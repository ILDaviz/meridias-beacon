//! Nested ORM mutation engine (`ResolveNested`, `DelegatesPreSaveArguments`,
//! and all 5 nested relation handlers: `NestedBelongsTo`, `NestedOneToOne`,
//! `NestedOneToMany`, `NestedManyToMany`, and `NestedMorphTo`).
//!
//! Mirrors `Nuwave\Lighthouse\Execution\Arguments\ResolveNested` and
//! `Nuwave\Lighthouse\Schema\Directives\RelationDirective` nested mutation handlers.

mod belongs_to;
mod many_to_many;
mod one_to_many;
mod one_to_one;

pub use belongs_to::{NestedBelongsTo, NestedMorphTo};
pub(crate) use belongs_to::{
    assert_all_pending_connects, has_active_pending_connects, restore_pending_connects,
    scope_pending_connects, snapshot_pending_connects,
};
use belongs_to::{
    attach_unattached_connects, begin_pre_save_connects, discard_unattached_connects,
};
pub use many_to_many::{NestedManyToMany, PivotContext};
pub use one_to_many::NestedOneToMany;
pub use one_to_one::NestedOneToOne;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{ArgumentSet, GraphQLObject, directive_string_arg};

use super::filters::{ModelFilter, QuerySpec};
use super::mutations::{TransactionalMutations, refresh_batch_results};
use super::relations::{RelationSpec, extract_object_field_json};
use super::{ErasedModel, ModelRegistry, RelationKind};

type BoxNestedFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Nested relation payload scheduled to run **before** the parent model is saved
/// (`BelongsTo` and `MorphTo`, whose foreign/morph columns reside on the parent row).
#[derive(Debug, Clone)]
pub struct PreSaveRelationInput {
    /// Exact relation specification from the parent model.
    pub spec: RelationSpec,
    /// Nested operation payload object (e.g. `{ "create": ..., "connect": ... }`).
    pub payload: JsonMap<String, JsonValue>,
}

/// Nested relation payload scheduled to run **after** the parent model is saved
/// (`HasOne`, `MorphOne`, `HasMany`, `MorphMany`, `BelongsToMany`, `MorphToMany`, `MorphedByMany`).
#[derive(Debug, Clone)]
pub struct PostSaveRelationInput {
    /// Exact relation specification from the parent model.
    pub spec: RelationSpec,
    /// Nested operation payload object (e.g. `{ "create": ..., "sync": ... }`).
    pub payload: JsonMap<String, JsonValue>,
}

/// Target record deletion queued by [`NestedBelongsTo`] `delete` so the parent row's
/// foreign key is cleared to `NULL` (or updated) *before* deleting the target row.
#[derive(Debug, Clone)]
pub struct DeferredBelongsToDelete {
    /// Registered target model name.
    pub target_model: String,
    /// Primary key value of the target record to delete.
    pub target_id: JsonValue,
}

/// Result of partitioning a mutation input map into pre-save nested relations,
/// parent scalar column values, and post-save nested relations.
#[derive(Debug, Clone, Default)]
pub struct PartitionedNestedInput {
    /// Scalar / direct column values belonging to the parent model itself.
    pub scalar_values: JsonMap<String, JsonValue>,
    /// Pre-save relation payloads (`BelongsTo`, `MorphTo`).
    pub pre_save: Vec<PreSaveRelationInput>,
    /// Post-save relation payloads (`HasOne`, `MorphOne`, `HasMany`, `MorphMany`,
    /// `BelongsToMany`, `MorphToMany`, `MorphedByMany`).
    pub post_save: Vec<PostSaveRelationInput>,
}

/// Partitions mutation inputs into pre-save nested arguments, parent columns, and
/// post-save nested arguments, and executes pre-save arguments prior to parent persistence.
///
/// Mirrors `Nuwave\Lighthouse\Support\Contracts\ProvidesResolver` /
/// `DelegatesPreSaveArguments`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DelegatesPreSaveArguments;

