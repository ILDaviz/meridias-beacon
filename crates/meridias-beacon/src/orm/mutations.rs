//! ORM mutation primitives (`TransactionalMutations`, `SaveModel`, `UpdateModel`,
//! `UpsertModel`, `ManyModelMutationDirective`, `ModifyModelExistenceDirective`,
//! and Relay global ID encoding/decoding for `@delete`/`@restore`/`@forceDelete`).

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use laravel::context::Context;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::{Directive, TrashedMode};
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{GraphQLObject, ResolvedValue};

use super::ErasedModel;
use super::nested::{
    assert_all_pending_connects, has_active_pending_connects, restore_pending_connects,
    scope_pending_connects, snapshot_pending_connects,
};
use super::relations::{extract_object_field_json, key_to_string};

/// SDL definition of `@create`.
pub const CREATE_DIRECTIVE_SDL: &str = "directive @create(model: String, relation: String) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@createMany`.
pub const CREATE_MANY_DIRECTIVE_SDL: &str = "directive @createMany(model: String, relation: String) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@update`.
pub const UPDATE_DIRECTIVE_SDL: &str = "directive @update(model: String, relation: String) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@updateMany`.
pub const UPDATE_MANY_DIRECTIVE_SDL: &str = "directive @updateMany(model: String, relation: String) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@upsert`.
pub const UPSERT_DIRECTIVE_SDL: &str = "directive @upsert(model: String, relation: String) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@upsertMany`.
pub const UPSERT_MANY_DIRECTIVE_SDL: &str = "directive @upsertMany(model: String, relation: String) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@delete`.
pub const DELETE_DIRECTIVE_SDL: &str = "directive @delete(model: String, relation: String, globalId: Boolean = false) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// Runs ORM mutation operations atomically inside a `laravel::db` transaction when `enabled == true`,
/// automatically rolling back all SQL statements (including nested relation mutations) on any `Err`.
///
/// Mirrors `Nuwave\Lighthouse\Database\TransactionalMutations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionalMutations {
    /// Whether mutations are wrapped in a database transaction (`true` by default).
    pub enabled: bool,
}

impl Default for TransactionalMutations {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl TransactionalMutations {
    /// Creates a [`TransactionalMutations`] coordinator.
    #[must_use]
    pub const fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    /// Executes `work` inside a `laravel::db` transaction (or savepoint if already nested)
    /// when `self.enabled` is `true` and an active Laravel application context exists.
    ///
    /// Any `Err(MeridiasBeaconError)` returned by `work` triggers an explicit transaction rollback
    /// and preserves the exact `MeridiasBeaconError` variant.
    pub async fn run<T, F, Fut>(&self, work: F) -> Result<T>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if !self.enabled || Context::current().is_none() {
            return work().await;
        }

        if has_active_pending_connects() {
            let snapshot = snapshot_pending_connects();
            let mut tx = laravel::db::begin().await.map_err(|err| {
                MeridiasBeaconError::internal(format!(
                    "Failed to begin mutation transaction: {err}"
                ))
            })?;

            let scoped = tx
                .scope(async move |_| Ok::<Result<T>, laravel::Error>(work().await))
                .await;

            return match scoped {
                Ok(Ok(val)) => {
                    tx.commit().await.map_err(|err| {
                        MeridiasBeaconError::internal(format!(
                            "Failed to commit mutation transaction: {err}"
                        ))
                    })?;
                    Ok(val)
                }
                Ok(Err(lh_err)) => {
                    let _ = tx.rollback().await;
                    restore_pending_connects(snapshot);
                    Err(lh_err)
                }
                Err(db_err) => {
                    let _ = tx.rollback().await;
                    restore_pending_connects(snapshot);
                    Err(MeridiasBeaconError::internal(format!(
                        "Mutation transaction failed: {db_err}"
                    )))
                }
            };
        }

