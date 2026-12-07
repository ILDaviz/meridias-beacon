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
    extract_id_list, find_children_for_binding, resolve_target_model,
};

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
                MeridiasBeaconError::model_not_found(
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
