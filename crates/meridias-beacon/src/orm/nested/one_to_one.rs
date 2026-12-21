//! Nested mutation handler for `HasOne` and `MorphOne` relations.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::GraphQLObject;

use super::super::relations::{RelationSpec, extract_object_field_json, key_to_string};
use super::super::{ErasedModel, ModelRegistry};
use super::{
    ParentChildBinding, ResolveNested, build_parent_child_binding, expect_object,
    extract_id_list, find_children_for_binding, find_record_by_pk, not_related_error,
    resolve_target_model,
};
use crate::directives::TrashedMode;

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
                    return Err(MeridiasBeaconError::directive(format!(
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
    /// by parent binding when `id` is omitted, and rejecting any `id` not bound to this parent).
    pub async fn update(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let mut child_map = expect_object(val, &spec.name, "update")?;
        let target_pk = target.primary_key();
        let existing = find_children_for_binding(target, binding)
            .await?
            .into_iter()
            .next();
        match child_map.get(target_pk).filter(|v| !v.is_null()) {
            Some(given_id) => {
                let Some(existing_child) = existing else {
                    return Err(not_related_error());
                };
                let existing_pk = extract_object_field_json(existing_child.as_ref(), target_pk);
                if key_to_string(&existing_pk) != key_to_string(given_id) {
                    return Err(not_related_error());
                }
                child_map.insert(target_pk.to_owned(), existing_pk);
            }
            None => {
                let existing_child = existing.ok_or_else(|| {
                    MeridiasBeaconError::model_not_found(
                        target.model_name(),
                        format!(
                            "No existing [{}] child found for OneToOne relation `{}`.",
                            target.model_name(),
                            spec.name
                        ),
                    )
                })?;
                let pk_val = extract_object_field_json(existing_child.as_ref(), target_pk);
                child_map.insert(target_pk.to_owned(), pk_val);
            }
        }
        binding.apply_to_map(&mut child_map);
        ResolveNested::update_in_tx(models, target, &child_map).await
    }

    /// Upserts a `HasOne` / `MorphOne` child record (updating the parent's existing child
    /// when `id` is omitted and a linked child already exists, and rejecting any `id` that
    /// differs from the existing child or belongs to another parent).
    pub async fn upsert(
        models: &ModelRegistry,
        target: &dyn ErasedModel,
        spec: &RelationSpec,
        val: &JsonValue,
        binding: &ParentChildBinding,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let mut child_map = expect_object(val, &spec.name, "upsert")?;
        let target_pk = target.primary_key();
        let existing = find_children_for_binding(target, binding)
            .await?
            .into_iter()
            .next();
        match (
            existing,
            child_map.get(target_pk).filter(|v| !v.is_null()),
        ) {
            (Some(existing_child), Some(given_id)) => {
                let existing_pk = extract_object_field_json(existing_child.as_ref(), target_pk);
                if key_to_string(&existing_pk) != key_to_string(given_id) {
                    return Err(not_related_error());
                }
                child_map.insert(target_pk.to_owned(), existing_pk);
            }
            (Some(existing_child), None) => {
                let pk_val = extract_object_field_json(existing_child.as_ref(), target_pk);
                child_map.insert(target_pk.to_owned(), pk_val);
            }
            (None, Some(given_id)) => {
                if find_record_by_pk(target, given_id, TrashedMode::With)
                    .await?
                    .is_some()
                {
                    return Err(not_related_error());
                }
            }
            (None, None) => {}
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
                let mut resolved_pks = Vec::with_capacity(ids.len());
                for id in ids {
                    let pk_val = child_by_key
                        .get(&key_to_string(&id))
                        .ok_or_else(not_related_error)?;
                    resolved_pks.push(pk_val.clone());
                }
                for pk_val in resolved_pks {
                    if let Some(removed) = target.delete_record(&pk_val, false).await? {
                        deleted.push(removed);
                    }
                }
            }
        }
        Ok(deleted)
    }
}
