//! Nested ORM mutation engine (`ResolveNested`, `DelegatesPreSaveArguments`,
//! and all 5 nested relation handlers: `NestedBelongsTo`, `NestedOneToOne`,
//! `NestedOneToMany`, `NestedManyToMany`, and `NestedMorphTo`).
//!
//! Mirrors `Nuwave\Lighthouse\Execution\Arguments\ResolveNested` and
//! `Nuwave\Lighthouse\Schema\Directives\RelationDirective` nested mutation handlers.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use laravel::db::{Builder as DbBuilder, Value as DbValue, Values as DbValues, col, table};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{LighthouseError, Result};
use crate::execution::{ArgumentSet, GraphQLObject, directive_string_arg};

use super::filters::{ModelFilter, QuerySpec, json_to_db_value};
use super::mutations::TransactionalMutations;
use super::relations::{DynamicRow, RelationSpec, extract_object_field_json, key_to_string};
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
                    return Err(LighthouseError::Execution(format!(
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
                    return Err(LighthouseError::directive(format!(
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
                    NestedMorphTo::apply_pre_save(
                        models,
                        &item.spec,
                        &item.payload,
                        &mut partitioned.scalar_values,
                    )
                    .await?;
                }
                other => {
                    return Err(LighthouseError::Execution(format!(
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
                Ok(out)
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
                Ok(out)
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
                Ok(out)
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

    fn create_in_tx<'a>(
        models: &'a ModelRegistry,
        model: &'a dyn ErasedModel,
        values: &'a JsonMap<String, JsonValue>,
    ) -> BoxNestedFuture<'a, Arc<dyn GraphQLObject>> {
        Box::pin(async move {
            let mut partitioned = DelegatesPreSaveArguments::partition(model, values)?;
            let deferred_deletes = DelegatesPreSaveArguments::apply_pre_save(
                models,
                model,
                None,
                &mut partitioned,
            )
            .await?;

            let saved = model.insert_record(&partitioned.scalar_values).await?;
            run_deferred_belongs_to_deletes(models, deferred_deletes).await?;
            apply_post_save_all(models, model, saved.as_ref(), &partitioned.post_save).await?;

            Ok(saved)
        })
    }

    fn update_in_tx<'a>(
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
                    LighthouseError::Execution(format!(
                        "@update on model [{}] requires primary key argument `{pk}`.",
                        model.model_name()
                    ))
                })?
                .clone();

            let existing_parent = find_record_by_pk(model, &raw_id, TrashedMode::Without)
                .await?
                .ok_or_else(|| {
                    LighthouseError::model_not_found(
                        model.model_name(),
                        format!(
                            "No query results for model [{}] with `{pk}` = {raw_id}.",
                            model.model_name()
                        ),
                    )
                })?;

            let existing_pk = extract_object_field_json(existing_parent.as_ref(), pk);
            let deferred_deletes = DelegatesPreSaveArguments::apply_pre_save(
                models,
                model,
                Some(existing_parent.as_ref()),
                &mut partitioned,
            )
            .await?;

            let saved = model
                .update_record(&existing_pk, &partitioned.scalar_values)
                .await?
                .ok_or_else(|| {
                    LighthouseError::model_not_found(
                        model.model_name(),
                        format!(
                            "No query results for model [{}] with `{pk}` = {existing_pk}.",
                            model.model_name()
                        ),
                    )
                })?;

            run_deferred_belongs_to_deletes(models, deferred_deletes).await?;
            apply_post_save_all(models, model, saved.as_ref(), &partitioned.post_save).await?;

            Ok(saved)
        })
    }

    fn upsert_in_tx<'a>(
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

            let deferred_deletes = DelegatesPreSaveArguments::apply_pre_save(
                models,
                model,
                existing_parent.as_deref(),
                &mut partitioned,
            )
            .await?;

            let saved = model
                .upsert_record(&partitioned.scalar_values, unique_by)
                .await?;
            run_deferred_belongs_to_deletes(models, deferred_deletes).await?;
            apply_post_save_all(models, model, saved.as_ref(), &partitioned.post_save).await?;

            Ok(saved)
        })
    }
}

/// Nested mutation handler for `BelongsTo` relations (`create`, `update`, `upsert`,
/// `connect`, `disconnect`, `delete`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NestedBelongsTo;

impl NestedBelongsTo {
    /// Applies a `BelongsTo` nested mutation payload to `parent_scalar_values` before
    /// the parent record is persisted, returning an optional deferred target delete.
    pub async fn apply_pre_save(
        models: &ModelRegistry,
        parent_model: &dyn ErasedModel,
        spec: &RelationSpec,
        payload: &JsonMap<String, JsonValue>,
        existing_parent: Option<&dyn GraphQLObject>,
        parent_scalar_values: &mut JsonMap<String, JsonValue>,
    ) -> Result<Option<DeferredBelongsToDelete>> {
        let target = resolve_target_model(models, spec, parent_model.model_name())?;
        let fk = spec.effective_belongs_to_fk();
        let owner_key = spec.effective_owner_key(target.primary_key());
        let mut deferred_delete = None;

        for (op, val) in payload {
            if val.is_null() {
                continue;
            }
            match op.as_str() {
                "create" | "update" | "upsert" | "connect" | "disconnect" | "delete" => {}
                other => {
                    return Err(LighthouseError::directive(format!(
                        "Unsupported BelongsTo nested mutation operation `{other}` on `{}.{}`.",
                        parent_model.model_name(),
                        spec.name
                    )));
                }
            }
        }

        // Process disconnect / delete first so a combined replacement (e.g. delete + create)
        // clears or queues deletion before binding the new target FK.
        if let Some(val) = payload.get("disconnect")
            && !val.is_null()
        {
            let should_disconnect = val.as_bool().ok_or_else(|| {
                LighthouseError::Execution(format!(
                    "BelongsTo `disconnect` on `{}.{}` expects a Boolean.",
                    parent_model.model_name(),
                    spec.name
                ))
            })?;
            if should_disconnect {
                parent_scalar_values.insert(fk.clone(), JsonValue::Null);
            }
        }

        if let Some(val) = payload.get("delete")
            && !val.is_null()
        {
            deferred_delete = Self::prepare_delete(
                target.as_ref(),
                spec,
                val,
                &fk,
                owner_key,
                existing_parent,
                parent_scalar_values,
            )
            .await?;
        }

        if let Some(val) = payload.get("connect")
            && !val.is_null()
        {
            let owner_val = Self::connect(target.as_ref(), spec, val, owner_key).await?;
            parent_scalar_values.insert(fk.clone(), owner_val);
        }

        if let Some(val) = payload.get("create")
            && !val.is_null()
        {
            let owner_val = Self::create(models, target.as_ref(), spec, val, owner_key).await?;
            parent_scalar_values.insert(fk.clone(), owner_val);
        }

        if let Some(val) = payload.get("update")
            && !val.is_null()
        {
            let owner_val = Self::update(
                models,
                target.as_ref(),
                spec,
                val,
                &fk,
                owner_key,
                existing_parent,
            )
            .await?;
            parent_scalar_values.insert(fk.clone(), owner_val);
        }

        if let Some(val) = payload.get("upsert")
            && !val.is_null()
        {
            let owner_val = Self::upsert(models, target.as_ref(), spec, val, owner_key).await?;
            parent_scalar_values.insert(fk, owner_val);
        }

        Ok(deferred_delete)
    }

