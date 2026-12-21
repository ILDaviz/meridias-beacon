//! Batched relation loaders (`ModelsLoader` trait + `SimpleModelsLoader`,
//! `CountModelsLoader`, `AggregateModelsLoader`, `PaginatedModelsLoader`) executing
//! minimal SQL queries across all 11 relation kinds to eliminate N+1 queries.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use laravel::db::{col, table};
use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{GraphQLObject, ResolvedValue};
use crate::order_by::OrderByHandler;
use crate::pagination::{
    ConnectionField, PaginationArgs, PaginationType, PaginatorField, SimplePaginatorField,
    ZeroPerPageLengthAwarePaginator, ZeroPerPagePaginator, paginate_slice,
};
use crate::where_conditions::WhereConditionsHandler;

use super::filters::{
    ModelFilter, QuerySpec, json_to_db_value, resolve_where_conditions_into_spec,
};
use super::relations::{
    DynamicRow, PivotObject, RelationSpec, extract_object_field_json, key_to_string,
};
use super::{AggregateFunction, ErasedModel, ModelRegistry, RelationKind};

/// Result loaded by a [`ModelsLoader`] for a single parent object in a cohort.
#[derive(Debug, Clone)]
pub enum LoadedRelation {
    /// Singular relation result (`@belongsTo`, `@hasOne`, `@hasOneThrough`, `@morphTo`, `@morphOne`).
    Single(Option<Arc<dyn GraphQLObject>>),
    /// Collection relation result (`@hasMany`, `@belongsToMany`, `@hasManyThrough`, `@morphMany`, `@morphToMany`, `@morphedByMany`).
    Many(Vec<Arc<dyn GraphQLObject>>),
    /// Batched count result (`@count(relation: ...)` / `@withCount`).
    Count(u64),
    /// Batched aggregate result (`@aggregate(relation: ...)`).
    Aggregate(JsonValue),
    /// Batched paginated relation result (`@hasMany(type: ...)` etc.).
    Paginated(ResolvedValue),
}

impl LoadedRelation {
    /// Converts this loaded relation value into a GraphQL [`ResolvedValue`].
    #[must_use]
    pub fn into_resolved_value(self) -> ResolvedValue {
        match self {
            Self::Single(Some(obj)) => ResolvedValue::Object(obj),
            Self::Single(None) => ResolvedValue::Null,
            Self::Many(items) => {
                ResolvedValue::List(items.into_iter().map(ResolvedValue::Object).collect())
            }
            Self::Count(n) => ResolvedValue::from(n as i64),
            Self::Aggregate(v) => ResolvedValue::from_json(v),
            Self::Paginated(v) => v,
        }
    }
}

/// Core batching loader trait matching `nuwave/lighthouse`'s `ModelsLoader`.
///
/// Given a cohort of `parents`, executes batched SQL queries and returns one
/// [`LoadedRelation`] per parent, aligned 1:1 with `parents`.
#[async_trait]
pub trait ModelsLoader: Send + Sync + fmt::Debug {
    /// Batch-loads the relation for all `parents` in a single cohort.
    async fn load(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
    ) -> Result<Vec<LoadedRelation>>;
}

/// Batched loader for all 11 standard & polymorphic relation kinds.
#[derive(Debug, Clone)]
pub struct SimpleModelsLoader {
    /// Exact registered parent model name (e.g. `"User"`, `"Post"`).
    pub parent_model: String,
    /// Full relation specification.
    pub relation: RelationSpec,
    /// Query constraints (filters, scopes, builders, global scopes, per-parent limit).
    pub spec: QuerySpec,
}

impl SimpleModelsLoader {
    /// Creates a new [`SimpleModelsLoader`].
    #[must_use]
    pub fn new(
        parent_model: impl Into<String>,
        relation: RelationSpec,
        spec: QuerySpec,
    ) -> Self {
        Self {
            parent_model: parent_model.into(),
            relation,
            spec,
        }
    }

