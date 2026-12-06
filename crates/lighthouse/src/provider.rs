//! Laravel service provider, fluent registration builder, and `inventory` auto-discovery.

use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;
use serde_json::Value;

#[cfg(feature = "async-mutations")]
use crate::async_mutations::AsyncMutationQueue;
use crate::auth::{
    AuthGuard, AuthenticatedUser, BoxAccessFuture, BoxGuardFuture, BoxQueryAuthFuture,
    FnAuthGuard, GateCallback, GraphQLPolicy, QueryPolicyCallback,
};
use crate::cache::{CacheKeyAndTags, CacheKeyAndTagsGenerator, QueryCache};
use crate::config::{
    FederationConfig, LighthouseConfig, OrderByConfig, PaginationConfig, SecurityConfig,
    SubscriptionsConfig, TracingConfig, WhereConditionsConfig,
};
#[cfg(feature = "feature-flags")]
use crate::feature_flags::FeatureFlagRegistry;
#[cfg(feature = "federation")]
use crate::federation::{BatchedEntityResolver, EntityResolver, EntityResolverProvider};
#[cfg(feature = "global-id")]
use crate::global_id::{Base64GlobalId, GlobalId, NodeRegistry, NodeResolverFn};
#[cfg(feature = "search")]
use crate::search::{ScoutEnhancer, SearchEngineAdapter, SearchQuery, SearchRegistry};
#[cfg(feature = "subscriptions")]
use crate::subscriptions::{
    GraphQLSubscription, RegisteredSubscription, SubscriptionBroadcaster, SubscriptionStorage,
};
#[cfg(feature = "tracing")]
use crate::tracing::TracingDriver;
use crate::directives::{
    ComplexityResolverDirective, FieldMiddleware, MockResolverService, TypeResolver,
};
use crate::error::Result;
use crate::events::LifecycleEventBus;
use crate::execution::{ErrorHandler, ResolvedValue};
use crate::scalars::{EnumRegistration, GraphQLEnum, GraphQLScalar};
use crate::validation::{
    AsyncValidationRule, QueryValidationRule, RateLimiterConfig, RateLimiterRegistry,
    RegisteredValidator, ThrottleContext, Validator,
};
use crate::where_conditions::{
    Operator, WhereConditionNode, WhereConditionsDirectiveConfig, WhereConditionsHandlerCallback,
};

/// Boxed future returned by registered `@event` dispatchers.
pub type BoxEventFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

/// Type-erased `@event` dispatcher callback receiving `(resolved_value, field_args)`.
pub type EventDispatcherFn =
    Arc<dyn Fn(ResolvedValue, Value) -> BoxEventFuture<'static> + Send + Sync + 'static>;

/// Boxed future returned by registered GraphQL resolver callbacks.
pub type BoxResolverFuture<'a> = Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>>;

/// Type-erased resolver callback stored in [`LighthouseRegistry`].
pub type ResolverCallback =
    Arc<dyn Fn(Value) -> BoxResolverFuture<'static> + Send + Sync + 'static>;

/// Trait for models that can be registered explicitly on [`LighthouseServiceProvider`].
///
/// Typically implemented automatically by `#[lighthouse::model]`.
pub trait RegisteredModel: Send + Sync + 'static {
    /// Exact GraphQL/Rust model name.
    fn model_name() -> &'static str;

    /// Optional type-erased model metadata descriptor (for ORM adapters).
    fn model_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Trait for authorization policies that can be registered explicitly on [`LighthouseServiceProvider`].
///
/// Typically implemented automatically by `#[lighthouse::policy]`.
pub trait RegisteredPolicy: Send + Sync + 'static {
    /// Exact policy name (e.g. `"PostPolicy"` or `"Post"`).
    fn policy_name() -> &'static str;

    /// Optional type-erased policy descriptor.
    fn policy_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Trait for custom SDL directives that can be registered explicitly on [`LighthouseServiceProvider`].
///
/// Typically implemented automatically by `#[lighthouse::directive]`.
pub trait RegisteredDirective: Send + Sync + 'static {
    /// Exact directive name without leading `@`.
    fn directive_name() -> &'static str;

    /// Optional type-erased directive factory/instance.
    fn directive_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Trait for custom GraphQL scalars that can be registered explicitly on [`LighthouseServiceProvider`].
///
/// Typically implemented automatically by `#[lighthouse::scalar]`.
pub trait RegisteredScalar: Send + Sync + 'static {
    /// Exact scalar type name in SDL.
    fn scalar_name() -> &'static str;

    /// Optional type-erased scalar implementation.
    fn scalar_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Auto-discovered model entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct ModelRegistration {
    /// Exact model name.
    pub name: &'static str,
    /// Factory producing optional type-erased ORM metadata.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for ModelRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ModelRegistration);

/// Auto-discovered policy entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct PolicyRegistration {
    /// Exact policy name.
    pub name: &'static str,
    /// Factory producing optional type-erased policy metadata.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for PolicyRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PolicyRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(PolicyRegistration);

/// Auto-discovered directive entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct DirectiveRegistration {
    /// Exact directive name without leading `@`.
    pub name: &'static str,
    /// Factory producing optional type-erased directive instance.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for DirectiveRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectiveRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(DirectiveRegistration);

/// Auto-discovered scalar entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct ScalarRegistration {
    /// Exact scalar name.
    pub name: &'static str,
    /// Factory producing optional type-erased scalar instance.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for ScalarRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScalarRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ScalarRegistration);

/// Auto-discovered resolver entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct ResolverRegistration {
    /// Exact resolver key (e.g. `"Query.hello"` or `"recent_stats"`).
    pub name: &'static str,
    /// Factory creating the async resolver callback.
    pub factory: fn() -> ResolverCallback,
}

impl fmt::Debug for ResolverRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolverRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ResolverRegistration);

/// Auto-discovered validator entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct ValidatorRegistration {
    /// Exact validator name.
    pub name: &'static str,
    /// Factory producing optional type-erased validator metadata.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for ValidatorRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatorRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(ValidatorRegistration);

/// Auto-discovered subscription entry submitted via `inventory::submit!`.
#[derive(Clone)]
pub struct SubscriptionRegistration {
    /// Exact subscription field name.
    pub name: &'static str,
    /// Factory producing optional type-erased subscription metadata.
    pub metadata: fn() -> Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for SubscriptionRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriptionRegistration")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

inventory::collect!(SubscriptionRegistration);

/// Registered component metadata stored in [`LighthouseRegistry`].
#[derive(Clone)]
pub struct ComponentEntry {
    /// Exact component name.
    pub name: String,
    /// Optional `TypeId` of the concrete Rust type when registered via generic builder method.
    pub type_id: Option<TypeId>,
    /// Optional type-erased metadata payload.
    pub metadata: Option<Arc<dyn Any + Send + Sync>>,
}

impl fmt::Debug for ComponentEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComponentEntry")
            .field("name", &self.name)
            .field("type_id", &self.type_id)
            .field("has_metadata", &self.metadata.is_some())
            .finish()
    }
}

