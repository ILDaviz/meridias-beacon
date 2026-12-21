//! Nested mutation handlers for `BelongsTo` and `MorphTo` relations.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::GraphQLObject;

use super::super::relations::{RelationSpec, extract_object_field_json, key_to_string};
use super::super::{ErasedModel, ModelRegistry};
use super::{
    DeferredBelongsToDelete, ResolveNested, expect_object, extract_scalar_or_id,
    find_record_by_column, find_record_by_pk, resolve_target_model,
};

type PendingConnectKey = (String, String, String);

#[derive(Clone)]
enum UnattachedConnect {
    BelongsTo {
        relation_name: String,
        fk_col: String,
        owner_key: String,
        target_model: Arc<dyn ErasedModel>,
        raw_id: JsonValue,
    },
    MorphTo {
        relation_name: String,
        morph_type_col: String,
        morph_id_col: String,
        models: ModelRegistry,
        target_model: Arc<dyn ErasedModel>,
        raw_id: JsonValue,
    },
}

#[derive(Clone)]
enum PendingConnectEntry {
    BelongsTo {
        child_model: Arc<dyn ErasedModel>,
        child_pk: JsonValue,
        relation_name: String,
        fk_col: String,
        owner_key: String,
        target_model: Arc<dyn ErasedModel>,
    },
    MorphTo {
        child_model: Arc<dyn ErasedModel>,
        child_pk: JsonValue,
        relation_name: String,
        morph_type_col: String,
        morph_id_col: String,
        models: ModelRegistry,
    },
}

#[derive(Clone, Default)]
pub(crate) struct PendingConnectsState {
    unattached: Vec<UnattachedConnect>,
    entries: BTreeMap<PendingConnectKey, PendingConnectEntry>,
}

tokio::task_local! {
    static PENDING_CONNECTS: Arc<Mutex<PendingConnectsState>>;
}

pub(crate) fn has_active_pending_connects() -> bool {
    PENDING_CONNECTS.try_with(|_| ()).is_ok()
}

pub(crate) fn snapshot_pending_connects() -> PendingConnectsState {
    PENDING_CONNECTS
        .try_with(|state| {
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        })
        .unwrap_or_default()
}

pub(crate) fn restore_pending_connects(snapshot: PendingConnectsState) {
    let _ = PENDING_CONNECTS.try_with(|state| {
        *state.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;
    });
}

pub(crate) async fn scope_pending_connects<T, F>(fut: F) -> T
where
    F: Future<Output = T>,
{
    let state = Arc::new(Mutex::new(PendingConnectsState::default()));
    PENDING_CONNECTS.scope(state, fut).await
}

pub(super) fn begin_pre_save_connects() -> Option<usize> {
    PENDING_CONNECTS
        .try_with(|state| state.lock().unwrap_or_else(|e| e.into_inner()).unattached.len())
        .ok()
}

pub(super) fn discard_unattached_connects(mark: Option<usize>) {
    let Some(mark) = mark else {
        return;
    };
    let _ = PENDING_CONNECTS.try_with(|state| {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if mark <= guard.unattached.len() {
            guard.unattached.truncate(mark);
        }
    });
}

pub(super) fn attach_unattached_connects(
    mark: Option<usize>,
    models: &ModelRegistry,
    parent_model: &dyn ErasedModel,
    saved: &dyn GraphQLObject,
) {
    let Some(mark) = mark else {
        return;
    };
    let child_pk = extract_object_field_json(saved, parent_model.primary_key());
    if child_pk.is_null() {
        return;
    }
    let Some(child_model) = models.get(parent_model.model_name()).cloned() else {
        return;
    };
    let child_pk_key = key_to_string(&child_pk);
    let child_model_name = parent_model.model_name().to_owned();

    let _ = PENDING_CONNECTS.try_with(|state| {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if mark >= guard.unattached.len() {
            return;
        }
        let items: Vec<UnattachedConnect> = guard.unattached.drain(mark..).collect();
        for item in items {
            match item {
                UnattachedConnect::BelongsTo {
                    relation_name,
                    fk_col,
                    owner_key,
                    target_model,
                    ..
                } => {
                    let key = (
                        child_model_name.clone(),
                        child_pk_key.clone(),
                        relation_name.clone(),
                    );
                    guard.entries.insert(
                        key,
                        PendingConnectEntry::BelongsTo {
                            child_model: Arc::clone(&child_model),
                            child_pk: child_pk.clone(),
                            relation_name,
                            fk_col,
                            owner_key,
                            target_model,
                        },
                    );
                }
                UnattachedConnect::MorphTo {
                    relation_name,
                    morph_type_col,
                    morph_id_col,
                    models,
                    ..
                } => {
                    let key = (
                        child_model_name.clone(),
                        child_pk_key.clone(),
                        relation_name.clone(),
                    );
                    guard.entries.insert(
                        key,
                        PendingConnectEntry::MorphTo {
                            child_model: Arc::clone(&child_model),
                            child_pk: child_pk.clone(),
                            relation_name,
                            morph_type_col,
                            morph_id_col,
                            models,
                        },
                    );
                }
            }
        }
    });
}

