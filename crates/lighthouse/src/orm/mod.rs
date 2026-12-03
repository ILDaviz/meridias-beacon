//! ORM bridge and adapters over `laravel::model` (`laravel-rust 0.1.4`).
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

pub mod batch_loader;
pub mod bind;
pub mod filters;
pub mod models_loader;
pub mod mutations;
pub mod nested;
pub mod relations;
pub mod soft_deletes;

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use laravel::context::Context;
use laravel::db::{Builder, Value as DbValue, Values as DbValues, col, table};
use laravel::model::Model;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::TrashedMode;
use crate::error::{LighthouseError, Result};
use crate::execution::{GraphQLObject, ResolvedValue};
use crate::order_by::OrderByHandler;
use crate::pagination::{
    ConnectionField, PaginationArgs, PaginationType, PaginatorField, SimplePaginatorField,
    ZeroPerPageLengthAwarePaginator, ZeroPerPagePaginator, paginate_slice,
};
use crate::where_conditions::WhereConditionsHandler;

pub use batch_loader::{BatchKey, BatchLoaderRegistry, RelationBatchLoader};
pub use bind::{
    BIND_DIRECTIVE_SDL, BindDefinition, BindDirective, ModelBinding, PendingBinding,
    collect_pending_bindings, resolve_bindings,
};
pub use filters::{
    BuilderInvocation, ModelFilter, QueryExtractContext, QuerySpec, ScopeInvocation,
    append_where_conditions_to_spec, apply_filters, extract_query_spec,
    extract_query_spec_with_context, filter_to_condition, json_to_db_value,
    normalize_auth_user_id, resolve_where_conditions_into_spec,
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
pub use relations::{
    AnnotatedObject, PivotObject, QueryCounter, RelationSpec, key_to_string, to_snake_case,
};
pub use soft_deletes::{
    FORCE_DELETE_DIRECTIVE_SDL, ForceDeleteDirective, RESTORE_DIRECTIVE_SDL, RestoreDirective,
    apply_trashed_filter, force_delete_model, restore_model, soft_delete_model,
};

/// Boxed future returned by custom `@paginate(builder: "...")` callbacks.
pub type BoxPaginatedFuture<'a> = Pin<Box<dyn Future<Output = Result<ResolvedValue>> + Send + 'a>>;

/// Type-erased custom paginated builder callback for `@paginate(builder: "...")`.
///
/// Receives `(coerced_args, validated_pagination_args)` and returns a paginated [`ResolvedValue`].
pub type PaginatedBuilderFn = Arc<
    dyn Fn(BTreeMap<String, JsonValue>, PaginationArgs) -> BoxPaginatedFuture<'static>
        + Send
        + Sync
        + 'static,
>;

/// Metadata describing a single database column on a [`GraphQLModel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDescriptor {
    /// Exact SQL column name.
    pub name: &'static str,
    /// Exact Rust struct field name.
    pub field: &'static str,
    /// Whether `create` requires this column to be provided.
    pub required: bool,
    /// Whether this column is the model's primary key.
    pub is_primary_key: bool,
    /// Whether this column is a managed timestamp (`created_at` / `updated_at`).
    pub is_timestamp: bool,
    /// Names of `#[belongs_to]` relations backed by this column.
    pub relations: &'static [&'static str],
}

/// Kind of ORM relation declared on a [`GraphQLModel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelationKind {
    /// `#[belongs_to]`
    BelongsTo,
    /// `#[has_one]`
    HasOne,
    /// `#[has_many]`
    HasMany,
    /// `#[belongs_to_many]`
    BelongsToMany,
    /// `#[has_one_through]`
    HasOneThrough,
    /// `#[has_many_through]`
    HasManyThrough,
    /// `#[morph_to]`
    MorphTo,
    /// `#[morph_one]`
    MorphOne,
    /// `#[morph_many]`
    MorphMany,
    /// `#[morph_to_many]`
    MorphToMany,
    /// `#[morphed_by_many]`
    MorphedByMany,
}

/// Metadata describing an ORM relation field declared on a [`GraphQLModel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationDescriptor {
    /// Exact Rust field / relation name.
    pub name: &'static str,
    /// Relation cardinality/type.
    pub kind: RelationKind,
    /// Target model type name (e.g. `"User"`, `"Comment"`).
    pub target: &'static str,
}

/// Supported SQL aggregate functions for `@aggregate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AggregateFunction {
    /// `COUNT`
    Count,
    /// `SUM`
    Sum,
    /// `AVG`
    Avg,
    /// `MIN`
    Min,
    /// `MAX`
    Max,
}

impl AggregateFunction {
    /// Parses a GraphQL `AggregateFunction` enum name (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`).
    pub fn from_graphql_name(name: &str) -> Result<Self> {
        match name.trim().to_ascii_uppercase().as_str() {
            "COUNT" => Ok(Self::Count),
            "SUM" => Ok(Self::Sum),
            "AVG" => Ok(Self::Avg),
            "MIN" => Ok(Self::Min),
            "MAX" => Ok(Self::Max),
            other => Err(LighthouseError::directive(format!(
                "Unknown AggregateFunction `{other}`; expected COUNT, SUM, AVG, MIN, or MAX."
            ))),
        }
    }
}

/// Trait implemented by `#[lighthouse::model]` to expose a `laravel::model::Model`
/// to the Lighthouse GraphQL engine.
pub trait GraphQLModel: Model + GraphQLObject + Sized + 'static {
    /// Returns the GraphQL model name (defaults to the Rust struct name, e.g. `"Post"`).
    fn model_name() -> &'static str {
        Self::META.name
    }

    /// Returns the underlying SQL table name.
    fn table_name() -> &'static str {
        Self::META.table
    }

    /// Returns the primary key column name.
    fn primary_key() -> &'static str {
        Self::META.key.name()
    }

    /// Returns the configured database connection name, or `None` for the default connection.
    fn connection_name() -> Option<&'static str> {
        Self::META.connection
    }

    /// Returns descriptors for all readable columns on this model.
    fn columns() -> Vec<ColumnDescriptor> {
        let pk = Self::primary_key();
        let created_col = Self::META.created_at.as_ref().map(|s| s.name);
        let updated_col = Self::META.updated_at.as_ref().map(|s| s.name);

        Self::META
            .columns
            .iter()
            .map(|c| ColumnDescriptor {
                name: c.name,
                field: c.field,
                required: c.required,
                is_primary_key: c.name == pk,
                is_timestamp: Some(c.name) == created_col || Some(c.name) == updated_col,
                relations: c.relations,
            })
            .collect()
    }

    /// Returns descriptors for writable columns (excluding primary key and managed timestamps).
    fn writable_columns() -> Vec<ColumnDescriptor> {
        Self::columns()
            .into_iter()
            .filter(|c| !c.is_primary_key && !c.is_timestamp)
            .collect()
    }

    /// Returns descriptors for ORM relations declared on this model (populated by `#[lighthouse::model]`).
    fn relations() -> Vec<RelationDescriptor> {
        Vec::new()
    }

    /// Returns enriched [`RelationSpec`]s (with key/pivot/through/morph overrides) for all relations.
    ///
    /// Defaults to converting [`Self::relations`] using Laravel naming conventions.
    fn relation_specs() -> Vec<RelationSpec> {
        Self::relations()
            .into_iter()
            .map(RelationSpec::from_descriptor)
            .collect()
    }

    /// Returns the polymorphic type discriminator name (defaults to `Self::META.morph`).
    fn morph_name() -> &'static str {
        Self::META.morph
    }

    /// Returns `true` when this model manages `created_at` / `updated_at` timestamps.
    fn has_timestamps() -> bool {
        Self::META.created_at.is_some() || Self::META.updated_at.is_some()
    }

    /// Returns the soft-delete timestamp column name if soft deletes are enabled
    /// via `#[lighthouse::model(soft_deletes)]` or `soft_deletes = "..."`.
    fn soft_delete_column() -> Option<&'static str> {
        None
    }
}

/// No-argument query scope function (`fn(Builder<M>) -> Builder<M>`).
pub type ScopeFn<M> = fn(Builder<M>) -> Builder<M>;