/// Consolidated registry of all discovered and explicitly registered GraphQL components.
///
/// Registered in Laravel's service container as a shared instance during
/// [`LighthouseServiceProvider::register`].
#[derive(Clone)]
pub struct LighthouseRegistry {
    /// Optional inline schema SDL override (used by tests or `include_schema!`).
    pub inline_schema: Option<String>,
    /// Application environment name used by `@hide` and `@show` (e.g. `"local"`, `"production"`).
    pub app_env: String,
    /// Optional local directory root override for `@upload`.
    pub upload_local_root: Option<PathBuf>,
    /// Registered models keyed by exact name.
    pub models: BTreeMap<String, ComponentEntry>,
    /// Explicitly registered model query scopes keyed by `model_name -> scope_name`.
    #[cfg(feature = "database")]
    pub model_scopes: BTreeMap<String, BTreeMap<String, crate::orm::ErasedScopeCallback>>,
    /// Explicitly registered model global scopes keyed by `model_name -> scope_name`.
    #[cfg(feature = "database")]
    pub model_global_scopes:
        BTreeMap<String, BTreeMap<String, crate::orm::ErasedGlobalScopeCallback>>,
    /// Explicitly registered custom `@builder` callbacks keyed by `model_name -> method_name`.
    #[cfg(feature = "database")]
    pub model_builders: BTreeMap<String, BTreeMap<String, crate::orm::ErasedBuilderCallback>>,
    /// Explicitly registered [`RelationSpec`](crate::orm::RelationSpec) overrides keyed by `model_name -> relation_name`.
    #[cfg(feature = "database")]
    pub model_relations: BTreeMap<String, BTreeMap<String, crate::orm::RelationSpec>>,
    /// Polymorphic morph aliases mapping `morph_type` -> exact registered model name.
    #[cfg(feature = "database")]
    pub morph_map: BTreeMap<String, String>,
    /// Explicitly registered custom `@paginate(builder: "...")` callbacks.
    #[cfg(feature = "database")]
    pub paginated_builders: BTreeMap<String, crate::orm::PaginatedBuilderFn>,
    /// Active pagination defaults (`default_count`, `max_count`).
    pub pagination: PaginationConfig,
    /// Whether relation batch loading (anti-N+1) is enabled.
    pub batchload_relations: bool,
    /// Whether ORM mutations execute atomically inside a database transaction (`true` by default).
    pub transactional_mutations: bool,
    /// Registered policies keyed by exact name.
    pub policies: BTreeMap<String, ComponentEntry>,
    /// Registered directives keyed by exact name.
    pub directives: BTreeMap<String, ComponentEntry>,
    /// Registered scalars keyed by exact name.
    pub scalars: BTreeMap<String, ComponentEntry>,
    /// Explicitly registered scalar instances keyed by SDL or class name.
    pub scalar_instances: BTreeMap<String, Arc<dyn GraphQLScalar>>,
    /// Registered GraphQL enum mappings keyed by exact SDL enum name.
    pub enums: BTreeMap<String, Arc<dyn GraphQLEnum>>,
    /// Registered custom `@interface` / `@union` type resolvers.
    pub type_resolvers: BTreeMap<String, Arc<dyn TypeResolver>>,
    /// Registered `@event` dispatchers keyed by event name.
    pub event_dispatchers: BTreeMap<String, EventDispatcherFn>,
    /// Registered resolvers keyed by exact name.
    pub resolvers: BTreeMap<String, ResolverCallback>,
    /// Registered validators keyed by exact name (from `inventory` or `register_validator`).
    pub validators: BTreeMap<String, ComponentEntry>,
    /// Explicitly registered [`Validator`] instances keyed by exact name.
    pub validator_instances: BTreeMap<String, Arc<dyn Validator>>,
    /// Registered custom `@complexity(resolver: "...")` resolvers keyed by exact name.
    pub complexity_resolvers: BTreeMap<String, Arc<dyn ComplexityResolverDirective>>,
    /// Registered named `@throttle(name: "...")` rate limiters.
    pub rate_limiters: RateLimiterRegistry,
    /// Registered custom named [`AsyncValidationRule`] implementations.
    pub async_validation_rules: BTreeMap<String, Arc<dyn AsyncValidationRule>>,
    /// Additional custom query validation rules appended to `ValidationRulesProvider`.
    pub validation_rules: Vec<Arc<dyn QueryValidationRule>>,
    /// Active query security settings (`max_query_depth`, `max_query_complexity`, `disable_introspection`).
    pub security: SecurityConfig,
    /// Dynamic `@whereConditions` settings (`allow_custom_operators`).
    pub where_conditions: WhereConditionsConfig,
    /// Dynamic `@orderBy` settings (`most_recent_column`).
    pub order_by: OrderByConfig,
    /// Optional custom [`Operator`] registered for `@whereConditions`.
    pub where_operator: Option<Arc<dyn Operator>>,
    /// Registered named `@whereConditions(handler: "...")` callbacks.
    pub where_conditions_handlers: BTreeMap<String, WhereConditionsHandlerCallback>,
    /// Default authentication guard names checked by `@guard` (synced from `LighthouseConfig::guards`).
    pub guards: Vec<String>,
    /// Explicitly registered custom [`AuthGuard`] implementations keyed by guard name.
    pub auth_guards: BTreeMap<String, Arc<dyn AuthGuard>>,
    /// Explicitly registered [`GraphQLPolicy`] instances keyed by policy or model name.
    pub policy_instances: BTreeMap<String, Arc<dyn GraphQLPolicy>>,
    /// Explicitly registered named gate ability callbacks.
    pub gates: BTreeMap<String, GateCallback>,
    /// Explicitly registered `@canQuery` query filter callbacks keyed by `(model, ability)`.
    pub query_policies: BTreeMap<(String, String), QueryPolicyCallback>,
    /// Shared [`QueryCache`] backing executable document caching and `@cache` / `@clearCache`.
    pub query_cache: QueryCache,
    /// Shared [`CacheKeyAndTags`] generator for `@cache` and `@clearCache`.
    pub cache_key_generator: Arc<dyn CacheKeyAndTags>,
    /// Registered subscriptions keyed by exact name.
    pub subscriptions: BTreeMap<String, ComponentEntry>,
    /// Subscription runtime settings (`broadcaster`, `storage`, `version`, `queue_broadcasts`, etc.).
    pub subscriptions_config: SubscriptionsConfig,
    /// Explicitly registered [`GraphQLSubscription`] instances keyed by exact name.
    #[cfg(feature = "subscriptions")]
    pub subscription_instances: BTreeMap<String, Arc<dyn GraphQLSubscription>>,
    /// Optional custom [`SubscriptionBroadcaster`] overriding the default driver.
    #[cfg(feature = "subscriptions")]
    pub subscription_broadcaster: Option<Arc<dyn SubscriptionBroadcaster>>,
    /// Optional custom [`SubscriptionStorage`] overriding cache/redis storage.
    #[cfg(feature = "subscriptions")]
    pub subscription_storage: Option<Arc<dyn SubscriptionStorage>>,
    /// Shared [`AsyncMutationQueue`] backing `@async` mutations.
    #[cfg(feature = "async-mutations")]
    pub async_mutation_queue: AsyncMutationQueue,
    /// Apollo Federation settings (synced from `LighthouseConfig::federation`).
    pub federation_config: FederationConfig,
    /// Query tracing settings (synced from `LighthouseConfig::tracing`).
    pub tracing_config: TracingConfig,
    /// Shared Relay [`GlobalId`] codec (defaults to [`Base64GlobalId`]).
    #[cfg(feature = "global-id")]
    pub global_id: Arc<dyn GlobalId>,
    /// Shared Relay [`NodeRegistry`] backing `Query.node(id: ID!)` and `@node`.
    #[cfg(feature = "global-id")]
    pub node_registry: NodeRegistry,
    /// Shared Apollo Federation [`EntityResolverProvider`] backing `Query._entities`.
    #[cfg(feature = "federation")]
    pub entity_resolvers: EntityResolverProvider,
    /// Shared [`SearchRegistry`] backing `@search` and `@scoutBuilder`.
    #[cfg(feature = "search")]
    pub search_registry: SearchRegistry,
    /// Shared [`FeatureFlagRegistry`] backing `@feature`.
    #[cfg(feature = "feature-flags")]
    pub feature_flags: FeatureFlagRegistry,
    /// Optional explicit [`TracingDriver`] overriding [`TracingConfig::driver`].
    #[cfg(feature = "tracing")]
    pub tracing_driver: Option<Arc<dyn TracingDriver>>,
    /// Shared `@mock` resolver service.
    pub mocks: MockResolverService,
    /// Shared lifecycle event bus/recorder.
    pub events: LifecycleEventBus,
    /// Explicitly registered global field middleware chain.
    pub field_middlewares: Vec<Arc<dyn FieldMiddleware>>,
    /// Explicitly registered GraphQL error handlers.
    pub error_handlers: Vec<Arc<dyn ErrorHandler>>,
}