    /// Creates a new `BelongsTo` target model recursively and returns its `owner_key` value.
    pub async fn create(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        owner_key: &str,
    ) -> Result<JsonValue> {
        let obj_map = expect_object(val, &spec.name, "create")?;
        let created = ResolveNested::create_in_tx(models, target, &obj_map).await?;
        Ok(extract_object_field_json(created.as_ref(), owner_key))
    }

    /// Updates an existing `BelongsTo` target model recursively and returns its `owner_key` value.
    pub async fn update(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        fk: &str,
        owner_key: &str,
        existing_parent: Option<&dyn GraphQLObject>,
    ) -> Result<JsonValue> {
        let mut obj_map = expect_object(val, &spec.name, "update")?;
        let target_pk = target.primary_key();
        if obj_map.get(target_pk).is_none_or(JsonValue::is_null)
            && let Some(parent_obj) = existing_parent
        {
            let current_fk = extract_object_field_json(parent_obj, fk);
            if !current_fk.is_null() {
                if owner_key == target_pk {
                    obj_map.insert(target_pk.to_owned(), current_fk);
                } else if let Some(found) =
                    find_record_by_column(target, owner_key, &current_fk).await?
                {
                    let pk_val = extract_object_field_json(found.as_ref(), target_pk);
                    obj_map.insert(target_pk.to_owned(), pk_val);
                }
            }
        }
        let updated = ResolveNested::update_in_tx(models, target, &obj_map).await?;
        Ok(extract_object_field_json(updated.as_ref(), owner_key))
    }

    /// Upserts a `BelongsTo` target model recursively and returns its `owner_key` value.
    pub async fn upsert(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        owner_key: &str,
    ) -> Result<JsonValue> {
        let obj_map = expect_object(val, &spec.name, "upsert")?;
        let saved = ResolveNested::upsert_in_tx(models, target, &obj_map, None).await?;
        Ok(extract_object_field_json(saved.as_ref(), owner_key))
    }

    /// Validates that the target record referenced by `val` exists and returns its `owner_key` value.
    pub async fn connect(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        owner_key: &str,
    ) -> Result<JsonValue> {
        let raw_id = extract_scalar_or_id(val, owner_key).ok_or_else(|| {
            LighthouseError::Execution(format!(
                "BelongsTo `connect` on `{}` expects a scalar ID.",
                spec.name
            ))
        })?;
        let found = find_record_by_column(target, owner_key, &raw_id)
            .await?
            .ok_or_else(|| {
                LighthouseError::model_not_found(
                    target.model_name(),
                    format!(
                        "Cannot connect BelongsTo `{}`: no [{}] record found with `{owner_key}` = {raw_id}.",
                        spec.name,
                        target.model_name()
                    ),
                )
            })?;
        Ok(extract_object_field_json(found.as_ref(), owner_key))
    }

    async fn prepare_delete(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        fk: &str,
        owner_key: &str,
        existing_parent: Option<&dyn GraphQLObject>,
        parent_scalar_values: &mut JsonMap<String, JsonValue>,
    ) -> Result<Option<DeferredBelongsToDelete>> {
        let target_pk = target.primary_key();
        let owner_to_delete = match val {
            JsonValue::Bool(false) => return Ok(None),
            JsonValue::Bool(true) => existing_parent
                .map(|p| extract_object_field_json(p, fk))
                .filter(|v| !v.is_null())
                .or_else(|| {
                    parent_scalar_values
                        .get(fk)
                        .filter(|v| !v.is_null())
                        .cloned()
                }),
            other => Some(extract_scalar_or_id(other, owner_key).unwrap_or_else(|| other.clone())),
        };

        parent_scalar_values.insert(fk.to_owned(), JsonValue::Null);

        let Some(owner_val) = owner_to_delete else {
            return Ok(None);
        };

        let target_id = if owner_key == target_pk {
            find_record_by_pk(target, &owner_val, TrashedMode::Without)
                .await?
                .map(|obj| extract_object_field_json(obj.as_ref(), target_pk))
                .unwrap_or(owner_val)
        } else {
            find_record_by_column(target, owner_key, &owner_val)
                .await?
                .map(|obj| extract_object_field_json(obj.as_ref(), target_pk))
                .unwrap_or(owner_val)
        };

        let _ = spec;
        Ok(Some(DeferredBelongsToDelete {
            target_model: target.model_name().to_owned(),
            target_id,
        }))
    }
}

/// Nested mutation handler for `MorphTo` relations (`connect`, `disconnect`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NestedMorphTo;

