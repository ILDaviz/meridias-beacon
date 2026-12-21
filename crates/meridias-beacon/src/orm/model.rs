//! GraphQL model trait, metadata descriptors, scope/builder registrations, and erased model trait.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use laravel::db::Builder;
use laravel::model::Model;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{GraphQLObject, ResolvedValue};
use crate::pagination::PaginationArgs;

use super::filters::{ModelFilter, QuerySpec, ScopeInvocation};
use super::registry::ModelRegistry;
use super::relations::RelationSpec;

/// Metadata describing a single database column on a [`GraphQLModel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDescriptor {
    /// Exact SQL column name.
    pub name: &'static str,
    /// Exact Rust struct field name.
    pub field: &'static str,
    /// Whether `create` requires this column to be provided.
    pub required: bool,
    /// Whether this column is the model's primary key.
    pub is_primary_key: bool,
    /// Whether this column is a managed timestamp (`created_at` / `updated_at`).
    pub is_timestamp: bool,
    /// Names of `#[belongs_to]` relations backed by this column.
    pub relations: &'static [&'static str],
}

/// Kind of ORM relation declared on a [`GraphQLModel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelationKind {
    /// `#[belongs_to]`
    BelongsTo,
    /// `#[has_one]`
    HasOne,
    /// `#[has_many]`
    HasMany,
    /// `#[belongs_to_many]`
    BelongsToMany,
    /// `#[has_one_through]`
    HasOneThrough,
    /// `#[has_many_through]`
    HasManyThrough,
    /// `#[morph_to]`
    MorphTo,
    /// `#[morph_one]`
    MorphOne,
    /// `#[morph_many]`
    MorphMany,
    /// `#[morph_to_many]`
    MorphToMany,
    /// `#[morphed_by_many]`
    MorphedByMany,
}

/// Metadata describing an ORM relation field declared on a [`GraphQLModel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationDescriptor {
    /// Exact Rust field / relation name.
    pub name: &'static str,
    /// Relation cardinality/type.
    pub kind: RelationKind,
    /// Target model type name (e.g. `"User"`, `"Comment"`).
    pub target: &'static str,
}

/// Supported SQL aggregate functions for `@aggregate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AggregateFunction {
    /// `COUNT`
    Count,
    /// `SUM`
    Sum,
    /// `AVG`
    Avg,
    /// `MIN`
    Min,
    /// `MAX`
    Max,
}

impl AggregateFunction {
    /// Parses a GraphQL `AggregateFunction` enum name (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`).
    pub fn from_graphql_name(name: &str) -> Result<Self> {
        match name.trim().to_ascii_uppercase().as_str() {
            "COUNT" => Ok(Self::Count),
            "SUM" => Ok(Self::Sum),
            "AVG" => Ok(Self::Avg),
            "MIN" => Ok(Self::Min),
            "MAX" => Ok(Self::Max),
            other => Err(MeridiasBeaconError::directive(format!(
                "Unknown AggregateFunction `{other}`; expected COUNT, SUM, AVG, MIN, or MAX."
            ))),
        }
    }
}

