#![forbid(unsafe_code)]
//! `meridias-beacon` (`meridias_beacon`) — an SDL-first GraphQL server framework for
//! [Laravel Rust](https://crates.io/crates/laravel-rust) (`laravel-rust = "0.3.0"`),
//! inspired by [`nuwave/lighthouse`](https://github.com/nuwave/lighthouse).
//!
//! Write your GraphQL API in `.graphql` Schema Definition Language (SDL) files annotated
//! with built-in directives (`@all`, `@find`, `@paginate`, `@create`, `@guard`, `@can*`,
//! `@rules`, `@whereConditions`, `@orderBy`, `@subscription`, and more), pair them with
//! zero-ceremony procedural macros (`#[model]`, `#[policy]`, `#[resolver]`, `#[directive]`,
//! `#[scalar]`, `#[enum_type]`, `#[validator]`, `#[scope]`, `#[subscription]`,
//! `include_schema!`), and mount [`MeridiasBeaconServiceProvider`] on `laravel::Application`.
//!
//! # Quickstart
//!
//! ```rust
//! use meridias_beacon::config::{PaginationConfig, SecurityConfig};
//! use meridias_beacon::prelude::*;
//!
//! let provider = MeridiasBeaconServiceProvider::new()
//!     .schema_sdl("type Query { hello(name: String = \"world\"): String! }")
//!     .pagination(PaginationConfig {
//!         default_count: Some(15),
//!         max_count: Some(100),
//!         ..Default::default()
//!     })
//!     .security(SecurityConfig {
//!         max_query_complexity: 250,
//!         max_query_depth: 10,
//!         ..Default::default()
//!     })
//!     .register_resolver("Query.hello", |args| async move {
//!         let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("world");
//!         Ok(serde_json::json!(format!("Hello, {name}!")))
//!     });
//!
//! // Register `provider` inside `laravel::Application::configure().with_providers(...)`.
//! let _ = provider;
//! ```
//!
//! For everyday imports without shadowing `std::result::Result`, use [`prelude`].
//! For integration tests, use [`testing::prelude`].
//!
//! # Cargo Feature Flags
//!
//! `meridias-beacon` enables `database` by default. For application crates, disable default
//! features and enable only what you use (always pairing `database`, `search`, or `full` with
//! at least one concrete database driver feature):
//!
//! - `database`, `database-sqlite`, `database-postgres`, `database-mysql` — ORM models,
//!   queries, anti-N+1 batch-loaded relations, pagination, nested mutations, and soft deletes.
//! - `subscriptions` — `@subscription`, `@broadcast`, Reverb/Pusher/Echo SSE/Log drivers,
//!   and `/graphql/subscriptions/*` routes.
//! - `redis` — Live `laravel::redis` persistence for `RedisSubscriptionStorage`.
//! - `federation` — Apollo Federation v1/v2 (`_service`, `_entities`, `BatchedEntityResolver`).
//! - `defer` — `@defer` incremental delivery over `multipart/mixed`.
//! - `async-mutations` — `@async` queued mutations (`AsyncMutationQueue`).
//! - `tracing` / `opentelemetry` — `@tracing`, `ApolloTracing`, `FederatedTracing` (`ftv1`),
//!   native `::tracing` spans, and `OpenTelemetryBridge`.
//! - `search` — `@search`, `@scoutBuilder`, and `LaravelSearchableAdapter`.
//! - `feature-flags` — `@feature` schema visibility and runtime gating.
//! - `global-id` — Relay `@globalId`, `@node`, `Base64GlobalId`, and `Query.node`.
//! - `full` — Enables all non-driver features above.
//!
//! # Key Modules
//!
//! - [`provider`] — [`MeridiasBeaconServiceProvider`], fluent registrations, and `inventory` discovery.
//! - [`config`] — [`MeridiasBeaconConfig`] typed configuration (`BEACON_*` env overrides and [`MeridiasBeaconConfig::production`]).
//! - [`schema`] & [`ast`] — SDL stitching (`#import`), `DocumentAST`, validation, printing, and `ASTCache`.
//! - [`execution`] & [`http`] — Query executor, `GraphQLContext`, error pipeline, controller, and middleware.
//! - [`auth`], [`validation`], [`cache`], [`cache_control`] — Guards, policies, validation rules, rate limiting, and caching.
//! - [`console`] — All 16 `meridias:*` Artisan console commands.
//! - [`testing`] — In-process HTTP GraphQL helpers, assertions, inline schemas, and `@mock` resolvers.
//! - [`error`] & [`events`] — [`MeridiasBeaconError`], [`ClientSafe`], and [`LifecycleEventBus`].