impl NestedMorphTo {
    /// Applies a `MorphTo` nested mutation payload to `parent_scalar_values` before
    /// the parent record is persisted.
    pub async fn apply_pre_save(
        models: &ModelRegistry,
        spec: &RelationSpec,
        payload: &JsonMap<String, JsonValue>,
        parent_scalar_values: &mut JsonMap<String, JsonValue>,
    ) -> Result<()> {
        let morph_type_col = spec.effective_morph_type();
        let morph_id_col = spec.effective_morph_id();

        for (op, val) in payload {
            if val.is_null() {
                continue;
            }
            match op.as_str() {
                "connect" => {
                    let (morph_type, target_id) = Self::connect(models, spec, val).await?;
                    parent_scalar_values
                        .insert(morph_type_col.clone(), JsonValue::String(morph_type));
                    parent_scalar_values.insert(morph_id_col.clone(), target_id);
                }
                "disconnect" => {
                    let should_disconnect = val.as_bool().ok_or_else(|| {
                        LighthouseError::Execution(format!(
                            "MorphTo `disconnect` on `{}` expects a Boolean.",
                            spec.name
                        ))
                    })?;
                    if should_disconnect {
                        Self::disconnect(&morph_type_col, &morph_id_col, parent_scalar_values);
                    }
                }
                other => {
                    return Err(LighthouseError::directive(format!(
                        "Unsupported MorphTo nested mutation operation `{other}` on `{}`.",
                        spec.name
                    )));
                }
            }
        }

        Ok(())
    }

    /// Resolves `{ type, id }` via [`ModelRegistry::resolve_morph`], validates that the
    /// target record exists, and returns `(target.morph_name(), target_pk_value)`.
    pub async fn connect(
        models: &ModelRegistry,
        spec: &RelationSpec,
        val: &JsonValue,
    ) -> Result<(String, JsonValue)> {
        let obj = expect_object(val, &spec.name, "connect")?;
        let type_str = obj
            .get("type")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                LighthouseError::Execution(format!(
                    "MorphTo `connect` on `{}` requires a non-empty `type` string.",
                    spec.name
                ))
            })?;
        let raw_id = obj
            .get("id")
            .filter(|v| !v.is_null())
            .ok_or_else(|| {
                LighthouseError::Execution(format!(
                    "MorphTo `connect` on `{}` requires a non-null `id`.",
                    spec.name
                ))
            })?;

        let target = models.resolve_morph(type_str).ok_or_else(|| {
            LighthouseError::directive(format!(
                "Unregistered morph target `{type_str}` for MorphTo relation `{}`.",
                spec.name
            ))
        })?;

        let found = find_record_by_pk(target.as_ref(), raw_id, TrashedMode::Without)
            .await?
            .ok_or_else(|| {
                LighthouseError::model_not_found(
                    target.model_name(),
                    format!(
                        "Cannot connect MorphTo `{}`: target [{}] with `{}` = {raw_id} not found.",
                        spec.name,
                        target.model_name(),
                        target.primary_key()
                    ),
                )
            })?;

        let pk_val = extract_object_field_json(found.as_ref(), target.primary_key());
        Ok((target.morph_name().to_owned(), pk_val))
    }

    /// Clears `morph_type` and `morph_id` to `NULL` on `parent_scalar_values`.
    pub fn disconnect(
        morph_type_col: &str,
        morph_id_col: &str,
        parent_scalar_values: &mut JsonMap<String, JsonValue>,
    ) {
        parent_scalar_values.insert(morph_type_col.to_owned(), JsonValue::Null);
        parent_scalar_values.insert(morph_id_col.to_owned(), JsonValue::Null);
    }
}

/// Nested mutation handler for singular `HasOne` and `MorphOne` relations
/// (`create`, `update`, `upsert`, `delete`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NestedOneToOne;

impl NestedOneToOne {
    /// Executes all `HasOne` / `MorphOne` nested operations for `parent_obj`.
    pub async fn apply_post_save(
        models: &ModelRegistry,
        parent_model: &dyn ErasedModel,
        parent_obj: &dyn GraphQLObject,
        spec: &RelationSpec,
        payload: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        let target = resolve_target_model(models, spec, parent_model.model_name())?;
        let binding = build_parent_child_binding(parent_model, parent_obj, spec)?;

        for (op, val) in payload {
            if val.is_null() {
                continue;
            }
            match op.as_str() {
                "create" => {
                    Self::create(models, target.as_ref(), spec, val, &binding).await?;
                }
                "update" => {
                    Self::update(models, target.as_ref(), spec, val, &binding).await?;
                }
                "upsert" => {
                    Self::upsert(models, target.as_ref(), spec, val, &binding).await?;
                }
                "delete" => {
                    Self::delete(target.as_ref(), spec, val, &binding).await?;
                }
                other => {
                    return Err(LighthouseError::directive(format!(
                        "Unsupported OneToOne nested mutation operation `{other}` on `{}.{}`.",
                        parent_model.model_name(),
                        spec.name
                    )));
                }
            }
        }

        Ok(())
    }

    /// Creates a new `HasOne` / `MorphOne` child record with parent binding columns applied.
    pub async fn create(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let mut child_map = expect_object(val, &spec.name, "create")?;
        binding.apply_to_map(&mut child_map);
        ResolveNested::create_in_tx(models, target, &child_map).await
    }

    /// Updates an existing `HasOne` / `MorphOne` child record (resolving the current child
    /// by parent binding when `id` is omitted).
    pub async fn update(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let mut child_map = expect_object(val, &spec.name, "update")?;
        let target_pk = target.primary_key();
        if child_map.get(target_pk).is_none_or(JsonValue::is_null) {
            let existing = find_children_for_binding(target, binding).await?;
            let first = existing.into_iter().next().ok_or_else(|| {
                LighthouseError::model_not_found(
                    target.model_name(),
                    format!(
                        "No existing [{}] child found for OneToOne relation `{}`.",
                        target.model_name(),
                        spec.name
                    ),
                )
            })?;
            let pk_val = extract_object_field_json(first.as_ref(), target_pk);
            child_map.insert(target_pk.to_owned(), pk_val);
        }
        binding.apply_to_map(&mut child_map);
        ResolveNested::update_in_tx(models, target, &child_map).await
    }