/// Argument-accepting query scope function (`fn(Builder<M>, JsonValue) -> Builder<M>`).
pub type ArgScopeFn<M> = fn(Builder<M>, JsonValue) -> Builder<M>;

/// Global query scope function automatically applied to every query on `M`.
pub type GlobalScopeFn<M> = fn(Builder<M>) -> Builder<M>;

/// Custom `@builder` query callback function (`fn(Builder<M>, Option<JsonValue>) -> Builder<M>`).
pub type BuilderFn<M> = fn(Builder<M>, Option<JsonValue>) -> Builder<M>;

/// Type-erased `laravel::db::Builder<M>` boxed for `inventory` and registry storage.
pub type BoxedBuilder = Box<dyn Any + Send>;

/// Static function pointer applying a type-erased scope to a [`BoxedBuilder`].
pub type ErasedScopeFn = fn(BoxedBuilder, Option<JsonValue>) -> Result<BoxedBuilder>;

/// Static function pointer applying a type-erased global scope to a [`BoxedBuilder`].
pub type ErasedGlobalScopeFn = fn(BoxedBuilder) -> Result<BoxedBuilder>;

/// Static function pointer applying a type-erased `@builder` callback to a [`BoxedBuilder`].
pub type ErasedBuilderFn = fn(BoxedBuilder, Option<JsonValue>) -> Result<BoxedBuilder>;

/// Type-erased runtime scope callback operating on a boxed `Builder<M>`.
pub type ErasedScopeCallback =
    Arc<dyn Fn(BoxedBuilder, Option<JsonValue>) -> Result<BoxedBuilder> + Send + Sync + 'static>;

/// Type-erased runtime global-scope callback operating on a boxed `Builder<M>`.
pub type ErasedGlobalScopeCallback =
    Arc<dyn Fn(BoxedBuilder) -> Result<BoxedBuilder> + Send + Sync + 'static>;

/// Type-erased runtime `@builder` callback operating on a boxed `Builder<M>`.
pub type ErasedBuilderCallback =
    Arc<dyn Fn(BoxedBuilder, Option<JsonValue>) -> Result<BoxedBuilder> + Send + Sync + 'static>;

/// Helper for proc-macros and registrations: applies a typed [`ScopeFn<M>`] to a boxed `Builder<M>`.
pub fn apply_erased_scope<M: GraphQLModel>(
    builder: Box<dyn Any + Send>,
    arg: Option<JsonValue>,
    scope: ScopeFn<M>,
) -> Result<Box<dyn Any + Send>> {
    // When attached to a boolean GraphQL argument (`@scope`), `false` or `null` skips the scope.
    if matches!(arg, Some(JsonValue::Bool(false) | JsonValue::Null)) {
        return Ok(builder);
    }
    let typed = builder.downcast::<Builder<M>>().map_err(|_| {
        LighthouseError::Execution(format!(
            "Scope builder type mismatch for model `{}`.",
            M::model_name()
        ))
    })?;
    Ok(Box::new(scope(*typed)))
}

/// Helper for proc-macros and registrations: applies a typed [`ArgScopeFn<M>`] to a boxed `Builder<M>`.
pub fn apply_erased_arg_scope<M: GraphQLModel>(
    builder: Box<dyn Any + Send>,
    arg: Option<JsonValue>,
    scope: ArgScopeFn<M>,
) -> Result<Box<dyn Any + Send>> {
    let typed = builder.downcast::<Builder<M>>().map_err(|_| {
        LighthouseError::Execution(format!(
            "Argument scope builder type mismatch for model `{}`.",
            M::model_name()
        ))
    })?;
    Ok(Box::new(scope(*typed, arg.unwrap_or(JsonValue::Null))))
}

/// Helper for proc-macros and registrations: applies a typed [`GlobalScopeFn<M>`] to a boxed `Builder<M>`.
pub fn apply_erased_global_scope<M: GraphQLModel>(
    builder: Box<dyn Any + Send>,
    scope: GlobalScopeFn<M>,
) -> Result<Box<dyn Any + Send>> {
    let typed = builder.downcast::<Builder<M>>().map_err(|_| {
        LighthouseError::Execution(format!(
            "Global scope builder type mismatch for model `{}`.",
            M::model_name()
        ))
    })?;
    Ok(Box::new(scope(*typed)))
}

/// Helper for registrations: applies a typed [`BuilderFn<M>`] to a boxed `Builder<M>`.
pub fn apply_erased_builder<M: GraphQLModel>(
    builder: Box<dyn Any + Send>,
    value: Option<JsonValue>,
    callback: BuilderFn<M>,
) -> Result<Box<dyn Any + Send>> {
    let typed = builder.downcast::<Builder<M>>().map_err(|_| {
        LighthouseError::Execution(format!(
            "Custom @builder type mismatch for model `{}`.",
            M::model_name()
        ))
    })?;
    Ok(Box::new(callback(*typed, value)))
}

/// Wraps a typed closure `Fn(Builder<M>, Option<JsonValue>) -> Builder<M>` into an [`ErasedScopeCallback`].
#[must_use]
pub fn erase_scope_closure<M, F>(f: F) -> ErasedScopeCallback
where
    M: GraphQLModel,
    F: Fn(Builder<M>, Option<JsonValue>) -> Builder<M> + Send + Sync + 'static,
{
    Arc::new(move |builder, arg| {
        let typed = builder.downcast::<Builder<M>>().map_err(|_| {
            LighthouseError::Execution(format!(
                "Scope builder type mismatch for model `{}`.",
                M::model_name()
            ))
        })?;
        Ok(Box::new(f(*typed, arg)))
    })
}

/// Wraps a typed closure `Fn(Builder<M>) -> Builder<M>` into an [`ErasedGlobalScopeCallback`].
#[must_use]
pub fn erase_global_scope_closure<M, F>(f: F) -> ErasedGlobalScopeCallback
where
    M: GraphQLModel,
    F: Fn(Builder<M>) -> Builder<M> + Send + Sync + 'static,
{
    Arc::new(move |builder| {
        let typed = builder.downcast::<Builder<M>>().map_err(|_| {
            LighthouseError::Execution(format!(
                "Global scope builder type mismatch for model `{}`.",
                M::model_name()
            ))
        })?;
        Ok(Box::new(f(*typed)))
    })
}

/// Wraps a typed closure `Fn(Builder<M>, Option<JsonValue>) -> Builder<M>` into an [`ErasedBuilderCallback`].
#[must_use]
pub fn erase_builder_closure<M, F>(f: F) -> ErasedBuilderCallback
where
    M: GraphQLModel,
    F: Fn(Builder<M>, Option<JsonValue>) -> Builder<M> + Send + Sync + 'static,
{
    Arc::new(move |builder, value| {
        let typed = builder.downcast::<Builder<M>>().map_err(|_| {
            LighthouseError::Execution(format!(
                "Custom @builder type mismatch for model `{}`.",
                M::model_name()
            ))
        })?;
        Ok(Box::new(f(*typed, value)))
    })
}

/// Auto-discovered model scope submitted via `inventory::submit!` (e.g. by `#[lighthouse::scope]`).
#[derive(Clone)]
pub struct ScopeRegistration {
    /// Function returning the exact target model name (`<M as GraphQLModel>::model_name`).
    pub model_name: fn() -> &'static str,
    /// Exact scope name referenced in SDL (`@all(scopes: [...])` / `@scope(name: "...")`).
    pub name: &'static str,
    /// Whether this scope expects a GraphQL argument value.
    pub accepts_arg: bool,
    /// Type-erased scope application function.
    pub apply: ErasedScopeFn,
}

impl fmt::Debug for ScopeRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeRegistration")
            .field("model_name", &(self.model_name)())
            .field("name", &self.name)
            .field("accepts_arg", &self.accepts_arg)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ScopeRegistration);

/// Auto-discovered global model scope submitted via `inventory::submit!` (e.g. `#[lighthouse::scope(global)]`).
#[derive(Clone)]
pub struct GlobalScopeRegistration {
    /// Function returning the exact target model name (`<M as GraphQLModel>::model_name`).
    pub model_name: fn() -> &'static str,
    /// Exact global scope name (can be excluded via `@withoutGlobalScopes(exclude: ["..."])`).
    pub name: &'static str,
    /// Type-erased global scope application function.
    pub apply: ErasedGlobalScopeFn,
}