fn can_defer_connect(
    models: &ModelRegistry,
    parent_model: &dyn ErasedModel,
    target: &dyn ErasedModel,
) -> bool {
    has_active_pending_connects()
        && parent_model.connection_name().is_none()
        && target.connection_name().is_none()
        && models.get(parent_model.model_name()).is_some()
}

fn push_unattached_connect(item: UnattachedConnect) {
    let _ = PENDING_CONNECTS.try_with(|state| {
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unattached
            .push(item);
    });
}

/// Validates all deferred `BelongsTo` and `MorphTo` connects against the current
/// database state inside the active transaction before commit.
pub(crate) async fn assert_all_pending_connects() -> Result<()> {
    let snapshot = PENDING_CONNECTS
        .try_with(|state| {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        })
        .unwrap_or_default();

    for entry in snapshot.entries.into_values() {
        match entry {
            PendingConnectEntry::BelongsTo {
                child_model,
                child_pk,
                relation_name,
                fk_col,
                owner_key,
                target_model,
            } => {
                // Read without global scopes and including soft-deleted children:
                // a soft-deleted child is still checked because restore would bring back its FK.
                let Some(child) =
                    find_record_by_pk(child_model.as_ref(), &child_pk, TrashedMode::With).await?
                else {
                    continue;
                };
                let stored_fk = extract_object_field_json(child.as_ref(), &fk_col);
                if stored_fk.is_null() {
                    continue;
                }
                find_record_by_column(target_model.as_ref(), &owner_key, &stored_fk)
                    .await?
                    .ok_or_else(|| {
                        MeridiasBeaconError::model_not_found(
                            target_model.model_name(),
                            format!(
                                "Cannot connect BelongsTo `{relation_name}`: no [{}] record found with `{owner_key}` = {stored_fk}.",
                                target_model.model_name()
                            ),
                        )
                    })?;
            }
            PendingConnectEntry::MorphTo {
                child_model,
                child_pk,
                relation_name,
                morph_type_col,
                morph_id_col,
                models,
            } => {
                let Some(child) =
                    find_record_by_pk(child_model.as_ref(), &child_pk, TrashedMode::With).await?
                else {
                    continue;
                };
                let stored_type = extract_object_field_json(child.as_ref(), &morph_type_col);
                let stored_id = extract_object_field_json(child.as_ref(), &morph_id_col);
                let (Some(type_str), false) = (stored_type.as_str(), stored_id.is_null()) else {
                    continue;
                };
                let target = models.resolve_morph(type_str).ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "Unregistered morph target `{type_str}` for MorphTo relation `{relation_name}`."
                    ))
                })?;
                if target.connection_name().is_some() {
                    continue;
                }
                find_record_by_pk(target.as_ref(), &stored_id, TrashedMode::Without)
                    .await?
                    .ok_or_else(|| {
                        MeridiasBeaconError::model_not_found(
                            target.model_name(),
                            format!(
                                "Cannot connect MorphTo `{relation_name}`: target [{}] with `{}` = {stored_id} not found.",
                                target.model_name(),
                                target.primary_key()
                            ),
                        )
                    })?;
            }
        }
    }

    // Fallback for any direct pre-save connects recorded outside `ResolveNested::*_in_tx`.
    for item in snapshot.unattached {
        match item {
            UnattachedConnect::BelongsTo {
                relation_name,
                owner_key,
                target_model,
                raw_id,
                ..
            } => {
                find_record_by_column(target_model.as_ref(), &owner_key, &raw_id)
                    .await?
                    .ok_or_else(|| {
                        MeridiasBeaconError::model_not_found(
                            target_model.model_name(),
                            format!(
                                "Cannot connect BelongsTo `{relation_name}`: no [{}] record found with `{owner_key}` = {raw_id}.",
                                target_model.model_name()
                            ),
                        )
                    })?;
            }
            UnattachedConnect::MorphTo {
                relation_name,
                target_model,
                raw_id,
                ..
            } => {
                find_record_by_pk(target_model.as_ref(), &raw_id, TrashedMode::Without)
                    .await?
                    .ok_or_else(|| {
                        MeridiasBeaconError::model_not_found(
                            target_model.model_name(),
                            format!(
                                "Cannot connect MorphTo `{relation_name}`: target [{}] with `{}` = {raw_id} not found.",
                                target_model.model_name(),
                                target_model.primary_key()
                            ),
                        )
                    })?;
            }
        }
    }

    Ok(())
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
            let owner_val = if can_defer_connect(models, parent_model, target.as_ref()) {
                let raw_id = extract_scalar_or_id(val, owner_key).ok_or_else(|| {
                    MeridiasBeaconError::Execution(format!(
                        "BelongsTo `connect` on `{}` expects a scalar ID.",
                        spec.name
                    ))
                })?;
                push_unattached_connect(UnattachedConnect::BelongsTo {
                    relation_name: spec.name.clone(),
                    fk_col: fk.clone(),
                    owner_key: owner_key.to_owned(),
                    target_model: Arc::clone(&target),
                    raw_id: raw_id.clone(),
                });
                raw_id
            } else {
                Self::connect(target.as_ref(), spec, val, owner_key).await?
            };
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
        Self::apply_pre_save_inner(models, None, spec, payload, parent_scalar_values).await
    }

    pub(super) async fn apply_pre_save_for_parent(
        models: &ModelRegistry,
        parent_model: &dyn ErasedModel,
        spec: &RelationSpec,
        payload: &JsonMap<String, JsonValue>,
        parent_scalar_values: &mut JsonMap<String, JsonValue>,
    ) -> Result<()> {
        Self::apply_pre_save_inner(
            models,
            Some(parent_model),
            spec,
            payload,
            parent_scalar_values,
        )
        .await
    }

    async fn apply_pre_save_inner(
        models: &ModelRegistry,
        parent_model: Option<&dyn ErasedModel>,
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
                    let (target, raw_id) = Self::resolve_connect_target(models, spec, val)?;
                    let (morph_type, target_id) = if let Some(parent) = parent_model
                        && can_defer_connect(models, parent, target.as_ref())
                    {
                        push_unattached_connect(UnattachedConnect::MorphTo {
                            relation_name: spec.name.clone(),
                            morph_type_col: morph_type_col.clone(),
                            morph_id_col: morph_id_col.clone(),
                            models: models.clone(),
                            target_model: Arc::clone(&target),
                            raw_id: raw_id.clone(),
                        });
                        (target.morph_name().to_owned(), raw_id)
                    } else {
                        let found =
                            find_record_by_pk(target.as_ref(), &raw_id, TrashedMode::Without)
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
                        (target.morph_name().to_owned(), pk_val)
                    };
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

    fn resolve_connect_target(
        models: &ModelRegistry,
        spec: &RelationSpec,
        val: &JsonValue,
    ) -> Result<(Arc<dyn ErasedModel>, JsonValue)> {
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
            .cloned()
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

        Ok((target.clone(), raw_id))
    }

    /// Resolves `{ type, id }` via [`ModelRegistry::resolve_morph`], validates that the
    /// target record exists, and returns `(target.morph_name(), target_pk_value)`.
    pub async fn connect(
        models: &ModelRegistry,
        spec: &RelationSpec,
        val: &JsonValue,
    ) -> Result<(String, JsonValue)> {
        let (target, raw_id) = Self::resolve_connect_target(models, spec, val)?;

        let found = find_record_by_pk(target.as_ref(), &raw_id, TrashedMode::Without)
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