    /// Upserts a `HasOne` / `MorphOne` child record (updating the parent's existing child
    /// when `id` is omitted and a linked child already exists).
    pub async fn upsert(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let mut child_map = expect_object(val, &spec.name, "upsert")?;
        let target_pk = target.primary_key();
        if child_map.get(target_pk).is_none_or(JsonValue::is_null)
            && let Some(existing) = find_children_for_binding(target, binding)
                .await?
                .into_iter()
                .next()
        {
            let pk_val = extract_object_field_json(existing.as_ref(), target_pk);
            child_map.insert(target_pk.to_owned(), pk_val);
        }
        binding.apply_to_map(&mut child_map);
        ResolveNested::upsert_in_tx(models, target, &child_map, None).await
    }

    /// Deletes the `HasOne` / `MorphOne` child record (`delete: true` or `delete: <id>`).
    pub async fn delete(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let target_pk = target.primary_key();
        let mut deleted = Vec::new();
        match val {
            JsonValue::Bool(false) | JsonValue::Null => {}
            JsonValue::Bool(true) => {
                let children = find_children_for_binding(target, binding).await?;
                for child in children {
                    let pk_val = extract_object_field_json(child.as_ref(), target_pk);
                    if let Some(removed) = target.delete_record(&pk_val, false).await? {
                        deleted.push(removed);
                    }
                }
            }
            other => {
                let ids = extract_id_list(other, target_pk, &spec.name, "delete")?;
                let children = find_children_for_binding(target, binding).await?;
                let child_by_key: BTreeMap<String, JsonValue> = children
                    .into_iter()
                    .map(|c| {
                        let pk_val = extract_object_field_json(c.as_ref(), target_pk);
                        (key_to_string(&pk_val), pk_val)
                    })
                    .collect();
                for id in ids {
                    if let Some(pk_val) = child_by_key.get(&key_to_string(&id))
                        && let Some(removed) = target.delete_record(pk_val, false).await?
                    {
                        deleted.push(removed);
                    }
                }
            }
        }
        Ok(deleted)
    }
}

/// Nested mutation handler for `HasMany` and `MorphMany` relations
/// (`create`, `update`, `upsert`, `delete`, `connect`, `disconnect`, `sync`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NestedOneToMany;

impl NestedOneToMany {
    /// Executes all `HasMany` / `MorphMany` nested operations for `parent_obj`.
    pub async fn apply_post_save(
        models: &ModelRegistry,
        parent_model: &dyn ErasedModel,
        parent_obj: &dyn GraphQLObject,
        spec: &RelationSpec,
        payload: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        let target = resolve_target_model(models, spec, parent_model.model_name())?;
        let binding = build_parent_child_binding(parent_model, parent_obj, spec)?;

        for (op, val) in payload {
            if val.is_null() {
                continue;
            }
            match op.as_str() {
                "create" => {
                    Self::create(models, target.as_ref(), spec, val, &binding).await?;
                }
                "update" => {
                    Self::update(models, target.as_ref(), spec, val, &binding).await?;
                }
                "upsert" => {
                    Self::upsert(models, target.as_ref(), spec, val, &binding).await?;
                }
                "delete" => {
                    Self::delete(target.as_ref(), spec, val, &binding).await?;
                }
                "connect" => {
                    Self::connect(target.as_ref(), spec, val, &binding).await?;
                }
                "disconnect" => {
                    Self::disconnect(target.as_ref(), spec, val, &binding).await?;
                }
                "sync" => {
                    Self::sync(target.as_ref(), spec, val, &binding).await?;
                }
                other => {
                    return Err(LighthouseError::directive(format!(
                        "Unsupported OneToMany nested mutation operation `{other}` on `{}.{}`.",
                        parent_model.model_name(),
                        spec.name
                    )));
                }
            }
        }

        Ok(())
    }