impl DelegatesPreSaveArguments {
    /// Partitions `values` according to `model.relation_spec(key)` into scalar columns,
    /// pre-save (`BelongsTo`, `MorphTo`) payloads, and post-save (`Has*` / `*Many`) payloads.
    pub fn partition(
        model: &dyn ErasedModel,
        values: &JsonMap<String, JsonValue>,
    ) -> Result<PartitionedNestedInput> {
        let mut partitioned = PartitionedNestedInput::default();

        for (key, value) in values {
            let Some(spec) = model.relation_spec(key) else {
                partitioned.scalar_values.insert(key.clone(), value.clone());
                continue;
            };

            if value.is_null() {
                continue;
            }

            let payload = match value {
                JsonValue::Object(map) => map.clone(),
                other => {
                    return Err(MeridiasBeaconError::Execution(format!(
                        "Nested mutation payload for relation `{}` on `{}` must be an input object, got {other}.",
                        spec.name,
                        model.model_name()
                    )));
                }
            };

            match spec.kind {
                RelationKind::BelongsTo | RelationKind::MorphTo => {
                    partitioned
                        .pre_save
                        .push(PreSaveRelationInput { spec, payload });
                }
                RelationKind::HasOne
                | RelationKind::MorphOne
                | RelationKind::HasMany
                | RelationKind::MorphMany
                | RelationKind::BelongsToMany
                | RelationKind::MorphToMany
                | RelationKind::MorphedByMany => {
                    partitioned
                        .post_save
                        .push(PostSaveRelationInput { spec, payload });
                }
                RelationKind::HasOneThrough | RelationKind::HasManyThrough => {
                    return Err(MeridiasBeaconError::directive(format!(
                        "Nested mutations are not supported on `{:?}` relation `{}` of `{}`.",
                        spec.kind,
                        spec.name,
                        model.model_name()
                    )));
                }
            }
        }

        Ok(partitioned)
    }

    /// Executes all pre-save nested relation operations (`BelongsTo` and `MorphTo`)
    /// on `partitioned`, mutating `partitioned.scalar_values` with the resulting foreign/morph
    /// column values before the parent row is saved.
    pub async fn apply_pre_save(
        models: &ModelRegistry,
        parent_model: &dyn ErasedModel,
        existing_parent: Option<&dyn GraphQLObject>,
        partitioned: &mut PartitionedNestedInput,
    ) -> Result<Vec<DeferredBelongsToDelete>> {
        let mut deferred_deletes = Vec::new();
        for item in &partitioned.pre_save {
            match item.spec.kind {
                RelationKind::BelongsTo => {
                    if let Some(deferred) = NestedBelongsTo::apply_pre_save(
                        models,
                        parent_model,
                        &item.spec,
                        &item.payload,
                        existing_parent,
                        &mut partitioned.scalar_values,
                    )
                    .await?
                    {
                        deferred_deletes.push(deferred);
                    }
                }
                RelationKind::MorphTo => {
                    NestedMorphTo::apply_pre_save_for_parent(
                        models,
                        parent_model,
                        &item.spec,
                        &item.payload,
                        &mut partitioned.scalar_values,
                    )
                    .await?;
                }
                other => {
                    return Err(MeridiasBeaconError::Execution(format!(
                        "Unexpected pre-save relation kind `{other:?}` for `{}`.",
                        item.spec.name
                    )));
                }
            }
        }
        Ok(deferred_deletes)
    }
}

/// Recursive nested mutation resolver orchestrating pre-save (`BelongsTo`, `MorphTo`),
/// parent persistence (`create`, `update`, `upsert`), and post-save (`HasOne`, `MorphOne`,
/// `HasMany`, `MorphMany`, `BelongsToMany`, `MorphToMany`, `MorphedByMany`) inside a single
/// [`TransactionalMutations`] boundary.
#[derive(Debug, Clone, Copy, Default)]
pub struct ResolveNested;

