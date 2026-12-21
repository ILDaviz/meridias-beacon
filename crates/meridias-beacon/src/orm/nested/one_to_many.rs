//! Nested mutation handler for `HasMany` and `MorphMany` relations.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::GraphQLObject;

use super::super::relations::{RelationSpec, extract_object_field_json, key_to_string};
use super::super::{ErasedModel, ModelRegistry};
use super::{
    ParentChildBinding, ResolveNested, build_parent_child_binding, expect_object_list,
    extract_id_list, find_children_for_binding, find_record_by_pk, not_related_error,
    resolve_target_model,
};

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
                    return Err(MeridiasBeaconError::directive(format!(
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

    /// Updates one or more child records bound to `binding`, rejecting any ID not related to the parent.
    pub async fn update(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "update")?;
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let target_pk = target.primary_key();
        let current = find_children_for_binding(target, binding).await?;
        let child_by_key: BTreeMap<String, JsonValue> = current
            .into_iter()
            .map(|c| {
                let pk_val = extract_object_field_json(c.as_ref(), target_pk);
                (key_to_string(&pk_val), pk_val)
            })
            .collect();

        let mut validated = Vec::with_capacity(items.len());
        for mut item in items {
            let given_id = item
                .get(target_pk)
                .filter(|v| !v.is_null())
                .ok_or_else(|| {
                    MeridiasBeaconError::Execution(format!(
                        "@update on model [{}] requires primary key argument `{target_pk}`.",
                        target.model_name()
                    ))
                })?;
            let pk_val = child_by_key
                .get(&key_to_string(given_id))
                .ok_or_else(not_related_error)?;
            item.insert(target_pk.to_owned(), pk_val.clone());
            binding.apply_to_map(&mut item);
            validated.push(item);
        }

        let mut updated = Vec::with_capacity(validated.len());
        for item in validated {
            updated.push(ResolveNested::update_in_tx(models, target, &item).await?);
        }
        Ok(updated)
    }

    /// Upserts one or more child records bound to `binding`, rejecting any explicit ID that
    /// already exists outside this parent relation (including soft-deleted rows).
    pub async fn upsert(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let items = expect_object_list(val, &spec.name, "upsert")?;
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let target_pk = target.primary_key();
        let current = find_children_for_binding(target, binding).await?;
        let child_by_key: BTreeMap<String, JsonValue> = current
            .into_iter()
            .map(|c| {
                let pk_val = extract_object_field_json(c.as_ref(), target_pk);
                (key_to_string(&pk_val), pk_val)
            })
            .collect();

        let mut validated = Vec::with_capacity(items.len());
        for mut item in items {
            if let Some(given_id) = item.get(target_pk).filter(|v| !v.is_null()) {
                if let Some(pk_val) = child_by_key.get(&key_to_string(given_id)) {
                    item.insert(target_pk.to_owned(), pk_val.clone());
                } else if find_record_by_pk(target, given_id, TrashedMode::With)
                    .await?
                    .is_some()
                {
                    return Err(not_related_error());
                }
            }
            binding.apply_to_map(&mut item);
            validated.push(item);
        }

        let mut saved = Vec::with_capacity(validated.len());
        for item in validated {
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

        let mut resolved_pks = Vec::with_capacity(ids.len());
        for id in ids {
            let pk_val = child_by_key
                .get(&key_to_string(&id))
                .ok_or_else(not_related_error)?;
            resolved_pks.push(pk_val.clone());
        }

        let mut deleted = Vec::with_capacity(resolved_pks.len());
        for pk_val in resolved_pks {
            if let Some(removed) = target.delete_record(&pk_val, false).await? {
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
                    MeridiasBeaconError::model_not_found(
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

        let mut resolved_pks = Vec::with_capacity(ids.len());
        for id in ids {
            let pk_val = child_by_key
                .get(&key_to_string(&id))
                .ok_or_else(not_related_error)?;
            resolved_pks.push(pk_val.clone());
        }

        let mut clear_map = JsonMap::new();
        binding.clear_in_map(&mut clear_map);

        let mut disconnected = Vec::with_capacity(resolved_pks.len());
        for pk_val in resolved_pks {
            if let Some(updated) = target.update_record(&pk_val, &clear_map).await? {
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
                    MeridiasBeaconError::model_not_found(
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