        scope_pending_connects(async move {
            let mut tx = laravel::db::begin().await.map_err(|err| {
                MeridiasBeaconError::internal(format!(
                    "Failed to begin mutation transaction: {err}"
                ))
            })?;

            let scoped = tx
                .scope(async move |_| {
                    let res = match work().await {
                        Ok(val) => match assert_all_pending_connects().await {
                            Ok(()) => Ok(val),
                            Err(err) => Err(err),
                        },
                        Err(err) => Err(err),
                    };
                    Ok::<Result<T>, laravel::Error>(res)
                })
                .await;

            match scoped {
                Ok(Ok(val)) => {
                    tx.commit().await.map_err(|err| {
                        MeridiasBeaconError::internal(format!(
                            "Failed to commit mutation transaction: {err}"
                        ))
                    })?;
                    Ok(val)
                }
                Ok(Err(lh_err)) => {
                    let _ = tx.rollback().await;
                    Err(lh_err)
                }
                Err(db_err) => {
                    let _ = tx.rollback().await;
                    Err(MeridiasBeaconError::internal(format!(
                        "Mutation transaction failed: {db_err}"
                    )))
                }
            }
        })
        .await
    }
}

/// Encodes `(type_name, id)` into a standard Relay base64 global ID (`base64("Type:id")`).
#[must_use]
pub fn encode_global_id(type_name: &str, id: &str) -> String {
    let raw = format!("{type_name}:{id}");
    BASE64_STANDARD.encode(raw.as_bytes())
}

/// Decodes a Relay base64 global ID (`base64("Type:id")`) into `(type_name, id)`.
///
/// When `expected_type` is `Some(expected)`, verifies that the decoded type matches `expected`.
pub fn decode_global_id(raw: &str, expected_type: Option<&str>) -> Result<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MeridiasBeaconError::Execution(format!(
            "Invalid Relay global ID `{raw}`."
        )));
    }
    let bytes = BASE64_STANDARD.decode(trimmed).map_err(|_| {
        MeridiasBeaconError::Execution(format!("Invalid Relay global ID `{raw}`."))
    })?;
    let decoded = String::from_utf8(bytes).map_err(|_| {
        MeridiasBeaconError::Execution(format!("Invalid UTF-8 in Relay global ID `{raw}`."))
    })?;
    let Some((ty, id)) = decoded.split_once(':') else {
        return Err(MeridiasBeaconError::Execution(format!(
            "Invalid Relay global ID `{raw}`: expected `Type:id`."
        )));
    };
    if ty.is_empty() || id.is_empty() {
        return Err(MeridiasBeaconError::Execution(format!(
            "Invalid Relay global ID `{raw}`: empty type or id."
        )));
    }
    if let Some(expected) = expected_type
        && ty != expected
    {
        return Err(MeridiasBeaconError::Execution(format!(
            "Relay global ID `{raw}` has type `{ty}`, expected `{expected}`."
        )));
    }
    Ok((ty.to_owned(), id.to_owned()))
}

/// Resolves an incoming GraphQL ID value, decoding a Relay global ID when `global_id == true`.
pub fn resolve_id_value(
    raw: &JsonValue,
    global_id: bool,
    expected_model: Option<&str>,
) -> Result<JsonValue> {
    if !global_id {
        return Ok(raw.clone());
    }
    let raw_str = raw.as_str().ok_or_else(|| {
        MeridiasBeaconError::Execution(format!(
            "globalId: true expects a base64 String/ID argument, got {raw}."
        ))
    })?;
    let (_ty, id_str) = decode_global_id(raw_str, expected_model)?;
    if let Ok(int_id) = id_str.parse::<i64>() {
        Ok(JsonValue::from(int_id))
    } else {
        Ok(JsonValue::String(id_str))
    }
}

/// Directive & executor backing `@create` (mirroring Lighthouse's `SaveModel`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveModel {
    /// Optional explicit model name.
    pub model: Option<String>,
    /// Optional relation name for nested creation.
    pub relation: Option<String>,
}

impl SaveModel {
    /// Creates a new [`SaveModel`] handler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts a new model record from `values` inside `transactions`.
    pub async fn execute(
        model: &dyn ErasedModel,
        values: &JsonMap<String, JsonValue>,
        transactions: &TransactionalMutations,
    ) -> Result<Arc<dyn GraphQLObject>> {
        transactions.run(|| model.insert_record(values)).await
    }
}