    async fn load_grouped_items(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
        apply_per_parent_limit: bool,
    ) -> Result<Vec<Vec<Arc<dyn GraphQLObject>>>> {
        if parents.is_empty() {
            return Ok(Vec::new());
        }

        let parent_meta = models.get(&self.parent_model);
        let parent_pk = parent_meta.map(|m| m.primary_key()).unwrap_or("id");
        let parent_morph = parent_meta
            .map(|m| m.morph_name().to_owned())
            .unwrap_or_else(|| super::relations::to_snake_case(&self.parent_model));

        // Strip SQL-level limit when batch-loading multiple parents so one parent doesn't starve siblings;
        // enforce `spec.limit` per parent in memory after grouping.
        let mut batch_spec = self.spec.clone();
        if !batch_spec.where_conditions.is_empty()
            && batch_spec.compiled_conditions.0.is_empty()
            && self.relation.kind != RelationKind::MorphTo
            && let Ok(target) = resolve_target_model(&self.relation, models)
        {
            resolve_where_conditions_into_spec(
                &mut batch_spec,
                &WhereConditionsHandler::new(),
                target.as_ref(),
                models,
            )?;
        }
        let per_parent_limit = if apply_per_parent_limit {
            batch_spec.limit.take().map(|l| l as usize)
        } else {
            batch_spec.limit = None;
            None
        };

        let mut grouped: Vec<Vec<Arc<dyn GraphQLObject>>> = match self.relation.kind {
            RelationKind::BelongsTo => {
                self.load_belongs_to(parents, models, &batch_spec).await?
            }
            RelationKind::HasOne | RelationKind::HasMany => {
                self.load_has_one_or_many(parents, parent_pk, models, &batch_spec)
                    .await?
            }
            RelationKind::MorphOne | RelationKind::MorphMany => {
                self.load_morph_one_or_many(parents, parent_pk, &parent_morph, models, &batch_spec)
                    .await?
            }
            RelationKind::MorphTo => {
                self.load_morph_to(parents, models, &batch_spec).await?
            }
            RelationKind::BelongsToMany => {
                self.load_pivot_many(parents, parent_pk, None, models, &batch_spec)
                    .await?
            }
            RelationKind::MorphToMany => {
                let morph_col = self.relation.effective_morph_type();
                self.load_pivot_many(
                    parents,
                    parent_pk,
                    Some((morph_col, parent_morph)),
                    models,
                    &batch_spec,
                )
                .await?
            }
            RelationKind::MorphedByMany => {
                let target_model = resolve_target_model(&self.relation, models)?;
                let target_morph = target_model.morph_name().to_owned();
                let morph_col = self.relation.effective_morph_type();
                self.load_pivot_many(
                    parents,
                    parent_pk,
                    Some((morph_col, target_morph)),
                    models,
                    &batch_spec,
                )
                .await?
            }
            RelationKind::HasOneThrough | RelationKind::HasManyThrough => {
                self.load_through(parents, parent_pk, models, &batch_spec)
                    .await?
            }
        };

        if !self.spec.order_by.is_empty()
            && self.relation.kind != RelationKind::MorphTo
            && (OrderByHandler::has_relation_clauses(&self.spec.order_by)
                || matches!(
                    self.relation.kind,
                    RelationKind::BelongsToMany
                        | RelationKind::MorphToMany
                        | RelationKind::MorphedByMany
                        | RelationKind::HasOneThrough
                        | RelationKind::HasManyThrough
                ))
        {
            for bucket in &mut grouped {
                if bucket.len() > 1 {
                    OrderByHandler::sort_objects_by_relations(
                        bucket,
                        &self.relation.target,
                        &self.spec.order_by,
                        models,
                    )
                    .await?;
                }
            }
        }

        if let Some(limit) = per_parent_limit {
            for bucket in &mut grouped {
                bucket.truncate(limit);
            }
        }

        Ok(grouped)
    }

    async fn load_belongs_to(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
        spec: &QuerySpec,
    ) -> Result<Vec<Vec<Arc<dyn GraphQLObject>>>> {
        let target = resolve_target_model(&self.relation, models)?;
        let fk = self.relation.effective_belongs_to_fk();
        let owner_key = self.relation.effective_owner_key(target.primary_key());

        let parent_fk_vals: Vec<JsonValue> = parents
            .iter()
            .map(|p| extract_object_field_json(p.as_ref(), &fk))
            .collect();
        let unique_keys = dedup_non_null_keys(&parent_fk_vals);
        if unique_keys.is_empty() {
            return Ok(vec![Vec::new(); parents.len()]);
        }

        let related = target.fetch_by_column_in(owner_key, &unique_keys, spec).await?;
        let mut by_key: HashMap<String, Arc<dyn GraphQLObject>> = HashMap::new();
        for item in related {
            let k = key_to_string(&extract_object_field_json(item.as_ref(), owner_key));
            by_key.entry(k).or_insert(item);
        }

        Ok(parent_fk_vals
            .iter()
            .map(|fk_val| {
                if fk_val.is_null() {
                    Vec::new()
                } else {
                    by_key
                        .get(&key_to_string(fk_val))
                        .cloned()
                        .into_iter()
                        .collect()
                }
            })
            .collect())
    }

    async fn load_has_one_or_many(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        parent_pk: &str,
        models: &ModelRegistry,
        spec: &QuerySpec,
    ) -> Result<Vec<Vec<Arc<dyn GraphQLObject>>>> {
        let target = resolve_target_model(&self.relation, models)?;
        let local_key = self.relation.effective_local_key(parent_pk);
        let fk = self.relation.effective_has_fk(&self.parent_model);

        let parent_keys: Vec<JsonValue> = parents
            .iter()
            .map(|p| extract_object_field_json(p.as_ref(), local_key))
            .collect();
        let unique_keys = dedup_non_null_keys(&parent_keys);
        if unique_keys.is_empty() {
            return Ok(vec![Vec::new(); parents.len()]);
        }

        let related = target.fetch_by_column_in(&fk, &unique_keys, spec).await?;
        let mut grouped: HashMap<String, Vec<Arc<dyn GraphQLObject>>> = HashMap::new();
        for item in related {
            let k = key_to_string(&extract_object_field_json(item.as_ref(), &fk));
            grouped.entry(k).or_default().push(item);
        }

        Ok(parent_keys
            .iter()
            .map(|pk_val| {
                if pk_val.is_null() {
                    Vec::new()
                } else {
                    grouped
                        .get(&key_to_string(pk_val))
                        .cloned()
                        .unwrap_or_default()
                }
            })
            .collect())
    }