/// Trait implemented by `#[meridias_beacon::model]` to expose a `laravel::model::Model`
/// to the Lighthouse GraphQL engine.
pub trait GraphQLModel: Model + GraphQLObject + Sized + 'static {
    /// Returns the GraphQL model name (defaults to the Rust struct name, e.g. `"Post"`).
    fn model_name() -> &'static str {
        Self::META.name
    }

    /// Returns the underlying SQL table name.
    fn table_name() -> &'static str {
        Self::META.table
    }

    /// Returns the primary key column name.
    fn primary_key() -> &'static str {
        Self::META.key.name()
    }

    /// Returns `true` when this model's primary key field has a Rust integer type.
    fn has_integer_key() -> bool {
        false
    }

    /// Returns the configured database connection name, or `None` for the default connection.
    fn connection_name() -> Option<&'static str> {
        Self::META.connection
    }

    /// Returns descriptors for all readable columns on this model.
    fn columns() -> Vec<ColumnDescriptor> {
        let pk = Self::primary_key();
        let created_col = Self::META.created_at.as_ref().map(|s| s.name);
        let updated_col = Self::META.updated_at.as_ref().map(|s| s.name);

        Self::META
            .columns
            .iter()
            .map(|c| ColumnDescriptor {
                name: c.name,
                field: c.field,
                required: c.required,
                is_primary_key: c.name == pk,
                is_timestamp: Some(c.name) == created_col || Some(c.name) == updated_col,
                relations: c.relations,
            })
            .collect()
    }

    /// Returns descriptors for writable columns (excluding primary key and managed timestamps).
    fn writable_columns() -> Vec<ColumnDescriptor> {
        Self::columns()
            .into_iter()
            .filter(|c| !c.is_primary_key && !c.is_timestamp)
            .collect()
    }

    /// Returns descriptors for ORM relations declared on this model (populated by `#[meridias_beacon::model]`).
    fn relations() -> Vec<RelationDescriptor> {
        Vec::new()
    }

    /// Returns enriched [`RelationSpec`]s (with key/pivot/through/morph overrides) for all relations.
    ///
    /// Defaults to converting [`Self::relations`] using Laravel naming conventions.
    fn relation_specs() -> Vec<RelationSpec> {
        Self::relations()
            .into_iter()
            .map(RelationSpec::from_descriptor)
            .collect()
    }

    /// Returns the polymorphic type discriminator name (defaults to `Self::META.morph`).
    fn morph_name() -> &'static str {
        Self::META.morph
    }

    /// Returns `true` when this model manages `created_at` / `updated_at` timestamps.
    fn has_timestamps() -> bool {
        Self::META.created_at.is_some() || Self::META.updated_at.is_some()
    }

    /// Returns the soft-delete timestamp column name if soft deletes are enabled
    /// via `#[meridias_beacon::model(soft_deletes)]` or `soft_deletes = "..."`.
    fn soft_delete_column() -> Option<&'static str> {
        None
    }
}

/// No-argument query scope function (`fn(Builder<M>) -> Builder<M>`).
pub type ScopeFn<M> = fn(Builder<M>) -> Builder<M>;

/// Argument-accepting query scope function (`fn(Builder<M>, JsonValue) -> Builder<M>`).
pub type ArgScopeFn<M> = fn(Builder<M>, JsonValue) -> Builder<M>;

/// Global query scope function automatically applied to every query on `M`.
pub type GlobalScopeFn<M> = fn(Builder<M>) -> Builder<M>;

/// Custom `@builder` query callback function (`fn(Builder<M>, Option<JsonValue>) -> Builder<M>`).
pub type BuilderFn<M> = fn(Builder<M>, Option<JsonValue>) -> Builder<M>;

/// Type-erased `laravel::db::Builder<M>` boxed for `inventory` and registry storage.
pub type BoxedBuilder = Box<dyn Any + Send>;

/// Static function pointer applying a type-erased scope to a [`BoxedBuilder`].
pub type ErasedScopeFn = fn(BoxedBuilder, Option<JsonValue>) -> Result<BoxedBuilder>;

/// Static function pointer applying a type-erased global scope to a [`BoxedBuilder`].
pub type ErasedGlobalScopeFn = fn(BoxedBuilder) -> Result<BoxedBuilder>;

/// Static function pointer applying a type-erased `@builder` callback to a [`BoxedBuilder`].
pub type ErasedBuilderFn = fn(BoxedBuilder, Option<JsonValue>) -> Result<BoxedBuilder>;

/// Type-erased runtime scope callback operating on a boxed `Builder<M>`.
pub type ErasedScopeCallback =
    Arc<dyn Fn(BoxedBuilder, Option<JsonValue>) -> Result<BoxedBuilder> + Send + Sync + 'static>;

