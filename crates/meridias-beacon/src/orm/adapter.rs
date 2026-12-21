//! Concrete [`ErasedModel`] adapter (`ModelAdapter<M>`) and dynamic SQL query/write helpers.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use laravel::db::{AssertSqlSafe, Builder, Condition, Connection, Driver, col};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{GraphQLObject, ResolvedValue};
use crate::order_by::{
    DEFAULT_MAX_IN_MEMORY_ORDER_BY_ROWS, OrderByClause, OrderByHandler, SortDirection,
};
use crate::pagination::{
    ConnectionField, Cursor, CursorMode, PaginationArgs, PaginationType, PaginatorField,
    SimplePaginatorField, ZeroPerPageLengthAwarePaginator, ZeroPerPagePaginator, paginate_slice,
};
use crate::where_conditions::WhereConditionsHandler;

use super::filters::{
    ModelFilter, QuerySpec, apply_filters_qualified_for_model, json_to_db_value,
    resolve_where_conditions_into_spec,
};
use super::model::{
    AggregateFunction, ArgScopeFn, BuilderFn, BuilderRegistration, ColumnDescriptor,
    ErasedBuilderCallback, ErasedGlobalScopeCallback, ErasedModel, ErasedScopeCallback,
    GlobalScopeFn, GlobalScopeRegistration, GraphQLModel, RelationDescriptor, ScopeFn,
    ScopeRegistration, apply_erased_arg_scope, apply_erased_builder, apply_erased_global_scope,
    apply_erased_scope, downcast_builder,
};
use super::registry::ModelRegistry;
use super::relations::{DynamicRow, RelationSpec, extract_object_field_json, key_to_string};
use super::soft_deletes::apply_trashed_filter_qualified;
use super::writes::{
    delete_record, insert_record, numeric_aggregate_to_json, restore_record, update_record,
    upsert_record,
};

/// Concrete [`ErasedModel`] adapter wrapping a [`GraphQLModel`] type `M`.
#[derive(Clone)]
pub struct ModelAdapter<M: GraphQLModel> {
    scopes: BTreeMap<String, ErasedScopeCallback>,
    global_scopes: BTreeMap<String, ErasedGlobalScopeCallback>,
    builders: BTreeMap<String, ErasedBuilderCallback>,
    relations: BTreeMap<String, RelationSpec>,
    _marker: std::marker::PhantomData<fn() -> M>,
}