    async fn load_morph_one_or_many(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        parent_pk: &str,
        parent_morph: &str,
        models: &ModelRegistry,
        spec: &QuerySpec,
    ) -> Result<Vec<Vec<Arc<dyn GraphQLObject>>>> {
        let target = resolve_target_model(&self.relation, models)?;
        let local_key = self.relation.effective_local_key(parent_pk);
        let morph_type_col = self.relation.effective_morph_type();
        let morph_id_col = self.relation.effective_morph_id();

        let parent_keys: Vec<JsonValue> = parents
            .iter()
            .map(|p| extract_object_field_json(p.as_ref(), local_key))
            .collect();
        let unique_keys = dedup_non_null_keys(&parent_keys);
        if unique_keys.is_empty() {
            return Ok(vec![Vec::new(); parents.len()]);
        }

        let mut morph_spec = spec.clone();
        morph_spec.filters.push(ModelFilter::Eq {
            column: morph_type_col,
            value: JsonValue::String(parent_morph.to_owned()),
        });

        let related = target
            .fetch_by_column_in(&morph_id_col, &unique_keys, &morph_spec)
            .await?;
        let mut grouped: HashMap<String, Vec<Arc<dyn GraphQLObject>>> = HashMap::new();
        for item in related {
            let k = key_to_string(&extract_object_field_json(item.as_ref(), &morph_id_col));
            grouped.entry(k).or_default().push(item);
        }

        Ok(parent_keys
            .iter()
            .map(|pk_val| {
                if pk_val.is_null() {
                    Vec::new()
                } else {
                    grouped
                        .get(&key_to_string(pk_val))
                        .cloned()
                        .unwrap_or_default()
                }
            })
            .collect())
    }

    async fn load_morph_to(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
        spec: &QuerySpec,
    ) -> Result<Vec<Vec<Arc<dyn GraphQLObject>>>> {
        let morph_type_col = self.relation.effective_morph_type();
        let morph_id_col = self.relation.effective_morph_id();

        // Group parent indices by their morph_type discriminator so we issue 1 SQL query per distinct target type!
        let mut by_type: BTreeMap<String, Vec<(usize, JsonValue)>> = BTreeMap::new();
        for (idx, parent) in parents.iter().enumerate() {
            let ty_val = extract_object_field_json(parent.as_ref(), &morph_type_col);
            let id_val = extract_object_field_json(parent.as_ref(), &morph_id_col);
            if let Some(ty_str) = ty_val.as_str()
                && !ty_str.is_empty()
                && !id_val.is_null()
            {
                by_type
                    .entry(ty_str.to_owned())
                    .or_default()
                    .push((idx, id_val));
            }
        }

        let mut results: Vec<Vec<Arc<dyn GraphQLObject>>> = vec![Vec::new(); parents.len()];

        for (morph_type_str, entries) in by_type {
            let target = models.resolve_morph(&morph_type_str).ok_or_else(|| {
                MeridiasBeaconError::directive(format!(
                    "Unregistered morph target `{morph_type_str}` for @morphTo relation `{}`.",
                    self.relation.name
                ))
            })?;
            let target_pk = target.primary_key();
            let raw_ids: Vec<JsonValue> = entries.iter().map(|(_, id)| id.clone()).collect();
            let unique_ids = dedup_non_null_keys(&raw_ids);
            if unique_ids.is_empty() {
                continue;
            }

            let related = target.fetch_by_column_in(target_pk, &unique_ids, spec).await?;
            let mut by_id: HashMap<String, Arc<dyn GraphQLObject>> = HashMap::new();
            for item in related {
                let k = key_to_string(&extract_object_field_json(item.as_ref(), target_pk));
                by_id.entry(k).or_insert(item);
            }

            for (parent_idx, id_val) in entries {
                if let Some(found) = by_id.get(&key_to_string(&id_val)) {
                    results[parent_idx].push(Arc::clone(found));
                }
            }
        }

        Ok(results)
    }

    async fn load_pivot_many(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        parent_pk: &str,
        morph_filter: Option<(String, String)>,
        models: &ModelRegistry,
        spec: &QuerySpec,
    ) -> Result<Vec<Vec<Arc<dyn GraphQLObject>>>> {
        let target = resolve_target_model(&self.relation, models)?;
        let local_key = self.relation.effective_local_key(parent_pk);
        let owner_key = self.relation.effective_owner_key(target.primary_key());
        let pivot_table = self
            .relation
            .effective_pivot_table(&self.parent_model, target.model_name());
        let foreign_pivot_key = self
            .relation
            .effective_foreign_pivot_key(&self.parent_model);
        let related_pivot_key = self
            .relation
            .effective_related_pivot_key(target.model_name());

        let parent_keys: Vec<JsonValue> = parents
            .iter()
            .map(|p| extract_object_field_json(p.as_ref(), local_key))
            .collect();
        let unique_parent_keys = dedup_non_null_keys(&parent_keys);
        if unique_parent_keys.is_empty() {
            return Ok(vec![Vec::new(); parents.len()]);
        }

        // Batched Query 1: read matching pivot rows for all parents in the cohort.
        let db_parent_keys: Vec<_> = unique_parent_keys.iter().map(json_to_db_value).collect();
        let mut pivot_query = table(pivot_table.as_str())
            .filter(col(&foreign_pivot_key).is_in(db_parent_keys));
        if let Some((morph_col, morph_val)) = morph_filter {
            pivot_query = pivot_query.filter(col(&morph_col).eq(morph_val));
        }

        let pivot_rows: Vec<DynamicRow> = pivot_query.get().await.map_err(|err| {
            MeridiasBeaconError::internal(format!(
                "Failed to batch-load pivot table `{pivot_table}` for relation `{}`: {err}",
                self.relation.name
            ))
        })?;

        if pivot_rows.is_empty() {
            return Ok(vec![Vec::new(); parents.len()]);
        }

        let related_keys_raw: Vec<JsonValue> = pivot_rows
            .iter()
            .filter_map(|r| r.columns.get(&related_pivot_key).cloned())
            .collect();
        let unique_related_keys = dedup_non_null_keys(&related_keys_raw);
        if unique_related_keys.is_empty() {
            return Ok(vec![Vec::new(); parents.len()]);
        }

        // Batched Query 2: fetch all related target models matching the collected related keys.
        let related_models = target
            .fetch_by_column_in(owner_key, &unique_related_keys, spec)
            .await?;
        let mut target_by_key: HashMap<String, Arc<dyn GraphQLObject>> = HashMap::new();
        for item in related_models {
            let k = key_to_string(&extract_object_field_json(item.as_ref(), owner_key));
            target_by_key.entry(k).or_insert(item);
        }

        // Group pivot-wrapped related models by parent key.
        let mut grouped: HashMap<String, Vec<Arc<dyn GraphQLObject>>> = HashMap::new();
        for prow in pivot_rows {
            let Some(p_val) = prow.columns.get(&foreign_pivot_key) else {
                continue;
            };
            let Some(r_val) = prow.columns.get(&related_pivot_key) else {
                continue;
            };
            let r_key = key_to_string(r_val);
            let Some(related_obj) = target_by_key.get(&r_key) else {
                continue;
            };

            let mut pivot_map = BTreeMap::new();
            for (col_name, col_val) in &prow.columns {
                if self.relation.pivot_columns.is_empty()
                    || self.relation.pivot_columns.iter().any(|c| c == col_name)
                    || col_name == &foreign_pivot_key
                    || col_name == &related_pivot_key
                {
                    pivot_map.insert(col_name.clone(), ResolvedValue::from_json(col_val.clone()));
                }
            }

            let wrapped: Arc<dyn GraphQLObject> =
                Arc::new(PivotObject::new(Arc::clone(related_obj), pivot_map));
            grouped
                .entry(key_to_string(p_val))
                .or_default()
                .push(wrapped);
        }

        Ok(parent_keys
            .iter()
            .map(|pk_val| {
                if pk_val.is_null() {
                    Vec::new()
                } else {
                    grouped
                        .get(&key_to_string(pk_val))
                        .cloned()
                        .unwrap_or_default()
                }
            })
            .collect())
    }