/// Type-erased runtime global-scope callback operating on a boxed `Builder<M>`.
pub type ErasedGlobalScopeCallback =
    Arc<dyn Fn(BoxedBuilder) -> Result<BoxedBuilder> + Send + Sync + 'static>;

/// Type-erased runtime `@builder` callback operating on a boxed `Builder<M>`.
pub type ErasedBuilderCallback =
    Arc<dyn Fn(BoxedBuilder, Option<JsonValue>) -> Result<BoxedBuilder> + Send + Sync + 'static>;

pub(crate) fn downcast_builder<M: GraphQLModel>(
    builder: BoxedBuilder,
    context: &str,
) -> Result<Builder<M>> {
    builder.downcast::<Builder<M>>().map(|b| *b).map_err(|_| {
        MeridiasBeaconError::Execution(format!(
            "{context} type mismatch for model `{}`.",
            M::model_name()
        ))
    })
}

/// Helper for proc-macros and registrations: applies a typed [`ScopeFn<M>`] to a boxed `Builder<M>`.
pub fn apply_erased_scope<M: GraphQLModel>(
    builder: Box<dyn Any + Send>,
    arg: Option<JsonValue>,
    scope: ScopeFn<M>,
) -> Result<Box<dyn Any + Send>> {
    // When attached to a boolean GraphQL argument (`@scope`), `false` or `null` skips the scope.
    if matches!(arg, Some(JsonValue::Bool(false) | JsonValue::Null)) {
        return Ok(builder);
    }
    let typed = downcast_builder::<M>(builder, "Scope builder")?;
    Ok(Box::new(scope(typed)))
}

/// Helper for proc-macros and registrations: applies a typed [`ArgScopeFn<M>`] to a boxed `Builder<M>`.
pub fn apply_erased_arg_scope<M: GraphQLModel>(
    builder: Box<dyn Any + Send>,
    arg: Option<JsonValue>,
    scope: ArgScopeFn<M>,
) -> Result<Box<dyn Any + Send>> {
    let typed = downcast_builder::<M>(builder, "Argument scope builder")?;
    Ok(Box::new(scope(typed, arg.unwrap_or(JsonValue::Null))))
}

/// Helper for proc-macros and registrations: applies a typed [`GlobalScopeFn<M>`] to a boxed `Builder<M>`.
pub fn apply_erased_global_scope<M: GraphQLModel>(
    builder: Box<dyn Any + Send>,
    scope: GlobalScopeFn<M>,
) -> Result<Box<dyn Any + Send>> {
    let typed = downcast_builder::<M>(builder, "Global scope builder")?;
    Ok(Box::new(scope(typed)))
}

/// Helper for registrations: applies a typed [`BuilderFn<M>`] to a boxed `Builder<M>`.
pub fn apply_erased_builder<M: GraphQLModel>(
    builder: Box<dyn Any + Send>,
    value: Option<JsonValue>,
    callback: BuilderFn<M>,
) -> Result<Box<dyn Any + Send>> {
    let typed = downcast_builder::<M>(builder, "Custom @builder")?;
    Ok(Box::new(callback(typed, value)))
}

/// Wraps a typed closure `Fn(Builder<M>, Option<JsonValue>) -> Builder<M>` into an [`ErasedScopeCallback`].
#[must_use]
pub fn erase_scope_closure<M, F>(f: F) -> ErasedScopeCallback
where
    M: GraphQLModel,
    F: Fn(Builder<M>, Option<JsonValue>) -> Builder<M> + Send + Sync + 'static,
{
    Arc::new(move |builder, arg| {
        let typed = downcast_builder::<M>(builder, "Scope builder")?;
        Ok(Box::new(f(typed, arg)))
    })
}