impl<M: GraphQLModel> fmt::Debug for ModelAdapter<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelAdapter")
            .field("model", &M::model_name())
            .field("table", &M::table_name())
            .field("scopes", &self.scopes.keys().collect::<Vec<_>>())
            .field(
                "global_scopes",
                &self.global_scopes.keys().collect::<Vec<_>>(),
            )
            .field("builders", &self.builders.keys().collect::<Vec<_>>())
            .field("relations", &self.relations.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl<M: GraphQLModel> Default for ModelAdapter<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M: GraphQLModel> ModelAdapter<M> {
    /// Creates a new adapter for model `M`, automatically merging `inventory`-discovered
    /// scopes, global scopes, builders, and `M::relation_specs()`.
    #[must_use]
    pub fn new() -> Self {
        let target = M::model_name();
        let mut scopes: BTreeMap<String, ErasedScopeCallback> = BTreeMap::new();
        let mut global_scopes: BTreeMap<String, ErasedGlobalScopeCallback> = BTreeMap::new();
        let mut builders: BTreeMap<String, ErasedBuilderCallback> = BTreeMap::new();
        let mut relations: BTreeMap<String, RelationSpec> = BTreeMap::new();

        for spec in M::relation_specs() {
            relations.insert(spec.name.clone(), spec);
        }

        for reg in inventory::iter::<ScopeRegistration> {
            if (reg.model_name)() == target {
                scopes.insert(reg.name.to_owned(), Arc::new(reg.apply));
            }
        }
        for reg in inventory::iter::<GlobalScopeRegistration> {
            if (reg.model_name)() == target {
                global_scopes.insert(reg.name.to_owned(), Arc::new(reg.apply));
            }
        }
        for reg in inventory::iter::<BuilderRegistration> {
            if (reg.model_name)() == target {
                builders.insert(reg.name.to_owned(), Arc::new(reg.apply));
            }
        }

        Self {
            scopes,
            global_scopes,
            builders,
            relations,
            _marker: std::marker::PhantomData,
        }
    }

    /// Registers (or overrides) a [`RelationSpec`] on this model adapter.
    #[must_use]
    pub fn with_relation(mut self, spec: RelationSpec) -> Self {
        self.relations.insert(spec.name.clone(), spec);
        self
    }

    /// Registers a no-argument query scope (`fn(Builder<M>) -> Builder<M>`).
    #[must_use]
    pub fn with_scope(mut self, name: impl Into<String>, scope: ScopeFn<M>) -> Self {
        self.scopes.insert(
            name.into(),
            Arc::new(move |b, arg| apply_erased_scope::<M>(b, arg, scope)),
        );
        self
    }

    /// Registers an argument-accepting query scope (`fn(Builder<M>, JsonValue) -> Builder<M>`).
    #[must_use]
    pub fn with_arg_scope(mut self, name: impl Into<String>, scope: ArgScopeFn<M>) -> Self {
        self.scopes.insert(
            name.into(),
            Arc::new(move |b, arg| apply_erased_arg_scope::<M>(b, arg, scope)),
        );
        self
    }

    /// Registers a global scope automatically applied unless excluded by `@withoutGlobalScopes`.
    #[must_use]
    pub fn with_global_scope(mut self, name: impl Into<String>, scope: GlobalScopeFn<M>) -> Self {
        self.global_scopes.insert(
            name.into(),
            Arc::new(move |b| apply_erased_global_scope::<M>(b, scope)),
        );
        self
    }

    /// Registers a custom `@builder(method: "...")` callback.
    #[must_use]
    pub fn with_builder(mut self, name: impl Into<String>, callback: BuilderFn<M>) -> Self {
        self.builders.insert(
            name.into(),
            Arc::new(move |b, val| apply_erased_builder::<M>(b, val, callback)),
        );
        self
    }

    fn build_query(&self, spec: &QuerySpec) -> Result<Builder<M>> {
        let mut query = laravel::model::__query::<M>();

        if let Some(conn) = M::connection_name()
            && M::META.connection != Some(conn)
        {
            query = query.connection(conn);
        }

        query = apply_trashed_filter_qualified(
            query,
            Some(M::table_name()),
            M::soft_delete_column(),
            spec.trashed,
        );

        // Apply active global scopes in deterministic name order.
        for (name, scope_fn) in &self.global_scopes {
            if spec.is_global_scope_active(name) {
                let boxed = scope_fn(Box::new(query))?;
                query = downcast_builder::<M>(
                    boxed,
                    &format!("Global scope `{name}` returned mismatched builder"),
                )?;
            }
        }

        // Apply explicit scopes.
        for inv in &spec.scopes {
            let scope_fn = self.scopes.get(&inv.name).ok_or_else(|| {
                MeridiasBeaconError::Directive(format!(
                    "Unknown scope `{}` on model `{}`",
                    inv.name,
                    M::model_name()
                ))
            })?;
            let boxed = scope_fn(Box::new(query), inv.argument.clone())?;
            query = downcast_builder::<M>(
                boxed,
                &format!("Scope `{}` returned mismatched builder", inv.name),
            )?;
        }

        // Apply custom @builder callbacks.
        for inv in &spec.builders {
            let builder_fn = self.builders.get(&inv.method).ok_or_else(|| {
                MeridiasBeaconError::Directive(format!(
                    "Unknown @builder method `{}` on model `{}`",
                    inv.method,
                    M::model_name()
                ))
            })?;
            let boxed = builder_fn(Box::new(query), inv.value.clone())?;
            query = downcast_builder::<M>(
                boxed,
                &format!("@builder `{}` returned mismatched builder", inv.method),
            )?;
        }

        // Apply all filters (supporting `orWhere` clauses), qualified with M::table_name()
        // so LEFT JOINs for relation @orderBy never cause ambiguous column references.
        query = apply_filters_qualified_for_model(
            query,
            &spec.filters,
            M::primary_key(),
            Some(M::table_name()),
            M::has_integer_key(),
        )?;

        // Apply pre-compiled `@whereConditions` / `@whereHasConditions` or lazily compile fallback.
        if !spec.compiled_conditions.0.is_empty() {
            for cond in &spec.compiled_conditions.0 {
                query = query.filter(cond.clone());
            }
        } else if !spec.where_conditions.is_empty() {
            let fallback_models = ModelRegistry::from_inventory();
            let handler = WhereConditionsHandler::new();
            for node in &spec.where_conditions {
                if !node.is_empty() {
                    let cond = handler.build_condition(node, self, &fallback_models)?;
                    query = query.filter(cond);
                }
            }
        }

        // Apply SQL `ORDER BY` directly when no relation/aggregate sort clauses are present.
        if !spec.order_by.is_empty() && !OrderByHandler::has_relation_clauses(&spec.order_by) {
            query = OrderByHandler::apply_column_orders(&spec.order_by, query);
        }

        if let Some(limit) = spec.limit {
            query = query.limit(limit);
        }

        Ok(query)
    }

    fn resolve_connection(&self) -> Result<Connection> {
        let conn = match M::connection_name().or(M::META.connection) {
            Some(name) => laravel::db::connection(name),
            None => laravel::db::default_connection(),
        };
        conn.map_err(|err| {
            MeridiasBeaconError::internal(format!("Database connection failed: {err}"))
        })
    }

    fn resolve_driver(&self) -> Option<Driver> {
        self.resolve_connection().ok().map(|c| c.driver())
    }

    fn build_query_with_relation_orders(
        &self,
        spec: &QuerySpec,
        models: &ModelRegistry,
    ) -> Result<Option<Builder<M>>> {
        let mut base_spec = spec.clone();
        let limit = base_spec.limit.take();
        let base_query = self.build_query(&base_spec)?;
        let allow_joins = self.global_scopes.is_empty()
            && spec.scopes.is_empty()
            && spec.builders.is_empty();
        let driver = self.resolve_driver();
        let Some(mut ordered) = OrderByHandler::try_apply_sql_orders(
            &spec.order_by,
            self,
            models,
            base_query,
            driver,
            allow_joins,
        )?
        else {
            return Ok(None);
        };
        if let Some(lim) = limit {
            ordered = ordered.limit(lim);
        }
        Ok(Some(ordered))
    }

    async fn fetch_paginated_from_builder(
        &self,
        base_spec: &QuerySpec,
        ordered_query: Builder<M>,
        pagination: &PaginationArgs,
    ) -> Result<ResolvedValue> {
        let mut count_spec = base_spec.clone();
        count_spec.order_by.clear();
        count_spec.limit = None;

        if pagination.is_unlimited() {
            let rows: Vec<M> = ordered_query.get().await.map_err(|err| {
                MeridiasBeaconError::internal(format!("Database unlimited pagination failed: {err}"))
            })?;
            let total = rows.len();
            let per_page = total.max(1);
            let items: Vec<ResolvedValue> = rows
                .into_iter()
                .map(|r| ResolvedValue::Object(Arc::new(r)))
                .collect();
            return Ok(match pagination.pagination_type {
                PaginationType::Paginator => PaginatorField::build(items, total, per_page, 1),
                PaginationType::Simple => SimplePaginatorField::build(items, false, per_page, 1),
                PaginationType::Connection => {
                    ConnectionField::build(items, 0, total, per_page, 1, false, false)
                }
            });
        }

        match pagination.pagination_type {
            PaginationType::Simple => {
                let window = pagination.resolve_window(None)?;
                let fetch_limit = window.limit.saturating_add(1) as u64;
                let mut rows: Vec<M> = ordered_query
                    .offset(window.offset as u64)
                    .limit(fetch_limit)
                    .get()
                    .await
                    .map_err(|err| {
                        MeridiasBeaconError::internal(format!(
                            "Database simple pagination failed: {err}"
                        ))
                    })?;

                let has_more = rows.len() > window.limit;
                if has_more {
                    rows.truncate(window.limit);
                }
                let items: Vec<ResolvedValue> = rows
                    .into_iter()
                    .map(|r| ResolvedValue::Object(Arc::new(r)))
                    .collect();
                Ok(SimplePaginatorField::build(
                    items,
                    has_more,
                    pagination.per_page(),
                    window.current_page,
                ))
            }
            PaginationType::Paginator => {
                let window = pagination.resolve_window(None)?;
                let (total, rows): (usize, Vec<M>) = if pagination.needs_total {
                    let cnt = self.fetch_count(&count_spec).await? as usize;
                    if cnt == 0 || window.offset >= cnt {
                        (cnt, Vec::new())
                    } else {
                        let fetched = ordered_query
                            .offset(window.offset as u64)
                            .limit(window.limit as u64)
                            .get()
                            .await
                            .map_err(|err| {
                                MeridiasBeaconError::internal(format!(
                                    "Database paginator query failed: {err}"
                                ))
                            })?;
                        (cnt, fetched)
                    }
                } else {
                    let fetch_limit = window.limit.saturating_add(1) as u64;
                    let mut fetched = ordered_query
                        .offset(window.offset as u64)
                        .limit(fetch_limit)
                        .get()
                        .await
                        .map_err(|err| {
                            MeridiasBeaconError::internal(format!(
                                "Database paginator query failed: {err}"
                            ))
                        })?;
                    let has_more = fetched.len() > window.limit;
                    if has_more {
                        fetched.truncate(window.limit);
                    }
                    let inferred = window
                        .offset
                        .saturating_add(fetched.len())
                        .saturating_add(usize::from(has_more));
                    (inferred, fetched)
                };

                let items: Vec<ResolvedValue> = rows
                    .into_iter()
                    .map(|r| ResolvedValue::Object(Arc::new(r)))
                    .collect();
                Ok(PaginatorField::build(
                    items,
                    total,
                    pagination.per_page(),
                    window.current_page,
                ))
            }
            PaginationType::Connection => {
                if pagination.last.is_none() {
                    let window = pagination.resolve_window(None)?;
                    if window.limit == 0 {
                        let total = if pagination.needs_total {
                            self.fetch_count(&count_spec).await? as usize
                        } else {
                            0
                        };
                        return Ok(ConnectionField::build(
                            Vec::new(),
                            window.offset,
                            total,
                            pagination.per_page(),
                            window.current_page,
                            window.offset < total,
                            window.offset > 0,
                        ));
                    }
                    if !pagination.needs_total {
                        let fetch_limit = window.limit.saturating_add(1) as u64;
                        let mut rows: Vec<M> = ordered_query
                            .offset(window.offset as u64)
                            .limit(fetch_limit)
                            .get()
                            .await
                            .map_err(|err| {
                                MeridiasBeaconError::internal(format!(
                                    "Database connection pagination failed: {err}"
                                ))
                            })?;
                        let has_next = rows.len() > window.limit;
                        if has_next {
                            rows.truncate(window.limit);
                        }
                        let count = rows.len();
                        let total = window
                            .offset
                            .saturating_add(count)
                            .saturating_add(usize::from(has_next));
                        let items: Vec<ResolvedValue> = rows
                            .into_iter()
                            .map(|r| ResolvedValue::Object(Arc::new(r)))
                            .collect();
                        return Ok(ConnectionField::build(
                            items,
                            window.offset,
                            total,
                            pagination.per_page(),
                            window.current_page,
                            has_next,
                            window.offset > 0,
                        ));
                    }

                    let total = self.fetch_count(&count_spec).await? as usize;
                    let rows: Vec<M> = if total == 0 || window.offset >= total {
                        Vec::new()
                    } else {
                        ordered_query
                            .offset(window.offset as u64)
                            .limit(window.limit as u64)
                            .get()
                            .await
                            .map_err(|err| {
                                MeridiasBeaconError::internal(format!(
                                    "Database connection pagination failed: {err}"
                                ))
                            })?
                    };
                    let count = rows.len();
                    let items: Vec<ResolvedValue> = rows
                        .into_iter()
                        .map(|r| ResolvedValue::Object(Arc::new(r)))
                        .collect();
                    return Ok(ConnectionField::build(
                        items,
                        window.offset,
                        total,
                        pagination.per_page(),
                        window.current_page,
                        window.offset.saturating_add(count) < total,
                        window.offset > 0,
                    ));
                }

                let total = self.fetch_count(&count_spec).await? as usize;
                let window = pagination.resolve_window(Some(total))?;
                let rows: Vec<M> = if window.limit == 0 {
                    Vec::new()
                } else {
                    ordered_query
                        .offset(window.offset as u64)
                        .limit(window.limit as u64)
                        .get()
                        .await
                        .map_err(|err| {
                            MeridiasBeaconError::internal(format!(
                                "Database connection pagination failed: {err}"
                            ))
                        })?
                };
                let count = rows.len();
                let items: Vec<ResolvedValue> = rows
                    .into_iter()
                    .map(|r| ResolvedValue::Object(Arc::new(r)))
                    .collect();
                Ok(ConnectionField::build(
                    items,
                    window.offset,
                    total,
                    pagination.per_page(),
                    window.current_page,
                    window.offset.saturating_add(count) < total,
                    window.offset > 0,
                ))
            }
        }
    }

    async fn fetch_keyset_connection(
        &self,
        base_spec: &QuerySpec,
        pagination: &PaginationArgs,
    ) -> Result<ResolvedValue> {
        let pk = M::primary_key();
        let table_name = M::table_name();

        // Build deterministic sort columns: explicit column @orderBy + PK tie-breaker.
        let mut sort_cols: Vec<(String, SortDirection)> = Vec::new();
        let mut has_pk = false;
        for clause in &base_spec.order_by {
            if let OrderByClause::Column { column, direction } = clause {
                if column == pk {
                    has_pk = true;
                }
                sort_cols.push((column.clone(), *direction));
            }
        }
        if !has_pk {
            let tie_dir = sort_cols
                .first()
                .map_or(SortDirection::Asc, |(_, d)| *d);
            sort_cols.push((pk.to_owned(), tie_dir));
        }

        let is_backward = pagination.last.is_some();
        let requested = if is_backward {
            pagination.last.unwrap_or(0)
        } else {
            pagination.first.or(pagination.default_count).unwrap_or(10)
        };

        let mut unfiltered_spec = base_spec.clone();
        unfiltered_spec.order_by.clear();
        unfiltered_spec.limit = None;

        if requested == 0 {
            let total = if pagination.needs_total {
                self.fetch_count(&unfiltered_spec).await? as usize
            } else {
                0
            };
            return Ok(ConnectionField::build_with_cursors(
                Vec::new(),
                total,
                0,
                1,
                false,
                false,
            ));
        }

        let mut query = self.build_query(&unfiltered_spec)?;

        // Apply optional `after` cursor bound (strictly greater in forward sort order).
        if let Some(after_cursor) = &pagination.after {
            let values = Cursor::decode_keyset(after_cursor)?;
            if values.len() != sort_cols.len() {
                return Err(MeridiasBeaconError::Execution(format!(
                    "Keyset cursor arity mismatch: expected {} sort value(s), got {}.",
                    sort_cols.len(),
                    values.len()
                )));
            }
            if let Some(cond) = build_keyset_bound_condition(table_name, &sort_cols, &values, false)
            {
                query = query.filter(cond);
            }
        }

        // Apply optional `before` cursor bound (strictly less in forward sort order).
        if let Some(before_cursor) = &pagination.before {
            let values = Cursor::decode_keyset(before_cursor)?;
            if values.len() != sort_cols.len() {
                return Err(MeridiasBeaconError::Execution(format!(
                    "Keyset cursor arity mismatch: expected {} sort value(s), got {}.",
                    sort_cols.len(),
                    values.len()
                )));
            }
            if let Some(cond) = build_keyset_bound_condition(table_name, &sort_cols, &values, true)
            {
                query = query.filter(cond);
            }
        }

        // Apply ORDER BY (reversed for backward `last` pagination, then reversed back in memory).
        for (col_name, dir) in &sort_cols {
            let effective_dir = if is_backward {
                match dir {
                    SortDirection::Asc => SortDirection::Desc,
                    SortDirection::Desc => SortDirection::Asc,
                }
            } else {
                *dir
            };
            let qcol = if col_name.contains('.') {
                col_name.clone()
            } else {
                format!("{table_name}.{col_name}")
            };
            query = match effective_dir {
                SortDirection::Asc => query.order_by(col(qcol).asc()),
                SortDirection::Desc => query.order_by(col(qcol).desc()),
            };
        }

        if pagination.is_unlimited() {
            let rows: Vec<M> = query.get().await.map_err(|err| {
                MeridiasBeaconError::internal(format!(
                    "Database keyset connection pagination failed: {err}"
                ))
            })?;
            let total = rows.len();
            let mut items_with_cursors = Vec::with_capacity(total);
            for row in rows {
                let obj: Arc<dyn GraphQLObject> = Arc::new(row);
                let mut key_vals = Vec::with_capacity(sort_cols.len());
                for (col_name, _) in &sort_cols {
                    key_vals.push(extract_object_field_json(obj.as_ref(), col_name));
                }
                let encoded = Cursor::encode_keyset(&key_vals)?;
                items_with_cursors.push((encoded, ResolvedValue::Object(obj)));
            }
            return Ok(ConnectionField::build_with_cursors(
                items_with_cursors,
                total,
                total.max(1),
                1,
                false,
                false,
            ));
        }

        let fetch_limit = requested.saturating_add(1) as u64;
        let mut rows: Vec<M> = query
            .limit(fetch_limit)
            .get()
            .await
            .map_err(|err| {
                MeridiasBeaconError::internal(format!(
                    "Database keyset connection pagination failed: {err}"
                ))
            })?;

        let has_more_in_dir = rows.len() > requested;
        if has_more_in_dir {
            rows.truncate(requested);
        }
        if is_backward {
            rows.reverse();
        }

        let (has_next, has_prev) = if is_backward {
            (pagination.before.is_some(), has_more_in_dir)
        } else {
            (has_more_in_dir, pagination.after.is_some())
        };

        let total = if pagination.needs_total {
            self.fetch_count(&unfiltered_spec).await? as usize
        } else {
            rows.len().saturating_add(usize::from(has_next))
        };

        let mut items_with_cursors = Vec::with_capacity(rows.len());
        for row in rows {
            let obj: Arc<dyn GraphQLObject> = Arc::new(row);
            let mut key_vals = Vec::with_capacity(sort_cols.len());
            for (col_name, _) in &sort_cols {
                key_vals.push(extract_object_field_json(obj.as_ref(), col_name));
            }
            let encoded = Cursor::encode_keyset(&key_vals)?;
            items_with_cursors.push((encoded, ResolvedValue::Object(obj)));
        }

        Ok(ConnectionField::build_with_cursors(
            items_with_cursors,
            total,
            requested,
            1,
            has_next,
            has_prev,
        ))
    }

    fn resolve_spec_conditions(&self, spec: &QuerySpec, models: &ModelRegistry) -> Result<QuerySpec> {
        let mut resolved = spec.clone();
        if !resolved.where_conditions.is_empty() && resolved.compiled_conditions.0.is_empty() {
            resolve_where_conditions_into_spec(
                &mut resolved,
                &WhereConditionsHandler::new(),
                self,
                models,
            )?;
        }
        Ok(resolved)
    }

    async fn zero_per_page_response(
        &self,
        base_spec: &QuerySpec,
        pagination: &PaginationArgs,
    ) -> Result<ResolvedValue> {
        match pagination.pagination_type {
            PaginationType::Simple => {
                Ok(ZeroPerPagePaginator::new(pagination.page).to_resolved_value())
            }
            PaginationType::Paginator => {
                let total = if pagination.needs_total {
                    self.fetch_count(base_spec).await? as usize
                } else {
                    0
                };
                Ok(ZeroPerPageLengthAwarePaginator::new(total, pagination.page).to_paginator_value())
            }
            PaginationType::Connection => {
                let total = if pagination.needs_total {
                    self.fetch_count(base_spec).await? as usize
                } else {
                    0
                };
                Ok(
                    ZeroPerPageLengthAwarePaginator::new(total, pagination.page)
                        .to_connection_value(),
                )
            }
        }
    }
}

#[async_trait]
impl<M: GraphQLModel> ErasedModel for ModelAdapter<M> {
    fn model_name(&self) -> &'static str {
        M::model_name()
    }

    fn table_name(&self) -> &'static str {
        M::table_name()
    }

    fn primary_key(&self) -> &'static str {
        M::primary_key()
    }

    fn connection_name(&self) -> Option<&'static str> {
        M::connection_name()
    }

    fn columns(&self) -> Vec<ColumnDescriptor> {
        M::columns()
    }

    fn writable_columns(&self) -> Vec<ColumnDescriptor> {
        M::writable_columns()
    }

    fn relations(&self) -> Vec<RelationDescriptor> {
        M::relations()
    }

    fn relation_specs(&self) -> Vec<RelationSpec> {
        self.relations.values().cloned().collect()
    }

    fn relation_spec(&self, name: &str) -> Option<RelationSpec> {
        self.relations.get(name).cloned()
    }

    fn morph_name(&self) -> &'static str {
        M::morph_name()
    }

    fn has_timestamps(&self) -> bool {
        M::has_timestamps()
    }

    fn has_integer_key(&self) -> bool {
        M::has_integer_key()
    }

    fn soft_delete_column(&self) -> Option<&'static str> {
        M::soft_delete_column()
    }

    fn with_extensions(
        &self,
        scopes: BTreeMap<String, ErasedScopeCallback>,
        global_scopes: BTreeMap<String, ErasedGlobalScopeCallback>,
        builders: BTreeMap<String, ErasedBuilderCallback>,
    ) -> Arc<dyn ErasedModel> {
        let mut next = self.clone();
        next.scopes.extend(scopes);
        next.global_scopes.extend(global_scopes);
        next.builders.extend(builders);
        Arc::new(next)
    }

    fn with_relations(&self, relations: BTreeMap<String, RelationSpec>) -> Arc<dyn ErasedModel> {
        let mut next = self.clone();
        next.relations.extend(relations);
        Arc::new(next)
    }

    async fn query_all(&self, spec: &QuerySpec) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        if OrderByHandler::has_relation_clauses(&spec.order_by) {
            let fallback_models = ModelRegistry::from_inventory();
            return self.query_all_with_models(spec, &fallback_models).await;
        }
        let query = self.build_query(spec)?;
        let rows: Vec<M> = query
            .get()
            .await
            .map_err(|err| MeridiasBeaconError::internal(format!("Database query failed: {err}")))?;

        Ok(rows
            .into_iter()
            .map(|row| Arc::new(row) as Arc<dyn GraphQLObject>)
            .collect())
    }

    async fn query_all_with_models(
        &self,
        spec: &QuerySpec,
        models: &ModelRegistry,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let mut resolved_spec = self.resolve_spec_conditions(spec, models)?;

        if !OrderByHandler::has_relation_clauses(&resolved_spec.order_by) {
            let query = self.build_query(&resolved_spec)?;
            let rows: Vec<M> = query.get().await.map_err(|err| {
                MeridiasBeaconError::internal(format!("Database query failed: {err}"))
            })?;
            return Ok(rows
                .into_iter()
                .map(|row| Arc::new(row) as Arc<dyn GraphQLObject>)
                .collect());
        }

        if let Some(ordered_query) = self.build_query_with_relation_orders(&resolved_spec, models)?
        {
            let rows: Vec<M> = ordered_query.get().await.map_err(|err| {
                MeridiasBeaconError::internal(format!("Database query failed: {err}"))
            })?;
            return Ok(rows
                .into_iter()
                .map(|row| Arc::new(row) as Arc<dyn GraphQLObject>)
                .collect());
        }

        // Unpushable fallback (e.g. `@morphTo`, `*Through`, cross-connection):
        // check row count cap before materializing into memory to prevent OOM.
        let mut count_spec = resolved_spec.clone();
        count_spec.limit = None;
        count_spec.order_by.clear();
        let row_count = self.fetch_count(&count_spec).await? as usize;
        if row_count > DEFAULT_MAX_IN_MEMORY_ORDER_BY_ROWS {
            return Err(MeridiasBeaconError::Execution(format!(
                "In-memory @orderBy relation fallback on `{}` refused to load {row_count} rows (limit: {DEFAULT_MAX_IN_MEMORY_ORDER_BY_ROWS}).",
                M::model_name()
            )));
        }

        let limit = resolved_spec.limit.take();
        let query = self.build_query(&resolved_spec)?;
        let rows: Vec<M> = query
            .get()
            .await
            .map_err(|err| MeridiasBeaconError::internal(format!("Database query failed: {err}")))?;
        let mut objects: Vec<Arc<dyn GraphQLObject>> = rows
            .into_iter()
            .map(|row| Arc::new(row) as Arc<dyn GraphQLObject>)
            .collect();
        OrderByHandler::sort_objects_by_relations(
            &mut objects,
            M::model_name(),
            &resolved_spec.order_by,
            models,
        )
        .await?;
        if let Some(lim) = limit {
            objects.truncate(lim as usize);
        }
        Ok(objects)
    }

    async fn fetch_by_column_in(
        &self,
        column: &str,
        values: &[JsonValue],
        spec: &QuerySpec,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        if values.is_empty() {
            return Ok(Vec::new());
        }
        let mut batch_spec = spec.clone();
        batch_spec.filters.push(ModelFilter::In {
            column: column.to_owned(),
            values: values.to_vec(),
        });
        self.query_all(&batch_spec).await
    }

    async fn fetch_partitioned_page(
        &self,
        partition_col: &str,
        partition_values: &[JsonValue],
        spec: &QuerySpec,
        offset: usize,
        limit: usize,
        include_totals: bool,
    ) -> Result<Option<(Vec<Arc<dyn GraphQLObject>>, HashMap<String, u64>)>> {
        if partition_values.is_empty() || limit == 0 {
            return Ok(Some((Vec::new(), HashMap::new())));
        }
        if OrderByHandler::has_relation_clauses(&spec.order_by)
            || !is_safe_ident(partition_col)
        {
            return Ok(None);
        }

        let mut base_spec = spec.clone();
        base_spec.limit = None;
        base_spec.order_by.clear();
        base_spec.filters.push(ModelFilter::In {
            column: partition_col.to_owned(),
            values: partition_values.to_vec(),
        });

        let base_query = self.build_query(&base_spec)?;
        let conn = self.resolve_connection()?;
        let driver = conn.driver();
        let base_sql = base_query.to_sql().map_err(|err| {
            MeridiasBeaconError::internal(format!("Failed to compile partitioned query: {err}"))
        })?;

        let q = |ident: &str| quote_ident(driver, ident);
        let part_q = q(partition_col);
        let pk_q = q(M::primary_key());

        let mut order_parts: Vec<String> = Vec::new();
        for clause in &spec.order_by {
            if let OrderByClause::Column { column, direction } = clause {
                if !is_safe_ident(column) {
                    return Ok(None);
                }
                let dir_sql = match direction {
                    SortDirection::Asc => "ASC",
                    SortDirection::Desc => "DESC",
                };
                order_parts.push(format!("__b.{} {dir_sql}", q(column)));
            }
        }
        if order_parts.is_empty() {
            order_parts.push(format!("__b.{pk_q} ASC"));
        }
        let order_sql = order_parts.join(", ");

        let select_cols: Vec<String> = M::META
            .columns
            .iter()
            .map(|c| format!("__w.{}", q(c.name)))
            .collect();
        if select_cols.is_empty() {
            return Ok(None);
        }
        let select_list = select_cols.join(", ");
        let end = offset.saturating_add(limit);

        if include_totals {
            struct WindowedRowWithTotal<T> {
                model: T,
                total: i64,
            }

            impl<T: laravel::db::FromRow> laravel::db::FromRow for WindowedRowWithTotal<T> {
                fn from_row(row: &laravel::db::Row) -> laravel::Result<Self> {
                    let model = T::from_row(row)?;
                    let total = row.try_get::<i64>("__beacon_total")?;
                    Ok(Self { model, total })
                }

                fn __read_from(&mut self, connection: &Arc<str>) {
                    self.model.__read_from(connection);
                }
            }

            let wrapped_sql = format!(
                "SELECT {select_list}, __w.__beacon_total FROM (\
                    SELECT __b.*, \
                        ROW_NUMBER() OVER (PARTITION BY __b.{part_q} ORDER BY {order_sql}) AS __beacon_rn, \
                        COUNT(*) OVER (PARTITION BY __b.{part_q}) AS __beacon_total \
                    FROM ({}) AS __b\
                ) AS __w \
                WHERE __w.__beacon_rn > {offset} AND __w.__beacon_rn <= {end} \
                ORDER BY __w.{part_q} ASC, __w.__beacon_rn ASC",
                base_sql.text()
            );

            let mut raw_q = conn.query(AssertSqlSafe(wrapped_sql));
            for binding in base_sql.bindings().iter().cloned() {
                raw_q = raw_q.bind(binding);
            }

            let rows: Vec<WindowedRowWithTotal<M>> = raw_q.select_as().await.map_err(|err| {
                MeridiasBeaconError::internal(format!("Partitioned window pagination failed: {err}"))
            })?;

            let mut objects = Vec::with_capacity(rows.len());
            let mut totals = HashMap::new();
            for row in rows {
                let obj: Arc<dyn GraphQLObject> = Arc::new(row.model);
                let fk_val = extract_object_field_json(obj.as_ref(), partition_col);
                if !fk_val.is_null() {
                    let key = key_to_string(&fk_val);
                    totals.entry(key).or_insert(row.total.max(0) as u64);
                }
                objects.push(obj);
            }
            return Ok(Some((objects, totals)));
        }

        let wrapped_sql = format!(
            "SELECT {select_list} FROM (\
                SELECT __b.*, ROW_NUMBER() OVER (PARTITION BY __b.{part_q} ORDER BY {order_sql}) AS __beacon_rn \
                FROM ({}) AS __b\
            ) AS __w \
            WHERE __w.__beacon_rn > {offset} AND __w.__beacon_rn <= {end} \
            ORDER BY __w.{part_q} ASC, __w.__beacon_rn ASC",
            base_sql.text()
        );

        let mut raw_q = conn.query(AssertSqlSafe(wrapped_sql));
        for binding in base_sql.bindings().iter().cloned() {
            raw_q = raw_q.bind(binding);
        }

        let rows: Vec<M> = raw_q.select_as().await.map_err(|err| {
            MeridiasBeaconError::internal(format!("Partitioned window pagination failed: {err}"))
        })?;

        Ok(Some((
            rows.into_iter()
                .map(|r| Arc::new(r) as Arc<dyn GraphQLObject>)
                .collect(),
            HashMap::new(),
        )))
    }

    async fn fetch_partitioned_counts(
        &self,
        partition_col: &str,
        partition_values: &[JsonValue],
        spec: &QuerySpec,
    ) -> Result<Option<HashMap<String, u64>>> {
        if partition_values.is_empty() {
            return Ok(Some(HashMap::new()));
        }
        if !is_safe_ident(partition_col) {
            return Ok(None);
        }

        let mut base_spec = spec.clone();
        base_spec.limit = None;
        base_spec.order_by.clear();
        base_spec.filters.push(ModelFilter::In {
            column: partition_col.to_owned(),
            values: partition_values.to_vec(),
        });

        let base_query = self.build_query(&base_spec)?;
        let conn = self.resolve_connection()?;
        let driver = conn.driver();
        let base_sql = base_query.to_sql().map_err(|err| {
            MeridiasBeaconError::internal(format!("Failed to compile partitioned count query: {err}"))
        })?;

        let part_q = quote_ident(driver, partition_col);
        let wrapped_sql = format!(
            "SELECT __b.{part_q} AS __beacon_part, COUNT(*) AS __beacon_cnt \
            FROM ({}) AS __b \
            GROUP BY __b.{part_q}",
            base_sql.text()
        );

        let mut raw_q = conn.query(AssertSqlSafe(wrapped_sql));
        for binding in base_sql.bindings().iter().cloned() {
            raw_q = raw_q.bind(binding);
        }

        let rows: Vec<DynamicRow> = match raw_q.select_as().await {
            Ok(r) => r,
            Err(_) => return Ok(None),
        };

        let mut counts = HashMap::with_capacity(rows.len());
        for row in rows {
            if let (Some(part_val), Some(cnt_val)) = (
                row.columns.get("__beacon_part"),
                row.columns.get("__beacon_cnt"),
            ) {
                let cnt = cnt_val
                    .as_u64()
                    .or_else(|| cnt_val.as_i64().and_then(|n| u64::try_from(n).ok()))
                    .or_else(|| cnt_val.as_str().and_then(|s| s.parse::<u64>().ok()))
                    .unwrap_or(0);
                counts.insert(key_to_string(part_val), cnt);
            }
        }
        Ok(Some(counts))
    }

    async fn fetch_paginated(
        &self,
        spec: &QuerySpec,
        pagination: &PaginationArgs,
    ) -> Result<ResolvedValue> {
        if OrderByHandler::has_relation_clauses(&spec.order_by) {
            let fallback_models = ModelRegistry::from_inventory();
            return self
                .fetch_paginated_with_models(spec, pagination, &fallback_models)
                .await;
        }
        let mut base_spec = spec.clone();
        base_spec.limit = None;

        // Zero-per-page fast path (`first: 0` / `last: 0`): skip fetching any rows!
        if pagination.is_zero_per_page() {
            return self.zero_per_page_response(&base_spec, pagination).await;
        }

        // Opt-in O(log N) keyset cursor pagination for `CONNECTION`.
        if pagination.pagination_type == PaginationType::Connection
            && pagination.cursor_mode == CursorMode::Keyset
        {
            return self.fetch_keyset_connection(&base_spec, pagination).await;
        }

        // Unlimited mode (`first: null` with `allowUnlimited`): single query with no LIMIT/OFFSET or COUNT(*).
        if pagination.is_unlimited() {
            let rows: Vec<M> = self.build_query(&base_spec)?.get().await.map_err(|err| {
                MeridiasBeaconError::internal(format!("Database unlimited pagination failed: {err}"))
            })?;
            let total = rows.len();
            let per_page = total.max(1);
            let items: Vec<ResolvedValue> = rows
                .into_iter()
                .map(|r| ResolvedValue::Object(Arc::new(r)))
                .collect();
            return Ok(match pagination.pagination_type {
                PaginationType::Paginator => PaginatorField::build(items, total, per_page, 1),
                PaginationType::Simple => SimplePaginatorField::build(items, false, per_page, 1),
                PaginationType::Connection => {
                    ConnectionField::build(items, 0, total, per_page, 1, false, false)
                }
            });
        }

        match pagination.pagination_type {
            PaginationType::Simple => {
                let window = pagination.resolve_window(None)?;
                let fetch_limit = window.limit.saturating_add(1) as u64;
                let query = self
                    .build_query(&base_spec)?
                    .offset(window.offset as u64)
                    .limit(fetch_limit);
                let mut rows: Vec<M> = query.get().await.map_err(|err| {
                    MeridiasBeaconError::internal(format!("Database simple pagination failed: {err}"))
                })?;

                let has_more = rows.len() > window.limit;
                if has_more {
                    rows.truncate(window.limit);
                }
                let items: Vec<ResolvedValue> = rows
                    .into_iter()
                    .map(|r| ResolvedValue::Object(Arc::new(r)))
                    .collect();
                Ok(SimplePaginatorField::build(
                    items,
                    has_more,
                    pagination.per_page(),
                    window.current_page,
                ))
            }
            PaginationType::Paginator => {
                let window = pagination.resolve_window(None)?;

                let (total, rows): (usize, Vec<M>) = if pagination.needs_total {
                    let cnt = self.fetch_count(&base_spec).await? as usize;
                    if cnt == 0 || window.offset >= cnt {
                        (cnt, Vec::new())
                    } else {
                        let fetched = self
                            .build_query(&base_spec)?
                            .offset(window.offset as u64)
                            .limit(window.limit as u64)
                            .get()
                            .await
                            .map_err(|err| {
                                MeridiasBeaconError::internal(format!(
                                    "Database paginator query failed: {err}"
                                ))
                            })?;
                        (cnt, fetched)
                    }
                } else {
                    // Zero-COUNT fast path: fetch `limit + 1` rows in 1 SQL query so
                    // `paginatorInfo { count currentPage firstItem lastItem perPage hasMorePages }`
                    // are all exact without running `COUNT(*)`.
                    let fetch_limit = window.limit.saturating_add(1) as u64;
                    let mut fetched = self
                        .build_query(&base_spec)?
                        .offset(window.offset as u64)
                        .limit(fetch_limit)
                        .get()
                        .await
                        .map_err(|err| {
                            MeridiasBeaconError::internal(format!(
                                "Database paginator query failed: {err}"
                            ))
                        })?;
                    let has_more = fetched.len() > window.limit;
                    if has_more {
                        fetched.truncate(window.limit);
                    }
                    let inferred = window
                        .offset
                        .saturating_add(fetched.len())
                        .saturating_add(usize::from(has_more));
                    (inferred, fetched)
                };

                let items: Vec<ResolvedValue> = rows
                    .into_iter()
                    .map(|r| ResolvedValue::Object(Arc::new(r)))
                    .collect();
                Ok(PaginatorField::build(
                    items,
                    total,
                    pagination.per_page(),
                    window.current_page,
                ))
            }
            PaginationType::Connection => {
                if pagination.last.is_none() {
                    let window = pagination.resolve_window(None)?;
                    if window.limit == 0 {
                        let total = if pagination.needs_total {
                            self.fetch_count(&base_spec).await? as usize
                        } else {
                            0
                        };
                        let has_next = window.offset < total;
                        let has_prev = window.offset > 0;
                        return Ok(ConnectionField::build(
                            Vec::new(),
                            window.offset,
                            total,
                            pagination.per_page(),
                            window.current_page,
                            has_next,
                            has_prev,
                        ));
                    }

                    if !pagination.needs_total {
                        // Zero-COUNT fast path: fetch `limit + 1` rows in 1 SQL query to detect `hasNextPage`.
                        let fetch_limit = window.limit.saturating_add(1) as u64;
                        let mut rows: Vec<M> = self
                            .build_query(&base_spec)?
                            .offset(window.offset as u64)
                            .limit(fetch_limit)
                            .get()
                            .await
                            .map_err(|err| {
                                MeridiasBeaconError::internal(format!(
                                    "Database connection pagination failed: {err}"
                                ))
                            })?;
                        let has_next = rows.len() > window.limit;
                        if has_next {
                            rows.truncate(window.limit);
                        }
                        let count = rows.len();
                        let total = window
                            .offset
                            .saturating_add(count)
                            .saturating_add(usize::from(has_next));
                        let has_prev = window.offset > 0;
                        let items: Vec<ResolvedValue> = rows
                            .into_iter()
                            .map(|r| ResolvedValue::Object(Arc::new(r)))
                            .collect();
                        return Ok(ConnectionField::build(
                            items,
                            window.offset,
                            total,
                            pagination.per_page(),
                            window.current_page,
                            has_next,
                            has_prev,
                        ));
                    }

                    // Forward connection needing exact `total`.
                    let total = self.fetch_count(&base_spec).await? as usize;
                    let rows: Vec<M> = if total == 0 || window.offset >= total {
                        Vec::new()
                    } else {
                        self.build_query(&base_spec)?
                            .offset(window.offset as u64)
                            .limit(window.limit as u64)
                            .get()
                            .await
                            .map_err(|err| {
                                MeridiasBeaconError::internal(format!(
                                    "Database connection pagination failed: {err}"
                                ))
                            })?
                    };
                    let count = rows.len();
                    let has_next = window.offset.saturating_add(count) < total;
                    let has_prev = window.offset > 0;
                    let items: Vec<ResolvedValue> = rows
                        .into_iter()
                        .map(|r| ResolvedValue::Object(Arc::new(r)))
                        .collect();
                    return Ok(ConnectionField::build(
                        items,
                        window.offset,
                        total,
                        pagination.per_page(),
                        window.current_page,
                        has_next,
                        has_prev,
                    ));
                }

                // Backward Relay pagination (`last` / `before`) needs total to compute starting offset.
                let total = self.fetch_count(&base_spec).await? as usize;
                let window = pagination.resolve_window(Some(total))?;
                let rows: Vec<M> = if window.limit == 0 {
                    Vec::new()
                } else {
                    let query = self
                        .build_query(&base_spec)?
                        .offset(window.offset as u64)
                        .limit(window.limit as u64);
                    query.get().await.map_err(|err| {
                        MeridiasBeaconError::internal(format!(
                            "Database connection pagination failed: {err}"
                        ))
                    })?
                };
                let count = rows.len();
                let has_next = window.offset.saturating_add(count) < total;
                let has_prev = window.offset > 0;
                let items: Vec<ResolvedValue> = rows
                    .into_iter()
                    .map(|r| ResolvedValue::Object(Arc::new(r)))
                    .collect();
                Ok(ConnectionField::build(
                    items,
                    window.offset,
                    total,
                    pagination.per_page(),
                    window.current_page,
                    has_next,
                    has_prev,
                ))
            }
        }
    }

    async fn fetch_paginated_with_models(
        &self,
        spec: &QuerySpec,
        pagination: &PaginationArgs,
        models: &ModelRegistry,
    ) -> Result<ResolvedValue> {
        let resolved_spec = self.resolve_spec_conditions(spec, models)?;

        if !OrderByHandler::has_relation_clauses(&resolved_spec.order_by) {
            return self.fetch_paginated(&resolved_spec, pagination).await;
        }

        let mut base_spec = resolved_spec;
        base_spec.limit = None;
        if pagination.is_zero_per_page() {
            return self.zero_per_page_response(&base_spec, pagination).await;
        }

        if let Some(ordered_query) = self.build_query_with_relation_orders(&base_spec, models)? {
            return self
                .fetch_paginated_from_builder(&base_spec, ordered_query, pagination)
                .await;
        }

        let objects = self.query_all_with_models(&base_spec, models).await?;
        let items: Vec<ResolvedValue> = objects.into_iter().map(ResolvedValue::Object).collect();
        paginate_slice(items, pagination)
    }

    async fn fetch_first(&self, spec: &QuerySpec) -> Result<Option<Arc<dyn GraphQLObject>>> {
        if OrderByHandler::has_relation_clauses(&spec.order_by) {
            let fallback_models = ModelRegistry::from_inventory();
            return self.fetch_first_with_models(spec, &fallback_models).await;
        }
        let query = self.build_query(spec)?;
        let row: Option<M> = query
            .first()
            .await
            .map_err(|err| MeridiasBeaconError::internal(format!("Database query failed: {err}")))?;

        Ok(row.map(|r| Arc::new(r) as Arc<dyn GraphQLObject>))
    }

    async fn fetch_first_with_models(
        &self,
        spec: &QuerySpec,
        models: &ModelRegistry,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let resolved_spec = self.resolve_spec_conditions(spec, models)?;

        if !OrderByHandler::has_relation_clauses(&resolved_spec.order_by) {
            return self.fetch_first(&resolved_spec).await;
        }

        let mut first_spec = resolved_spec;
        first_spec.limit = Some(1);
        if let Some(ordered_query) = self.build_query_with_relation_orders(&first_spec, models)? {
            let row: Option<M> = ordered_query.first().await.map_err(|err| {
                MeridiasBeaconError::internal(format!("Database query failed: {err}"))
            })?;
            return Ok(row.map(|r| Arc::new(r) as Arc<dyn GraphQLObject>));
        }

        Ok(self
            .query_all_with_models(&first_spec, models)
            .await?
            .into_iter()
            .next())
    }

    async fn fetch_find(
        &self,
        spec: &QuerySpec,
        fail: bool,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let mut find_spec = spec.clone();
        find_spec.limit = Some(2);
        let query = self.build_query(&find_spec)?;
        let mut rows: Vec<M> = query
            .get()
            .await
            .map_err(|err| MeridiasBeaconError::internal(format!("Database query failed: {err}")))?;

        match rows.len() {
            0 => {
                if fail {
                    Err(MeridiasBeaconError::model_not_found(
                        M::model_name(),
                        format!("No query results for model [{}].", M::model_name()),
                    ))
                } else {
                    Ok(None)
                }
            }
            1 => Ok(Some(Arc::new(rows.remove(0)) as Arc<dyn GraphQLObject>)),
            _ => Err(MeridiasBeaconError::Execution(format!(
                "The query for @find on model [{}] returned more than one result.",
                M::model_name()
            ))),
        }
    }

    async fn fetch_count(&self, spec: &QuerySpec) -> Result<u64> {
        let query = self.build_query(spec)?;
        query
            .count()
            .await
            .map_err(|err| MeridiasBeaconError::internal(format!("Database count failed: {err}")))
    }

    async fn fetch_aggregate(
        &self,
        function: AggregateFunction,
        column: &str,
        spec: &QuerySpec,
    ) -> Result<JsonValue> {
        let mut query = self.build_query(spec)?;
        match function {
            AggregateFunction::Count => {
                if column != "*" && !column.trim().is_empty() {
                    query = query.filter(col(column).is_not_null());
                }
                let count = query.count().await.map_err(|err| {
                    MeridiasBeaconError::internal(format!("Database COUNT aggregate failed: {err}"))
                })?;
                Ok(JsonValue::from(count))
            }
            AggregateFunction::Sum => match query.sum::<i64>(column).await {
                Ok(val) => Ok(val.map_or(JsonValue::Null, JsonValue::from)),
                Err(_) => {
                    let sum: Option<f64> = query.sum(column).await.map_err(|err| {
                        MeridiasBeaconError::internal(format!("Database SUM aggregate failed: {err}"))
                    })?;
                    Ok(numeric_aggregate_to_json(sum))
                }
            },
            AggregateFunction::Avg => {
                let avg: Option<f64> = query.avg(column).await.map_err(|err| {
                    MeridiasBeaconError::internal(format!("Database AVG aggregate failed: {err}"))
                })?;
                Ok(avg.map_or(JsonValue::Null, JsonValue::from))
            }
            AggregateFunction::Min => match query.min::<i64>(column).await {
                Ok(val) => Ok(val.map_or(JsonValue::Null, JsonValue::from)),
                Err(_) => match query.min::<f64>(column).await {
                    Ok(val) => Ok(numeric_aggregate_to_json(val)),
                    Err(_) => {
                        let s: Option<String> = query.min(column).await.map_err(|err| {
                            MeridiasBeaconError::internal(format!(
                                "Database MIN aggregate failed: {err}"
                            ))
                        })?;
                        Ok(s.map_or(JsonValue::Null, JsonValue::String))
                    }
                },
            },
            AggregateFunction::Max => match query.max::<i64>(column).await {
                Ok(val) => Ok(val.map_or(JsonValue::Null, JsonValue::from)),
                Err(_) => match query.max::<f64>(column).await {
                    Ok(val) => Ok(numeric_aggregate_to_json(val)),
                    Err(_) => {
                        let s: Option<String> = query.max(column).await.map_err(|err| {
                            MeridiasBeaconError::internal(format!(
                                "Database MAX aggregate failed: {err}"
                            ))
                        })?;
                        Ok(s.map_or(JsonValue::Null, JsonValue::String))
                    }
                },
            },
        }
    }

    async fn find_by_column(
        &self,
        column: &str,
        value: &JsonValue,
        scope: Option<&str>,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let mut spec = QuerySpec::new().with_filter(ModelFilter::Eq {
            column: column.to_owned(),
            value: value.clone(),
        });
        if let Some(scope_name) = scope {
            spec = spec.with_scope(scope_name);
        }
        self.fetch_first(&spec).await
    }

    async fn find_by_pk_with_trashed(
        &self,
        id: &JsonValue,
        trashed: TrashedMode,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let spec = QuerySpec::new()
            .with_trashed(trashed)
            .without_all_global_scopes()
            .with_filter(ModelFilter::WhereKey { value: id.clone() });
        self.fetch_first(&spec).await
    }

    async fn insert_record(
        &self,
        values: &JsonMap<String, JsonValue>,
    ) -> Result<Arc<dyn GraphQLObject>> {
        insert_record::<M>(self, values).await
    }

    async fn update_record(
        &self,
        id: &JsonValue,
        values: &JsonMap<String, JsonValue>,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        update_record::<M>(self, id, values).await
    }

    async fn upsert_record(
        &self,
        values: &JsonMap<String, JsonValue>,
        unique_by: Option<&[String]>,
    ) -> Result<Arc<dyn GraphQLObject>> {
        upsert_record::<M>(self, values, unique_by).await
    }

    async fn delete_record(
        &self,
        id: &JsonValue,
        force: bool,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        delete_record::<M>(self, id, force).await
    }

    async fn restore_record(&self, id: &JsonValue) -> Result<Option<Arc<dyn GraphQLObject>>> {
        restore_record::<M>(self, id).await
    }
}