impl ResolveNested {
    /// Normalizes a GraphQL [`ArgumentSet`] into a nested-mutation-ready `JsonMap`,
    /// translating argument/input-field `@create`, `@createMany`, `@update`, `@updateMany`,
    /// `@upsert`, `@upsertMany`, and `@delete` directives (including `relation: "..."`)
    /// into canonical `{ "<operation>": <payload> }` relation entries.
    #[must_use]
    pub fn normalize_argument_set(args: &ArgumentSet) -> JsonMap<String, JsonValue> {
        let mut out = JsonMap::new();
        for (key, arg) in &args.arguments {
            let normalized_val = if let Some(nested) = &arg.nested {
                JsonValue::Object(Self::normalize_argument_set(nested))
            } else if !arg.nested_list.is_empty() {
                JsonValue::Array(
                    arg.nested_list
                        .iter()
                        .map(|set| JsonValue::Object(Self::normalize_argument_set(set)))
                        .collect(),
                )
            } else {
                arg.value.clone()
            };

            if let Some((directive_name, op_key, rel_override)) = detect_nested_directive(arg) {
                let target_key = rel_override.unwrap_or_else(|| key.clone());
                if normalized_val.is_null() {
                    continue;
                }
                let already_wrapped = normalized_val
                    .as_object()
                    .is_some_and(|m| m.contains_key(op_key));
                let entry_val = if already_wrapped {
                    normalized_val
                } else {
                    let mut wrapped = JsonMap::new();
                    wrapped.insert(op_key.to_owned(), normalized_val);
                    JsonValue::Object(wrapped)
                };
                let _ = directive_name;
                out.insert(target_key, entry_val);
            } else {
                out.insert(key.clone(), normalized_val);
            }
        }
        out
    }

    /// Creates a new `model` record and executes all nested pre-save and post-save
    /// relation mutations atomically inside `transactions`.
    pub async fn create(
        models: &ModelRegistry,
        model: &dyn ErasedModel,
        values: &JsonMap<String, JsonValue>,
        transactions: &TransactionalMutations,
    ) -> Result<Arc<dyn GraphQLObject>> {
        transactions
            .run(|| Self::create_in_tx(models, model, values))
            .await
    }

    /// Updates an existing `model` record and executes all nested pre-save and post-save
    /// relation mutations atomically inside `transactions`.
    pub async fn update(
        models: &ModelRegistry,
        model: &dyn ErasedModel,
        values: &JsonMap<String, JsonValue>,
        transactions: &TransactionalMutations,
    ) -> Result<Arc<dyn GraphQLObject>> {
        transactions
            .run(|| Self::update_in_tx(models, model, values))
            .await
    }

    /// Upserts a `model` record (matching by `unique_by` or primary key) and executes all
    /// nested pre-save and post-save relation mutations atomically inside `transactions`.
    pub async fn upsert(
        models: &ModelRegistry,
        model: &dyn ErasedModel,
        values: &JsonMap<String, JsonValue>,
        unique_by: Option<&[String]>,
        transactions: &TransactionalMutations,
    ) -> Result<Arc<dyn GraphQLObject>> {
        transactions
            .run(|| Self::upsert_in_tx(models, model, values, unique_by))
            .await
    }

    /// Creates multiple `model` records with nested relations inside one transaction.
    pub async fn create_many(
        models: &ModelRegistry,
        model: &dyn ErasedModel,
        inputs: &[JsonMap<String, JsonValue>],
        transactions: &TransactionalMutations,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        transactions
            .run(|| async {
                let mut out = Vec::with_capacity(inputs.len());
                for input in inputs {
                    out.push(Self::create_in_tx(models, model, input).await?);
                }
                refresh_batch_results(model, out).await
            })
            .await
    }

    /// Updates multiple `model` records with nested relations inside one transaction.
    pub async fn update_many(
        models: &ModelRegistry,
        model: &dyn ErasedModel,
        inputs: &[JsonMap<String, JsonValue>],
        transactions: &TransactionalMutations,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        transactions
            .run(|| async {
                let mut out = Vec::with_capacity(inputs.len());
                for input in inputs {
                    out.push(Self::update_in_tx(models, model, input).await?);
                }
                refresh_batch_results(model, out).await
            })
            .await
    }

    /// Upserts multiple `model` records with nested relations inside one transaction.
    pub async fn upsert_many(
        models: &ModelRegistry,
        model: &dyn ErasedModel,
        inputs: &[JsonMap<String, JsonValue>],
        unique_by: Option<&[String]>,
        transactions: &TransactionalMutations,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        transactions
            .run(|| async {
                let mut out = Vec::with_capacity(inputs.len());
                for input in inputs {
                    out.push(Self::upsert_in_tx(models, model, input, unique_by).await?);
                }
                refresh_batch_results(model, out).await
            })
            .await
    }