impl fmt::Debug for GlobalScopeRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GlobalScopeRegistration")
            .field("model_name", &(self.model_name)())
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(GlobalScopeRegistration);

/// Auto-discovered custom `@builder` callback submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct BuilderRegistration {
    /// Target model name function (`<M as GraphQLModel>::model_name`).
    pub model_name: fn() -> &'static str,
    /// Exact `@builder(method: "...")` name.
    pub name: &'static str,
    /// Type-erased builder application function.
    pub apply: ErasedBuilderFn,
}

impl fmt::Debug for BuilderRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuilderRegistration")
            .field("model_name", &(self.model_name)())
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(BuilderRegistration);

/// Object-safe erased model interface stored in [`ModelRegistry`].
#[async_trait]
pub trait ErasedModel: Send + Sync + fmt::Debug {
    /// Returns the registered model name (exact match with SDL `@model(class: ...)` / type name).
    fn model_name(&self) -> &'static str;

    /// Returns the underlying SQL table name.
    fn table_name(&self) -> &'static str;

    /// Returns the primary key column name.
    fn primary_key(&self) -> &'static str;

    /// Returns the optional database connection name (`None` = default connection).
    fn connection_name(&self) -> Option<&'static str>;

    /// Returns descriptors for all readable columns on this model.
    fn columns(&self) -> Vec<ColumnDescriptor>;

    /// Returns descriptors for writable columns on this model.
    fn writable_columns(&self) -> Vec<ColumnDescriptor>;

    /// Returns descriptors for ORM relations declared on this model.
    fn relations(&self) -> Vec<RelationDescriptor>;

    /// Returns enriched [`RelationSpec`]s declared or registered on this model.
    fn relation_specs(&self) -> Vec<RelationSpec>;

    /// Looks up a single [`RelationSpec`] by exact relation name.
    fn relation_spec(&self, name: &str) -> Option<RelationSpec> {
        self.relation_specs()
            .into_iter()
            .find(|spec| spec.name == name)
    }

    /// Returns the polymorphic morph type name (e.g. `"post"`).
    fn morph_name(&self) -> &'static str;

    /// Returns whether this model tracks timestamps.
    fn has_timestamps(&self) -> bool;

    /// Returns the optional soft-delete column name.
    fn soft_delete_column(&self) -> Option<&'static str>;

    /// Returns a cloned adapter enriched with additional runtime scopes, global scopes, and builders.
    fn with_extensions(
        &self,
        scopes: BTreeMap<String, ErasedScopeCallback>,
        global_scopes: BTreeMap<String, ErasedGlobalScopeCallback>,
        builders: BTreeMap<String, ErasedBuilderCallback>,
    ) -> Arc<dyn ErasedModel>;

    /// Returns a cloned adapter enriched with additional runtime [`RelationSpec`] overrides.
    fn with_relations(&self, relations: BTreeMap<String, RelationSpec>) -> Arc<dyn ErasedModel>;

    /// Executes an `@all`-style query using a full [`QuerySpec`].
    async fn query_all(&self, spec: &QuerySpec) -> Result<Vec<Arc<dyn GraphQLObject>>>;