impl Directive for SaveModel {
    fn name(&self) -> &str {
        "create"
    }

    fn definition(&self) -> &str {
        CREATE_DIRECTIVE_SDL
    }
}

/// Directive & executor backing `@update` (mirroring Lighthouse's `UpdateModel`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateModel {
    /// Optional explicit model name.
    pub model: Option<String>,
    /// Optional relation name for nested updates.
    pub relation: Option<String>,
}

impl UpdateModel {
    /// Creates a new [`UpdateModel`] handler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Updates an existing model record identified by its primary key in `values` inside `transactions`.
    ///
    /// Returns [`MeridiasBeaconError::ClientSafeModelNotFound`] when no matching row exists.
    pub async fn execute(
        model: &dyn ErasedModel,
        values: &JsonMap<String, JsonValue>,
        transactions: &TransactionalMutations,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let pk = model.primary_key();
        let id = values.get(pk).filter(|v| !v.is_null()).ok_or_else(|| {
            MeridiasBeaconError::Execution(format!(
                "@update on model [{}] requires primary key argument `{pk}`.",
                model.model_name()
            ))
        })?;

        transactions
            .run(|| async {
                model.update_record(id, values).await?.ok_or_else(|| {
                    MeridiasBeaconError::model_not_found(
                        model.model_name(),
                        format!(
                            "No query results for model [{}] with `{pk}` = {id}.",
                            model.model_name()
                        ),
                    )
                })
            })
            .await
    }
}

impl Directive for UpdateModel {
    fn name(&self) -> &str {
        "update"
    }

    fn definition(&self) -> &str {
        UPDATE_DIRECTIVE_SDL
    }
}

/// Directive & executor backing `@upsert` (mirroring Lighthouse's `UpsertModel`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpsertModel {
    /// Optional explicit model name.
    pub model: Option<String>,
    /// Optional relation name for nested upserts.
    pub relation: Option<String>,
}

impl UpsertModel {
    /// Creates a new [`UpsertModel`] handler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or updates a model record inside `transactions`.
    pub async fn execute(
        model: &dyn ErasedModel,
        values: &JsonMap<String, JsonValue>,
        unique_by: Option<&[String]>,
        transactions: &TransactionalMutations,
    ) -> Result<Arc<dyn GraphQLObject>> {
        transactions
            .run(|| model.upsert_record(values, unique_by))
            .await
    }
}

impl Directive for UpsertModel {
    fn name(&self) -> &str {
        "upsert"
    }

    fn definition(&self) -> &str {
        UPSERT_DIRECTIVE_SDL
    }
}

/// Bulk mutation operation kind for [`ManyModelMutationDirective`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ManyMutationKind {
    /// `@createMany`
    Create,
    /// `@updateMany`
    Update,
    /// `@upsertMany`
    Upsert,
}

/// Bulk model mutation handler backing `@createMany`, `@updateMany`, and `@upsertMany`
/// (mirroring Lighthouse's `ManyModelMutationDirective`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManyModelMutationDirective {
    /// Operation kind (`Create`, `Update`, or `Upsert`).
    pub kind: ManyMutationKind,
    /// Optional explicit model name.
    pub model: Option<String>,
    /// Optional relation name for nested bulk mutations.
    pub relation: Option<String>,
}

impl ManyModelMutationDirective {
    /// Creates a [`ManyModelMutationDirective`] for `kind`.
    #[must_use]
    pub const fn new(kind: ManyMutationKind) -> Self {
        Self {
            kind,
            model: None,
            relation: None,
        }
    }