fn is_safe_ident(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn quote_ident(driver: Driver, ident: &str) -> String {
    match driver {
        Driver::MySql | Driver::MariaDb => format!("`{ident}`"),
        _ => format!("\"{ident}\""),
    }
}

/// Builds a driver-agnostic lexicographic keyset bound condition:
/// `(c0 op0 v0) OR (c0 = v0 AND c1 op1 v1) OR ...`
///
/// When `is_before == false` (`after` cursor): compares strictly AFTER `values` in `sort_cols` order.
/// When `is_before == true` (`before` cursor): compares strictly BEFORE `values` in `sort_cols` order.
fn build_keyset_bound_condition(
    table_name: &str,
    sort_cols: &[(String, SortDirection)],
    values: &[JsonValue],
    is_before: bool,
) -> Option<Condition> {
    let mut disjuncts: Option<Condition> = None;

    for i in 0..sort_cols.len() {
        let mut prefix: Option<Condition> = None;
        for j in 0..i {
            let qcol = qualify_keyset_col(table_name, &sort_cols[j].0);
            let eq_cond = if values[j].is_null() {
                col(qcol).is_null()
            } else {
                col(qcol).eq(json_to_db_value(&values[j]))
            };
            prefix = Some(match prefix {
                Some(p) => p & eq_cond,
                None => eq_cond,
            });
        }

        let (ref col_name, dir) = sort_cols[i];
        let qcol = qualify_keyset_col(table_name, col_name);
        let want_gt = match (dir, is_before) {
            (SortDirection::Asc, false) | (SortDirection::Desc, true) => true,
            (SortDirection::Desc, false) | (SortDirection::Asc, true) => false,
        };

        let cmp_cond = if values[i].is_null() {
            // Treat NULL as smallest: strictly greater than NULL is IS NOT NULL;
            // nothing is strictly less than NULL.
            if want_gt {
                col(qcol).is_not_null()
            } else {
                continue;
            }
        } else if want_gt {
            col(qcol).gt(json_to_db_value(&values[i]))
        } else {
            col(qcol).lt(json_to_db_value(&values[i]))
        };

        let branch = match prefix {
            Some(p) => p & cmp_cond,
            None => cmp_cond,
        };
        disjuncts = Some(match disjuncts {
            Some(prev) => prev | branch,
            None => branch,
        });
    }

    disjuncts
}

fn qualify_keyset_col(table_name: &str, col_name: &str) -> String {
    if col_name.contains('.') {
        col_name.to_owned()
    } else {
        format!("{table_name}.{col_name}")
    }
}