    /// Executes [`Self::create`] from a GraphQL [`ArgumentSet`].
    pub async fn create_from_args(
        models: &ModelRegistry,
        model: &dyn ErasedModel,
        args: &ArgumentSet,
        transactions: &TransactionalMutations,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let map = Self::normalize_argument_set(args);
        Self::create(models, model, &map, transactions).await
    }

    /// Executes [`Self::update`] from a GraphQL [`ArgumentSet`].
    pub async fn update_from_args(
        models: &ModelRegistry,
        model: &dyn ErasedModel,
        args: &ArgumentSet,
        transactions: &TransactionalMutations,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let map = Self::normalize_argument_set(args);
        Self::update(models, model, &map, transactions).await
    }

    /// Executes [`Self::upsert`] from a GraphQL [`ArgumentSet`].
    pub async fn upsert_from_args(
        models: &ModelRegistry,
        model: &dyn ErasedModel,
        args: &ArgumentSet,
        unique_by: Option<&[String]>,
        transactions: &TransactionalMutations,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let map = Self::normalize_argument_set(args);
        Self::upsert(models, model, &map, unique_by, transactions).await
    }

    pub(super) fn create_in_tx<'a>(
        models: &'a ModelRegistry,
        model: &'a dyn ErasedModel,
        values: &'a JsonMap<String, JsonValue>,
    ) -> BoxNestedFuture<'a, Arc<dyn GraphQLObject>> {
        Box::pin(async move {
            let mut partitioned = DelegatesPreSaveArguments::partition(model, values)?;
            let connect_mark = begin_pre_save_connects();
            let deferred_deletes = match DelegatesPreSaveArguments::apply_pre_save(
                models,
                model,
                None,
                &mut partitioned,
            )
            .await
            {
                Ok(deletes) => deletes,
                Err(err) => {
                    discard_unattached_connects(connect_mark);
                    return Err(err);
                }
            };

            let saved = match model.insert_record(&partitioned.scalar_values).await {
                Ok(saved) => saved,
                Err(err) => {
                    discard_unattached_connects(connect_mark);
                    return Err(err);
                }
            };
            attach_unattached_connects(connect_mark, models, model, saved.as_ref());
            run_deferred_belongs_to_deletes(models, deferred_deletes).await?;
            apply_post_save_all(models, model, saved.as_ref(), &partitioned.post_save).await?;

            Ok(saved)
        })
    }

    pub(super) fn update_in_tx<'a>(
        models: &'a ModelRegistry,
        model: &'a dyn ErasedModel,
        values: &'a JsonMap<String, JsonValue>,
    ) -> BoxNestedFuture<'a, Arc<dyn GraphQLObject>> {
        Box::pin(async move {
            let mut partitioned = DelegatesPreSaveArguments::partition(model, values)?;
            let pk = model.primary_key();
            let raw_id = partitioned
                .scalar_values
                .get(pk)
                .filter(|v| !v.is_null())
                .ok_or_else(|| {
                    MeridiasBeaconError::Execution(format!(
                        "@update on model [{}] requires primary key argument `{pk}`.",
                        model.model_name()
                    ))
                })?
                .clone();

            let existing_parent = find_record_by_pk(model, &raw_id, TrashedMode::Without)
                .await?
                .ok_or_else(|| {
                    MeridiasBeaconError::model_not_found(
                        model.model_name(),
                        format!(
                            "No query results for model [{}] with `{pk}` = {raw_id}.",
                            model.model_name()
                        ),
                    )
                })?;

            let existing_pk = extract_object_field_json(existing_parent.as_ref(), pk);
            let connect_mark = begin_pre_save_connects();
            let deferred_deletes = match DelegatesPreSaveArguments::apply_pre_save(
                models,
                model,
                Some(existing_parent.as_ref()),
                &mut partitioned,
            )
            .await
            {
                Ok(deletes) => deletes,
                Err(err) => {
                    discard_unattached_connects(connect_mark);
                    return Err(err);
                }
            };

            let saved = match model
                .update_record(&existing_pk, &partitioned.scalar_values)
                .await
            {
                Ok(Some(saved)) => saved,
                Ok(None) => {
                    discard_unattached_connects(connect_mark);
                    return Err(MeridiasBeaconError::model_not_found(
                        model.model_name(),
                        format!(
                            "No query results for model [{}] with `{pk}` = {existing_pk}.",
                            model.model_name()
                        ),
                    ));
                }
                Err(err) => {
                    discard_unattached_connects(connect_mark);
                    return Err(err);
                }
            };
            attach_unattached_connects(connect_mark, models, model, saved.as_ref());

            run_deferred_belongs_to_deletes(models, deferred_deletes).await?;
            apply_post_save_all(models, model, saved.as_ref(), &partitioned.post_save).await?;

            Ok(saved)
        })
    }

    pub(super) fn upsert_in_tx<'a>(
        models: &'a ModelRegistry,
        model: &'a dyn ErasedModel,
        values: &'a JsonMap<String, JsonValue>,
        unique_by: Option<&'a [String]>,
    ) -> BoxNestedFuture<'a, Arc<dyn GraphQLObject>> {
        Box::pin(async move {
            let mut partitioned = DelegatesPreSaveArguments::partition(model, values)?;
            let pk = model.primary_key();

            let existing_parent = find_existing_for_upsert(
                model,
                &partitioned.scalar_values,
                unique_by,
                pk,
            )
            .await?;

            // Normalize string PK `"1"` to DB's typed PK when an existing row matched.
            if let Some(existing) = &existing_parent {
                let db_pk = extract_object_field_json(existing.as_ref(), pk);
                if !db_pk.is_null() {
                    partitioned.scalar_values.insert(pk.to_owned(), db_pk);
                }
            }

            let connect_mark = begin_pre_save_connects();
            let deferred_deletes = match DelegatesPreSaveArguments::apply_pre_save(
                models,
                model,
                existing_parent.as_deref(),
                &mut partitioned,
            )
            .await
            {
                Ok(deletes) => deletes,
                Err(err) => {
                    discard_unattached_connects(connect_mark);
                    return Err(err);
                }
            };

            let saved = match model
                .upsert_record(&partitioned.scalar_values, unique_by)
                .await
            {
                Ok(saved) => saved,
                Err(err) => {
                    discard_unattached_connects(connect_mark);
                    return Err(err);
                }
            };
            attach_unattached_connects(connect_mark, models, model, saved.as_ref());
            run_deferred_belongs_to_deletes(models, deferred_deletes).await?;
            apply_post_save_all(models, model, saved.as_ref(), &partitioned.post_save).await?;

            Ok(saved)
        })
    }
}