    /// Executes an `@all`-style query with an explicit [`ModelRegistry`] for `@whereConditions`
    /// (`HAS`) and relation/aggregate `@orderBy`.
    async fn query_all_with_models(
        &self,
        spec: &QuerySpec,
        models: &ModelRegistry,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>>;

    /// Batch-fetches rows where `column IN (values)` together with `spec` constraints.
    async fn fetch_by_column_in(
        &self,
        column: &str,
        values: &[JsonValue],
        spec: &QuerySpec,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>>;

    /// Executes a paginated query (`PAGINATOR`, `SIMPLE`, or `CONNECTION`), honoring `first: 0`
    /// zero-per-page fast paths without fetching rows.
    async fn fetch_paginated(
        &self,
        spec: &QuerySpec,
        pagination: &PaginationArgs,
    ) -> Result<ResolvedValue>;

    /// Executes a paginated query with an explicit [`ModelRegistry`] for `@whereConditions`
    /// (`HAS`) and relation/aggregate `@orderBy`.
    async fn fetch_paginated_with_models(
        &self,
        spec: &QuerySpec,
        pagination: &PaginationArgs,
        models: &ModelRegistry,
    ) -> Result<ResolvedValue>;

    /// Legacy convenience wrapper for `@all` delegating to [`ErasedModel::query_all`].
    async fn fetch_all(
        &self,
        filters: &[ModelFilter],
        scopes: &[String],
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let mut spec = QuerySpec::new();
        spec.filters = filters.to_vec();
        spec.scopes = scopes
            .iter()
            .cloned()
            .map(|name| ScopeInvocation {
                name,
                argument: None,
            })
            .collect();
        self.query_all(&spec).await
    }

    /// Executes a `@first` query returning the first matching model or `None`.
    async fn fetch_first(&self, spec: &QuerySpec) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Executes a `@first` query with an explicit [`ModelRegistry`] for `@whereConditions`
    /// (`HAS`) and relation/aggregate `@orderBy`.
    async fn fetch_first_with_models(
        &self,
        spec: &QuerySpec,
        models: &ModelRegistry,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Executes a `@find` query returning a unique matching model.
    ///
    /// - Returns `Err(LighthouseError::ClientSafeModelNotFound)` when no row matches and `fail == true`.
    /// - Returns `Ok(None)` when no row matches and `fail == false`.
    /// - Returns `Err(LighthouseError::Execution)` when more than one row matches.
    async fn fetch_find(
        &self,
        spec: &QuerySpec,
        fail: bool,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Executes a `@count` query returning the matching row count.
    async fn fetch_count(&self, spec: &QuerySpec) -> Result<u64>;

    /// Executes an `@aggregate` query (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`) on `column`.
    async fn fetch_aggregate(
        &self,
        function: AggregateFunction,
        column: &str,
        spec: &QuerySpec,
    ) -> Result<JsonValue>;

    /// Finds a single model by `column = value` (used by `@bind`), optionally applying a named `scope`.
    async fn find_by_column(
        &self,
        column: &str,
        value: &JsonValue,
        scope: Option<&str>,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Finds a single model by primary key with explicit [`TrashedMode`] visibility.
    async fn find_by_pk_with_trashed(
        &self,
        id: &JsonValue,
        trashed: TrashedMode,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Inserts a new row into this model's table (populating timestamps when `has_timestamps()`)
    /// and returns the reloaded model instance.
    async fn insert_record(
        &self,
        values: &JsonMap<String, JsonValue>,
    ) -> Result<Arc<dyn GraphQLObject>>;

    /// Updates an existing row identified by primary key `id` (refreshing `updated_at` when
    /// `has_timestamps()`) and returns the reloaded model instance, or `None` if not found.
    async fn update_record(
        &self,
        id: &JsonValue,
        values: &JsonMap<String, JsonValue>,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Inserts or updates a row matching `unique_by` (or primary key when omitted) and returns
    /// the reloaded model instance.
    async fn upsert_record(
        &self,
        values: &JsonMap<String, JsonValue>,
        unique_by: Option<&[String]>,
    ) -> Result<Arc<dyn GraphQLObject>>;

    /// Deletes a row by primary key (soft-deleting via `deleted_at` when supported and `!force`,
    /// otherwise issuing a SQL `DELETE`), returning the deleted model instance if found.
    async fn delete_record(
        &self,
        id: &JsonValue,
        force: bool,
    ) -> Result<Option<Arc<dyn GraphQLObject>>>;

    /// Restores a soft-deleted row by clearing its soft-delete column to `NULL` and returns
    /// the reloaded model instance, or `None` if no matching row exists.
    async fn restore_record(&self, id: &JsonValue) -> Result<Option<Arc<dyn GraphQLObject>>>;
}

/// Concrete [`ErasedModel`] adapter wrapping a [`GraphQLModel`] type `M`.
#[derive(Clone)]
pub struct ModelAdapter<M: GraphQLModel> {
    scopes: BTreeMap<String, ErasedScopeCallback>,
    global_scopes: BTreeMap<String, ErasedGlobalScopeCallback>,
    builders: BTreeMap<String, ErasedBuilderCallback>,
    relations: BTreeMap<String, RelationSpec>,
    _marker: std::marker::PhantomData<fn() -> M>,
}

impl<M: GraphQLModel> fmt::Debug for ModelAdapter<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelAdapter")
            .field("model", &M::model_name())
            .field("table", &M::table_name())
            .field("scopes", &self.scopes.keys().collect::<Vec<_>>())
            .field(
                "global_scopes",
                &self.global_scopes.keys().collect::<Vec<_>>(),
            )
            .field("builders", &self.builders.keys().collect::<Vec<_>>())
            .field("relations", &self.relations.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl<M: GraphQLModel> Default for ModelAdapter<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M: GraphQLModel> ModelAdapter<M> {
    /// Creates a new adapter for model `M`, automatically merging `inventory`-discovered
    /// scopes, global scopes, builders, and `M::relation_specs()`.
    #[must_use]
    pub fn new() -> Self {
        let target = M::model_name();
        let mut scopes: BTreeMap<String, ErasedScopeCallback> = BTreeMap::new();
        let mut global_scopes: BTreeMap<String, ErasedGlobalScopeCallback> = BTreeMap::new();
        let mut builders: BTreeMap<String, ErasedBuilderCallback> = BTreeMap::new();
        let mut relations: BTreeMap<String, RelationSpec> = BTreeMap::new();

        for spec in M::relation_specs() {
            relations.insert(spec.name.clone(), spec);
        }

        for reg in inventory::iter::<ScopeRegistration> {
            if (reg.model_name)() == target {
                scopes.insert(reg.name.to_owned(), Arc::new(reg.apply));
            }
        }
        for reg in inventory::iter::<GlobalScopeRegistration> {
            if (reg.model_name)() == target {
                global_scopes.insert(reg.name.to_owned(), Arc::new(reg.apply));
            }
        }
        for reg in inventory::iter::<BuilderRegistration> {
            if (reg.model_name)() == target {
                builders.insert(reg.name.to_owned(), Arc::new(reg.apply));
            }
        }

        Self {
            scopes,
            global_scopes,
            builders,
            relations,
            _marker: std::marker::PhantomData,
        }
    }

    /// Registers (or overrides) a [`RelationSpec`] on this model adapter.
    #[must_use]
    pub fn with_relation(mut self, spec: RelationSpec) -> Self {
        self.relations.insert(spec.name.clone(), spec);
        self
    }

    /// Registers a no-argument query scope (`fn(Builder<M>) -> Builder<M>`).
    #[must_use]
    pub fn with_scope(mut self, name: impl Into<String>, scope: ScopeFn<M>) -> Self {
        self.scopes.insert(
            name.into(),
            Arc::new(move |b, arg| apply_erased_scope::<M>(b, arg, scope)),
        );
        self
    }

    /// Registers an argument-accepting query scope (`fn(Builder<M>, JsonValue) -> Builder<M>`).
    #[must_use]
    pub fn with_arg_scope(mut self, name: impl Into<String>, scope: ArgScopeFn<M>) -> Self {
        self.scopes.insert(
            name.into(),
            Arc::new(move |b, arg| apply_erased_arg_scope::<M>(b, arg, scope)),
        );
        self
    }

    /// Registers a global scope automatically applied unless excluded by `@withoutGlobalScopes`.
    #[must_use]
    pub fn with_global_scope(mut self, name: impl Into<String>, scope: GlobalScopeFn<M>) -> Self {
        self.global_scopes.insert(
            name.into(),
            Arc::new(move |b| apply_erased_global_scope::<M>(b, scope)),
        );
        self
    }

    /// Registers a custom `@builder(method: "...")` callback.
    #[must_use]
    pub fn with_builder(mut self, name: impl Into<String>, callback: BuilderFn<M>) -> Self {
        self.builders.insert(
            name.into(),
            Arc::new(move |b, val| apply_erased_builder::<M>(b, val, callback)),
        );
        self
    }

    fn build_query(&self, spec: &QuerySpec) -> Result<Builder<M>> {
        let mut query = laravel::model::__query::<M>();

        if let Some(conn) = M::connection_name()
            && M::META.connection != Some(conn)
        {
            query = query.connection(conn);
        }

        query = apply_trashed_filter(query, M::soft_delete_column(), spec.trashed);

        // Apply active global scopes in deterministic name order.
        for (name, scope_fn) in &self.global_scopes {
            if spec.is_global_scope_active(name) {
                let boxed = scope_fn(Box::new(query))?;
                query = *boxed.downcast::<Builder<M>>().map_err(|_| {
                    LighthouseError::Execution(format!(
                        "Global scope `{name}` returned mismatched builder type for `{}`.",
                        M::model_name()
                    ))
                })?;
            }
        }

        // Apply explicit scopes.
        for inv in &spec.scopes {
            let scope_fn = self.scopes.get(&inv.name).ok_or_else(|| {
                LighthouseError::Directive(format!(
                    "Unknown scope `{}` on model `{}`",
                    inv.name,
                    M::model_name()
                ))
            })?;
            let boxed = scope_fn(Box::new(query), inv.argument.clone())?;
            query = *boxed.downcast::<Builder<M>>().map_err(|_| {
                LighthouseError::Execution(format!(
                    "Scope `{}` returned mismatched builder type for `{}`.",
                    inv.name,
                    M::model_name()
                ))
            })?;
        }

        // Apply custom @builder callbacks.
        for inv in &spec.builders {
            let builder_fn = self.builders.get(&inv.method).ok_or_else(|| {
                LighthouseError::Directive(format!(
                    "Unknown @builder method `{}` on model `{}`",
                    inv.method,
                    M::model_name()
                ))
            })?;
            let boxed = builder_fn(Box::new(query), inv.value.clone())?;
            query = *boxed.downcast::<Builder<M>>().map_err(|_| {
                LighthouseError::Execution(format!(
                    "@builder `{}` returned mismatched builder type for `{}`.",
                    inv.method,
                    M::model_name()
                ))
            })?;
        }

        // Apply all filters (supporting `orWhere` clauses).
        query = apply_filters(query, &spec.filters, M::primary_key())?;

        // Apply pre-compiled `@whereConditions` / `@whereHasConditions` or lazily compile fallback.
        if !spec.compiled_conditions.0.is_empty() {
            for cond in &spec.compiled_conditions.0 {
                query = query.filter(cond.clone());
            }
        } else if !spec.where_conditions.is_empty() {
            let fallback_models = ModelRegistry::from_inventory();
            let handler = WhereConditionsHandler::new();
            for node in &spec.where_conditions {
                if !node.is_empty() {
                    let cond = handler.build_condition(node, self, &fallback_models)?;
                    query = query.filter(cond);
                }
            }
        }

        // Apply SQL `ORDER BY` directly when no relation/aggregate sort clauses are present.
        if !spec.order_by.is_empty() && !OrderByHandler::has_relation_clauses(&spec.order_by) {
            query = OrderByHandler::apply_column_orders(&spec.order_by, query);
        }

        if let Some(limit) = spec.limit {
            query = query.limit(limit);
        }

        Ok(query)
    }
}

#[async_trait]
impl<M: GraphQLModel> ErasedModel for ModelAdapter<M> {
    fn model_name(&self) -> &'static str {
        M::model_name()
    }

    fn table_name(&self) -> &'static str {
        M::table_name()
    }

    fn primary_key(&self) -> &'static str {
        M::primary_key()
    }

    fn connection_name(&self) -> Option<&'static str> {
        M::connection_name()
    }

    fn columns(&self) -> Vec<ColumnDescriptor> {
        M::columns()
    }

    fn writable_columns(&self) -> Vec<ColumnDescriptor> {
        M::writable_columns()
    }

    fn relations(&self) -> Vec<RelationDescriptor> {
        M::relations()
    }

    fn relation_specs(&self) -> Vec<RelationSpec> {
        self.relations.values().cloned().collect()
    }

    fn relation_spec(&self, name: &str) -> Option<RelationSpec> {
        self.relations.get(name).cloned()
    }

    fn morph_name(&self) -> &'static str {
        M::morph_name()
    }

    fn has_timestamps(&self) -> bool {
        M::has_timestamps()
    }

    fn soft_delete_column(&self) -> Option<&'static str> {
        M::soft_delete_column()
    }

    fn with_extensions(
        &self,
        scopes: BTreeMap<String, ErasedScopeCallback>,
        global_scopes: BTreeMap<String, ErasedGlobalScopeCallback>,
        builders: BTreeMap<String, ErasedBuilderCallback>,
    ) -> Arc<dyn ErasedModel> {
        let mut next = self.clone();
        next.scopes.extend(scopes);
        next.global_scopes.extend(global_scopes);
        next.builders.extend(builders);
        Arc::new(next)
    }

    fn with_relations(&self, relations: BTreeMap<String, RelationSpec>) -> Arc<dyn ErasedModel> {
        let mut next = self.clone();
        next.relations.extend(relations);
        Arc::new(next)
    }

    async fn query_all(&self, spec: &QuerySpec) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        if OrderByHandler::has_relation_clauses(&spec.order_by) {
            let fallback_models = ModelRegistry::from_inventory();
            return self.query_all_with_models(spec, &fallback_models).await;
        }
        let query = self.build_query(spec)?;
        let rows: Vec<M> = query
            .get()
            .await
            .map_err(|err| LighthouseError::Execution(format!("Database query failed: {err}")))?;

        Ok(rows
            .into_iter()
            .map(|row| Arc::new(row) as Arc<dyn GraphQLObject>)
            .collect())
    }

    async fn query_all_with_models(
        &self,
        spec: &QuerySpec,
        models: &ModelRegistry,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        let mut resolved_spec = spec.clone();
        if !resolved_spec.where_conditions.is_empty() && resolved_spec.compiled_conditions.0.is_empty()
        {
            resolve_where_conditions_into_spec(
                &mut resolved_spec,
                &WhereConditionsHandler::new(),
                self,
                models,
            )?;
        }

        if !OrderByHandler::has_relation_clauses(&resolved_spec.order_by) {
            let query = self.build_query(&resolved_spec)?;
            let rows: Vec<M> = query.get().await.map_err(|err| {
                LighthouseError::Execution(format!("Database query failed: {err}"))
            })?;
            return Ok(rows
                .into_iter()
                .map(|row| Arc::new(row) as Arc<dyn GraphQLObject>)
                .collect());
        }

        let limit = resolved_spec.limit.take();
        let query = self.build_query(&resolved_spec)?;
        let rows: Vec<M> = query
            .get()
            .await
            .map_err(|err| LighthouseError::Execution(format!("Database query failed: {err}")))?;
        let mut objects: Vec<Arc<dyn GraphQLObject>> = rows
            .into_iter()
            .map(|row| Arc::new(row) as Arc<dyn GraphQLObject>)
            .collect();
        OrderByHandler::sort_objects_by_relations(
            &mut objects,
            M::model_name(),
            &resolved_spec.order_by,
            models,
        )
        .await?;
        if let Some(lim) = limit {
            objects.truncate(lim as usize);
        }
        Ok(objects)
    }

    async fn fetch_by_column_in(
        &self,
        column: &str,
        values: &[JsonValue],
        spec: &QuerySpec,
    ) -> Result<Vec<Arc<dyn GraphQLObject>>> {
        if values.is_empty() {
            return Ok(Vec::new());
        }
        let mut batch_spec = spec.clone();
        batch_spec.filters.push(ModelFilter::In {
            column: column.to_owned(),
            values: values.to_vec(),
        });
        self.query_all(&batch_spec).await
    }

    async fn fetch_paginated(
        &self,
        spec: &QuerySpec,
        pagination: &PaginationArgs,
    ) -> Result<ResolvedValue> {
        if OrderByHandler::has_relation_clauses(&spec.order_by) {
            let fallback_models = ModelRegistry::from_inventory();
            return self
                .fetch_paginated_with_models(spec, pagination, &fallback_models)
                .await;
        }
        let mut base_spec = spec.clone();
        base_spec.limit = None;

        // Zero-per-page fast path (`first: 0` / `last: 0`): skip fetching any rows!
        if pagination.is_zero_per_page() {
            return match pagination.pagination_type {
                PaginationType::Simple => {
                    Ok(ZeroPerPagePaginator::new(pagination.page).to_resolved_value())
                }
                PaginationType::Paginator => {
                    let total = self.fetch_count(&base_spec).await? as usize;
                    Ok(ZeroPerPageLengthAwarePaginator::new(total, pagination.page)
                        .to_paginator_value())
                }
                PaginationType::Connection => {
                    let total = self.fetch_count(&base_spec).await? as usize;
                    Ok(ZeroPerPageLengthAwarePaginator::new(total, pagination.page)
                        .to_connection_value())
                }
            };
        }

        match pagination.pagination_type {
            PaginationType::Simple => {
                let window = pagination.resolve_window(None)?;
                let fetch_limit = window.limit.saturating_add(1) as u64;
                let query = self
                    .build_query(&base_spec)?
                    .offset(window.offset as u64)
                    .limit(fetch_limit);
                let mut rows: Vec<M> = query.get().await.map_err(|err| {
                    LighthouseError::Execution(format!("Database simple pagination failed: {err}"))
                })?;

                let has_more = rows.len() > window.limit;
                if has_more {
                    rows.truncate(window.limit);
                }
                let items: Vec<ResolvedValue> = rows
                    .into_iter()
                    .map(|r| ResolvedValue::Object(Arc::new(r)))
                    .collect();
                Ok(SimplePaginatorField::build(
                    items,
                    has_more,
                    pagination.per_page(),
                    window.current_page,
                ))
            }
            PaginationType::Paginator => {
                let total = self.fetch_count(&base_spec).await? as usize;
                let window = pagination.resolve_window(Some(total))?;
                let query = self
                    .build_query(&base_spec)?
                    .offset(window.offset as u64)
                    .limit(window.limit as u64);
                let rows: Vec<M> = query.get().await.map_err(|err| {
                    LighthouseError::Execution(format!("Database paginator query failed: {err}"))
                })?;
                let items: Vec<ResolvedValue> = rows
                    .into_iter()
                    .map(|r| ResolvedValue::Object(Arc::new(r)))
                    .collect();
                Ok(PaginatorField::build(
                    items,
                    total,
                    pagination.per_page(),
                    window.current_page,
                ))
            }
            PaginationType::Connection => {
                let total = self.fetch_count(&base_spec).await? as usize;
                let window = pagination.resolve_window(Some(total))?;
                let rows: Vec<M> = if window.limit == 0 {
                    Vec::new()
                } else {
                    let query = self
                        .build_query(&base_spec)?
                        .offset(window.offset as u64)
                        .limit(window.limit as u64);
                    query.get().await.map_err(|err| {
                        LighthouseError::Execution(format!(
                            "Database connection pagination failed: {err}"
                        ))
                    })?
                };
                let count = rows.len();
                let has_next = window.offset.saturating_add(count) < total;
                let has_prev = window.offset > 0;
                let items: Vec<ResolvedValue> = rows
                    .into_iter()
                    .map(|r| ResolvedValue::Object(Arc::new(r)))
                    .collect();
                Ok(ConnectionField::build(
                    items,
                    window.offset,
                    total,
                    pagination.per_page(),
                    window.current_page,
                    has_next,
                    has_prev,
                ))
            }
        }
    }

    async fn fetch_paginated_with_models(
        &self,
        spec: &QuerySpec,
        pagination: &PaginationArgs,
        models: &ModelRegistry,
    ) -> Result<ResolvedValue> {
        let mut resolved_spec = spec.clone();
        if !resolved_spec.where_conditions.is_empty() && resolved_spec.compiled_conditions.0.is_empty()
        {
            resolve_where_conditions_into_spec(
                &mut resolved_spec,
                &WhereConditionsHandler::new(),
                self,
                models,
            )?;
        }

        if !OrderByHandler::has_relation_clauses(&resolved_spec.order_by) {
            return self.fetch_paginated(&resolved_spec, pagination).await;
        }

        let mut base_spec = resolved_spec;
        base_spec.limit = None;
        if pagination.is_zero_per_page() {
            return match pagination.pagination_type {
                PaginationType::Simple => {
                    Ok(ZeroPerPagePaginator::new(pagination.page).to_resolved_value())
                }
                PaginationType::Paginator => {
                    let total = self.fetch_count(&base_spec).await? as usize;
                    Ok(ZeroPerPageLengthAwarePaginator::new(total, pagination.page)
                        .to_paginator_value())
                }
                PaginationType::Connection => {
                    let total = self.fetch_count(&base_spec).await? as usize;
                    Ok(ZeroPerPageLengthAwarePaginator::new(total, pagination.page)
                        .to_connection_value())
                }
            };
        }

        let objects = self.query_all_with_models(&base_spec, models).await?;
        let items: Vec<ResolvedValue> = objects.into_iter().map(ResolvedValue::Object).collect();
        paginate_slice(items, pagination)
    }

    async fn fetch_first(&self, spec: &QuerySpec) -> Result<Option<Arc<dyn GraphQLObject>>> {
        if OrderByHandler::has_relation_clauses(&spec.order_by) {
            let fallback_models = ModelRegistry::from_inventory();
            return self.fetch_first_with_models(spec, &fallback_models).await;
        }
        let query = self.build_query(spec)?;
        let row: Option<M> = query
            .first()
            .await
            .map_err(|err| LighthouseError::Execution(format!("Database query failed: {err}")))?;

        Ok(row.map(|r| Arc::new(r) as Arc<dyn GraphQLObject>))
    }

    async fn fetch_first_with_models(
        &self,
        spec: &QuerySpec,
        models: &ModelRegistry,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let mut resolved_spec = spec.clone();
        if !resolved_spec.where_conditions.is_empty() && resolved_spec.compiled_conditions.0.is_empty()
        {
            resolve_where_conditions_into_spec(
                &mut resolved_spec,
                &WhereConditionsHandler::new(),
                self,
                models,
            )?;
        }

        if !OrderByHandler::has_relation_clauses(&resolved_spec.order_by) {
            return self.fetch_first(&resolved_spec).await;
        }

        let mut first_spec = resolved_spec;
        first_spec.limit = Some(1);
        Ok(self
            .query_all_with_models(&first_spec, models)
            .await?
            .into_iter()
            .next())
    }

    async fn fetch_find(
        &self,
        spec: &QuerySpec,
        fail: bool,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let mut find_spec = spec.clone();
        find_spec.limit = Some(2);
        let query = self.build_query(&find_spec)?;
        let mut rows: Vec<M> = query
            .get()
            .await
            .map_err(|err| LighthouseError::Execution(format!("Database query failed: {err}")))?;

        match rows.len() {
            0 => {
                if fail {
                    Err(LighthouseError::model_not_found(
                        M::model_name(),
                        format!("No query results for model [{}].", M::model_name()),
                    ))
                } else {
                    Ok(None)
                }
            }
            1 => Ok(Some(Arc::new(rows.remove(0)) as Arc<dyn GraphQLObject>)),
            _ => Err(LighthouseError::Execution(format!(
                "The query for @find on model [{}] returned more than one result.",
                M::model_name()
            ))),
        }
    }

    async fn fetch_count(&self, spec: &QuerySpec) -> Result<u64> {
        let query = self.build_query(spec)?;
        query
            .count()
            .await
            .map_err(|err| LighthouseError::Execution(format!("Database count failed: {err}")))
    }

    async fn fetch_aggregate(
        &self,
        function: AggregateFunction,
        column: &str,
        spec: &QuerySpec,
    ) -> Result<JsonValue> {
        let mut query = self.build_query(spec)?;
        match function {
            AggregateFunction::Count => {
                if column != "*" && !column.trim().is_empty() {
                    query = query.filter(col(column).is_not_null());
                }
                let count = query.count().await.map_err(|err| {
                    LighthouseError::Execution(format!("Database COUNT aggregate failed: {err}"))
                })?;
                Ok(JsonValue::from(count))
            }
            AggregateFunction::Sum => match query.sum::<i64>(column).await {
                Ok(val) => Ok(val.map_or(JsonValue::Null, JsonValue::from)),
                Err(_) => {
                    let sum: Option<f64> = query.sum(column).await.map_err(|err| {
                        LighthouseError::Execution(format!("Database SUM aggregate failed: {err}"))
                    })?;
                    Ok(numeric_aggregate_to_json(sum))
                }
            },
            AggregateFunction::Avg => {
                let avg: Option<f64> = query.avg(column).await.map_err(|err| {
                    LighthouseError::Execution(format!("Database AVG aggregate failed: {err}"))
                })?;
                Ok(avg.map_or(JsonValue::Null, JsonValue::from))
            }
            AggregateFunction::Min => match query.min::<i64>(column).await {
                Ok(val) => Ok(val.map_or(JsonValue::Null, JsonValue::from)),
                Err(_) => match query.min::<f64>(column).await {
                    Ok(val) => Ok(numeric_aggregate_to_json(val)),
                    Err(_) => {
                        let s: Option<String> = query.min(column).await.map_err(|err| {
                            LighthouseError::Execution(format!(
                                "Database MIN aggregate failed: {err}"
                            ))
                        })?;
                        Ok(s.map_or(JsonValue::Null, JsonValue::String))
                    }
                },
            },
            AggregateFunction::Max => match query.max::<i64>(column).await {
                Ok(val) => Ok(val.map_or(JsonValue::Null, JsonValue::from)),
                Err(_) => match query.max::<f64>(column).await {
                    Ok(val) => Ok(numeric_aggregate_to_json(val)),
                    Err(_) => {
                        let s: Option<String> = query.max(column).await.map_err(|err| {
                            LighthouseError::Execution(format!(
                                "Database MAX aggregate failed: {err}"
                            ))
                        })?;
                        Ok(s.map_or(JsonValue::Null, JsonValue::String))
                    }
                },
            },
        }
    }

    async fn find_by_column(
        &self,
        column: &str,
        value: &JsonValue,
        scope: Option<&str>,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let mut spec = QuerySpec::new().with_filter(ModelFilter::Eq {
            column: column.to_owned(),
            value: value.clone(),
        });
        if let Some(scope_name) = scope {
            spec = spec.with_scope(scope_name);
        }
        self.fetch_first(&spec).await
    }

    async fn find_by_pk_with_trashed(
        &self,
        id: &JsonValue,
        trashed: TrashedMode,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let spec = QuerySpec::new()
            .with_trashed(trashed)
            .without_all_global_scopes()
            .with_filter(ModelFilter::WhereKey { value: id.clone() });
        self.fetch_first(&spec).await
    }

    async fn insert_record(
        &self,
        values: &JsonMap<String, JsonValue>,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let pk = M::primary_key();
        let (row, _has_values) = build_write_values::<M>(values, true, true);
        let tbl = table_for_model::<M>();

        let explicit_pk = values.get(pk).filter(|v| !v.is_null()).cloned();
        let target_id = if let Some(pk_val) = explicit_pk {
            tbl.insert(row).await.map_err(|err| {
                LighthouseError::Execution(format!(
                    "Database insert failed on `{}`: {err}",
                    M::table_name()
                ))
            })?;
            pk_val
        } else {
            let inserted_id = tbl.insert_get_id(row, pk).await.map_err(|err| {
                LighthouseError::Execution(format!(
                    "Database insert failed on `{}`: {err}",
                    M::table_name()
                ))
            })?;
            JsonValue::from(inserted_id)
        };

        self.find_by_pk_with_trashed(&target_id, TrashedMode::With)
            .await?
            .ok_or_else(|| {
                LighthouseError::Execution(format!(
                    "Inserted row `{target_id}` on `{}` could not be reloaded.",
                    M::table_name()
                ))
            })
    }

    async fn update_record(
        &self,
        id: &JsonValue,
        values: &JsonMap<String, JsonValue>,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let existing = self
            .find_by_pk_with_trashed(id, TrashedMode::Without)
            .await?;
        let Some(existing_obj) = existing else {
            return Ok(None);
        };

        let (row, has_values) = build_write_values::<M>(values, false, false);
        if has_values {
            let pk = M::primary_key();
            table_for_model::<M>()
                .filter(col(pk).eq(json_to_db_value(id)))
                .update(row)
                .await
                .map_err(|err| {
                    LighthouseError::Execution(format!(
                        "Database update failed on `{}`: {err}",
                        M::table_name()
                    ))
                })?;
        }

        let reloaded = self
            .find_by_pk_with_trashed(id, TrashedMode::Without)
            .await?;
        Ok(reloaded.or(Some(existing_obj)))
    }

    async fn upsert_record(
        &self,
        values: &JsonMap<String, JsonValue>,
        unique_by: Option<&[String]>,
    ) -> Result<Arc<dyn GraphQLObject>> {
        let pk = M::primary_key();

        let existing = if let Some(cols) = unique_by
            && !cols.is_empty()
        {
            let mut spec = QuerySpec::new()
                .with_trashed(TrashedMode::Without)
                .without_all_global_scopes();
            let mut has_all_keys = true;
            for col_name in cols {
                if let Some(v) = values.get(col_name).filter(|v| !v.is_null()) {
                    spec = spec.with_filter(ModelFilter::Eq {
                        column: col_name.clone(),
                        value: v.clone(),
                    });
                } else {
                    has_all_keys = false;
                    break;
                }
            }
            if has_all_keys {
                self.fetch_first(&spec).await?
            } else {
                None
            }
        } else if let Some(pk_val) = values.get(pk).filter(|v| !v.is_null()) {
            self.find_by_pk_with_trashed(pk_val, TrashedMode::Without)
                .await?
        } else {
            None
        };

        if let Some(found) = existing {
            let existing_id = match found.resolve_field(pk)? {
                Some(ResolvedValue::Scalar(v)) => v,
                _ => values.get(pk).cloned().unwrap_or(JsonValue::Null),
            };
            if let Some(updated) = self.update_record(&existing_id, values).await? {
                return Ok(updated);
            }
        }

        self.insert_record(values).await
    }

    async fn delete_record(
        &self,
        id: &JsonValue,
        force: bool,
    ) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let pk = M::primary_key();

        if !force
            && let Some(deleted_col) = M::soft_delete_column()
        {
            let existing = self
                .find_by_pk_with_trashed(id, TrashedMode::Without)
                .await?;
            if existing.is_none() {
                return Ok(None);
            }

            let now_str = current_timestamp_string();
            let mut row = DbValues::new().set(deleted_col, DbValue::Text(Some(now_str.clone().into())));
            if M::has_timestamps() {
                let updated_col = M::META
                    .updated_at
                    .as_ref()
                    .map_or("updated_at", |s| s.name);
                if has_model_column::<M>(updated_col) {
                    row = row.set(updated_col, DbValue::Text(Some(now_str.into())));
                }
            }

            table_for_model::<M>()
                .filter(col(pk).eq(json_to_db_value(id)))
                .update(row)
                .await
                .map_err(|err| {
                    LighthouseError::Execution(format!(
                        "Database soft-delete failed on `{}`: {err}",
                        M::table_name()
                    ))
                })?;

            return self.find_by_pk_with_trashed(id, TrashedMode::With).await;
        }

        let existing = self.find_by_pk_with_trashed(id, TrashedMode::With).await?;
        let Some(deleted_obj) = existing else {
            return Ok(None);
        };

        table_for_model::<M>()
            .filter(col(pk).eq(json_to_db_value(id)))
            .delete()
            .await
            .map_err(|err| {
                LighthouseError::Execution(format!(
                    "Database delete failed on `{}`: {err}",
                    M::table_name()
                ))
            })?;

        Ok(Some(deleted_obj))
    }