impl Default for LighthouseRegistry {
    fn default() -> Self {
        Self {
            inline_schema: None,
            app_env: "local".to_owned(),
            upload_local_root: None,
            models: BTreeMap::new(),
            #[cfg(feature = "database")]
            model_scopes: BTreeMap::new(),
            #[cfg(feature = "database")]
            model_global_scopes: BTreeMap::new(),
            #[cfg(feature = "database")]
            model_builders: BTreeMap::new(),
            #[cfg(feature = "database")]
            model_relations: BTreeMap::new(),
            #[cfg(feature = "database")]
            morph_map: BTreeMap::new(),
            #[cfg(feature = "database")]
            paginated_builders: BTreeMap::new(),
            pagination: PaginationConfig::default(),
            batchload_relations: true,
            transactional_mutations: true,
            policies: BTreeMap::new(),
            directives: BTreeMap::new(),
            scalars: BTreeMap::new(),
            scalar_instances: BTreeMap::new(),
            enums: BTreeMap::new(),
            type_resolvers: BTreeMap::new(),
            event_dispatchers: BTreeMap::new(),
            resolvers: BTreeMap::new(),
            validators: BTreeMap::new(),
            validator_instances: BTreeMap::new(),
            complexity_resolvers: BTreeMap::new(),
            rate_limiters: RateLimiterRegistry::new(),
            async_validation_rules: BTreeMap::new(),
            validation_rules: Vec::new(),
            security: SecurityConfig::default(),
            where_conditions: WhereConditionsConfig::default(),
            order_by: OrderByConfig::default(),
            where_operator: None,
            where_conditions_handlers: BTreeMap::new(),
            guards: vec!["web".to_owned()],
            auth_guards: BTreeMap::new(),
            policy_instances: BTreeMap::new(),
            gates: BTreeMap::new(),
            query_policies: BTreeMap::new(),
            query_cache: QueryCache::default(),
            cache_key_generator: Arc::new(CacheKeyAndTagsGenerator::new()),
            subscriptions: BTreeMap::new(),
            subscriptions_config: SubscriptionsConfig::default(),
            #[cfg(feature = "subscriptions")]
            subscription_instances: BTreeMap::new(),
            #[cfg(feature = "subscriptions")]
            subscription_broadcaster: None,
            #[cfg(feature = "subscriptions")]
            subscription_storage: None,
            #[cfg(feature = "async-mutations")]
            async_mutation_queue: AsyncMutationQueue::new(),
            federation_config: FederationConfig::default(),
            tracing_config: TracingConfig::default(),
            #[cfg(feature = "global-id")]
            global_id: Arc::new(Base64GlobalId::new()),
            #[cfg(feature = "global-id")]
            node_registry: NodeRegistry::new(),
            #[cfg(feature = "federation")]
            entity_resolvers: EntityResolverProvider::new(),
            #[cfg(feature = "search")]
            search_registry: SearchRegistry::new(),
            #[cfg(feature = "feature-flags")]
            feature_flags: FeatureFlagRegistry::new(),
            #[cfg(feature = "tracing")]
            tracing_driver: None,
            mocks: MockResolverService::new(),
            events: LifecycleEventBus::new(),
            field_middlewares: Vec::new(),
            error_handlers: Vec::new(),
        }
    }
}

impl fmt::Debug for LighthouseRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LighthouseRegistry")
            .field("has_inline_schema", &self.inline_schema.is_some())
            .field("app_env", &self.app_env)
            .field("upload_local_root", &self.upload_local_root)
            .field("models", &self.models.keys().collect::<Vec<_>>())
            .field("policies", &self.policies.keys().collect::<Vec<_>>())
            .field("directives", &self.directives.keys().collect::<Vec<_>>())
            .field("scalars", &self.scalars.keys().collect::<Vec<_>>())
            .field(
                "scalar_instances",
                &self.scalar_instances.keys().collect::<Vec<_>>(),
            )
            .field("enums", &self.enums.keys().collect::<Vec<_>>())
            .field(
                "type_resolvers",
                &self.type_resolvers.keys().collect::<Vec<_>>(),
            )
            .field(
                "event_dispatchers",
                &self.event_dispatchers.keys().collect::<Vec<_>>(),
            )
            .field("resolvers", &self.resolvers.keys().collect::<Vec<_>>())
            .field("validators", &self.validators.keys().collect::<Vec<_>>())
            .field(
                "validator_instances",
                &self.validator_instances.keys().collect::<Vec<_>>(),
            )
            .field(
                "complexity_resolvers",
                &self.complexity_resolvers.keys().collect::<Vec<_>>(),
            )
            .field("rate_limiters", &self.rate_limiters)
            .field(
                "async_validation_rules",
                &self.async_validation_rules.keys().collect::<Vec<_>>(),
            )
            .field("validation_rules_count", &self.validation_rules.len())
            .field("security", &self.security)
            .field("where_conditions", &self.where_conditions)
            .field("order_by", &self.order_by)
            .field("has_where_operator", &self.where_operator.is_some())
            .field(
                "where_conditions_handlers",
                &self.where_conditions_handlers.keys().collect::<Vec<_>>(),
            )
            .field("guards", &self.guards)
            .field("auth_guards", &self.auth_guards.keys().collect::<Vec<_>>())
            .field(
                "policy_instances",
                &self.policy_instances.keys().collect::<Vec<_>>(),
            )
            .field("gates", &self.gates.keys().collect::<Vec<_>>())
            .field(
                "query_policies",
                &self.query_policies.keys().collect::<Vec<_>>(),
            )
            .field("query_cache", &self.query_cache)
            .field("subscriptions", &self.subscriptions.keys().collect::<Vec<_>>())
            .field("subscriptions_config", &self.subscriptions_config)
            .field("federation_config", &self.federation_config)
            .field("tracing_config", &self.tracing_config)
            .field("mocks", &self.mocks)
            .field("events", &self.events)
            .field("field_middlewares_count", &self.field_middlewares.len())
            .field("error_handlers_count", &self.error_handlers.len())
            .finish()
    }
}

/// Laravel service provider for `lighthouse-rust`.
///
/// Integrates GraphQL configuration, component discovery/registration, and
/// HTTP route mounting with `laravel::Application`.
#[derive(Clone)]
pub struct LighthouseServiceProvider {
    schema_path: Option<PathBuf>,
    inline_schema: Option<String>,
    config_override: Option<LighthouseConfig>,
    security_override: Option<SecurityConfig>,
    pagination_override: Option<PaginationConfig>,
    batchload_relations_override: Option<bool>,
    transactional_mutations_override: Option<bool>,
    where_conditions_override: Option<WhereConditionsConfig>,
    order_by_override: Option<OrderByConfig>,
    where_operator: Option<Arc<dyn Operator>>,
    where_conditions_handlers: BTreeMap<String, WhereConditionsHandlerCallback>,
    guards_override: Option<Vec<String>>,
    auth_guards: BTreeMap<String, Arc<dyn AuthGuard>>,
    policy_instances: BTreeMap<String, Arc<dyn GraphQLPolicy>>,
    gates: BTreeMap<String, GateCallback>,
    query_policies: BTreeMap<(String, String), QueryPolicyCallback>,
    query_cache_override: Option<QueryCache>,
    cache_key_generator: Option<Arc<dyn CacheKeyAndTags>>,
    subscriptions_override: Option<SubscriptionsConfig>,
    subscriptions: Vec<ComponentEntry>,
    #[cfg(feature = "subscriptions")]
    subscription_instances: BTreeMap<String, Arc<dyn GraphQLSubscription>>,
    #[cfg(feature = "subscriptions")]
    subscription_broadcaster: Option<Arc<dyn SubscriptionBroadcaster>>,
    #[cfg(feature = "subscriptions")]
    subscription_storage: Option<Arc<dyn SubscriptionStorage>>,
    #[cfg(feature = "async-mutations")]
    async_mutation_queue: Option<AsyncMutationQueue>,
    federation_override: Option<FederationConfig>,
    tracing_override: Option<TracingConfig>,
    #[cfg(feature = "global-id")]
    global_id: Option<Arc<dyn GlobalId>>,
    #[cfg(feature = "global-id")]
    node_registry: NodeRegistry,
    #[cfg(feature = "federation")]
    entity_resolvers: EntityResolverProvider,
    #[cfg(feature = "search")]
    search_registry: SearchRegistry,
    #[cfg(feature = "feature-flags")]
    feature_flags: FeatureFlagRegistry,
    #[cfg(feature = "tracing")]
    tracing_driver: Option<Arc<dyn TracingDriver>>,
    app_env_override: Option<String>,
    upload_local_root: Option<PathBuf>,
    auto_discovery: bool,
    models: Vec<ComponentEntry>,
    #[cfg(feature = "database")]
    model_scopes: BTreeMap<String, BTreeMap<String, crate::orm::ErasedScopeCallback>>,
    #[cfg(feature = "database")]
    model_global_scopes: BTreeMap<String, BTreeMap<String, crate::orm::ErasedGlobalScopeCallback>>,
    #[cfg(feature = "database")]
    model_builders: BTreeMap<String, BTreeMap<String, crate::orm::ErasedBuilderCallback>>,
    #[cfg(feature = "database")]
    model_relations: BTreeMap<String, BTreeMap<String, crate::orm::RelationSpec>>,
    #[cfg(feature = "database")]
    morph_map: BTreeMap<String, String>,
    #[cfg(feature = "database")]
    paginated_builders: BTreeMap<String, crate::orm::PaginatedBuilderFn>,
    policies: Vec<ComponentEntry>,
    directives: Vec<ComponentEntry>,
    scalars: Vec<ComponentEntry>,
    validators: Vec<ComponentEntry>,
    validator_instances: BTreeMap<String, Arc<dyn Validator>>,
    complexity_resolvers: BTreeMap<String, Arc<dyn ComplexityResolverDirective>>,
    rate_limiters: RateLimiterRegistry,
    async_validation_rules: BTreeMap<String, Arc<dyn AsyncValidationRule>>,
    validation_rules: Vec<Arc<dyn QueryValidationRule>>,
    scalar_instances: BTreeMap<String, Arc<dyn GraphQLScalar>>,
    enums: BTreeMap<String, Arc<dyn GraphQLEnum>>,
    type_resolvers: BTreeMap<String, Arc<dyn TypeResolver>>,
    event_dispatchers: BTreeMap<String, EventDispatcherFn>,
    resolvers: BTreeMap<String, ResolverCallback>,
    mocks: MockResolverService,
    events: LifecycleEventBus,
    field_middlewares: Vec<Arc<dyn FieldMiddleware>>,
    error_handlers: Vec<Arc<dyn ErrorHandler>>,
}