/// Resolved parent-to-child foreign/morph column binding used by [`NestedOneToOne`] and [`NestedOneToMany`].
#[derive(Debug, Clone)]
pub struct ParentChildBinding {
    /// Column/value pairs to set on child rows when binding to the parent.
    pub columns: Vec<(String, JsonValue)>,
}

impl ParentChildBinding {
    /// Applies all bound foreign/morph columns into `map`.
    pub fn apply_to_map(&self, map: &mut JsonMap<String, JsonValue>) {
        for (col_name, val) in &self.columns {
            map.insert(col_name.clone(), val.clone());
        }
    }

    /// Sets all bound foreign/morph columns to `JsonValue::Null` in `map`.
    pub fn clear_in_map(&self, map: &mut JsonMap<String, JsonValue>) {
        for (col_name, _) in &self.columns {
            map.insert(col_name.clone(), JsonValue::Null);
        }
    }
}

fn apply_post_save_all<'a>(
    models: &'a ModelRegistry,
    parent_model: &'a dyn ErasedModel,
    parent_obj: &'a dyn GraphQLObject,
    post_save: &'a [PostSaveRelationInput],
) -> BoxNestedFuture<'a, ()> {
    Box::pin(async move {
        for item in post_save {
            match item.spec.kind {
                RelationKind::HasOne | RelationKind::MorphOne => {
                    NestedOneToOne::apply_post_save(
                        models,
                        parent_model,
                        parent_obj,
                        &item.spec,
                        &item.payload,
                    )
                    .await?;
                }
                RelationKind::HasMany | RelationKind::MorphMany => {
                    NestedOneToMany::apply_post_save(
                        models,
                        parent_model,
                        parent_obj,
                        &item.spec,
                        &item.payload,
                    )
                    .await?;
                }
                RelationKind::BelongsToMany
                | RelationKind::MorphToMany
                | RelationKind::MorphedByMany => {
                    NestedManyToMany::apply_post_save(
                        models,
                        parent_model,
                        parent_obj,
                        &item.spec,
                        &item.payload,
                    )
                    .await?;
                }
                other => {
                    return Err(MeridiasBeaconError::Execution(format!(
                        "Unexpected post-save relation kind `{other:?}` for `{}`.",
                        item.spec.name
                    )));
                }
            }
        }
        Ok(())
    })
}