    /// Executes all items in `inputs` atomically inside a single transaction.
    pub async fn execute(
        kind: ManyMutationKind,
        model: &dyn ErasedModel,
        inputs: &[JsonMap<String, JsonValue>],
        transactions: &TransactionalMutations,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        transactions
            .run(|| async {
                let mut results = Vec::with_capacity(inputs.len());
                let pk = model.primary_key();
                for input in inputs {
                    let obj = match kind {
                        ManyMutationKind::Create => model.insert_record(input).await?,
                        ManyMutationKind::Update => {
                            let id = input.get(pk).filter(|v| !v.is_null()).ok_or_else(|| {
                                MeridiasBeaconError::Execution(format!(
                                    "@updateMany on model [{}] requires primary key `{pk}` in every item.",
                                    model.model_name()
                                ))
                            })?;
                            model.update_record(id, input).await?.ok_or_else(|| {
                                MeridiasBeaconError::model_not_found(
                                    model.model_name(),
                                    format!(
                                        "No query results for model [{}] with `{pk}` = {id}.",
                                        model.model_name()
                                    ),
                                )
                            })?
                        }
                        ManyMutationKind::Upsert => model.upsert_record(input, None).await?,
                    };
                    results.push(obj);
                }
                refresh_batch_results(model, results).await
            })
            .await
    }
}

/// Refreshes every record returned by `@createMany`, `@updateMany`, or `@upsertMany`
/// once after the entire batch so repeated IDs reflect the final state (#2848).
///
/// Queries without global scopes and includes soft-deleted rows. If a later input
/// hard-deleted a record, the state left by its own input is preserved.
pub(crate) async fn refresh_batch_results(
    model: &dyn ErasedModel,
    results: Vec<Arc<dyn GraphQLObject>>,
) -> Result<Vec<Arc<dyn GraphQLObject>>> {
    let pk = model.primary_key();
    let mut cache: BTreeMap<String, Option<Arc<dyn GraphQLObject>>> = BTreeMap::new();
    let mut refreshed = Vec::with_capacity(results.len());

    for result in results {
        let pk_val = extract_object_field_json(result.as_ref(), pk);
        if pk_val.is_null() {
            refreshed.push(result);
            continue;
        }
        let key = key_to_string(&pk_val);
        let latest = if let Some(cached) = cache.get(&key) {
            cached.clone()
        } else {
            let fetched = model
                .find_by_pk_with_trashed(&pk_val, TrashedMode::With)
                .await?;
            cache.insert(key, fetched.clone());
            fetched
        };
        refreshed.push(latest.unwrap_or(result));
    }

    Ok(refreshed)
}

impl Directive for ManyModelMutationDirective {
    fn name(&self) -> &str {
        match self.kind {
            ManyMutationKind::Create => "createMany",
            ManyMutationKind::Update => "updateMany",
            ManyMutationKind::Upsert => "upsertMany",
        }
    }

    fn definition(&self) -> &str {
        match self.kind {
            ManyMutationKind::Create => CREATE_MANY_DIRECTIVE_SDL,
            ManyMutationKind::Update => UPDATE_MANY_DIRECTIVE_SDL,
            ManyMutationKind::Upsert => UPSERT_MANY_DIRECTIVE_SDL,
        }
    }
}

/// Existence-modifying action for [`ModifyModelExistenceDirective`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExistenceAction {
    /// `@delete` (soft-deletes when the model supports soft deletes, otherwise hard deletes).
    Delete,
    /// `@restore` (clears `deleted_at` on a soft-deleted model).
    Restore,
    /// `@forceDelete` (permanently deletes, bypassing soft deletes).
    ForceDelete,
}

/// Unified handler for `@delete`, `@restore`, and `@forceDelete` supporting single IDs,
/// arrays of IDs, and Relay `globalId: true` decoding
/// (mirroring Lighthouse's `ModifyModelExistenceDirective`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModifyModelExistenceDirective {
    /// Action to perform (`Delete`, `Restore`, or `ForceDelete`).
    pub action: ExistenceAction,
    /// Whether incoming IDs should be decoded as Relay global IDs (`base64("Type:id")`).
    pub global_id: bool,
    /// Optional explicit model name.
    pub model: Option<String>,
}

