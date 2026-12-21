//! ORM bridge and adapters over `laravel::model` (`laravel-rust 0.3.0`).
//!
//! Provides:
//! - Enriched [`GraphQLModel`] trait (table, primary key, connection, columns, writable columns,
//!   relations, timestamps, soft deletes).
//! - [`ModelRegistry`] with `inventory` auto-discovery for models, scopes, global scopes, and
//!   custom `@builder` callbacks, plus explicit override registration.
//! - [`filters`] covering all 12 built-in filter directives (`@eq`..`@whereJsonContains`) +
//!   [`QuerySpec`] extraction (`@limit`, `@scope`, `@builder`, `@withoutGlobalScopes`).
//! - [`bind`] implementing `@bind` (`BindDirective`, `BindDefinition`, `ModelBinding`,
//!   `PendingBinding`, and `bind::validation`).

pub mod adapter;
pub mod batch_loader;
pub mod bind;
pub mod filters;
pub mod model;
pub mod models_loader;
pub mod mutations;
pub mod nested;
pub mod registry;
pub mod relations;
pub mod soft_deletes;
mod writes;

pub use adapter::ModelAdapter;
pub use batch_loader::{BatchKey, BatchLoaderRegistry, RelationBatchLoader};
pub use bind::{
    BIND_DIRECTIVE_SDL, BindDefinition, BindDirective, ModelBinding, PendingBinding,
    collect_pending_bindings, resolve_bindings,
};
pub use filters::{
    BuilderInvocation, ModelFilter, QueryExtractContext, QuerySpec, ScopeInvocation,
    append_where_conditions_to_spec, apply_filters, extract_query_spec,
    extract_query_spec_with_context, filter_to_condition, json_to_db_value,
    normalize_auth_user_id, parse_integer_key_db_value, resolve_where_conditions_into_spec,
};
pub use model::{
    AggregateFunction, ArgScopeFn, BoxedBuilder, BuilderFn, BuilderRegistration, ColumnDescriptor,
    ErasedBuilderCallback, ErasedBuilderFn, ErasedGlobalScopeCallback, ErasedGlobalScopeFn,
    ErasedModel, ErasedScopeCallback, ErasedScopeFn, GlobalScopeFn, GlobalScopeRegistration,
    GraphQLModel, RelationDescriptor, RelationKind, ScopeFn, ScopeRegistration,
    apply_erased_arg_scope, apply_erased_builder, apply_erased_global_scope, apply_erased_scope,
    erase_builder_closure, erase_global_scope_closure, erase_scope_closure,
};
pub use models_loader::{
    AggregateModelsLoader, CountModelsLoader, LoadedRelation, ModelsLoader, PaginatedModelsLoader,
    SimpleModelsLoader,
};
pub use mutations::{
    CREATE_DIRECTIVE_SDL, CREATE_MANY_DIRECTIVE_SDL, DELETE_DIRECTIVE_SDL, ExistenceAction,
    ManyModelMutationDirective, ManyMutationKind, ModifyModelExistenceDirective, SaveModel,
    TransactionalMutations, UPDATE_DIRECTIVE_SDL, UPDATE_MANY_DIRECTIVE_SDL, UPSERT_DIRECTIVE_SDL,
    UPSERT_MANY_DIRECTIVE_SDL, UpdateModel, UpsertModel, decode_global_id, encode_global_id,
    resolve_id_value,
};
pub use nested::{
    DeferredBelongsToDelete, DelegatesPreSaveArguments, NestedBelongsTo, NestedManyToMany,
    NestedMorphTo, NestedOneToMany, NestedOneToOne, ParentChildBinding, PartitionedNestedInput,
    PivotContext, PostSaveRelationInput, PreSaveRelationInput, ResolveNested,
};
pub use registry::{
    BoxPaginatedFuture, ErasedModelHandle, ModelRegistry, PaginatedBuilderFn, db_value_to_resolved,
    resolve_model_column,
};
pub use relations::{
    AnnotatedObject, PivotObject, QueryCounter, RelationSpec, key_to_string, to_snake_case,
};
pub use soft_deletes::{
    FORCE_DELETE_DIRECTIVE_SDL, ForceDeleteDirective, RESTORE_DIRECTIVE_SDL, RestoreDirective,
    apply_trashed_filter, force_delete_model, restore_model, soft_delete_model,
};