async fn run_deferred_belongs_to_deletes(
    models: &ModelRegistry,
    deferred: Vec<DeferredBelongsToDelete>,
) -> Result<()> {
    for item in deferred {
        if let Some(target) = models.get(&item.target_model) {
            target.delete_record(&item.target_id, false).await?;
        }
    }
    Ok(())
}

pub(super) fn resolve_target_model(
    models: &ModelRegistry,
    spec: &RelationSpec,
    parent_name: &str,
) -> Result<Arc<dyn ErasedModel>> {
    models.get(&spec.target).cloned().ok_or_else(|| {
        MeridiasBeaconError::definition(format!(
            "Target model `{}` for relation `{}` on `{parent_name}` is not registered.",
            spec.target, spec.name
        ))
    })
}

pub(super) fn build_parent_child_binding(
    parent_model: &dyn ErasedModel,
    parent_obj: &dyn GraphQLObject,
    spec: &RelationSpec,
) -> Result<ParentChildBinding> {
    let local_key = spec.effective_local_key(parent_model.primary_key());
    let parent_key_val = extract_object_field_json(parent_obj, local_key);
    if parent_key_val.is_null() {
        return Err(MeridiasBeaconError::Execution(format!(
            "Parent `{}` key `{local_key}` is null after save; cannot bind relation `{}`.",
            parent_model.model_name(),
            spec.name
        )));
    }

    let columns = match spec.kind {
        RelationKind::HasOne | RelationKind::HasMany => {
            let fk = spec.effective_has_fk(parent_model.model_name());
            vec![(fk, parent_key_val)]
        }
        RelationKind::MorphOne | RelationKind::MorphMany => {
            let morph_type_col = spec.effective_morph_type();
            let morph_id_col = spec.effective_morph_id();
            vec![
                (
                    morph_type_col,
                    JsonValue::String(parent_model.morph_name().to_owned()),
                ),
                (morph_id_col, parent_key_val),
            ]
        }
        other => {
            return Err(MeridiasBeaconError::Execution(format!(
                "Relation `{}` of kind `{other:?}` does not use parent-child binding.",
                spec.name
            )));
        }
    };

    Ok(ParentChildBinding { columns })
}

pub(super) const NOT_RELATED_TO_PARENT_ERROR: &str =
    "Cannot modify a model that is not related to the given parent.";

pub(super) fn not_related_error() -> MeridiasBeaconError {
    MeridiasBeaconError::Execution(NOT_RELATED_TO_PARENT_ERROR.to_owned())
}

pub(super) async fn find_children_for_binding(
    target: &dyn ErasedModel,
    binding: &ParentChildBinding,
) -> Result<Vec<Arc<dyn GraphQLObject>>> {
    let mut spec = QuerySpec::new()
        .with_trashed(TrashedMode::Without)
        .without_all_global_scopes();
    for (col_name, val) in &binding.columns {
        spec = spec.with_filter(ModelFilter::Eq {
            column: col_name.clone(),
            value: val.clone(),
        });
    }
    target.query_all(&spec).await
}

async fn find_existing_for_upsert(
    model: &dyn ErasedModel,
    values: &JsonMap<String, JsonValue>,
    unique_by: Option<&[String]>,
    pk: &str,
) -> Result<Option<Arc<dyn GraphQLObject>>> {
    if let Some(cols) = unique_by
        && !cols.is_empty()
    {
        let mut spec = QuerySpec::new()
            .with_trashed(TrashedMode::Without)
            .without_all_global_scopes();
        for col_name in cols {
            let Some(v) = values.get(col_name).filter(|v| !v.is_null()) else {
                return Ok(None);
            };
            spec = spec.with_filter(ModelFilter::Eq {
                column: col_name.clone(),
                value: v.clone(),
            });
        }
        return model.fetch_first(&spec).await;
    }

    if let Some(pk_val) = values.get(pk).filter(|v| !v.is_null()) {
        return find_record_by_pk(model, pk_val, TrashedMode::Without).await;
    }

    Ok(None)
}