/// Wraps a typed closure `Fn(Builder<M>) -> Builder<M>` into an [`ErasedGlobalScopeCallback`].
#[must_use]
pub fn erase_global_scope_closure<M, F>(f: F) -> ErasedGlobalScopeCallback
where
    M: GraphQLModel,
    F: Fn(Builder<M>) -> Builder<M> + Send + Sync + 'static,
{
    Arc::new(move |builder| {
        let typed = downcast_builder::<M>(builder, "Global scope builder")?;
        Ok(Box::new(f(typed)))
    })
}

/// Wraps a typed closure `Fn(Builder<M>, Option<JsonValue>) -> Builder<M>` into an [`ErasedBuilderCallback`].
#[must_use]
pub fn erase_builder_closure<M, F>(f: F) -> ErasedBuilderCallback
where
    M: GraphQLModel,
    F: Fn(Builder<M>, Option<JsonValue>) -> Builder<M> + Send + Sync + 'static,
{
    Arc::new(move |builder, value| {
        let typed = downcast_builder::<M>(builder, "Custom @builder")?;
        Ok(Box::new(f(typed, value)))
    })
}

/// Auto-discovered model scope submitted via `inventory::submit!` (e.g. by `#[meridias_beacon::scope]`).
#[derive(Clone)]
pub struct ScopeRegistration {
    /// Function returning the exact target model name (`<M as GraphQLModel>::model_name`).
    pub model_name: fn() -> &'static str,
    /// Exact scope name referenced in SDL (`@all(scopes: [...])` / `@scope(name: "...")`).
    pub name: &'static str,
    /// Whether this scope expects a GraphQL argument value.
    pub accepts_arg: bool,
    /// Type-erased scope application function.
    pub apply: ErasedScopeFn,
}

impl fmt::Debug for ScopeRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeRegistration")
            .field("model_name", &(self.model_name)())
            .field("name", &self.name)
            .field("accepts_arg", &self.accepts_arg)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ScopeRegistration);

/// Auto-discovered global model scope submitted via `inventory::submit!` (e.g. `#[meridias_beacon::scope(global)]`).
#[derive(Clone)]
pub struct GlobalScopeRegistration {
    /// Function returning the exact target model name (`<M as GraphQLModel>::model_name`).
    pub model_name: fn() -> &'static str,
    /// Exact global scope name (can be excluded via `@withoutGlobalScopes(exclude: ["..."])`).
    pub name: &'static str,
    /// Type-erased global scope application function.
    pub apply: ErasedGlobalScopeFn,
}

impl fmt::Debug for GlobalScopeRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlobalScopeRegistration")
            .field("model_name", &(self.model_name)())
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(GlobalScopeRegistration);

/// Auto-discovered custom `@builder` callback submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct BuilderRegistration {
    /// Target model name function (`<M as GraphQLModel>::model_name`).
    pub model_name: fn() -> &'static str,
    /// Exact `@builder(method: "...")` name.
    pub name: &'static str,
    /// Type-erased builder application function.
    pub apply: ErasedBuilderFn,
}

impl fmt::Debug for BuilderRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuilderRegistration")
            .field("model_name", &(self.model_name)())
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(BuilderRegistration);

/// Object-safe erased model interface stored in [`ModelRegistry`].
#[async_trait]
pub trait ErasedModel: Send + Sync + fmt::Debug {
    /// Returns the registered model name (exact match with SDL `@model(class: ...)` / type name).
    fn model_name(&self) -> &'static str;

    /// Returns the underlying SQL table name.
    fn table_name(&self) -> &'static str;

    /// Returns the primary key column name.
    fn primary_key(&self) -> &'static str;

    /// Returns `true` when this model's primary key field has a Rust integer type.
    fn has_integer_key(&self) -> bool {
        false
    }

    /// Returns the optional database connection name (`None` = default connection).
    fn connection_name(&self) -> Option<&'static str>;

    /// Returns descriptors for all readable columns on this model.
    fn columns(&self) -> Vec<ColumnDescriptor>;

    /// Returns descriptors for writable columns on this model.
    fn writable_columns(&self) -> Vec<ColumnDescriptor>;