impl ModifyModelExistenceDirective {
    /// Creates a new [`ModifyModelExistenceDirective`].
    #[must_use]
    pub const fn new(action: ExistenceAction, global_id: bool) -> Self {
        Self {
            action,
            global_id,
            model: None,
        }
    }

    /// Executes the existence action on a single ID inside `transactions`.
    pub async fn execute_single(
        &self,
        model: &dyn ErasedModel,
        raw_id: &JsonValue,
        transactions: &TransactionalMutations,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let id = resolve_id_value(raw_id, self.global_id, Some(model.model_name()))?;
        transactions
            .run(|| async {
                match self.action {
                    ExistenceAction::Delete => model.delete_record(&id, false).await,
                    ExistenceAction::ForceDelete => model.delete_record(&id, true).await,
                    ExistenceAction::Restore => model.restore_record(&id).await,
                }
            })
            .await
    }

    /// Executes the existence action on a list of IDs atomically inside `transactions`.
    pub async fn execute_many(
        &self,
        model: &dyn ErasedModel,
        raw_ids: &[JsonValue],
        transactions: &TransactionalMutations,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let mut decoded_ids = Vec::with_capacity(raw_ids.len());
        for raw_id in raw_ids {
            decoded_ids.push(resolve_id_value(
                raw_id,
                self.global_id,
                Some(model.model_name()),
            )?);
        }

        transactions
            .run(|| async {
                let mut affected = Vec::with_capacity(decoded_ids.len());
                for id in &decoded_ids {
                    let res = match self.action {
                        ExistenceAction::Delete => model.delete_record(id, false).await?,
                        ExistenceAction::ForceDelete => model.delete_record(id, true).await?,
                        ExistenceAction::Restore => model.restore_record(id).await?,
                    };
                    if let Some(obj) = res {
                        affected.push(obj);
                    }
                }
                Ok(affected)
            })
            .await
    }

    /// Resolves ID(s) from coerced GraphQL field `args` (checking `id_arg`, `"id"`, `"ids"`,
    /// or the first argument) and returns either a single `ResolvedValue` or `ResolvedValue::List`.
    pub async fn execute_from_args(
        &self,
        model: &dyn ErasedModel,
        args: &BTreeMap<String, JsonValue>,
        id_arg: Option<&str>,
        returns_list: bool,
        transactions: &TransactionalMutations,
    ) -> Result<ResolvedValue> {
        let pk = model.primary_key();
        let val = id_arg
            .and_then(|k| args.get(k))
            .or_else(|| args.get(pk))
            .or_else(|| args.get("id"))
            .or_else(|| args.get("ids"))
            .or_else(|| args.values().next())
            .ok_or_else(|| {
                MeridiasBeaconError::Execution(format!(
                    "@{} on model [{}] requires an ID argument.",
                    self.name(),
                    model.model_name()
                ))
            })?;

        if let JsonValue::Array(items) = val {
            let objs = self.execute_many(model, items, transactions).await?;
            return Ok(ResolvedValue::List(
                objs.into_iter().map(ResolvedValue::Object).collect(),
            ));
        }

        if returns_list {
            let objs = self
                .execute_many(model, std::slice::from_ref(val), transactions)
                .await?;
            return Ok(ResolvedValue::List(
                objs.into_iter().map(ResolvedValue::Object).collect(),
            ));
        }

        let obj = self.execute_single(model, val, transactions).await?;
        Ok(obj.map_or(ResolvedValue::Null, ResolvedValue::Object))
    }
}

impl Directive for ModifyModelExistenceDirective {
    fn name(&self) -> &str {
        match self.action {
            ExistenceAction::Delete => "delete",
            ExistenceAction::Restore => "restore",
            ExistenceAction::ForceDelete => "forceDelete",
        }
    }

    fn definition(&self) -> &str {
        match self.action {
            ExistenceAction::Delete => DELETE_DIRECTIVE_SDL,
            ExistenceAction::Restore => super::soft_deletes::RESTORE_DIRECTIVE_SDL,
            ExistenceAction::ForceDelete => super::soft_deletes::FORCE_DELETE_DIRECTIVE_SDL,
        }
    }
}