    async fn restore_record(&self, id: &JsonValue) -> Result<Option<Arc<dyn GraphQLObject>>> {
        let Some(deleted_col) = M::soft_delete_column() else {
            return Err(LighthouseError::directive(format!(
                "Model `{}` does not support soft deletes (`@restore`).",
                M::model_name()
            )));
        };

        let existing = self.find_by_pk_with_trashed(id, TrashedMode::With).await?;
        if existing.is_none() {
            return Ok(None);
        }

        let mut row = DbValues::new().set(deleted_col, DbValue::Text(None));
        if M::has_timestamps() {
            let updated_col = M::META
                .updated_at
                .as_ref()
                .map_or("updated_at", |s| s.name);
            if has_model_column::<M>(updated_col) {
                row = row.set(
                    updated_col,
                    DbValue::Text(Some(current_timestamp_string().into())),
                );
            }
        }

        let pk = M::primary_key();
        table_for_model::<M>()
            .filter(col(pk).eq(json_to_db_value(id)))
            .update(row)
            .await
            .map_err(|err| {
                LighthouseError::Execution(format!(
                    "Database restore failed on `{}`: {err}",
                    M::table_name()
                ))
            })?;

        self.find_by_pk_with_trashed(id, TrashedMode::Without).await
    }
}

fn table_for_model<M: GraphQLModel>() -> Builder {
    let builder = table(M::table_name());
    if let Some(conn) = M::connection_name() {
        builder.connection(conn)
    } else {
        builder
    }
}