    /// Returns descriptors for ORM relations declared on this model.
    fn relations(&self) -> Vec<RelationDescriptor>;

    /// Returns enriched [`RelationSpec`]s declared or registered on this model.
    fn relation_specs(&self) -> Vec<RelationSpec>;

    /// Looks up a single [`RelationSpec`] by exact relation name.
    fn relation_spec(&self, name: &str) -> Option<RelationSpec> {
        self.relation_specs()
            .into_iter()
            .find(|spec| spec.name == name)
    }

    /// Returns the polymorphic morph type name (e.g. `"post"`).
    fn morph_name(&self) -> &'static str;

    /// Returns whether this model tracks timestamps.
    fn has_timestamps(&self) -> bool;

    /// Returns the optional soft-delete column name.
    fn soft_delete_column(&self) -> Option<&'static str>;

    /// Returns a cloned adapter enriched with additional runtime scopes, global scopes, and builders.
    fn with_extensions(
        &self,
        scopes: BTreeMap<String, ErasedScopeCallback>,
        global_scopes: BTreeMap<String, ErasedGlobalScopeCallback>,
        builders: BTreeMap<String, ErasedBuilderCallback>,
    ) -> Arc<dyn ErasedModel>;

    /// Returns a cloned adapter enriched with additional runtime [`RelationSpec`] overrides.
    fn with_relations(&self, relations: BTreeMap<String, RelationSpec>) -> Arc<dyn ErasedModel>;

    /// Executes an `@all`-style query using a full [`QuerySpec`].
    async fn query_all(&self, spec: &QuerySpec) -> Result<Vec<Arc<dyn GraphQLObject>>>;