    async fn load_through(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        parent_pk: &str,
        models: &ModelRegistry,
        spec: &QuerySpec,
    ) -> Result<Vec<Vec<Arc<dyn GraphQLObject>>>> {
        let target = resolve_target_model(&self.relation, models)?;
        let through_table = self.relation.through_table.as_deref().ok_or_else(|| {
            MeridiasBeaconError::directive(format!(
                "Through relation `{}` requires `through_table` metadata.",
                self.relation.name
            ))
        })?;

        let local_key = self.relation.effective_local_key(parent_pk);
        let first_key = self
            .relation
            .first_key
            .clone()
            .unwrap_or_else(|| format!("{}_id", super::relations::to_snake_case(&self.parent_model)));
        let second_local_key = self
            .relation
            .second_local_key
            .as_deref()
            .unwrap_or("id");
        let second_key = self.relation.second_key.clone().ok_or_else(|| {
            MeridiasBeaconError::directive(format!(
                "Through relation `{}` requires `second_key` metadata.",
                self.relation.name
            ))
        })?;

        let parent_keys: Vec<JsonValue> = parents
            .iter()
            .map(|p| extract_object_field_json(p.as_ref(), local_key))
            .collect();
        let unique_parent_keys = dedup_non_null_keys(&parent_keys);
        if unique_parent_keys.is_empty() {
            return Ok(vec![Vec::new(); parents.len()]);
        }

        // Batched Query 1: read matching intermediate rows.
        let db_parent_keys: Vec<_> = unique_parent_keys.iter().map(json_to_db_value).collect();
        let through_rows: Vec<DynamicRow> = table(through_table)
            .filter(col(&first_key).is_in(db_parent_keys))
            .get()
            .await
            .map_err(|err| {
                MeridiasBeaconError::internal(format!(
                    "Failed to batch-load through table `{through_table}` for relation `{}`: {err}",
                    self.relation.name
                ))
            })?;

        if through_rows.is_empty() {
            return Ok(vec![Vec::new(); parents.len()]);
        }

        let through_ids_raw: Vec<JsonValue> = through_rows
            .iter()
            .filter_map(|r| r.columns.get(second_local_key).cloned())
            .collect();
        let unique_through_ids = dedup_non_null_keys(&through_ids_raw);
        if unique_through_ids.is_empty() {
            return Ok(vec![Vec::new(); parents.len()]);
        }

        // Batched Query 2: fetch all final target models referencing those intermediate rows.
        let related_models = target
            .fetch_by_column_in(&second_key, &unique_through_ids, spec)
            .await?;

        let mut target_by_through: HashMap<String, Vec<Arc<dyn GraphQLObject>>> = HashMap::new();
        for item in related_models {
            let k = key_to_string(&extract_object_field_json(item.as_ref(), &second_key));
            target_by_through.entry(k).or_default().push(item);
        }

        let mut grouped: HashMap<String, Vec<Arc<dyn GraphQLObject>>> = HashMap::new();
        for trow in through_rows {
            let Some(p_val) = trow.columns.get(&first_key) else {
                continue;
            };
            let Some(t_val) = trow.columns.get(second_local_key) else {
                continue;
            };
            if let Some(items) = target_by_through.get(&key_to_string(t_val)) {
                grouped
                    .entry(key_to_string(p_val))
                    .or_default()
                    .extend(items.iter().cloned());
            }
        }

        Ok(parent_keys
            .iter()
            .map(|pk_val| {
                if pk_val.is_null() {
                    Vec::new()
                } else {
                    grouped
                        .get(&key_to_string(pk_val))
                        .cloned()
                        .unwrap_or_default()
                }
            })
            .collect())
    }
}