pub(super) async fn find_record_by_pk(
    model: &dyn ErasedModel,
    raw_id: &JsonValue,
    trashed: TrashedMode,
) -> Result<Option<Arc<dyn GraphQLObject>>> {
    if let Some(found) = model.find_by_pk_with_trashed(raw_id, trashed).await? {
        return Ok(Some(found));
    }
    if let Some(int_val) = parse_canonical_int(raw_id) {
        return model
            .find_by_pk_with_trashed(&JsonValue::from(int_val), trashed)
            .await;
    }
    Ok(None)
}

pub(super) async fn find_record_by_column(
    model: &dyn ErasedModel,
    column: &str,
    raw_val: &JsonValue,
) -> Result<Option<Arc<dyn GraphQLObject>>> {
    if column == model.primary_key() {
        return find_record_by_pk(model, raw_val, TrashedMode::Without).await;
    }
    if let Some(found) = model.find_by_column(column, raw_val, None).await? {
        return Ok(Some(found));
    }
    if let Some(int_val) = parse_canonical_int(raw_val) {
        return model
            .find_by_column(column, &JsonValue::from(int_val), None)
            .await;
    }
    Ok(None)
}

fn parse_canonical_int(val: &JsonValue) -> Option<i64> {
    let s = val.as_str()?;
    let n = s.parse::<i64>().ok()?;
    if n.to_string() == s { Some(n) } else { None }
}

pub(super) fn expect_object(
    val: &JsonValue,
    relation_name: &str,
    op_name: &str,
) -> Result<JsonMap<String, JsonValue>> {
    match val {
        JsonValue::Object(map) => Ok(map.clone()),
        other => Err(MeridiasBeaconError::Execution(format!(
            "Nested `{op_name}` on relation `{relation_name}` expects an object, got {other}."
        ))),
    }
}

pub(super) fn expect_object_list(
    val: &JsonValue,
    relation_name: &str,
    op_name: &str,
) -> Result<Vec<JsonMap<String, JsonValue>>> {
    match val {
        JsonValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(expect_object(item, relation_name, op_name)?);
            }
            Ok(out)
        }
        JsonValue::Object(map) => Ok(vec![map.clone()]),
        other => Err(MeridiasBeaconError::Execution(format!(
            "Nested `{op_name}` on relation `{relation_name}` expects an array of objects, got {other}."
        ))),
    }
}

pub(super) fn extract_scalar_or_id(val: &JsonValue, owner_key: &str) -> Option<JsonValue> {
    match val {
        JsonValue::Null => None,
        JsonValue::Object(map) => map
            .get(owner_key)
            .or_else(|| map.get("id"))
            .filter(|v| !v.is_null())
            .cloned(),
        scalar => Some(scalar.clone()),
    }
}

pub(super) fn extract_id_list(
    val: &JsonValue,
    owner_key: &str,
    relation_name: &str,
    op_name: &str,
) -> Result<Vec<JsonValue>> {
    match val {
        JsonValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let id = extract_scalar_or_id(item, owner_key).ok_or_else(|| {
                    MeridiasBeaconError::Execution(format!(
                        "Nested `{op_name}` on relation `{relation_name}` requires non-null IDs."
                    ))
                })?;
                out.push(id);
            }
            Ok(out)
        }
        JsonValue::Null => Ok(Vec::new()),
        single => {
            let id = extract_scalar_or_id(single, owner_key).ok_or_else(|| {
                MeridiasBeaconError::Execution(format!(
                    "Nested `{op_name}` on relation `{relation_name}` requires non-null IDs."
                ))
            })?;
            Ok(vec![id])
        }
    }
}

fn detect_nested_directive(
    arg: &crate::execution::Argument,
) -> Option<(&'static str, &'static str, Option<String>)> {
    const MAPPING: [(&str, &str); 7] = [
        ("create", "create"),
        ("createMany", "create"),
        ("update", "update"),
        ("updateMany", "update"),
        ("upsert", "upsert"),
        ("upsertMany", "upsert"),
        ("delete", "delete"),
    ];

    for (dir_name, op_key) in MAPPING {
        if let Some(dir) = arg.directive(dir_name) {
            let rel = directive_string_arg(dir, "relation");
            return Some((dir_name, op_key, rel));
        }
    }
    None
}