fn has_model_column<M: GraphQLModel>(col_name: &str) -> bool {
    M::META.columns.iter().any(|c| c.name == col_name)
}

fn current_timestamp_string() -> String {
    if Context::current().is_some() {
        laravel::now().timestamp().to_string()
    } else {
        laravel::time::Timestamp::now().to_string()
    }
}

fn build_write_values<M: GraphQLModel>(
    values: &JsonMap<String, JsonValue>,
    include_pk: bool,
    is_insert: bool,
) -> (DbValues, bool) {
    let pk = M::primary_key();
    let mut row = DbValues::new();
    let mut has_values = false;

    for col_meta in M::META.columns {
        if !include_pk && col_meta.name == pk {
            continue;
        }
        let val = values
            .get(col_meta.name)
            .or_else(|| values.get(col_meta.field));
        if let Some(v) = val {
            if include_pk && col_meta.name == pk && v.is_null() {
                continue;
            }
            row = row.set(col_meta.name, json_to_db_value(v));
            has_values = true;
        }
    }

    if M::has_timestamps() {
        let now_str = current_timestamp_string();
        if is_insert {
            let created_col = M::META
                .created_at
                .as_ref()
                .map_or("created_at", |s| s.name);
            if has_model_column::<M>(created_col) && !values.contains_key(created_col) {
                row = row.set(created_col, DbValue::Text(Some(now_str.clone().into())));
                has_values = true;
            }
        }
        let updated_col = M::META
            .updated_at
            .as_ref()
            .map_or("updated_at", |s| s.name);
        if has_model_column::<M>(updated_col) && !values.contains_key(updated_col) {
            row = row.set(updated_col, DbValue::Text(Some(now_str.into())));
            has_values = true;
        }
    }

    (row, has_values)
}