#[async_trait]
impl ModelsLoader for SimpleModelsLoader {
    async fn load(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
    ) -> Result<Vec<LoadedRelation>> {
        let grouped = self.load_grouped_items(parents, models, true).await?;
        let singular = self.relation.is_singular();
        Ok(grouped
            .into_iter()
            .map(|mut items| {
                if singular {
                    LoadedRelation::Single(if items.is_empty() {
                        None
                    } else {
                        Some(items.remove(0))
                    })
                } else {
                    LoadedRelation::Many(items)
                }
            })
            .collect())
    }
}

/// Batched loader computing per-parent relation counts (`@count(relation: ...)` / `@withCount`).
#[derive(Debug, Clone)]
pub struct CountModelsLoader {
    /// Exact registered parent model name.
    pub parent_model: String,
    /// Target relation specification.
    pub relation: RelationSpec,
    /// Query filters/scopes applied to the counted relation.
    pub spec: QuerySpec,
}

impl CountModelsLoader {
    /// Creates a new [`CountModelsLoader`].
    #[must_use]
    pub fn new(
        parent_model: impl Into<String>,
        relation: RelationSpec,
        spec: QuerySpec,
    ) -> Self {
        Self {
            parent_model: parent_model.into(),
            relation,
            spec,
        }
    }

    /// SQL `GROUP BY` fast path for unfiltered `HasMany` / `HasOne` relation counts,
    /// avoiding hydrating full child models just to count them.
    async fn try_load_grouped_counts_sql(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
    ) -> Result<Option<Vec<LoadedRelation>>> {
        if !matches!(
            self.relation.kind,
            RelationKind::HasMany
                | RelationKind::HasOne
                | RelationKind::MorphMany
                | RelationKind::MorphOne
        ) {
            return Ok(None);
        }

        let target = resolve_target_model(&self.relation, models)?;
        let parent_meta = models.get(&self.parent_model);
        let parent_pk = parent_meta.map(|m| m.primary_key()).unwrap_or("id");
        let local_key = self.relation.effective_local_key(parent_pk);
        let is_morph = matches!(
            self.relation.kind,
            RelationKind::MorphMany | RelationKind::MorphOne
        );
        let fk = if is_morph {
            self.relation.effective_morph_id()
        } else {
            self.relation.effective_has_fk(&self.parent_model)
        };

        let parent_keys: Vec<JsonValue> = parents
            .iter()
            .map(|p| extract_object_field_json(p.as_ref(), local_key))
            .collect();
        let unique_keys = dedup_non_null_keys(&parent_keys);
        if unique_keys.is_empty() {
            return Ok(Some(vec![LoadedRelation::Count(0); parents.len()]));
        }

        let mut count_spec = self.spec.clone();
        if is_morph {
            let parent_morph = parent_meta
                .map(|m| m.morph_name().to_owned())
                .unwrap_or_else(|| super::relations::to_snake_case(&self.parent_model));
            count_spec.filters.push(ModelFilter::Eq {
                column: self.relation.effective_morph_type(),
                value: JsonValue::String(parent_morph),
            });
        }
        if !count_spec.where_conditions.is_empty() && count_spec.compiled_conditions.0.is_empty() {
            resolve_where_conditions_into_spec(
                &mut count_spec,
                &WhereConditionsHandler::new(),
                target.as_ref(),
                models,
            )?;
        }

        let counts_by_fk: HashMap<String, u64> = if count_spec.filters.is_empty()
            && count_spec.scopes.is_empty()
            && count_spec.builders.is_empty()
            && count_spec.where_conditions.is_empty()
            && count_spec.compiled_conditions.0.is_empty()
            && target.soft_delete_column().is_none()
        {
            let db_keys: Vec<_> = unique_keys.iter().map(json_to_db_value).collect();
            let mut q = table(target.table_name())
                .select((fk.as_str(), col("*").count().alias("__beacon_cnt")))
                .filter(col(&fk).is_in(db_keys))
                .group_by([fk.as_str()]);
            if let Some(conn) = target.connection_name() {
                q = q.connection(conn);
            }
            let rows: Vec<DynamicRow> = match q.get().await {
                Ok(rows) => rows,
                Err(_) => return Ok(None),
            };
            let mut map = HashMap::with_capacity(rows.len());
            for row in rows {
                if let (Some(fk_val), Some(cnt_val)) =
                    (row.columns.get(&fk), row.columns.get("__beacon_cnt"))
                {
                    let cnt = cnt_val
                        .as_u64()
                        .or_else(|| cnt_val.as_i64().and_then(|n| u64::try_from(n).ok()))
                        .or_else(|| cnt_val.as_str().and_then(|s| s.parse::<u64>().ok()))
                        .unwrap_or(0);
                    map.insert(key_to_string(fk_val), cnt);
                }
            }
            map
        } else {
            let Some(map) = target
                .fetch_partitioned_counts(&fk, &unique_keys, &count_spec)
                .await?
            else {
                return Ok(None);
            };
            map
        };

        let out = parent_keys
            .iter()
            .map(|pk_val| {
                if pk_val.is_null() {
                    LoadedRelation::Count(0)
                } else {
                    let count = counts_by_fk
                        .get(&key_to_string(pk_val))
                        .copied()
                        .unwrap_or(0);
                    LoadedRelation::Count(
                        if matches!(self.relation.kind, RelationKind::HasOne | RelationKind::MorphOne)
                        {
                            count.min(1)
                        } else {
                            count
                        },
                    )
                }
            })
            .collect();
        Ok(Some(out))
    }
}

