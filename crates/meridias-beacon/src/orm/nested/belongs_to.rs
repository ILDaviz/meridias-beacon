//! Nested mutation handlers for `BelongsTo` and `MorphTo` relations.

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::GraphQLObject;

use super::super::relations::{RelationSpec, extract_object_field_json};
use super::super::{ErasedModel, ModelRegistry};
use super::{
    DeferredBelongsToDelete, ResolveNested, expect_object, extract_scalar_or_id,
    find_record_by_column, find_record_by_pk, resolve_target_model,
};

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
                    return Err(MeridiasBeaconError::directive(format!(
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
                MeridiasBeaconError::Execution(format!(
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
            MeridiasBeaconError::Execution(format!(
                "BelongsTo `connect` on `{}` expects a scalar ID.",
                spec.name
            ))
        })?;
        let found = find_record_by_column(target, owner_key, &raw_id)
            .await?
            .ok_or_else(|| {
                MeridiasBeaconError::model_not_found(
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
                        MeridiasBeaconError::Execution(format!(
                            "MorphTo `disconnect` on `{}` expects a Boolean.",
                            spec.name
                        ))
                    })?;
                    if should_disconnect {
                        Self::disconnect(&morph_type_col, &morph_id_col, parent_scalar_values);
                    }
                }
                other => {
                    return Err(MeridiasBeaconError::directive(format!(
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
                MeridiasBeaconError::Execution(format!(
                    "MorphTo `connect` on `{}` requires a non-empty `type` string.",
                    spec.name
                ))
            })?;
        let raw_id = obj
            .get("id")
            .filter(|v| !v.is_null())
            .ok_or_else(|| {
                MeridiasBeaconError::Execution(format!(
                    "MorphTo `connect` on `{}` requires a non-null `id`.",
                    spec.name
                ))
            })?;

        let target = models.resolve_morph(type_str).ok_or_else(|| {
            MeridiasBeaconError::directive(format!(
                "Unregistered morph target `{type_str}` for MorphTo relation `{}`.",
                spec.name
            ))
        })?;

        let found = find_record_by_pk(target.as_ref(), raw_id, TrashedMode::Without)
            .await?
            .ok_or_else(|| {
                MeridiasBeaconError::model_not_found(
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