fn numeric_aggregate_to_json(value: Option<f64>) -> JsonValue {
    match value {
        None => JsonValue::Null,
        Some(v) => {
            if v.is_finite()
                && v.fract() == 0.0
                && v >= (i64::MIN as f64)
                && v <= (i64::MAX as f64)
            {
                JsonValue::from(v as i64)
            } else {
                JsonValue::from(v)
            }
        }
    }
}

/// Concrete wrapper stored inside [`crate::provider::ComponentEntry::metadata`]
/// so `LighthouseRegistry` can hold type-erased ORM adapters without `orm` coupling
/// into `provider.rs`.
#[derive(Clone, Debug)]
pub struct ErasedModelHandle(pub Arc<dyn ErasedModel>);

impl ErasedModelHandle {
    /// Constructs an [`ErasedModelHandle`] for a [`GraphQLModel`] type `M`.
    #[must_use]
    pub fn of<M: GraphQLModel>() -> Self {
        Self(Arc::new(ModelAdapter::<M>::new()))
    }
}

/// Registry mapping exact Rust/SDL model names to [`ErasedModel`] adapters,
/// polymorphic morph aliases, and custom `@paginate(builder: "...")` builders.
#[derive(Clone, Default)]
pub struct ModelRegistry {
    models: BTreeMap<String, Arc<dyn ErasedModel>>,
    morph_map: BTreeMap<String, String>,
    paginated_builders: BTreeMap<String, PaginatedBuilderFn>,
}