    /// Creates one or more child records bound to `binding`.
    pub async fn create(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "create")?;
        let mut created = Vec::with_capacity(items.len());
        for mut item in items {
            binding.apply_to_map(&mut item);
            created.push(ResolveNested::create_in_tx(models, target, &item).await?);
        }
        Ok(created)
    }

    /// Updates one or more child records bound to `binding`.
    pub async fn update(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "update")?;
        let mut updated = Vec::with_capacity(items.len());
        for mut item in items {
            binding.apply_to_map(&mut item);
            updated.push(ResolveNested::update_in_tx(models, target, &item).await?);
        }
        Ok(updated)
    }

    /// Upserts one or more child records bound to `binding`.
    pub async fn upsert(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "upsert")?;
        let mut saved = Vec::with_capacity(items.len());
        for mut item in items {
            binding.apply_to_map(&mut item);
            saved.push(ResolveNested::upsert_in_tx(models, target, &item, None).await?);
        }
        Ok(saved)
    }

    /// Deletes child records matching the given IDs that belong to `binding`.
    pub async fn delete(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let target_pk = target.primary_key();
        let ids = extract_id_list(val, target_pk, &spec.name, "delete")?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let current = find_children_for_binding(target, binding).await?;
        let child_by_key: BTreeMap<String, JsonValue> = current
            .into_iter()
            .map(|c| {
                let pk_val = extract_object_field_json(c.as_ref(), target_pk);
                (key_to_string(&pk_val), pk_val)
            })
            .collect();

        let mut deleted = Vec::new();
        for id in ids {
            if let Some(pk_val) = child_by_key.get(&key_to_string(&id))
                && let Some(removed) = target.delete_record(pk_val, false).await?
            {
                deleted.push(removed);
            }
        }
        Ok(deleted)
    }

    /// Connects existing target records by ID to `binding` (validating each target exists).
    pub async fn connect(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let target_pk = target.primary_key();
        let ids = extract_id_list(val, target_pk, &spec.name, "connect")?;
        let mut bind_map = JsonMap::new();
        binding.apply_to_map(&mut bind_map);

        let mut connected = Vec::with_capacity(ids.len());
        for id in ids {
            let existing = find_record_by_pk(target, &id, TrashedMode::Without)
                .await?
                .ok_or_else(|| {
                    LighthouseError::model_not_found(
                        target.model_name(),
                        format!(
                            "Cannot connect OneToMany `{}`: target [{}] with `{target_pk}` = {id} not found.",
                            spec.name,
                            target.model_name()
                        ),
                    )
                })?;
            let pk_val = extract_object_field_json(existing.as_ref(), target_pk);
            if let Some(updated) = target.update_record(&pk_val, &bind_map).await? {
                connected.push(updated);
            }
        }
        Ok(connected)
    }

    /// Disconnects the specified child IDs belonging to `binding` by setting their
    /// foreign/morph columns to `NULL`.
    pub async fn disconnect(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let target_pk = target.primary_key();
        let ids = extract_id_list(val, target_pk, &spec.name, "disconnect")?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let current = find_children_for_binding(target, binding).await?;
        let child_by_key: BTreeMap<String, JsonValue> = current
            .into_iter()
            .map(|c| {
                let pk_val = extract_object_field_json(c.as_ref(), target_pk);
                (key_to_string(&pk_val), pk_val)
            })
            .collect();

        let mut clear_map = JsonMap::new();
        binding.clear_in_map(&mut clear_map);

        let mut disconnected = Vec::new();
        for id in ids {
            if let Some(pk_val) = child_by_key.get(&key_to_string(&id))
                && let Some(updated) = target.update_record(pk_val, &clear_map).await?
            {
                disconnected.push(updated);
            }
        }
        Ok(disconnected)
    }

    /// Synchronizes children for `binding`: disconnects currently linked children omitted
    /// from `val` and connects all IDs specified in `val`.
    pub async fn sync(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let target_pk = target.primary_key();
        let desired_ids = extract_id_list(val, target_pk, &spec.name, "sync")?;
        let desired_keys: BTreeSet<String> = desired_ids.iter().map(key_to_string).collect();

        // Validate all desired targets exist before mutating links.
        let mut resolved_pks = Vec::with_capacity(desired_ids.len());
        for id in &desired_ids {
            let existing = find_record_by_pk(target, id, TrashedMode::Without)
                .await?
                .ok_or_else(|| {
                    LighthouseError::model_not_found(
                        target.model_name(),
                        format!(
                            "Cannot sync OneToMany `{}`: target [{}] with `{target_pk}` = {id} not found.",
                            spec.name,
                            target.model_name()
                        ),
                    )
                })?;
            resolved_pks.push(extract_object_field_json(existing.as_ref(), target_pk));
        }

        // Disconnect omitted children.
        let current = find_children_for_binding(target, binding).await?;
        let mut clear_map = JsonMap::new();
        binding.clear_in_map(&mut clear_map);
        for child in current {
            let child_pk = extract_object_field_json(child.as_ref(), target_pk);
            if !desired_keys.contains(&key_to_string(&child_pk)) {
                target.update_record(&child_pk, &clear_map).await?;
            }
        }

        // Connect desired children.
        let mut bind_map = JsonMap::new();
        binding.apply_to_map(&mut bind_map);
        let mut synced = Vec::with_capacity(resolved_pks.len());
        for pk_val in resolved_pks {
            if let Some(updated) = target.update_record(&pk_val, &bind_map).await? {
                synced.push(updated);
            }
        }
        Ok(synced)
    }
}

/// Nested mutation handler for `BelongsToMany`, `MorphToMany`, and `MorphedByMany` relations
/// (`create`, `update`, `upsert`, `delete`, `connect`, `disconnect`, `sync`,
/// `syncWithoutDetaching`), with full pivot column support for both
/// `{ id, ...pivot }` and `{ id, pivot: { ... } }` input shapes.
#[derive(Debug, Clone, Copy, Default)]
pub struct NestedManyToMany;

impl NestedManyToMany {
    /// Executes all `BelongsToMany` / `MorphToMany` / `MorphedByMany` nested operations for `parent_obj`.
    pub async fn apply_post_save(
        models: &ModelRegistry,
        parent_model: &dyn ErasedModel,
        parent_obj: &dyn GraphQLObject,
        spec: &RelationSpec,
        payload: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        let target = resolve_target_model(models, spec, parent_model.model_name())?;
        let ctx = PivotContext::from_spec(parent_model, parent_obj, target.as_ref(), spec);

        for (op, val) in payload {
            if val.is_null() {
                continue;
            }
            match op.as_str() {
                "create" => {
                    Self::create(models, target.as_ref(), spec, val, &ctx).await?;
                }
                "update" => {
                    Self::update(models, target.as_ref(), spec, val, &ctx).await?;
                }
                "upsert" => {
                    Self::upsert(models, target.as_ref(), spec, val, &ctx).await?;
                }
                "delete" => {
                    Self::delete(target.as_ref(), spec, val, &ctx).await?;
                }
                "connect" => {
                    Self::connect(target.as_ref(), spec, val, &ctx).await?;
                }
                "disconnect" => {
                    Self::disconnect(target.as_ref(), spec, val, &ctx).await?;
                }
                "sync" => {
                    Self::sync(target.as_ref(), spec, val, &ctx).await?;
                }
                "syncWithoutDetaching" | "sync_without_detaching" => {
                    Self::sync_without_detaching(target.as_ref(), spec, val, &ctx).await?;
                }
                other => {
                    return Err(LighthouseError::directive(format!(
                        "Unsupported ManyToMany nested mutation operation `{other}` on `{}.{}`.",
                        parent_model.model_name(),
                        spec.name
                    )));
                }
            }
        }

        Ok(())
    }