pub mod ast;
#[cfg(feature = "async-mutations")]
pub mod async_mutations;
pub mod auth;
pub mod cache;
pub mod cache_control;
pub mod config;
pub mod console;
#[cfg(feature = "defer")]
pub mod defer;
pub mod directives;
pub mod error;
pub mod events;
pub mod execution;
#[cfg(feature = "feature-flags")]
pub mod feature_flags;
#[cfg(feature = "federation")]
pub mod federation;
#[cfg(feature = "global-id")]
pub mod global_id;
pub mod http;
pub mod order_by;
#[cfg(feature = "database")]
pub mod orm;
pub mod pagination;
pub mod prelude;
pub mod provider;
pub mod scalars;
pub mod schema;
#[cfg(feature = "search")]
pub mod search;
pub mod select;
#[cfg(feature = "subscriptions")]
pub mod subscriptions;
pub mod testing;
#[cfg(feature = "tracing")]
pub mod tracing;
pub mod validation;
pub mod where_conditions;

#[doc(hidden)]
pub use async_trait as __async_trait;
#[doc(hidden)]
pub use inventory as __inventory;

/// Default embedded GraphQL schema containing Lighthouse's built-in scalars,
/// enums, and core directive definitions.
pub const DEFAULT_SCHEMA: &str = include_str!("../resources/default-schema.graphql");

