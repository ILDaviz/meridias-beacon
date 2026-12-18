//! Soft-delete ORM helpers, `@restore` and `@forceDelete` directive types,
//! and `TrashedMode` query builder application.

use std::sync::Arc;

use laravel::db::{Builder, col};
use serde_json::Value as JsonValue;

use crate::directives::{Directive, TrashedMode};
use crate::error::Result;
use crate::execution::GraphQLObject;

use super::ErasedModel;
use super::mutations::{ExistenceAction, ModifyModelExistenceDirective, TransactionalMutations};

/// SDL definition of `@restore`.
pub const RESTORE_DIRECTIVE_SDL: &str =
    "directive @restore(model: String, globalId: Boolean = false) on FIELD_DEFINITION";

/// SDL definition of `@forceDelete`.
pub const FORCE_DELETE_DIRECTIVE_SDL: &str =
    "directive @forceDelete(model: String, globalId: Boolean = false) on FIELD_DEFINITION";

/// Built-in `@restore` directive restoring soft-deleted model(s).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreDirective {
    /// Optional explicit model name.
    pub model: Option<String>,
    /// Whether to decode Relay global IDs (`base64("Type:id")`).
    pub global_id: bool,
}

impl Directive for RestoreDirective {
    fn name(&self) -> &str {
        "restore"
    }

    fn definition(&self) -> &str {
        RESTORE_DIRECTIVE_SDL
    }
}

/// Built-in `@forceDelete` directive permanently deleting model(s).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForceDeleteDirective {
    /// Optional explicit model name.
    pub model: Option<String>,
    /// Whether to decode Relay global IDs (`base64("Type:id")`).
    pub global_id: bool,
}

impl Directive for ForceDeleteDirective {
    fn name(&self) -> &str {
        "forceDelete"
    }

    fn definition(&self) -> &str {
        FORCE_DELETE_DIRECTIVE_SDL
    }
}

/// Applies [`TrashedMode`] filtering onto `query` when `soft_delete_column` is configured.
pub fn apply_trashed_filter<M>(
    query: Builder<M>,
    soft_delete_column: Option<&str>,
    mode: TrashedMode,
) -> Builder<M> {
    apply_trashed_filter_qualified(query, None, soft_delete_column, mode)
}

/// Applies [`TrashedMode`] filtering onto `query`, optionally qualifying the soft-delete column
/// with `table_name` so `LEFT JOIN`s never cause ambiguous column references.
pub(crate) fn apply_trashed_filter_qualified<M>(
    query: Builder<M>,
    table_name: Option<&str>,
    soft_delete_column: Option<&str>,
    mode: TrashedMode,
) -> Builder<M> {
    let Some(deleted_col) = soft_delete_column else {
        return query;
    };
    let qualified = match table_name {
        Some(tbl) if !deleted_col.contains('.') => std::borrow::Cow::Owned(format!("{tbl}.{deleted_col}")),
        _ => std::borrow::Cow::Borrowed(deleted_col),
    };
    match mode {
        TrashedMode::Without => query.filter(col(qualified.as_ref()).is_null()),
        TrashedMode::With => query,
        TrashedMode::Only => query.filter(col(qualified.as_ref()).is_not_null()),
    }
}

/// Soft-deletes (or hard-deletes if model has no soft-delete column) a single record by primary key.
pub async fn soft_delete_model(
    model: &dyn ErasedModel,
    id: &JsonValue,
    transactions: &TransactionalMutations,
) -> Result<Option<Arc<dyn GraphQLObject>>> {
    let directive = ModifyModelExistenceDirective::new(ExistenceAction::Delete, false);
    directive.execute_single(model, id, transactions).await
}

/// Restores a single soft-deleted record by primary key.
pub async fn restore_model(
    model: &dyn ErasedModel,
    id: &JsonValue,
    transactions: &TransactionalMutations,
) -> Result<Option<Arc<dyn GraphQLObject>>> {
    let directive = ModifyModelExistenceDirective::new(ExistenceAction::Restore, false);
    directive.execute_single(model, id, transactions).await
}

/// Permanently deletes a single record by primary key, bypassing soft deletes.
pub async fn force_delete_model(
    model: &dyn ErasedModel,
    id: &JsonValue,
    transactions: &TransactionalMutations,
) -> Result<Option<Arc<dyn GraphQLObject>>> {
    let directive = ModifyModelExistenceDirective::new(ExistenceAction::ForceDelete, false);
    directive.execute_single(model, id, transactions).await
}