#[async_trait]
impl ModelsLoader for CountModelsLoader {
    async fn load(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
    ) -> Result<Vec<LoadedRelation>> {
        if parents.is_empty() {
            return Ok(Vec::new());
        }
        if let Some(fast) = self.try_load_grouped_counts_sql(parents, models).await? {
            return Ok(fast);
        }
        let simple = SimpleModelsLoader::new(
            self.parent_model.clone(),
            self.relation.clone(),
            self.spec.clone(),
        );
        let grouped = simple.load_grouped_items(parents, models, false).await?;
        Ok(grouped
            .into_iter()
            .map(|items| LoadedRelation::Count(items.len() as u64))
            .collect())
    }
}

/// Batched loader computing per-parent relation aggregates (`@aggregate(relation: ...)`).
#[derive(Debug, Clone)]
pub struct AggregateModelsLoader {
    /// Exact registered parent model name.
    pub parent_model: String,
    /// Target relation specification.
    pub relation: RelationSpec,
    /// Aggregate function (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`).
    pub function: AggregateFunction,
    /// Target column on the related model.
    pub column: String,
    /// Query filters/scopes applied to the related model.
    pub spec: QuerySpec,
}

impl AggregateModelsLoader {
    /// Creates a new [`AggregateModelsLoader`].
    #[must_use]
    pub fn new(
        parent_model: impl Into<String>,
        relation: RelationSpec,
        function: AggregateFunction,
        column: impl Into<String>,
        spec: QuerySpec,
    ) -> Self {
        Self {
            parent_model: parent_model.into(),
            relation,
            function,
            column: column.into(),
            spec,
        }
    }
}

#[async_trait]
impl ModelsLoader for AggregateModelsLoader {
    async fn load(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
    ) -> Result<Vec<LoadedRelation>> {
        let simple = SimpleModelsLoader::new(
            self.parent_model.clone(),
            self.relation.clone(),
            self.spec.clone(),
        );
        let grouped = simple.load_grouped_items(parents, models, false).await?;
        Ok(grouped
            .into_iter()
            .map(|items| {
                LoadedRelation::Aggregate(compute_aggregate_over_objects(
                    &items,
                    self.function,
                    &self.column,
                ))
            })
            .collect())
    }
}

/// Batched loader returning per-parent paginated relation results (`PAGINATOR`, `SIMPLE`, `CONNECTION`).
#[derive(Debug, Clone)]
pub struct PaginatedModelsLoader {
    /// Exact registered parent model name.
    pub parent_model: String,
    /// Target relation specification.
    pub relation: RelationSpec,
    /// Query filters/scopes applied to the related model.
    pub spec: QuerySpec,
    /// Validated pagination arguments.
    pub pagination: PaginationArgs,
}

impl PaginatedModelsLoader {
    /// Creates a new [`PaginatedModelsLoader`].
    #[must_use]
    pub fn new(
        parent_model: impl Into<String>,
        relation: RelationSpec,
        spec: QuerySpec,
        pagination: PaginationArgs,
    ) -> Self {
        Self {
            parent_model: parent_model.into(),
            relation,
            spec,
            pagination,
        }
    }