    /// Creates target records recursively and attaches pivot rows (with optional pivot columns).
    pub async fn create(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "create")?;
        let mut created = Vec::with_capacity(items.len());
        for item in items {
            let (target_input, pivot_cols) = split_target_and_pivot(target, spec, &item);
            let obj = ResolveNested::create_in_tx(models, target, &target_input).await?;
            let target_key_val = extract_object_field_json(obj.as_ref(), &ctx.owner_key);
            ctx.insert_pivot_row(&target_key_val, &pivot_cols).await?;
            created.push(obj);
        }
        Ok(created)
    }

    /// Updates target records recursively and updates (or inserts) pivot columns when provided.
    pub async fn update(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "update")?;
        let mut updated = Vec::with_capacity(items.len());
        for item in items {
            let (target_input, pivot_cols) = split_target_and_pivot(target, spec, &item);
            let obj = ResolveNested::update_in_tx(models, target, &target_input).await?;
            let target_key_val = extract_object_field_json(obj.as_ref(), &ctx.owner_key);
            if !pivot_cols.is_empty() {
                ctx.upsert_pivot_row(&target_key_val, &pivot_cols).await?;
            }
            updated.push(obj);
        }
        Ok(updated)
    }

    /// Upserts target records recursively and ensures pivot rows exist (updating pivot columns if any).
    pub async fn upsert(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "upsert")?;
        let mut saved = Vec::with_capacity(items.len());
        for item in items {
            let (target_input, pivot_cols) = split_target_and_pivot(target, spec, &item);
            let obj = ResolveNested::upsert_in_tx(models, target, &target_input, None).await?;
            let target_key_val = extract_object_field_json(obj.as_ref(), &ctx.owner_key);
            ctx.upsert_pivot_row(&target_key_val, &pivot_cols).await?;
            saved.push(obj);
        }
        Ok(saved)
    }

    /// Detaches the pivot rows and deletes the target records for the specified IDs.
    pub async fn delete(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let target_pk = target.primary_key();
        let ids = extract_id_list(val, &ctx.owner_key, &spec.name, "delete")?;
        let mut deleted = Vec::new();
        for id in ids {
            let existing = find_record_by_column(target, &ctx.owner_key, &id).await?;
            let key_for_pivot = existing
                .as_ref()
                .map(|obj| extract_object_field_json(obj.as_ref(), &ctx.owner_key))
                .unwrap_or_else(|| id.clone());
            ctx.delete_pivot_for_related(&key_for_pivot).await?;

            let pk_val = existing
                .as_ref()
                .map(|obj| extract_object_field_json(obj.as_ref(), target_pk))
                .unwrap_or(id);
            if let Some(removed) = target.delete_record(&pk_val, false).await? {
                deleted.push(removed);
            }
        }
        Ok(deleted)
    }

    /// Attaches existing target records (with optional pivot columns in `{ id, ...pivot }` or
    /// `{ id, pivot: { ... } }` format), validating each target exists.
    pub async fn connect(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<()> {
        let entries = parse_pivot_entries(val, &ctx.owner_key, &spec.name, "connect")?;
        let mut validated = Vec::with_capacity(entries.len());
        for (raw_id, pivot_cols) in entries {
            let existing = find_record_by_column(target, &ctx.owner_key, &raw_id)
                .await?
                .ok_or_else(|| {
                    LighthouseError::model_not_found(
                        target.model_name(),
                        format!(
                            "Cannot connect ManyToMany `{}`: target [{}] with `{}` = {raw_id} not found.",
                            spec.name,
                            target.model_name(),
                            ctx.owner_key
                        ),
                    )
                })?;
            let owner_val = extract_object_field_json(existing.as_ref(), &ctx.owner_key);
            validated.push((owner_val, pivot_cols));
        }

        for (owner_val, pivot_cols) in validated {
            ctx.insert_pivot_row(&owner_val, &pivot_cols).await?;
        }
        Ok(())
    }

    /// Detaches the specified target IDs from the pivot table without deleting target records.
    pub async fn disconnect(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<()> {
        let ids = extract_id_list(val, &ctx.owner_key, &spec.name, "disconnect")?;
        for id in ids {
            let resolved_id = find_record_by_column(target, &ctx.owner_key, &id)
                .await?
                .map(|obj| extract_object_field_json(obj.as_ref(), &ctx.owner_key))
                .unwrap_or(id);
            ctx.delete_pivot_for_related(&resolved_id).await?;
        }
        Ok(())
    }

    /// Synchronizes pivot links for `parent_obj`: detaches omitted targets, attaches missing
    /// targets, and updates pivot columns on already-attached targets.
    pub async fn sync(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<()> {
        let entries = parse_pivot_entries(val, &ctx.owner_key, &spec.name, "sync")?;
        let mut validated = Vec::with_capacity(entries.len());
        let mut desired_keys = BTreeSet::new();
        for (raw_id, pivot_cols) in entries {
            let existing = find_record_by_column(target, &ctx.owner_key, &raw_id)
                .await?
                .ok_or_else(|| {
                    LighthouseError::model_not_found(
                        target.model_name(),
                        format!(
                            "Cannot sync ManyToMany `{}`: target [{}] with `{}` = {raw_id} not found.",
                            spec.name,
                            target.model_name(),
                            ctx.owner_key
                        ),
                    )
                })?;
            let owner_val = extract_object_field_json(existing.as_ref(), &ctx.owner_key);
            desired_keys.insert(key_to_string(&owner_val));
            validated.push((owner_val, pivot_cols));
        }

        let existing_rows = ctx.fetch_existing_pivot_rows().await?;
        let mut existing_keys = BTreeSet::new();
        for row in &existing_rows {
            if let Some(rel_val) = row.columns.get(&ctx.related_pivot_key) {
                let k = key_to_string(rel_val);
                if !desired_keys.contains(&k) {
                    ctx.delete_pivot_for_related(rel_val).await?;
                } else {
                    existing_keys.insert(k);
                }
            }
        }

        for (owner_val, pivot_cols) in validated {
            let k = key_to_string(&owner_val);
            if existing_keys.contains(&k) {
                if !pivot_cols.is_empty() {
                    ctx.update_pivot_row(&owner_val, &pivot_cols).await?;
                }
            } else {
                ctx.insert_pivot_row(&owner_val, &pivot_cols).await?;
                existing_keys.insert(k);
            }
        }

        Ok(())
    }

    /// Attaches missing target IDs and updates pivot columns on existing target IDs
    /// **without** detaching omitted pivot rows.
    pub async fn sync_without_detaching(
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        ctx: &PivotContext,
    ) -> Result<()> {
        let entries =
            parse_pivot_entries(val, &ctx.owner_key, &spec.name, "syncWithoutDetaching")?;
        let mut validated = Vec::with_capacity(entries.len());
        for (raw_id, pivot_cols) in entries {
            let existing = find_record_by_column(target, &ctx.owner_key, &raw_id)
                .await?
                .ok_or_else(|| {
                    LighthouseError::model_not_found(
                        target.model_name(),
                        format!(
                            "Cannot syncWithoutDetaching ManyToMany `{}`: target [{}] with `{}` = {raw_id} not found.",
                            spec.name,
                            target.model_name(),
                            ctx.owner_key
                        ),
                    )
                })?;
            let owner_val = extract_object_field_json(existing.as_ref(), &ctx.owner_key);
            validated.push((owner_val, pivot_cols));
        }

        let existing_rows = ctx.fetch_existing_pivot_rows().await?;
        let mut existing_keys: BTreeSet<String> = existing_rows
            .iter()
            .filter_map(|r| r.columns.get(&ctx.related_pivot_key))
            .map(key_to_string)
            .collect();

        for (owner_val, pivot_cols) in validated {
            let k = key_to_string(&owner_val);
            if existing_keys.contains(&k) {
                if !pivot_cols.is_empty() {
                    ctx.update_pivot_row(&owner_val, &pivot_cols).await?;
                }
            } else {
                ctx.insert_pivot_row(&owner_val, &pivot_cols).await?;
                existing_keys.insert(k);
            }
        }

        Ok(())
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

/// Resolved pivot table metadata for [`NestedManyToMany`] operations.
#[derive(Debug, Clone)]
pub struct PivotContext {
    /// Target model's owner/related key column (defaults to target PK).
    pub owner_key: String,
    /// Optional database connection name.
    pub connection: Option<String>,
    /// Pivot/join table name.
    pub pivot_table: String,
    /// Pivot column referencing the parent model.
    pub foreign_pivot_key: String,
    /// Pivot column referencing the target model.
    pub related_pivot_key: String,
    /// Parent model's local key value.
    pub parent_key_val: JsonValue,
    /// Optional polymorphic `(morph_type_col, morph_type_val)` filter for `MorphToMany`/`MorphedByMany`.
    pub morph_filter: Option<(String, String)>,
}

impl PivotContext {
    fn from_spec(
        parent_model: &dyn ErasedModel,
        parent_obj: &dyn GraphQLObject,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
    ) -> Self {
        let local_key = spec.effective_local_key(parent_model.primary_key());
        let parent_key_val = extract_object_field_json(parent_obj, local_key);
        let owner_key = spec.effective_owner_key(target.primary_key()).to_owned();
        let pivot_table =
            spec.effective_pivot_table(parent_model.model_name(), target.model_name());
        let foreign_pivot_key = spec.effective_foreign_pivot_key(parent_model.model_name());
        let related_pivot_key = spec.effective_related_pivot_key(target.model_name());

        let morph_filter = match spec.kind {
            RelationKind::MorphToMany => Some((
                spec.effective_morph_type(),
                parent_model.morph_name().to_owned(),
            )),
            RelationKind::MorphedByMany => Some((
                spec.effective_morph_type(),
                target.morph_name().to_owned(),
            )),
            _ => None,
        };

        Self {
            owner_key,
            connection: parent_model.connection_name().map(str::to_owned),
            pivot_table,
            foreign_pivot_key,
            related_pivot_key,
            parent_key_val,
            morph_filter,
        }
    }

    fn base_table(&self) -> DbBuilder {
        let builder = table(self.pivot_table.as_str());
        if let Some(conn) = &self.connection {
            builder.connection(conn.as_str())
        } else {
            builder
        }
    }

    fn scoped_query(&self) -> DbBuilder {
        let mut q = self
            .base_table()
            .filter(col(&self.foreign_pivot_key).eq(json_to_db_value(&self.parent_key_val)));
        if let Some((morph_col, morph_val)) = &self.morph_filter {
            q = q.filter(col(morph_col).eq(morph_val.as_str()));
        }
        q
    }

    async fn fetch_existing_pivot_rows(&self) -> Result<Vec<DynamicRow>> {
        self.scoped_query().get().await.map_err(|err| {
            LighthouseError::Execution(format!(
                "Failed to query pivot table `{}`: {err}",
                self.pivot_table
            ))
        })
    }

    async fn insert_pivot_row(
        &self,
        related_val: &JsonValue,
        pivot_cols: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        let mut row = DbValues::new()
            .set(
                self.foreign_pivot_key.as_str(),
                json_to_db_value(&self.parent_key_val),
            )
            .set(self.related_pivot_key.as_str(), json_to_db_value(related_val));

        if let Some((morph_col, morph_val)) = &self.morph_filter {
            row = row.set(
                morph_col.as_str(),
                DbValue::Text(Some(morph_val.clone().into())),
            );
        }

        for (k, v) in pivot_cols {
            if k == &self.foreign_pivot_key || k == &self.related_pivot_key {
                continue;
            }
            if let Some((morph_col, _)) = &self.morph_filter
                && k == morph_col
            {
                continue;
            }
            row = row.set(k.as_str(), json_to_db_value(v));
        }

        self.base_table().insert(row).await.map_err(|err| {
            LighthouseError::Execution(format!(
                "Failed to insert pivot row into `{}`: {err}",
                self.pivot_table
            ))
        })?;
        Ok(())
    }

    async fn update_pivot_row(
        &self,
        related_val: &JsonValue,
        pivot_cols: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        if pivot_cols.is_empty() {
            return Ok(());
        }
        let mut row = DbValues::new();
        let mut has_cols = false;
        for (k, v) in pivot_cols {
            if k == &self.foreign_pivot_key || k == &self.related_pivot_key {
                continue;
            }
            if let Some((morph_col, _)) = &self.morph_filter
                && k == morph_col
            {
                continue;
            }
            row = row.set(k.as_str(), json_to_db_value(v));
            has_cols = true;
        }
        if !has_cols {
            return Ok(());
        }

        self.scoped_query()
            .filter(col(&self.related_pivot_key).eq(json_to_db_value(related_val)))
            .update(row)
            .await
            .map_err(|err| {
                LighthouseError::Execution(format!(
                    "Failed to update pivot row in `{}`: {err}",
                    self.pivot_table
                ))
            })?;
        Ok(())
    }

    async fn upsert_pivot_row(
        &self,
        related_val: &JsonValue,
        pivot_cols: &JsonMap<String, JsonValue>,
    ) -> Result<()> {
        let existing: Vec<DynamicRow> = self
            .scoped_query()
            .filter(col(&self.related_pivot_key).eq(json_to_db_value(related_val)))
            .get()
            .await
            .map_err(|err| {
                LighthouseError::Execution(format!(
                    "Failed to check pivot row in `{}`: {err}",
                    self.pivot_table
                ))
            })?;

        if existing.is_empty() {
            self.insert_pivot_row(related_val, pivot_cols).await
        } else {
            self.update_pivot_row(related_val, pivot_cols).await
        }
    }

    async fn delete_pivot_for_related(&self, related_val: &JsonValue) -> Result<()> {
        self.scoped_query()
            .filter(col(&self.related_pivot_key).eq(json_to_db_value(related_val)))
            .delete()
            .await
            .map_err(|err| {
                LighthouseError::Execution(format!(
                    "Failed to delete pivot row from `{}`: {err}",
                    self.pivot_table
                ))
            })?;
        Ok(())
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
                    return Err(LighthouseError::Execution(format!(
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

fn resolve_target_model(
    models: &ModelRegistry,
    spec: &RelationSpec,
    parent_name: &str,
) -> Result<Arc<dyn ErasedModel>> {
    models.get(&spec.target).cloned().ok_or_else(|| {
        LighthouseError::definition(format!(
            "Target model `{}` for relation `{}` on `{parent_name}` is not registered.",
            spec.target, spec.name
        ))
    })
}

fn build_parent_child_binding(
    parent_model: &dyn ErasedModel,
    parent_obj: &dyn GraphQLObject,
    spec: &RelationSpec,
) -> Result<ParentChildBinding> {
    let local_key = spec.effective_local_key(parent_model.primary_key());
    let parent_key_val = extract_object_field_json(parent_obj, local_key);
    if parent_key_val.is_null() {
        return Err(LighthouseError::Execution(format!(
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
            return Err(LighthouseError::Execution(format!(
                "Relation `{}` of kind `{other:?}` does not use parent-child binding.",
                spec.name
            )));
        }
    };

    Ok(ParentChildBinding { columns })
}

async fn find_children_for_binding(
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

async fn find_record_by_pk(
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

async fn find_record_by_column(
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

fn expect_object(
    val: &JsonValue,
    relation_name: &str,
    op_name: &str,
) -> Result<JsonMap<String, JsonValue>> {
    match val {
        JsonValue::Object(map) => Ok(map.clone()),
        other => Err(LighthouseError::Execution(format!(
            "Nested `{op_name}` on relation `{relation_name}` expects an object, got {other}."
        ))),
    }
}

fn expect_object_list(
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
        other => Err(LighthouseError::Execution(format!(
            "Nested `{op_name}` on relation `{relation_name}` expects an array of objects, got {other}."
        ))),
    }
}

fn extract_scalar_or_id(val: &JsonValue, owner_key: &str) -> Option<JsonValue> {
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

fn extract_id_list(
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
                    LighthouseError::Execution(format!(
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
                LighthouseError::Execution(format!(
                    "Nested `{op_name}` on relation `{relation_name}` requires non-null IDs."
                ))
            })?;
            Ok(vec![id])
        }
    }
}

fn parse_pivot_entries(
    val: &JsonValue,
    owner_key: &str,
    relation_name: &str,
    op_name: &str,
) -> Result<Vec<(JsonValue, JsonMap<String, JsonValue>)>> {
    let raw_items: Vec<&JsonValue> = match val {
        JsonValue::Array(items) => items.iter().collect(),
        JsonValue::Null => Vec::new(),
        single => vec![single],
    };

    let mut out = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        match item {
            JsonValue::Object(map) => {
                let id = map
                    .get(owner_key)
                    .or_else(|| map.get("id"))
                    .filter(|v| !v.is_null())
                    .cloned()
                    .ok_or_else(|| {
                        LighthouseError::Execution(format!(
                            "ManyToMany `{op_name}` on `{relation_name}` requires `{owner_key}` or `id` on each item."
                        ))
                    })?;

                let mut pivot_cols = JsonMap::new();
                if let Some(JsonValue::Object(nested_pivot)) = map.get("pivot") {
                    for (k, v) in nested_pivot {
                        pivot_cols.insert(k.clone(), v.clone());
                    }
                }
                for (k, v) in map {
                    if k != "id" && k != owner_key && k != "pivot" {
                        pivot_cols.insert(k.clone(), v.clone());
                    }
                }
                out.push((id, pivot_cols));
            }
            JsonValue::Null => {
                return Err(LighthouseError::Execution(format!(
                    "ManyToMany `{op_name}` on `{relation_name}` received null item."
                )));
            }
            scalar => out.push((scalar.clone(), JsonMap::new())),
        }
    }
    Ok(out)
}

fn split_target_and_pivot(
    target: &dyn ErasedModel,
    spec: &RelationSpec,
    item: &JsonMap<String, JsonValue>,
) -> (JsonMap<String, JsonValue>, JsonMap<String, JsonValue>) {
    let mut target_input = JsonMap::new();
    let mut pivot_cols = JsonMap::new();

    if let Some(JsonValue::Object(nested_pivot)) = item.get("pivot") {
        for (k, v) in nested_pivot {
            pivot_cols.insert(k.clone(), v.clone());
        }
    }

    let target_columns: BTreeSet<&str> = target
        .columns()
        .into_iter()
        .flat_map(|c| [c.name, c.field])
        .collect();

    for (k, v) in item {
        if k == "pivot" {
            continue;
        }
        let is_declared_pivot = spec.pivot_columns.iter().any(|p| p == k);
        let is_target_member =
            target_columns.contains(k.as_str()) || target.relation_spec(k).is_some();

        if is_declared_pivot && !is_target_member {
            pivot_cols.insert(k.clone(), v.clone());
        } else {
            target_input.insert(k.clone(), v.clone());
        }
    }

    (target_input, pivot_cols)
}

fn detect_nested_directive(arg: &crate::execution::Argument) -> Option<(&'static str, &'static str, Option<String>)> {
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