    /// Executes an `@all`-style query with an explicit [`ModelRegistry`] for `@whereConditions`
    /// (`HAS`) and relation/aggregate `@orderBy`.
    async fn query_all_with_models(
        &self,
        spec: &QuerySpec,
        models: &ModelRegistry,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>>;

    /// Batch-fetches rows where `column IN (values)` together with `spec` constraints.
    async fn fetch_by_column_in(
        &self,
        column: &str,
        values: &[JsonValue],
        spec: &QuerySpec,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>>;

    /// Batch-fetches a per-parent sliced window (`offset`, `limit`) for all `partition_values`
    /// in a single SQL query using `ROW_NUMBER() OVER (PARTITION BY partition_col ORDER BY ...)`.
    ///
    /// When `include_totals` is `true`, the same window query also computes
    /// `COUNT(*) OVER (PARTITION BY partition_col)` so per-parent totals are returned alongside
    /// the sliced rows without issuing a second `GROUP BY` query.
    ///
    /// Returns `Ok(None)` when the model/query cannot be pushed down (e.g. relation `@orderBy`),
    /// allowing [`super::PaginatedModelsLoader`] to fall back cleanly.
    async fn fetch_partitioned_page(
        &self,
        _partition_col: &str,
        _partition_values: &[JsonValue],
        _spec: &QuerySpec,
        _offset: usize,
        _limit: usize,
        _include_totals: bool,
    ) -> Result<Option<(Vec<Arc<dyn GraphQLObject>>, std::collections::HashMap<String, u64>)>> {
        Ok(None)
    }

    /// Batch-fetches per-parent `COUNT(*)` totals for `partition_col IN (partition_values)`
    /// honoring all filters, scopes, soft deletes, and `@whereConditions` in `spec`.
    async fn fetch_partitioned_counts(
        &self,
        _partition_col: &str,
        _partition_values: &[JsonValue],
        _spec: &QuerySpec,
    ) -> Result<Option<std::collections::HashMap<String, u64>>> {
        Ok(None)
    }

    /// Executes a paginated query (`PAGINATOR`, `SIMPLE`, or `CONNECTION`), honoring `first: 0`
    /// zero-per-page fast paths without fetching rows.
    async fn fetch_paginated(
        &self,
        spec: &QuerySpec,
        pagination: &PaginationArgs,
    ) -> Result<ResolvedValue>;

    /// Executes a paginated query with an explicit [`ModelRegistry`] for `@whereConditions`
    /// (`HAS`) and relation/aggregate `@orderBy`.
    async fn fetch_paginated_with_models(
        &self,
        spec: &QuerySpec,
        pagination: &PaginationArgs,
        models: &ModelRegistry,
    ) -> Result<ResolvedValue>;

    /// Legacy convenience wrapper for `@all` delegating to [`ErasedModel::query_all`].
    async fn fetch_all(
        &self,
        filters: &[ModelFilter],
        scopes: &[String],
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let mut spec = QuerySpec::new();
        spec.filters = filters.to_vec();
        spec.scopes = scopes
            .iter()
            .cloned()
            .map(|name| ScopeInvocation {
                name,
                argument: None,
            })
            .collect();
        self.query_all(&spec).await
    }

    /// Executes a `@first` query returning the first matching model or `None`.
    async fn fetch_first(&self, spec: &QuerySpec) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Executes a `@first` query with an explicit [`ModelRegistry`] for `@whereConditions`
    /// (`HAS`) and relation/aggregate `@orderBy`.
    async fn fetch_first_with_models(
        &self,
        spec: &QuerySpec,
        models: &ModelRegistry,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Executes a `@find` query returning a unique matching model.
    ///
    /// - Returns `Err(MeridiasBeaconError::ClientSafeModelNotFound)` when no row matches and `fail == true`.
    /// - Returns `Ok(None)` when no row matches and `fail == false`.
    /// - Returns `Err(MeridiasBeaconError::Execution)` when more than one row matches.
    async fn fetch_find(
        &self,
        spec: &QuerySpec,
        fail: bool,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Executes a `@count` query returning the matching row count.
    async fn fetch_count(&self, spec: &QuerySpec) -> Result<u64>;

    /// Executes an `@aggregate` query (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`) on `column`.
    async fn fetch_aggregate(
        &self,
        function: AggregateFunction,
        column: &str,
        spec: &QuerySpec,
    ) -> Result<JsonValue>;

    /// Finds a single model by `column = value` (used by `@bind`), optionally applying a named `scope`.
    async fn find_by_column(
        &self,
        column: &str,
        value: &JsonValue,
        scope: Option<&str>,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Finds a single model by primary key with explicit [`TrashedMode`] visibility.
    async fn find_by_pk_with_trashed(
        &self,
        id: &JsonValue,
        trashed: TrashedMode,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Inserts a new row into this model's table (populating timestamps when `has_timestamps()`)
    /// and returns the reloaded model instance.
    async fn insert_record(
        &self,
        values: &JsonMap<String, JsonValue>,
    ) -> Result<Arc<dyn GraphQLObject>>;

    /// Updates an existing row identified by primary key `id` (refreshing `updated_at` when
    /// `has_timestamps()`) and returns the reloaded model instance, or `None` if not found.
    async fn update_record(
        &self,
        id: &JsonValue,
        values: &JsonMap<String, JsonValue>,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Inserts or updates a row matching `unique_by` (or primary key when omitted) and returns
    /// the reloaded model instance.
    async fn upsert_record(
        &self,
        values: &JsonMap<String, JsonValue>,
        unique_by: Option<&[String]>,
    ) -> Result<Arc<dyn GraphQLObject>>;

    /// Deletes a row by primary key (soft-deleting via `deleted_at` when supported and `!force`,
    /// otherwise issuing a SQL `DELETE`), returning the deleted model instance if found.
    async fn delete_record(
        &self,
        id: &JsonValue,
        force: bool,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Restores a soft-deleted row by clearing its soft-delete column to `NULL` and returns
    /// the reloaded model instance, or `None` if no matching row exists.
    async fn restore_record(&self, id: &JsonValue) -> Result<Option<Arc<dyn GraphQLObject>>>;
}