    /// SQL window-function pushdown (`ROW_NUMBER() OVER (PARTITION BY fk ORDER BY ...)`) for
    /// forward paginated `HasMany` / `HasOne` / `MorphMany` / `MorphOne` relations so only
    /// `O(parents * page_size)` rows are transferred from the database instead of all children.
    async fn try_load_windowed_sql(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
    ) -> Result<Option<Vec<LoadedRelation>>> {
        if self.pagination.last.is_some() {
            return Ok(None);
        }
        if !matches!(
            self.relation.kind,
            RelationKind::HasMany
                | RelationKind::HasOne
                | RelationKind::MorphMany
                | RelationKind::MorphOne
        ) {
            return Ok(None);
        }
        if OrderByHandler::has_relation_clauses(&self.spec.order_by) {
            return Ok(None);
        }

        let target = resolve_target_model(&self.relation, models)?;
        let parent_meta = models.get(&self.parent_model);
        let parent_pk = parent_meta.map(|m| m.primary_key()).unwrap_or("id");
        let local_key = self.relation.effective_local_key(parent_pk);
        let is_morph = matches!(
            self.relation.kind,
            RelationKind::MorphMany | RelationKind::MorphOne
        );
        let fk = if is_morph {
            self.relation.effective_morph_id()
        } else {
            self.relation.effective_has_fk(&self.parent_model)
        };

        let window = self.pagination.resolve_window(None)?;
        let parent_keys: Vec<JsonValue> = parents
            .iter()
            .map(|p| extract_object_field_json(p.as_ref(), local_key))
            .collect();
        let unique_keys = dedup_non_null_keys(&parent_keys);

        if unique_keys.is_empty() {
            let empty_val = match self.pagination.pagination_type {
                PaginationType::Simple => SimplePaginatorField::build(
                    Vec::new(),
                    false,
                    self.pagination.per_page(),
                    window.current_page,
                ),
                PaginationType::Paginator => PaginatorField::build(
                    Vec::new(),
                    0,
                    self.pagination.per_page(),
                    window.current_page,
                ),
                PaginationType::Connection => ConnectionField::build(
                    Vec::new(),
                    window.offset,
                    0,
                    self.pagination.per_page(),
                    window.current_page,
                    false,
                    window.offset > 0,
                ),
            };
            return Ok(Some(vec![LoadedRelation::Paginated(empty_val); parents.len()]));
        }

        let mut batch_spec = self.spec.clone();
        batch_spec.limit = None;
        if is_morph {
            let parent_morph = parent_meta
                .map(|m| m.morph_name().to_owned())
                .unwrap_or_else(|| super::relations::to_snake_case(&self.parent_model));
            batch_spec.filters.push(ModelFilter::Eq {
                column: self.relation.effective_morph_type(),
                value: JsonValue::String(parent_morph),
            });
        }
        if !batch_spec.where_conditions.is_empty() && batch_spec.compiled_conditions.0.is_empty() {
            resolve_where_conditions_into_spec(
                &mut batch_spec,
                &WhereConditionsHandler::new(),
                target.as_ref(),
                models,
            )?;
        }

        let needs_total = self.pagination.needs_total
            && self.pagination.pagination_type != PaginationType::Simple;

        let fetch_limit = if window.limit == 0 {
            0
        } else if needs_total {
            window.limit
        } else {
            window.limit.saturating_add(1)
        };

        let (rows, totals_by_fk) = if fetch_limit == 0 {
            let totals = if needs_total {
                match target
                    .fetch_partitioned_counts(&fk, &unique_keys, &batch_spec)
                    .await?
                {
                    Some(map) => Some(map),
                    None => return Ok(None),
                }
            } else {
                None
            };
            (Vec::new(), totals)
        } else {
            let Some((rows, mut totals)) = target
                .fetch_partitioned_page(
                    &fk,
                    &unique_keys,
                    &batch_spec,
                    window.offset,
                    fetch_limit,
                    needs_total,
                )
                .await?
            else {
                return Ok(None);
            };

            // On page > 1 (offset > 0), a parent with 0 < total <= offset yields no rows in the
            // window slice, so its partition total isn't present in `totals`. Issue a targeted
            // GROUP BY COUNT(*) only for those missing parent keys.
            if needs_total && window.offset > 0 {
                let missing_keys: Vec<JsonValue> = unique_keys
                    .iter()
                    .filter(|k| !totals.contains_key(&key_to_string(k)))
                    .cloned()
                    .collect();
                if !missing_keys.is_empty()
                    && let Some(extra_totals) = target
                        .fetch_partitioned_counts(&fk, &missing_keys, &batch_spec)
                        .await?
                {
                    totals.extend(extra_totals);
                }
            }

            (rows, needs_total.then_some(totals))
        };

        let mut grouped: HashMap<String, Vec<Arc<dyn GraphQLObject>>> = HashMap::new();
        for item in rows {
            let k = key_to_string(&extract_object_field_json(item.as_ref(), &fk));
            grouped.entry(k).or_default().push(item);
        }

        let mut out = Vec::with_capacity(parents.len());
        for pk_val in &parent_keys {
            let key_str = if pk_val.is_null() {
                None
            } else {
                Some(key_to_string(pk_val))
            };
            let mut bucket = key_str
                .as_deref()
                .and_then(|k| grouped.get(k))
                .cloned()
                .unwrap_or_default();

            let page_val = match self.pagination.pagination_type {
                PaginationType::Simple => {
                    let has_more = bucket.len() > window.limit;
                    if has_more {
                        bucket.truncate(window.limit);
                    }
                    let items: Vec<ResolvedValue> =
                        bucket.into_iter().map(ResolvedValue::Object).collect();
                    SimplePaginatorField::build(
                        items,
                        has_more,
                        self.pagination.per_page(),
                        window.current_page,
                    )
                }
                PaginationType::Paginator => {
                    let total = if let Some(ref counts) = totals_by_fk {
                        key_str
                            .as_deref()
                            .and_then(|k| counts.get(k))
                            .copied()
                            .unwrap_or(0) as usize
                    } else {
                        let has_more = bucket.len() > window.limit;
                        if has_more {
                            bucket.truncate(window.limit);
                        }
                        window
                            .offset
                            .saturating_add(bucket.len())
                            .saturating_add(usize::from(has_more))
                    };
                    let items: Vec<ResolvedValue> =
                        bucket.into_iter().map(ResolvedValue::Object).collect();
                    PaginatorField::build(
                        items,
                        total,
                        self.pagination.per_page(),
                        window.current_page,
                    )
                }
                PaginationType::Connection => {
                    let (total, has_next) = if let Some(ref counts) = totals_by_fk {
                        let t = key_str
                            .as_deref()
                            .and_then(|k| counts.get(k))
                            .copied()
                            .unwrap_or(0) as usize;
                        let hn = window.offset.saturating_add(bucket.len()) < t;
                        (t, hn)
                    } else {
                        let hn = bucket.len() > window.limit;
                        if hn {
                            bucket.truncate(window.limit);
                        }
                        let t = window
                            .offset
                            .saturating_add(bucket.len())
                            .saturating_add(usize::from(hn));
                        (t, hn)
                    };
                    let items: Vec<ResolvedValue> =
                        bucket.into_iter().map(ResolvedValue::Object).collect();
                    ConnectionField::build(
                        items,
                        window.offset,
                        total,
                        self.pagination.per_page(),
                        window.current_page,
                        has_next,
                        window.offset > 0,
                    )
                }
            };
            out.push(LoadedRelation::Paginated(page_val));
        }

        Ok(Some(out))
    }
}