pub use ast::{ASTBuilder, ASTCache, ASTHelper, CachedAST, DocumentAST};
#[cfg(feature = "async-mutations")]
pub use async_mutations::{
    ASYNC_DIRECTIVE_SDL, AsyncDirective, AsyncDispatchMode, AsyncMutation, AsyncMutationExecutorFn,
    AsyncMutationQueue, AsyncMutationRecord, AsyncRoot, BoxAsyncMutationFuture,
};
pub use auth::{
    AuthDirective, AuthGuard, AuthenticatedUser, AuthenticationErrorHandler,
    AuthorizationErrorHandler, CanDirective, CanFindDirective, CanModelDirective,
    CanQueryDirective, CanResolvedDirective, CanRootDirective, ContextAuthGuard, FnAuthGuard,
    GateCallback, GraphQLPolicy, GuardDirective, GuardRegistry, PolicyContext, PolicyRegistry,
    QueryAuthorization, QueryPolicyCallback, WhereAuthDirective, access_to_result, box_policy,
    build_policy_args, unbox_policy,
};
pub use cache::{
    CACHE_DIRECTIVE_SDL, CACHE_KEY_DIRECTIVE_SDL, CLEAR_CACHE_DIRECTIVE_SDL, CacheClearIdSource,
    CacheDirective, CacheFallbackMode, CacheKeyAndTags, CacheKeyAndTagsGenerator, CacheKeyDirective,
    CacheKeyParams, ClearCacheDirective, QueryCache, extract_parent_cache_key,
    find_cache_key_field,
};
pub use cache_control::{
    CACHE_CONTROL_DIRECTIVE_SDL, CacheControl, CacheControlDirective, CacheControlScope,
};
pub use config::MeridiasBeaconConfig;
pub use console::{
    CacheCommand, ClearCacheCommand, ClearQueryCacheCommand, ClearSchemaCacheCommand,
    DirectiveCommand, DirectiveGenerator, FieldCommand, FieldGenerator, FieldGeneratorCommand,
    GeneratedFile, GeneratorOptions, IdeHelperCommand, InterfaceCommand, InterfaceGenerator,
    MERIDIAS_BEACON_CONSOLE_COMMANDS, MeridiasBeaconGeneratorCommand, MutationCommand, MutationGenerator,
    PrintSchemaCommand, QueryCommand, QueryGenerator, ScalarCommand, ScalarGenerator,
    SubscriptionCommand, SubscriptionGenerator, UnionCommand, UnionGenerator,
    ValidateSchemaCommand, ValidatorCommand, ValidatorGenerator, all_console_commands,
    register_console_commands,
};
#[cfg(feature = "defer")]
pub use defer::{
    BoxDeferredFuture, CanStreamResponse, DEFER_DIRECTIVE_SDL, Defer, DeferrableDirective,
    DeferredResolution, DeferredTask, IncrementalChunk, IncrementalPayload, MULTIPART_BOUNDARY,
    MULTIPART_CONTENT_TYPE, MemoryStream, ResponseStream, ResponseStreamReceiver,
};
pub use directives::{
    Directive, FieldMiddleware, FieldResolver, FieldValue, MockDirective, MockResolverService,
    NextField, SoftDeletesDirective, SoftDeletesManipulator, TrashedDirective, TrashedMode,
    VOID_DIRECTIVE_SDL, VOID_ENUM_NAME, VOID_ENUM_SDL, VOID_ENUM_VALUE, VoidDirective,
    VoidManipulator,
};
pub use error::{ClientSafe, MeridiasBeaconError, Result};
pub use events::{LifecycleEvent, LifecycleEventBus};
#[cfg(feature = "feature-flags")]
pub use feature_flags::{
    BoxFeatureFuture, FEATURE_DIRECTIVE_SDL, FeatureDirective, FeatureFlagCallback,
    FeatureFlagRegistry, FeatureVisibility,
};
#[cfg(feature = "federation")]
pub use federation::{
    ASTManipulator, AUTHENTICATED_DIRECTIVE_SDL, AuthenticatedDirective, BatchedEntityResolver,
    BatchedEntityResolverFn, BoxBatchedEntityFuture, BoxEntityFuture, CACHE_TAG_DIRECTIVE_SDL,
    COMPOSE_DIRECTIVE_SDL, CONTEXT_DIRECTIVE_SDL, COST_DIRECTIVE_SDL, CacheTagDirective,
    ComposeDirective, ContextDirective, CostDirective, EXTENDS_DIRECTIVE_SDL,
    EXTERNAL_DIRECTIVE_SDL, EntityKey, EntityResolver, EntityResolverProvider, ExtendsDirective,
    ExternalDirective, FEDERATION_DIRECTIVE_NAMES, FEDERATION_V1_DIRECTIVE_NAMES,
    FEDERATION_V2_DIRECTIVE_NAMES, FEDERATION_V2_ONLY_DIRECTIVE_NAMES, FROM_CONTEXT_DIRECTIVE_SDL,
    FederationHelper, FederationPrintOptions, FederationPrinter, FederationSchemaValidator,
    FederationVersion, FieldSelection, FieldSet, FromContextDirective, INACCESSIBLE_DIRECTIVE_SDL,
    INTERFACE_OBJECT_DIRECTIVE_SDL, InaccessibleDirective, InterfaceObjectDirective,
    KEY_DIRECTIVE_SDL, KeyDirective, LINK_DIRECTIVE_SDL, LIST_SIZE_DIRECTIVE_SDL, LinkDirective,
    LinkImport, LinkPurpose, ListSizeDirective, OVERRIDE_DIRECTIVE_SDL, OverrideDirective,
    POLICY_DIRECTIVE_SDL, PROVIDES_DIRECTIVE_SDL, PolicyDirective, ProvidesDirective,
    REQUIRES_DIRECTIVE_SDL, REQUIRES_SCOPES_DIRECTIVE_SDL, RequiresDirective,
    RequiresScopesDirective, SHAREABLE_DIRECTIVE_SDL, ShareableDirective, SingleEntityResolverFn,
    TAG_DIRECTIVE_SDL, TagDirective, all_federation_directives, all_federation_v2_directives,
    is_federation_directive, is_federation_v2_directive,
};
#[cfg(feature = "global-id")]
pub use global_id::{
    Base64GlobalId, BoxNodeFuture, GLOBAL_ID_DIRECTIVE_SDL, GlobalId, GlobalIdDecodeMode,
    GlobalIdDirective, NODE_DIRECTIVE_SDL, NodeDirective, NodeManipulator, NodeRegistry,
    NodeResolverFn,
};
pub use meridias_beacon_macros::{
    directive, enum_type, include_schema, model, policy, resolver, scalar, scope, scopes,
    subscription, validator,
};
pub use order_by::{
    OrderByAggregate, OrderByClause, OrderByDirectiveConfig, OrderByHandler, OrderByManipulator,
    OrderByMetadata, OrderByRelationConfig, OrderByRelationMetadata, SortDirection,
};
#[cfg(feature = "database")]
pub use orm::{
    AggregateFunction, AggregateModelsLoader, AnnotatedObject, BatchKey, BatchLoaderRegistry,
    BindDefinition, BindDirective, BuilderInvocation, ColumnDescriptor, CountModelsLoader,
    DelegatesPreSaveArguments, ErasedModel, ExistenceAction, ForceDeleteDirective, GraphQLModel,
    LoadedRelation, ManyModelMutationDirective, ManyMutationKind, ModelAdapter, ModelBinding,
    ModelFilter, ModelRegistry, ModelsLoader, ModifyModelExistenceDirective, NestedBelongsTo,
    NestedManyToMany, NestedMorphTo, NestedOneToMany, NestedOneToOne, PaginatedModelsLoader,
    PendingBinding, PivotObject, QueryCounter, QuerySpec, RelationBatchLoader, RelationDescriptor,
    RelationKind, RelationSpec, ResolveNested, RestoreDirective, SaveModel, ScopeInvocation,
    SimpleModelsLoader, TransactionalMutations, UpdateModel, UpsertModel, decode_global_id,
    encode_global_id,
};
pub use pagination::{
    ConnectionField, Cursor, PageInfo, PaginationArgs, PaginationManipulator, PaginationType,
    PaginationWindow, PaginatorField, PaginatorInfo, SimplePaginatorField, SimplePaginatorInfo,
    ZeroPerPageLengthAwarePaginator, ZeroPerPagePaginator, paginate_slice,
};
pub use provider::{MeridiasBeaconRegistry, MeridiasBeaconServiceProvider};
pub use scalars::{
    Date, DateFormat, DateScalar, DateTime, DateTimeTz, DateTimeUtc, EnumRegistry, GraphQLEnum,
    GraphQLScalar, LaravelEnumType, MixedScalar, ScalarRegistry, Upload, UploadedFile,
};
pub use schema::{
    DirectiveLocator, RootType, SchemaBuilder, SchemaPrinter, SchemaSourceProvider,
    SchemaStitcher, SchemaValidator, TypeRegistry,
};
#[cfg(feature = "search")]
pub use search::{
    FnScoutEnhancer, InMemorySearchEngine, LaravelSearchableAdapter, SCOUT_BUILDER_DIRECTIVE_SDL,
    SEARCH_DIRECTIVE_SDL, ScoutBuilderDirective, ScoutEnhancer, SearchDirective,
    SearchEngineAdapter, SearchFilter, SearchFilterOperator, SearchHits, SearchQuery,
    SearchRegistry, SearchSort,
};
pub use select::{SELECT_DIRECTIVE_SDL, SelectColumns, SelectDirective, SelectValidator};
#[cfg(feature = "subscriptions")]
pub use subscriptions::{
    BROADCAST_DIRECTIVE_SDL, BroadcastDirective, BroadcastDriverManager, BroadcastExecutionFn,
    BroadcastJobQueue, BroadcastRecord, BroadcastSubscriptionJob, CacheSubscriptionStorage,
    ChannelAuthRequest, DefaultSubscriptionExceptionHandler, EchoBroadcaster, GraphQLSubscription,
    MERIDIAS_BEACON_SUBSCRIPTION_EVENT, LogBroadcaster, NotFoundSubscription, PusherBroadcaster,
    RedisSubscriptionStorage, RegisteredSubscription, ReverbBroadcaster, SseEvent, Subscriber,
    SubscriberBatchIterator, SubscriptionAuthorizer, SubscriptionBroadcaster,
    SubscriptionController, SubscriptionDirective, SubscriptionExceptionHandler, SubscriptionGuard,
    SubscriptionRegistry, SubscriptionResolverProvider, SubscriptionRouter, SubscriptionService,
    SubscriptionStorage, SUBSCRIPTION_DIRECTIVE_SDL, box_subscription,
    build_subscription_extensions, unbox_subscription,
};
#[cfg(feature = "opentelemetry")]
pub use tracing::{OpenTelemetryBridge, OpenTelemetryGraphQLConfig};
#[cfg(feature = "tracing")]
pub use tracing::{
    ApolloTracing, DecodedFtv1Node, DecodedFtv1Trace, FEDERATED_TRACING_HEADER,
    FEDERATED_TRACING_HEADER_VALUE, FederatedTracing, PhaseSpanRecord, ResolverSpanGuard,
    ResolverSpanRecord, TRACING_DIRECTIVE_SDL, TraceCollector, TraceSnapshot, TracingDirective,
    TracingDriver, TracingUtilities, build_span_attributes, decode_ftv1_trace, field_span,
    operation_span, record_span_error, tracing_driver_from_config,
};
pub use validation::{
    ArgumentSetValidation, ArgumentValidation, AsyncValidationRule,
    CacheableValidationRulesProvider, ComplexityDirective, DisableIntrospectionRule,
    LaravelRuleAdapter, MaxQueryComplexityRule, MaxQueryDepthRule,
    ProvidesCacheableValidationRules, ProvidesValidationRules, QueryValidationContext,
    QueryValidationRule, RateLimitException, RateLimiterConfig, RateLimiterFn, RateLimiterRegistry,
    RegisteredValidator, RulesDirective, RulesForArrayDirective, RulesGatherer, ThrottleContext,
    ThrottleDecision, ThrottleDirective, ValidateDirective, ValidationEngine,
    ValidationErrorHandler, ValidationRulesProvider, Validator, ValidatorDirective,
    ValidatorRegistry, WithReferenceRule,
};
pub use where_conditions::{
    HasCondition, Operator, SQLOperator, WhereConditionNode, WhereConditionsDirective,
    WhereConditionsDirectiveConfig, WhereConditionsHandler, WhereConditionsHandlerCallback,
    WhereConditionsManipulator, WhereDoesntHaveConditionsDirective,
    WhereDoesntHaveConditionsManipulator, WhereHasConditionsDirective,
    WhereHasConditionsManipulator,
};