impl fmt::Debug for ModelRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelRegistry")
            .field("models", &self.models.keys().collect::<Vec<_>>())
            .field("morph_map", &self.morph_map)
            .field(
                "paginated_builders",
                &self.paginated_builders.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl ModelRegistry {
    /// Creates an empty [`ModelRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`ModelRegistry`] populated with all `#[lighthouse::model]` types
    /// discovered via `inventory` (along with their `inventory`-discovered scopes,
    /// global scopes, builders, and default morph aliases).
    #[must_use]
    pub fn from_inventory() -> Self {
        let mut out = Self::new();
        for entry in inventory::iter::<crate::provider::ModelRegistration>() {
            if let Some(meta) = (entry.metadata)()
                && let Some(handle) = meta.downcast_ref::<ErasedModelHandle>()
            {
                out.insert_model_and_default_morphs(entry.name.to_owned(), Arc::clone(&handle.0));
            }
        }
        out
    }

    /// Extracts all ORM-backed models from a [`crate::provider::LighthouseRegistry`] and
    /// merges explicitly registered scopes, global scopes, custom `@builder` callbacks,
    /// relations, morph aliases, and custom `@paginate(builder: "...")` callbacks.
    #[must_use]
    pub fn from_lighthouse_registry(registry: &crate::provider::LighthouseRegistry) -> Self {
        let mut out = Self::new();
        for (name, entry) in &registry.models {
            if let Some(meta) = &entry.metadata
                && let Some(handle) = meta.downcast_ref::<ErasedModelHandle>()
            {
                let mut adapter = Arc::clone(&handle.0);
                let extra_scopes = registry
                    .model_scopes
                    .get(name)
                    .cloned()
                    .unwrap_or_default();
                let extra_global_scopes = registry
                    .model_global_scopes
                    .get(name)
                    .cloned()
                    .unwrap_or_default();
                let extra_builders = registry
                    .model_builders
                    .get(name)
                    .cloned()
                    .unwrap_or_default();
                if !extra_scopes.is_empty()
                    || !extra_global_scopes.is_empty()
                    || !extra_builders.is_empty()
                {
                    adapter = adapter.with_extensions(
                        extra_scopes,
                        extra_global_scopes,
                        extra_builders,
                    );
                }
                if let Some(extra_relations) = registry.model_relations.get(name)
                    && !extra_relations.is_empty()
                {
                    adapter = adapter.with_relations(extra_relations.clone());
                }
                out.insert_model_and_default_morphs(name.clone(), adapter);
            }
        }
        for (alias, model_name) in &registry.morph_map {
            out.morph_map.insert(alias.clone(), model_name.clone());
        }
        for (name, builder) in &registry.paginated_builders {
            out.paginated_builders
                .insert(name.clone(), Arc::clone(builder));
        }
        out
    }

    fn insert_model_and_default_morphs(&mut self, name: String, adapter: Arc<dyn ErasedModel>) {
        self.morph_map
            .entry(adapter.morph_name().to_owned())
            .or_insert_with(|| name.clone());
        self.morph_map
            .entry(name.clone())
            .or_insert_with(|| name.clone());
        self.morph_map
            .entry(adapter.table_name().to_owned())
            .or_insert_with(|| name.clone());
        self.models.insert(name, adapter);
    }

    /// Explicitly registers (or overrides) a [`GraphQLModel`] type `M`.
    pub fn register<M: GraphQLModel>(&mut self) {
        let adapter: Arc<dyn ErasedModel> = Arc::new(ModelAdapter::<M>::new());
        self.insert_model_and_default_morphs(adapter.model_name().to_owned(), adapter);
    }

    /// Explicitly registers a custom [`ErasedModel`] adapter (e.g. with explicit scopes/builders/relations).
    pub fn register_adapter(&mut self, adapter: Arc<dyn ErasedModel>) {
        self.insert_model_and_default_morphs(adapter.model_name().to_owned(), adapter);
    }

    /// Registers an explicit polymorphic morph alias (e.g. `"post"` -> `"Post"`).
    pub fn register_morph(&mut self, morph_alias: impl Into<String>, model_name: impl Into<String>) {
        self.morph_map.insert(morph_alias.into(), model_name.into());
    }

    /// Resolves a polymorphic `morph_type` string to its registered [`ErasedModel`].
    #[must_use]
    pub fn resolve_morph(&self, morph_type: &str) -> Option<&Arc<dyn ErasedModel>> {
        if let Some(mapped) = self.morph_map.get(morph_type)
            && let Some(model) = self.models.get(mapped)
        {
            return Some(model);
        }
        self.models.get(morph_type)
    }

    /// Registers a custom `@paginate(builder: "...")` callback.
    pub fn register_paginated_builder(
        &mut self,
        name: impl Into<String>,
        builder: PaginatedBuilderFn,
    ) {
        self.paginated_builders.insert(name.into(), builder);
    }

    /// Looks up a registered custom `@paginate(builder: "...")` callback.
    #[must_use]
    pub fn paginated_builder(&self, name: &str) -> Option<&PaginatedBuilderFn> {
        self.paginated_builders.get(name)
    }

    /// Looks up a registered model by its exact name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<dyn ErasedModel>> {
        self.models.get(name)
    }

    /// Returns `true` if a model with the given exact name is registered.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.models.contains_key(name)
    }

    /// Returns the number of registered models.
    #[must_use]
    pub fn len(&self) -> usize {
        self.models.len()
    }

    /// Returns `true` if no models are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// Returns all registered model names.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.models.keys().map(String::as_str).collect()
    }
}

/// Resolves a model column by its **exact Rust field name** (`Field::field`)
/// using `M::META.columns` without reflection or implicit case conversion.
pub fn resolve_model_column<M: Model>(model: &M, field_name: &str) -> Result<Option<ResolvedValue>> {
    for column in M::META.columns {
        if column.field == field_name {
            let db_val = (column.value)(model);
            return db_value_to_resolved(&db_val).map(Some);
        }
    }
    Ok(None)
}

/// Converts a [`laravel::db::Value`] into a [`ResolvedValue`].
pub fn db_value_to_resolved(value: &DbValue<'_>) -> Result<ResolvedValue> {
    let json = match value {
        DbValue::Boolean(v) => serde_json::to_value(v)?,
        DbValue::SmallInteger(v) => serde_json::to_value(v)?,
        DbValue::Integer(v) => serde_json::to_value(v)?,
        DbValue::BigInteger(v) => serde_json::to_value(v)?,
        DbValue::UnsignedInteger(v) => serde_json::to_value(v)?,
        DbValue::Real(v) => serde_json::to_value(v)?,
        DbValue::Double(v) => serde_json::to_value(v)?,
        DbValue::Text(v) => serde_json::to_value(v)?,
        DbValue::Binary(v) => serde_json::to_value(v)?,
        DbValue::Date(v) => serde_json::to_value(v)?,
        DbValue::Time(v) => serde_json::to_value(v)?,
        DbValue::DateTime(v) => serde_json::to_value(v)?,
        DbValue::Timestamp(v) => serde_json::to_value(v)?,
        DbValue::Decimal(None) | DbValue::Json(None) => JsonValue::Null,
        DbValue::Decimal(Some(d)) => JsonValue::String(d.to_string()),
        DbValue::Json(Some(encoded)) => serde_json::to_value(encoded)?,
        DbValue::Uuid(v) => serde_json::to_value(v)?,
        DbValue::Ulid(v) => serde_json::to_value(v)?,
        DbValue::Vector(v) => serde_json::to_value(v)?,
        _ => JsonValue::Null,
    };
    Ok(ResolvedValue::from_json(json))
}