impl Default for LighthouseServiceProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for LighthouseServiceProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LighthouseServiceProvider")
            .field("schema_path", &self.schema_path)
            .field("has_inline_schema", &self.inline_schema.is_some())
            .field("has_config_override", &self.config_override.is_some())
            .field("auto_discovery", &self.auto_discovery)
            .field("models_count", &self.models.len())
            .field("policies_count", &self.policies.len())
            .field("directives_count", &self.directives.len())
            .field("scalars_count", &self.scalars.len())
            .field("resolvers_count", &self.resolvers.len())
            .finish()
    }
}

impl LighthouseServiceProvider {
    /// Creates a new [`LighthouseServiceProvider`] with `inventory` auto-discovery enabled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema_path: None,
            inline_schema: None,
            config_override: None,
            security_override: None,
            pagination_override: None,
            batchload_relations_override: None,
            transactional_mutations_override: None,
            where_conditions_override: None,
            order_by_override: None,
            where_operator: None,
            where_conditions_handlers: BTreeMap::new(),
            guards_override: None,
            auth_guards: BTreeMap::new(),
            policy_instances: BTreeMap::new(),
            gates: BTreeMap::new(),
            query_policies: BTreeMap::new(),
            query_cache_override: None,
            cache_key_generator: None,
            subscriptions_override: None,
            subscriptions: Vec::new(),
            #[cfg(feature = "subscriptions")]
            subscription_instances: BTreeMap::new(),
            #[cfg(feature = "subscriptions")]
            subscription_broadcaster: None,
            #[cfg(feature = "subscriptions")]
            subscription_storage: None,
            #[cfg(feature = "async-mutations")]
            async_mutation_queue: None,
            federation_override: None,
            tracing_override: None,
            #[cfg(feature = "global-id")]
            global_id: None,
            #[cfg(feature = "global-id")]
            node_registry: NodeRegistry::new(),
            #[cfg(feature = "federation")]
            entity_resolvers: EntityResolverProvider::new(),
            #[cfg(feature = "search")]
            search_registry: SearchRegistry::new(),
            #[cfg(feature = "feature-flags")]
            feature_flags: FeatureFlagRegistry::new(),
            #[cfg(feature = "tracing")]
            tracing_driver: None,
            app_env_override: None,
            upload_local_root: None,
            auto_discovery: true,
            models: Vec::new(),
            #[cfg(feature = "database")]
            model_scopes: BTreeMap::new(),
            #[cfg(feature = "database")]
            model_global_scopes: BTreeMap::new(),
            #[cfg(feature = "database")]
            model_builders: BTreeMap::new(),
            #[cfg(feature = "database")]
            model_relations: BTreeMap::new(),
            #[cfg(feature = "database")]
            morph_map: BTreeMap::new(),
            #[cfg(feature = "database")]
            paginated_builders: BTreeMap::new(),
            policies: Vec::new(),
            directives: Vec::new(),
            scalars: Vec::new(),
            validators: Vec::new(),
            validator_instances: BTreeMap::new(),
            complexity_resolvers: BTreeMap::new(),
            rate_limiters: RateLimiterRegistry::new(),
            async_validation_rules: BTreeMap::new(),
            validation_rules: Vec::new(),
            scalar_instances: BTreeMap::new(),
            enums: BTreeMap::new(),
            type_resolvers: BTreeMap::new(),
            event_dispatchers: BTreeMap::new(),
            resolvers: BTreeMap::new(),
            mocks: MockResolverService::new(),
            events: LifecycleEventBus::new(),
            field_middlewares: Vec::new(),
            error_handlers: Vec::new(),
        }
    }

    /// Overrides the application environment name used by `@hide` / `@show`.
    #[must_use]
    pub fn app_env(mut self, env: impl Into<String>) -> Self {
        self.app_env_override = Some(env.into());
        self
    }

    /// Configures a local filesystem root override for `@upload` (primarily for tests).
    #[must_use]
    pub fn upload_local_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.upload_local_root = Some(root.into());
        self
    }

    /// Registers a concrete [`GraphQLScalar`] instance under an SDL/class name.
    #[must_use]
    pub fn register_scalar_instance(
        mut self,
        name: impl Into<String>,
        scalar: impl GraphQLScalar + 'static,
    ) -> Self {
        self.scalar_instances.insert(name.into(), Arc::new(scalar));
        self
    }

    /// Registers a [`GraphQLEnum`] mapping (supports `@enum(value: ...)`).
    #[must_use]
    pub fn register_enum(mut self, enum_type: impl GraphQLEnum + 'static) -> Self {
        self.enums
            .insert(enum_type.name().to_owned(), Arc::new(enum_type));
        self
    }

    /// Registers a custom [`TypeResolver`] under `name` for `@interface` or `@union`.
    #[must_use]
    pub fn register_type_resolver(
        mut self,
        name: impl Into<String>,
        resolver: impl TypeResolver + 'static,
    ) -> Self {
        self.type_resolvers
            .insert(name.into(), Arc::new(resolver));
        self
    }

    /// Registers an async `@event(dispatch: "...")` dispatcher callback under `name`.
    #[must_use]
    pub fn register_event_dispatcher<F, Fut>(
        mut self,
        name: impl Into<String>,
        dispatcher: F,
    ) -> Self
    where
        F: Fn(ResolvedValue, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.event_dispatchers.insert(
            name.into(),
            Arc::new(move |val, args| Box::pin(dispatcher(val, args))),
        );
        self
    }

    /// Attaches a shared [`MockResolverService`] (useful in tests with `@mock`).
    #[must_use]
    pub fn with_mocks(mut self, mocks: MockResolverService) -> Self {
        self.mocks = mocks;
        self
    }

    /// Returns a reference to this provider's [`MockResolverService`].
    #[must_use]
    pub fn mocks(&self) -> &MockResolverService {
        &self.mocks
    }

    /// Attaches a shared [`LifecycleEventBus`].
    #[must_use]
    pub fn with_events(mut self, events: LifecycleEventBus) -> Self {
        self.events = events;
        self
    }

    /// Returns a reference to this provider's [`LifecycleEventBus`].
    #[must_use]
    pub fn events(&self) -> &LifecycleEventBus {
        &self.events
    }

    /// Registers a global [`FieldMiddleware`] applied during field execution.
    #[must_use]
    pub fn register_field_middleware(mut self, middleware: impl FieldMiddleware + 'static) -> Self {
        self.field_middlewares.push(Arc::new(middleware));
        self
    }

    /// Registers a custom [`ErrorHandler`] for GraphQL error formatting/reporting.
    #[must_use]
    pub fn register_error_handler(mut self, handler: impl ErrorHandler + 'static) -> Self {
        self.error_handlers.push(Arc::new(handler));
        self
    }

    /// Sets the `.graphql` schema file path on [`LighthouseConfig::schema_path`].
    #[must_use]
    pub fn schema(mut self, path: impl Into<PathBuf>) -> Self {
        self.schema_path = Some(path.into());
        self
    }

    /// Provides an inline GraphQL SDL string (primarily for tests or `include_schema!`).
    #[must_use]
    pub fn schema_sdl(mut self, sdl: impl Into<String>) -> Self {
        self.inline_schema = Some(sdl.into());
        self
    }

    /// Replaces the default [`LighthouseConfig`] prior to application `with_config` callbacks.
    #[must_use]
    pub fn with_config(mut self, config: LighthouseConfig) -> Self {
        self.config_override = Some(config);
        self
    }

    /// Enables or disables `inventory` auto-discovery (enabled by default).
    #[must_use]
    pub fn auto_discovery(mut self, enabled: bool) -> Self {
        self.auto_discovery = enabled;
        self
    }

    /// Explicitly registers (or overrides) a model component.
    #[must_use]
    pub fn register_model<M: RegisteredModel>(mut self) -> Self {
        self.models.push(ComponentEntry {
            name: M::model_name().to_owned(),
            type_id: Some(TypeId::of::<M>()),
            metadata: M::model_metadata(),
        });
        self
    }

    /// Explicitly registers a no-argument query scope on model `M` (for `@all(scopes: [...])` / `@scope`).
    #[cfg(feature = "database")]
    #[must_use]
    pub fn register_model_scope<M, F>(mut self, name: impl Into<String>, scope: F) -> Self
    where
        M: crate::orm::GraphQLModel,
        F: Fn(laravel::db::Builder<M>) -> laravel::db::Builder<M> + Send + Sync + 'static,
    {
        let cb = crate::orm::erase_scope_closure::<M, _>(move |q, arg| {
            if matches!(arg, Some(Value::Bool(false) | Value::Null)) {
                return q;
            }
            scope(q)
        });
        self.model_scopes
            .entry(M::model_name().to_owned())
            .or_default()
            .insert(name.into(), cb);
        self
    }

    /// Explicitly registers an argument-accepting query scope on model `M` (for argument-level `@scope`).
    #[cfg(feature = "database")]
    #[must_use]
    pub fn register_model_arg_scope<M, F>(mut self, name: impl Into<String>, scope: F) -> Self
    where
        M: crate::orm::GraphQLModel,
        F: Fn(laravel::db::Builder<M>, Value) -> laravel::db::Builder<M> + Send + Sync + 'static,
    {
        let cb = crate::orm::erase_scope_closure::<M, _>(move |q, arg| {
            scope(q, arg.unwrap_or(Value::Null))
        });
        self.model_scopes
            .entry(M::model_name().to_owned())
            .or_default()
            .insert(name.into(), cb);
        self
    }

    /// Explicitly registers a global scope on model `M` (automatically applied unless excluded by `@withoutGlobalScopes`).
    #[cfg(feature = "database")]
    #[must_use]
    pub fn register_model_global_scope<M, F>(mut self, name: impl Into<String>, scope: F) -> Self
    where
        M: crate::orm::GraphQLModel,
        F: Fn(laravel::db::Builder<M>) -> laravel::db::Builder<M> + Send + Sync + 'static,
    {
        let cb = crate::orm::erase_global_scope_closure::<M, _>(scope);
        self.model_global_scopes
            .entry(M::model_name().to_owned())
            .or_default()
            .insert(name.into(), cb);
        self
    }

    /// Explicitly registers a custom `@builder(method: "...")` callback on model `M`.
    #[cfg(feature = "database")]
    #[must_use]
    pub fn register_model_builder<M, F>(mut self, name: impl Into<String>, builder: F) -> Self
    where
        M: crate::orm::GraphQLModel,
        F: Fn(laravel::db::Builder<M>, Option<Value>) -> laravel::db::Builder<M>
            + Send
            + Sync
            + 'static,
    {
        let cb = crate::orm::erase_builder_closure::<M, _>(builder);
        self.model_builders
            .entry(M::model_name().to_owned())
            .or_default()
            .insert(name.into(), cb);
        self
    }

    /// Explicitly registers a [`RelationSpec`](crate::orm::RelationSpec) override on model `M`.
    #[cfg(feature = "database")]
    #[must_use]
    pub fn register_relation<M: crate::orm::GraphQLModel>(
        mut self,
        spec: crate::orm::RelationSpec,
    ) -> Self {
        self.model_relations
            .entry(M::model_name().to_owned())
            .or_default()
            .insert(spec.name.clone(), spec);
        self
    }

    /// Explicitly registers a [`RelationSpec`](crate::orm::RelationSpec) override by exact model name.
    #[cfg(feature = "database")]
    #[must_use]
    pub fn register_relation_for(
        mut self,
        model_name: impl Into<String>,
        spec: crate::orm::RelationSpec,
    ) -> Self {
        self.model_relations
            .entry(model_name.into())
            .or_default()
            .insert(spec.name.clone(), spec);
        self
    }

    /// Registers a polymorphic morph alias (e.g. `"post"` -> `"Post"`) for `@morphTo`.
    #[cfg(feature = "database")]
    #[must_use]
    pub fn register_morph_type(
        mut self,
        alias: impl Into<String>,
        model_name: impl Into<String>,
    ) -> Self {
        self.morph_map.insert(alias.into(), model_name.into());
        self
    }

    /// Registers a custom `@paginate(builder: "...")` async pagination callback.
    #[cfg(feature = "database")]
    #[must_use]
    pub fn register_paginated_builder<F, Fut>(
        mut self,
        name: impl Into<String>,
        builder: F,
    ) -> Self
    where
        F: Fn(BTreeMap<String, Value>, crate::pagination::PaginationArgs) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        self.paginated_builders.insert(
            name.into(),
            Arc::new(move |args, pagination| Box::pin(builder(args, pagination))),
        );
        self
    }

    /// Overrides default pagination settings (`default_count`, `max_count`).
    #[must_use]
    pub fn pagination(mut self, pagination: PaginationConfig) -> Self {
        self.pagination_override = Some(pagination);
        self
    }

    /// Enables or disables anti-N+1 relation batch loading (`true` by default).
    #[must_use]
    pub fn batchload_relations(mut self, enabled: bool) -> Self {
        self.batchload_relations_override = Some(enabled);
        self
    }

    /// Enables or disables automatic database transactions around ORM mutations (`true` by default).
    #[must_use]
    pub fn transactional_mutations(mut self, enabled: bool) -> Self {
        self.transactional_mutations_override = Some(enabled);
        self
    }

    /// Explicitly registers (or overrides) a policy component.
    #[must_use]
    pub fn register_policy<P: RegisteredPolicy>(mut self) -> Self {
        self.policies.push(ComponentEntry {
            name: P::policy_name().to_owned(),
            type_id: Some(TypeId::of::<P>()),
            metadata: P::policy_metadata(),
        });
        self
    }

    /// Explicitly registers (or overrides) a custom SDL directive.
    #[must_use]
    pub fn register_directive<D: RegisteredDirective>(mut self) -> Self {
        self.directives.push(ComponentEntry {
            name: D::directive_name().to_owned(),
            type_id: Some(TypeId::of::<D>()),
            metadata: D::directive_metadata(),
        });
        self
    }

    /// Explicitly registers (or overrides) a custom GraphQL scalar.
    #[must_use]
    pub fn register_scalar<S: RegisteredScalar>(mut self) -> Self {
        self.scalars.push(ComponentEntry {
            name: S::scalar_name().to_owned(),
            type_id: Some(TypeId::of::<S>()),
            metadata: S::scalar_metadata(),
        });
        self
    }

    /// Explicitly registers (or overrides) a GraphQL [`Validator`] type (typically derived via `#[lighthouse::validator]`).
    #[must_use]
    pub fn register_validator<V: RegisteredValidator>(mut self) -> Self {
        self.validators.push(ComponentEntry {
            name: V::validator_name().to_owned(),
            type_id: Some(TypeId::of::<V>()),
            metadata: V::validator_metadata(),
        });
        self
    }

    /// Explicitly registers a concrete [`Validator`] instance under an exact name.
    #[must_use]
    pub fn register_validator_instance(
        mut self,
        name: impl Into<String>,
        validator: impl Validator + 'static,
    ) -> Self {
        self.validator_instances
            .insert(name.into(), Arc::new(validator));
        self
    }

    /// Registers a custom `@complexity(resolver: "...")` [`ComplexityResolverDirective`].
    #[must_use]
    pub fn register_complexity_resolver(
        mut self,
        name: impl Into<String>,
        resolver: impl ComplexityResolverDirective + 'static,
    ) -> Self {
        self.complexity_resolvers
            .insert(name.into(), Arc::new(resolver));
        self
    }

    /// Registers a named dynamic `@throttle(name: "...")` rate limiter closure.
    #[must_use]
    pub fn register_rate_limiter<F>(mut self, name: impl Into<String>, limiter: F) -> Self
    where
        F: Fn(&ThrottleContext<'_>) -> Option<RateLimiterConfig> + Send + Sync + 'static,
    {
        self.rate_limiters.register(name, limiter);
        self
    }

    /// Registers a named fixed-window `@throttle(name: "...")` rate limiter.
    #[must_use]
    pub fn register_fixed_rate_limiter(
        mut self,
        name: impl Into<String>,
        max_attempts: u32,
        decay_seconds: u64,
    ) -> Self {
        self.rate_limiters
            .register_fixed(name, max_attempts, decay_seconds);
        self
    }

    /// Registers a custom named [`AsyncValidationRule`] usable inside `@rules(apply: ["..."])`.
    #[must_use]
    pub fn register_async_validation_rule(
        mut self,
        rule: impl AsyncValidationRule + 'static,
    ) -> Self {
        self.async_validation_rules
            .insert(rule.name().to_owned(), Arc::new(rule));
        self
    }

    /// Registers an additional custom [`QueryValidationRule`] for query execution security.
    #[must_use]
    pub fn register_validation_rule(mut self, rule: impl QueryValidationRule + 'static) -> Self {
        self.validation_rules.push(Arc::new(rule));
        self
    }

    /// Overrides query security settings (`max_query_depth`, `max_query_complexity`, `disable_introspection`).
    #[must_use]
    pub fn security(mut self, security: SecurityConfig) -> Self {
        self.security_override = Some(security);
        self
    }

    /// Overrides dynamic `@whereConditions` settings (such as `allow_custom_operators`).
    #[must_use]
    pub fn where_conditions(mut self, config: WhereConditionsConfig) -> Self {
        self.where_conditions_override = Some(config);
        self
    }

    /// Overrides dynamic `@orderBy` settings (such as `most_recent_column`).
    #[must_use]
    pub fn order_by(mut self, config: OrderByConfig) -> Self {
        self.order_by_override = Some(config);
        self
    }

    /// Registers a custom [`Operator`] implementation for `@whereConditions`.
    #[must_use]
    pub fn register_where_operator(mut self, operator: Arc<dyn Operator>) -> Self {
        self.where_operator = Some(operator);
        self
    }

    /// Registers a named custom `@whereConditions(handler: "...")` /
    /// `@whereHasConditions(handler: "...")` callback.
    #[must_use]
    pub fn register_where_conditions_handler<F>(
        mut self,
        name: impl Into<String>,
        handler: F,
    ) -> Self
    where
        F: Fn(WhereConditionNode, &WhereConditionsDirectiveConfig) -> Result<WhereConditionNode>
            + Send
            + Sync
            + 'static,
    {
        self.where_conditions_handlers
            .insert(name.into(), Arc::new(handler));
        self
    }

    /// Overrides the default authentication guard names checked by `@guard`.
    #[must_use]
    pub fn guards(mut self, guards: Vec<String>) -> Self {
        self.guards_override = Some(guards);
        self
    }

    /// Registers a custom [`AuthGuard`] implementation under its guard name.
    #[must_use]
    pub fn register_guard(mut self, guard: Arc<dyn AuthGuard>) -> Self {
        self.auth_guards.insert(guard.name().to_owned(), guard);
        self
    }

    /// Registers a closure-based async authentication guard under `name`.
    #[must_use]
    pub fn register_guard_fn<F>(mut self, name: impl Into<String>, handler: F) -> Self
    where
        F: for<'a> Fn(&'a dyn crate::execution::GraphQLContext) -> BoxGuardFuture<'a>
            + Send
            + Sync
            + 'static,
    {
        let name = name.into();
        self.auth_guards
            .insert(name.clone(), Arc::new(FnAuthGuard::new(name, Arc::new(handler))));
        self
    }

    /// Explicitly registers a [`GraphQLPolicy`] instance under `name` (policy or model name).
    #[must_use]
    pub fn register_policy_instance(
        mut self,
        name: impl Into<String>,
        policy: Arc<dyn GraphQLPolicy>,
    ) -> Self {
        self.policy_instances.insert(name.into(), policy);
        self
    }

    /// Registers a named authorization gate ability callback.
    #[must_use]
    pub fn register_gate<F>(mut self, ability: impl Into<String>, callback: F) -> Self
    where
        F: for<'a> Fn(
                Option<&'a AuthenticatedUser>,
                Option<&'a (dyn Any + Send + Sync)>,
                &'a Value,
            ) -> BoxAccessFuture<'a>
            + Send
            + Sync
            + 'static,
    {
        self.gates.insert(ability.into(), Arc::new(callback));
        self
    }

    /// Registers a `@canQuery` query filter callback for `(model, ability)`.
    #[must_use]
    pub fn register_query_policy<F>(
        mut self,
        model: impl Into<String>,
        ability: impl Into<String>,
        callback: F,
    ) -> Self
    where
        F: for<'a> Fn(Option<&'a AuthenticatedUser>, &'a Value) -> BoxQueryAuthFuture<'a>
            + Send
            + Sync
            + 'static,
    {
        self.query_policies
            .insert((model.into(), ability.into()), Arc::new(callback));
        self
    }

    /// Overrides the shared [`QueryCache`] instance used for document and `@cache` caching.
    #[must_use]
    pub fn with_query_cache(mut self, cache: QueryCache) -> Self {
        self.query_cache_override = Some(cache);
        self
    }

    /// Overrides the [`CacheKeyAndTags`] generator used by `@cache` and `@clearCache`.
    #[must_use]
    pub fn with_cache_key_generator(mut self, generator: Arc<dyn CacheKeyAndTags>) -> Self {
        self.cache_key_generator = Some(generator);
        self
    }

    /// Overrides subscription settings (`broadcaster`, `storage`, `version`, `queue_broadcasts`, etc.).
    #[must_use]
    pub fn subscriptions(mut self, config: SubscriptionsConfig) -> Self {
        self.subscriptions_override = Some(config);
        self
    }

    /// Explicitly registers a [`RegisteredSubscription`] type `S` (usually annotated with `#[lighthouse::subscription]`).
    #[cfg(feature = "subscriptions")]
    #[must_use]
    pub fn register_subscription<S: RegisteredSubscription>(mut self) -> Self {
        self.subscriptions.push(ComponentEntry {
            name: S::subscription_name().to_owned(),
            type_id: Some(TypeId::of::<S>()),
            metadata: S::subscription_metadata(),
        });
        self
    }

    /// Explicitly registers a [`GraphQLSubscription`] instance under `name`.
    #[cfg(feature = "subscriptions")]
    #[must_use]
    pub fn register_subscription_instance(
        mut self,
        name: impl Into<String>,
        subscription: Arc<dyn GraphQLSubscription>,
    ) -> Self {
        self.subscription_instances
            .insert(name.into(), subscription);
        self
    }

    /// Overrides the active [`SubscriptionBroadcaster`] driver instance.
    #[cfg(feature = "subscriptions")]
    #[must_use]
    pub fn with_subscription_broadcaster(
        mut self,
        broadcaster: Arc<dyn SubscriptionBroadcaster>,
    ) -> Self {
        self.subscription_broadcaster = Some(broadcaster);
        self
    }

    /// Overrides the active [`SubscriptionStorage`] backend instance.
    #[cfg(feature = "subscriptions")]
    #[must_use]
    pub fn with_subscription_storage(mut self, storage: Arc<dyn SubscriptionStorage>) -> Self {
        self.subscription_storage = Some(storage);
        self
    }

    /// Overrides the shared [`AsyncMutationQueue`] used by `@async` mutations.
    #[cfg(feature = "async-mutations")]
    #[must_use]
    pub fn with_async_mutation_queue(mut self, queue: AsyncMutationQueue) -> Self {
        self.async_mutation_queue = Some(queue);
        self
    }

    /// Overrides Apollo Federation settings (`entities_resolver_namespace`).
    #[must_use]
    pub fn federation(mut self, config: FederationConfig) -> Self {
        self.federation_override = Some(config);
        self
    }

    /// Overrides GraphQL execution tracing settings (`driver`, `enabled`).
    #[must_use]
    pub fn tracing(mut self, config: TracingConfig) -> Self {
        self.tracing_override = Some(config);
        self
    }

    /// Overrides the Relay [`GlobalId`] encoder/decoder (defaults to [`Base64GlobalId`]).
    #[cfg(feature = "global-id")]
    #[must_use]
    pub fn with_global_id(mut self, codec: impl GlobalId + 'static) -> Self {
        self.global_id = Some(Arc::new(codec));
        self
    }

    /// Registers an async Relay `@node` resolver under a GraphQL type name or custom resolver key.
    #[cfg(feature = "global-id")]
    #[must_use]
    pub fn register_node_resolver<F, Fut>(
        mut self,
        key: impl Into<String>,
        resolver: F,
    ) -> Self
    where
        F: Fn(String, Arc<dyn crate::execution::GraphQLContext>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<ResolvedValue>>> + Send + 'static,
    {
        self.node_registry.register_resolver(key, resolver);
        self
    }

    /// Registers a pre-boxed Relay [`NodeResolverFn`] under `key`.
    #[cfg(feature = "global-id")]
    #[must_use]
    pub fn register_node_resolver_fn(
        mut self,
        key: impl Into<String>,
        resolver: NodeResolverFn,
    ) -> Self {
        self.node_registry.register_resolver_fn(key, resolver);
        self
    }

    /// Registers a single-entity Apollo Federation [`EntityResolver`] for `type_name`.
    #[cfg(feature = "federation")]
    #[must_use]
    pub fn register_entity_resolver(
        mut self,
        type_name: impl Into<String>,
        resolver: impl EntityResolver + 'static,
    ) -> Self {
        self.entity_resolvers
            .register_single(type_name, Arc::new(resolver));
        self
    }

    /// Registers a closure-based single-entity Apollo Federation resolver for `type_name`.
    #[cfg(feature = "federation")]
    #[must_use]
    pub fn register_entity_resolver_fn<F, Fut>(
        mut self,
        type_name: impl Into<String>,
        resolver: F,
    ) -> Self
    where
        F: Fn(
                serde_json::Map<String, Value>,
                Arc<dyn crate::execution::GraphQLContext>,
            ) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        self.entity_resolvers.register_single_fn(type_name, resolver);
        self
    }

    /// Registers a batched Apollo Federation [`BatchedEntityResolver`] for `type_name`.
    #[cfg(feature = "federation")]
    #[must_use]
    pub fn register_batched_entity_resolver(
        mut self,
        type_name: impl Into<String>,
        resolver: impl BatchedEntityResolver + 'static,
    ) -> Self {
        self.entity_resolvers
            .register_batched(type_name, Arc::new(resolver));
        self
    }

    /// Registers a closure-based batched Apollo Federation entity resolver for `type_name`.
    #[cfg(feature = "federation")]
    #[must_use]
    pub fn register_batched_entity_resolver_fn<F, Fut>(
        mut self,
        type_name: impl Into<String>,
        resolver: F,
    ) -> Self
    where
        F: Fn(
                Vec<serde_json::Map<String, Value>>,
                Arc<dyn crate::execution::GraphQLContext>,
            ) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = Result<Vec<ResolvedValue>>> + Send + 'static,
    {
        self.entity_resolvers
            .register_batched_fn(type_name, resolver);
        self
    }

    /// Registers a [`SearchEngineAdapter`] for a specific model or index name.
    #[cfg(feature = "search")]
    #[must_use]
    pub fn register_search_engine(
        mut self,
        index_or_model: impl Into<String>,
        engine: impl SearchEngineAdapter + 'static,
    ) -> Self {
        self.search_registry
            .register_engine(index_or_model, Arc::new(engine));
        self
    }

    /// Sets the default fallback [`SearchEngineAdapter`] for `@search`.
    #[cfg(feature = "search")]
    #[must_use]
    pub fn with_default_search_engine(mut self, engine: impl SearchEngineAdapter + 'static) -> Self {
        self.search_registry.set_default_engine(Arc::new(engine));
        self
    }

    /// Registers a [`ScoutEnhancer`] under `method` for `@scoutBuilder(method: "...")`.
    #[cfg(feature = "search")]
    #[must_use]
    pub fn register_scout_builder(
        mut self,
        method: impl Into<String>,
        enhancer: impl ScoutEnhancer + 'static,
    ) -> Self {
        self.search_registry
            .register_builder(method, Arc::new(enhancer));
        self
    }

    /// Registers a closure-based [`ScoutEnhancer`] under `method` for `@scoutBuilder(method: "...")`.
    #[cfg(feature = "search")]
    #[must_use]
    pub fn register_scout_builder_fn<F>(mut self, method: impl Into<String>, enhancer: F) -> Self
    where
        F: Fn(
                &mut SearchQuery,
                Option<&Value>,
                &dyn crate::execution::GraphQLContext,
            ) -> Result<()>
            + Send
            + Sync
            + 'static,
    {
        self.search_registry.register_builder_fn(method, enhancer);
        self
    }

    /// Registers a static boolean feature flag for `@feature(name: "...")`.
    #[cfg(feature = "feature-flags")]
    #[must_use]
    pub fn register_feature_flag(mut self, name: impl Into<String>, active: bool) -> Self {
        self.feature_flags.register_static(name, active);
        self
    }

    /// Registers a context-aware async feature flag evaluator for `@feature(name: "...")`.
    #[cfg(feature = "feature-flags")]
    #[must_use]
    pub fn register_feature_flag_fn<F, Fut>(
        mut self,
        name: impl Into<String>,
        callback: F,
    ) -> Self
    where
        F: Fn(Arc<dyn crate::execution::GraphQLContext>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<bool>> + Send + 'static,
    {
        self.feature_flags.register_fn(name, callback);
        self
    }

    /// Overrides the active [`TracingDriver`] implementation (e.g. `ApolloTracing`, `FederatedTracing`).
    #[cfg(feature = "tracing")]
    #[must_use]
    pub fn with_tracing_driver(mut self, driver: impl TracingDriver + 'static) -> Self {
        self.tracing_driver = Some(Arc::new(driver));
        self
    }

    /// Explicitly registers (or overrides) a named async field resolver.
    #[must_use]
    pub fn register_resolver<F, Fut>(mut self, name: impl Into<String>, resolver: F) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Value>> + Send + 'static,
    {
        self.resolvers.insert(
            name.into(),
            Arc::new(move |args| Box::pin(resolver(args))),
        );
        self
    }

    /// Builds the merged [`LighthouseRegistry`] from `inventory` auto-discovery and
    /// explicit builder registrations (explicit registrations win on name conflicts).
    #[must_use]
    pub fn build_registry(&self) -> LighthouseRegistry {
        let mut registry = LighthouseRegistry {
            inline_schema: self.inline_schema.clone(),
            app_env: self
                .app_env_override
                .clone()
                .unwrap_or_else(|| "local".to_owned()),
            upload_local_root: self.upload_local_root.clone(),
            mocks: self.mocks.clone(),
            events: self.events.clone(),
            field_middlewares: self.field_middlewares.clone(),
            error_handlers: self.error_handlers.clone(),
            ..LighthouseRegistry::default()
        };

        if self.auto_discovery {
            for entry in inventory::iter::<ModelRegistration> {
                registry.models.insert(
                    entry.name.to_owned(),
                    ComponentEntry {
                        name: entry.name.to_owned(),
                        type_id: None,
                        metadata: (entry.metadata)(),
                    },
                );
            }
            for entry in inventory::iter::<PolicyRegistration> {
                registry.policies.insert(
                    entry.name.to_owned(),
                    ComponentEntry {
                        name: entry.name.to_owned(),
                        type_id: None,
                        metadata: (entry.metadata)(),
                    },
                );
            }
            for entry in inventory::iter::<DirectiveRegistration> {
                registry.directives.insert(
                    entry.name.to_owned(),
                    ComponentEntry {
                        name: entry.name.to_owned(),
                        type_id: None,
                        metadata: (entry.metadata)(),
                    },
                );
            }
            for entry in inventory::iter::<ScalarRegistration> {
                registry.scalars.insert(
                    entry.name.to_owned(),
                    ComponentEntry {
                        name: entry.name.to_owned(),
                        type_id: None,
                        metadata: (entry.metadata)(),
                    },
                );
            }
            for entry in inventory::iter::<EnumRegistration> {
                let instance = (entry.factory)();
                registry.enums.insert(entry.name.to_owned(), instance);
            }
            for entry in inventory::iter::<ResolverRegistration> {
                registry
                    .resolvers
                    .insert(entry.name.to_owned(), (entry.factory)());
            }
            for entry in inventory::iter::<ValidatorRegistration> {
                registry.validators.insert(
                    entry.name.to_owned(),
                    ComponentEntry {
                        name: entry.name.to_owned(),
                        type_id: None,
                        metadata: (entry.metadata)(),
                    },
                );
            }
            for entry in inventory::iter::<SubscriptionRegistration> {
                registry.subscriptions.insert(
                    entry.name.to_owned(),
                    ComponentEntry {
                        name: entry.name.to_owned(),
                        type_id: None,
                        metadata: (entry.metadata)(),
                    },
                );
            }
        }

        for entry in &self.models {
            registry.models.insert(entry.name.clone(), entry.clone());
        }
        #[cfg(feature = "database")]
        {
            for (model_name, scopes) in &self.model_scopes {
                registry
                    .model_scopes
                    .entry(model_name.clone())
                    .or_default()
                    .extend(scopes.iter().map(|(k, v)| (k.clone(), Arc::clone(v))));
            }
            for (model_name, global_scopes) in &self.model_global_scopes {
                registry
                    .model_global_scopes
                    .entry(model_name.clone())
                    .or_default()
                    .extend(
                        global_scopes
                            .iter()
                            .map(|(k, v)| (k.clone(), Arc::clone(v))),
                    );
            }
            for (model_name, builders) in &self.model_builders {
                registry
                    .model_builders
                    .entry(model_name.clone())
                    .or_default()
                    .extend(builders.iter().map(|(k, v)| (k.clone(), Arc::clone(v))));
            }
            for (model_name, relations) in &self.model_relations {
                registry
                    .model_relations
                    .entry(model_name.clone())
                    .or_default()
                    .extend(relations.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            for (alias, model_name) in &self.morph_map {
                registry.morph_map.insert(alias.clone(), model_name.clone());
            }
            for (name, builder) in &self.paginated_builders {
                registry
                    .paginated_builders
                    .insert(name.clone(), Arc::clone(builder));
            }
        }
        if let Some(pag) = &self.pagination_override {
            registry.pagination = pag.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.pagination = cfg.pagination.clone();
        }
        if let Some(bl) = self.batchload_relations_override {
            registry.batchload_relations = bl;
        } else if let Some(cfg) = &self.config_override {
            registry.batchload_relations = cfg.batchload_relations;
        }
        if let Some(tm) = self.transactional_mutations_override {
            registry.transactional_mutations = tm;
        } else if let Some(cfg) = &self.config_override {
            registry.transactional_mutations = cfg.transactional_mutations;
        }
        for entry in &self.policies {
            registry.policies.insert(entry.name.clone(), entry.clone());
        }
        for entry in &self.directives {
            registry
                .directives
                .insert(entry.name.clone(), entry.clone());
        }
        for entry in &self.scalars {
            registry.scalars.insert(entry.name.clone(), entry.clone());
        }
        for entry in &self.validators {
            registry
                .validators
                .insert(entry.name.clone(), entry.clone());
        }
        for (name, validator) in &self.validator_instances {
            registry
                .validator_instances
                .insert(name.clone(), Arc::clone(validator));
        }
        for (name, resolver) in &self.complexity_resolvers {
            registry
                .complexity_resolvers
                .insert(name.clone(), Arc::clone(resolver));
        }
        registry.rate_limiters = self.rate_limiters.clone();
        for (name, rule) in &self.async_validation_rules {
            registry
                .async_validation_rules
                .insert(name.clone(), Arc::clone(rule));
        }
        registry.validation_rules = self.validation_rules.clone();
        if let Some(sec) = &self.security_override {
            registry.security = sec.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.security = cfg.security.clone();
        }
        if let Some(wc) = &self.where_conditions_override {
            registry.where_conditions = wc.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.where_conditions = cfg.where_conditions.clone();
        }
        if let Some(ob) = &self.order_by_override {
            registry.order_by = ob.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.order_by = cfg.order_by.clone();
        }
        registry.where_operator = self.where_operator.clone();
        for (name, handler) in &self.where_conditions_handlers {
            registry
                .where_conditions_handlers
                .insert(name.clone(), Arc::clone(handler));
        }
        if let Some(guards) = &self.guards_override {
            registry.guards = guards.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.guards = cfg.guards.clone();
        }
        for (name, guard) in &self.auth_guards {
            registry.auth_guards.insert(name.clone(), Arc::clone(guard));
        }
        for (name, policy) in &self.policy_instances {
            registry
                .policy_instances
                .insert(name.clone(), Arc::clone(policy));
        }
        for (ability, gate) in &self.gates {
            registry.gates.insert(ability.clone(), Arc::clone(gate));
        }
        for (key, cb) in &self.query_policies {
            registry.query_policies.insert(key.clone(), Arc::clone(cb));
        }
        if let Some(cache) = &self.query_cache_override {
            registry.query_cache = cache.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.query_cache = QueryCache::new(cfg.query_cache.clone());
        }
        if let Some(generator) = &self.cache_key_generator {
            registry.cache_key_generator = Arc::clone(generator);
        }
        if let Some(sub_cfg) = &self.subscriptions_override {
            registry.subscriptions_config = sub_cfg.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.subscriptions_config = cfg.subscriptions.clone();
        }
        for entry in &self.subscriptions {
            registry
                .subscriptions
                .insert(entry.name.clone(), entry.clone());
        }
        #[cfg(feature = "subscriptions")]
        {
            for (name, sub) in &self.subscription_instances {
                registry
                    .subscription_instances
                    .insert(name.clone(), Arc::clone(sub));
            }
            registry.subscription_broadcaster = self.subscription_broadcaster.clone();
            registry.subscription_storage = self.subscription_storage.clone();
        }
        #[cfg(feature = "async-mutations")]
        if let Some(queue) = &self.async_mutation_queue {
            registry.async_mutation_queue = queue.clone();
        }
        if let Some(fed_cfg) = &self.federation_override {
            registry.federation_config = fed_cfg.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.federation_config = cfg.federation.clone();
        }
        if let Some(trace_cfg) = &self.tracing_override {
            registry.tracing_config = trace_cfg.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.tracing_config = cfg.tracing.clone();
        }
        #[cfg(feature = "global-id")]
        {
            if let Some(codec) = &self.global_id {
                registry.global_id = Arc::clone(codec);
            }
            registry.node_registry = self.node_registry.clone();
        }
        #[cfg(feature = "federation")]
        {
            registry.entity_resolvers = self.entity_resolvers.clone();
        }
        #[cfg(feature = "search")]
        {
            registry.search_registry = self.search_registry.clone();
        }
        #[cfg(feature = "feature-flags")]
        {
            registry.feature_flags = self.feature_flags.clone();
        }
        #[cfg(feature = "tracing")]
        {
            registry.tracing_driver = self.tracing_driver.clone();
        }
        for (name, scalar) in &self.scalar_instances {
            registry
                .scalar_instances
                .insert(name.clone(), Arc::clone(scalar));
        }
        for (name, enum_type) in &self.enums {
            registry.enums.insert(name.clone(), Arc::clone(enum_type));
        }
        for (name, type_resolver) in &self.type_resolvers {
            registry
                .type_resolvers
                .insert(name.clone(), Arc::clone(type_resolver));
        }
        for (name, dispatcher) in &self.event_dispatchers {
            registry
                .event_dispatchers
                .insert(name.clone(), Arc::clone(dispatcher));
        }
        for (name, callback) in &self.resolvers {
            registry.resolvers.insert(name.clone(), Arc::clone(callback));
        }

        registry
    }
}

impl ServiceProvider for LighthouseServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);

        if let Some(override_cfg) = &self.config_override {
            config.set(override_cfg.clone());
        }

        if let Some(schema_path) = &self.schema_path {
            config.section_mut::<LighthouseConfig>().schema_path = schema_path.clone();
        }

        if let Some(security) = &self.security_override {
            config.section_mut::<LighthouseConfig>().security = security.clone();
        }

        if let Some(pagination) = &self.pagination_override {
            config.section_mut::<LighthouseConfig>().pagination = pagination.clone();
        }

        if let Some(batchload) = self.batchload_relations_override {
            config.section_mut::<LighthouseConfig>().batchload_relations = batchload;
        }

        if let Some(transactional) = self.transactional_mutations_override {
            config.section_mut::<LighthouseConfig>().transactional_mutations = transactional;
        }

        if let Some(wc) = &self.where_conditions_override {
            config.section_mut::<LighthouseConfig>().where_conditions = wc.clone();
        }

        if let Some(ob) = &self.order_by_override {
            config.section_mut::<LighthouseConfig>().order_by = ob.clone();
        }

        if let Some(guards) = &self.guards_override {
            config.section_mut::<LighthouseConfig>().guards = guards.clone();
        }

        if let Some(sub_cfg) = &self.subscriptions_override {
            config.section_mut::<LighthouseConfig>().subscriptions = sub_cfg.clone();
        }

        if let Some(fed_cfg) = &self.federation_override {
            config.section_mut::<LighthouseConfig>().federation = fed_cfg.clone();
        }

        if let Some(trace_cfg) = &self.tracing_override {
            config.section_mut::<LighthouseConfig>().tracing = trace_cfg.clone();
        }
    }

    fn register(&self, app: &mut Registrar) {
        let mut registry = self.build_registry();
        if self.app_env_override.is_none() {
            registry.app_env = app.config().app.env.as_str().to_owned();
        }
        let cfg = app.config().section::<LighthouseConfig>();
        if self.security_override.is_none() {
            registry.security = cfg.security.clone();
        }
        if self.pagination_override.is_none() {
            registry.pagination = cfg.pagination.clone();
        }
        if self.batchload_relations_override.is_none() {
            registry.batchload_relations = cfg.batchload_relations;
        }
        if self.transactional_mutations_override.is_none() {
            registry.transactional_mutations = cfg.transactional_mutations;
        }
        if self.where_conditions_override.is_none() {
            registry.where_conditions = cfg.where_conditions.clone();
        }
        if self.order_by_override.is_none() {
            registry.order_by = cfg.order_by.clone();
        }
        if self.guards_override.is_none() {
            registry.guards = cfg.guards.clone();
        }
        if self.query_cache_override.is_none() {
            registry.query_cache = QueryCache::new(cfg.query_cache.clone());
        }
        if self.subscriptions_override.is_none() {
            registry.subscriptions_config = cfg.subscriptions.clone();
        }
        if self.federation_override.is_none() {
            registry.federation_config = cfg.federation.clone();
        }
        if self.tracing_override.is_none() {
            registry.tracing_config = cfg.tracing.clone();
        }
        app.instance(registry.mocks.clone());
        app.instance(registry.events.clone());
        app.instance(registry.rate_limiters.clone());
        app.instance(registry.query_cache.clone());
        #[cfg(feature = "async-mutations")]
        app.instance(registry.async_mutation_queue.clone());
        crate::console::register_console_commands(app.commands());
        crate::http::register_graphql_endpoint(app, &registry);
        app.instance(registry);
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let _registry = app.resolve::<LighthouseRegistry>().await?;
        Ok(())
    }
}