#[async_trait]
impl ModelsLoader for PaginatedModelsLoader {
    async fn load(
        &self,
        parents: &[Arc<dyn GraphQLObject>],
        models: &ModelRegistry,
    ) -> Result<Vec<LoadedRelation>> {
        if parents.is_empty() {
            return Ok(Vec::new());
        }

        // Zero-per-page fast path (`first: 0`): skip row fetches for Simple/no-total, or use CountModelsLoader for totals.
        if self.pagination.is_zero_per_page() {
            if self.pagination.pagination_type == PaginationType::Simple {
                return Ok((0..parents.len())
                    .map(|_| {
                        LoadedRelation::Paginated(
                            ZeroPerPagePaginator::new(self.pagination.page).to_resolved_value(),
                        )
                    })
                    .collect());
            }

            if !self.pagination.needs_total {
                return Ok((0..parents.len())
                    .map(|_| {
                        let pag = ZeroPerPageLengthAwarePaginator::new(0, self.pagination.page);
                        let val = match self.pagination.pagination_type {
                            PaginationType::Connection => pag.to_connection_value(),
                            _ => pag.to_paginator_value(),
                        };
                        LoadedRelation::Paginated(val)
                    })
                    .collect());
            }

            let counter = CountModelsLoader::new(
                self.parent_model.clone(),
                self.relation.clone(),
                self.spec.clone(),
            );
            let counts = counter.load(parents, models).await?;
            return Ok(counts
                .into_iter()
                .map(|loaded| {
                    let total = match loaded {
                        LoadedRelation::Count(n) => n as usize,
                        _ => 0,
                    };
                    let pag = ZeroPerPageLengthAwarePaginator::new(total, self.pagination.page);
                    let val = match self.pagination.pagination_type {
                        PaginationType::Connection => pag.to_connection_value(),
                        _ => pag.to_paginator_value(),
                    };
                    LoadedRelation::Paginated(val)
                })
                .collect());
        }

        // Unlimited mode (`first: null` with `allowUnlimited`): skip windowed SQL and COUNT queries,
        // loading all children for all parents in a single batched query.
        if !self.pagination.is_unlimited()
            && let Some(windowed) = self.try_load_windowed_sql(parents, models).await?
        {
            return Ok(windowed);
        }

        let simple = SimpleModelsLoader::new(
            self.parent_model.clone(),
            self.relation.clone(),
            self.spec.clone(),
        );
        let grouped = simple.load_grouped_items(parents, models, false).await?;

        let mut out = Vec::with_capacity(grouped.len());
        for items in grouped {
            let resolved_items: Vec<ResolvedValue> =
                items.into_iter().map(ResolvedValue::Object).collect();
            let paginated = paginate_slice(resolved_items, &self.pagination)?;
            out.push(LoadedRelation::Paginated(paginated));
        }
        Ok(out)
    }
}

fn resolve_target_model<'a>(
    relation: &RelationSpec,
    models: &'a ModelRegistry,
) -> Result<&'a Arc<dyn ErasedModel>> {
    models.get(&relation.target).ok_or_else(|| {
        MeridiasBeaconError::directive(format!(
            "Target model `{}` for relation `{}` is not registered.",
            relation.target, relation.name
        ))
    })
}

fn dedup_non_null_keys(values: &[JsonValue]) -> Vec<JsonValue> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for v in values {
        if v.is_null() {
            continue;
        }
        let k = key_to_string(v);
        if seen.insert(k) {
            out.push(v.clone());
        }
    }
    out
}

fn compute_aggregate_over_objects(
    items: &[Arc<dyn GraphQLObject>],
    function: AggregateFunction,
    column: &str,
) -> JsonValue {
    let values: Vec<JsonValue> = if column == "*" {
        items.iter().map(|_| JsonValue::from(1)).collect()
    } else {
        items
            .iter()
            .map(|obj| extract_object_field_json(obj.as_ref(), column))
            .filter(|v| !v.is_null())
            .collect()
    };

    match function {
        AggregateFunction::Count => JsonValue::from(values.len() as u64),
        AggregateFunction::Sum => {
            if values.is_empty() {
                return JsonValue::Null;
            }
            let nums: Vec<f64> = values.iter().filter_map(JsonValue::as_f64).collect();
            if nums.is_empty() {
                return JsonValue::Null;
            }
            let sum: f64 = nums.iter().sum();
            float_or_int_json(sum)
        }
        AggregateFunction::Avg => {
            let nums: Vec<f64> = values.iter().filter_map(JsonValue::as_f64).collect();
            if nums.is_empty() {
                return JsonValue::Null;
            }
            let sum: f64 = nums.iter().sum();
            JsonValue::from(sum / (nums.len() as f64))
        }
        AggregateFunction::Min => {
            let nums: Vec<f64> = values.iter().filter_map(JsonValue::as_f64).collect();
            if !nums.is_empty() {
                let min = nums.into_iter().fold(f64::INFINITY, f64::min);
                return float_or_int_json(min);
            }
            values
                .iter()
                .filter_map(JsonValue::as_str)
                .min()
                .map_or(JsonValue::Null, |s| JsonValue::String(s.to_owned()))
        }
        AggregateFunction::Max => {
            let nums: Vec<f64> = values.iter().filter_map(JsonValue::as_f64).collect();
            if !nums.is_empty() {
                let max = nums.into_iter().fold(f64::NEG_INFINITY, f64::max);
                return float_or_int_json(max);
            }
            values
                .iter()
                .filter_map(JsonValue::as_str)
                .max()
                .map_or(JsonValue::Null, |s| JsonValue::String(s.to_owned()))
        }
    }
}

fn float_or_int_json(v: f64) -> JsonValue {
    if v.is_finite()
        && v.fract() == 0.0
        && v >= (i64::MIN as f64)
        && v <= (i64::MAX as f64)
    {
        JsonValue::from(v as i64)
    } else {
        JsonValue::from(v)
    }
}
