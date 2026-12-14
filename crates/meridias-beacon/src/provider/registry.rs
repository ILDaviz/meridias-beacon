//! Consolidated GraphQL component registry and explicit registration traits.

use std::any::{Any, TypeId};
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

#[cfg(feature = "async-mutations")]
use crate::async_mutations::AsyncMutationQueue;
use crate::auth::{AuthGuard, GateCallback, GraphQLPolicy, QueryPolicyCallback};
use crate::cache::{CacheKeyAndTags, CacheKeyAndTagsGenerator, QueryCache};
use crate::config::{
    FederationConfig, OrderByConfig, PaginationConfig, SecurityConfig, SubscriptionsConfig,
    TracingConfig, WhereConditionsConfig,
};
use crate::directives::{
    ComplexityResolverDirective, FieldMiddleware, MockResolverService, TypeResolver,
};
use crate::error::Result;
use crate::events::LifecycleEventBus;
use crate::execution::{ErrorHandler, ResolvedValue};
#[cfg(feature = "feature-flags")]
use crate::feature_flags::FeatureFlagRegistry;
#[cfg(feature = "federation")]
use crate::federation::EntityResolverProvider;
#[cfg(feature = "global-id")]
use crate::global_id::{Base64GlobalId, GlobalId, NodeRegistry};
use crate::scalars::{GraphQLEnum, GraphQLScalar};
#[cfg(feature = "search")]
use crate::search::SearchRegistry;
#[cfg(feature = "subscriptions")]
use crate::subscriptions::{GraphQLSubscription, SubscriptionBroadcaster, SubscriptionStorage};
#[cfg(feature = "tracing")]
use crate::tracing::TracingDriver;
use crate::validation::{AsyncValidationRule, QueryValidationRule, RateLimiterRegistry, Validator};
use crate::where_conditions::{Operator, WhereConditionsHandlerCallback};

use super::discovery::ResolverCallback;

/// Boxed future returned by registered `@event` dispatchers.
pub type BoxEventFuture<'a> = Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

/// Type-erased `@event` dispatcher callback receiving `(resolved_value, field_args)`.
pub type EventDispatcherFn =
    Arc<dyn Fn(ResolvedValue, Value) -> BoxEventFuture<'static> + Send + Sync + 'static>;

/// Trait for models that can be registered explicitly on [`MeridiasBeaconServiceProvider`](super::MeridiasBeaconServiceProvider).
///
/// Typically implemented automatically by `#[meridias_beacon::model]`.
pub trait RegisteredModel: Send + Sync + 'static {
    /// Exact GraphQL/Rust model name.
    fn model_name() -> &'static str;

    /// Optional type-erased model metadata descriptor (for ORM adapters).
    fn model_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Trait for authorization policies that can be registered explicitly on [`MeridiasBeaconServiceProvider`](super::MeridiasBeaconServiceProvider).
///
/// Typically implemented automatically by `#[meridias_beacon::policy]`.
pub trait RegisteredPolicy: Send + Sync + 'static {
    /// Exact policy name (e.g. `"PostPolicy"` or `"Post"`).
    fn policy_name() -> &'static str;

    /// Optional type-erased policy descriptor.
    fn policy_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Trait for custom SDL directives that can be registered explicitly on [`MeridiasBeaconServiceProvider`](super::MeridiasBeaconServiceProvider).
///
/// Typically implemented automatically by `#[meridias_beacon::directive]`.
pub trait RegisteredDirective: Send + Sync + 'static {
    /// Exact directive name without leading `@`.
    fn directive_name() -> &'static str;

    /// Optional type-erased directive factory/instance.
    fn directive_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Trait for custom GraphQL scalars that can be registered explicitly on [`MeridiasBeaconServiceProvider`](super::MeridiasBeaconServiceProvider).
///
/// Typically implemented automatically by `#[meridias_beacon::scalar]`.
pub trait RegisteredScalar: Send + Sync + 'static {
    /// Exact scalar type name in SDL.
    fn scalar_name() -> &'static str;

    /// Optional type-erased scalar implementation.
    fn scalar_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Registered component metadata stored in [`MeridiasBeaconRegistry`].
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
/// [`MeridiasBeaconServiceProvider::register`](super::MeridiasBeaconServiceProvider).
#[derive(Clone)]
pub struct MeridiasBeaconRegistry {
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
    /// Context-aware field resolvers receiving parent value and [`ResolveInfo`](crate::execution::ResolveInfo).
    pub field_resolvers: BTreeMap<String, crate::execution::FieldResolverFn>,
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
    /// Default authentication guard names checked by `@guard` (synced from `MeridiasBeaconConfig::guards`).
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
    /// Apollo Federation settings (synced from `MeridiasBeaconConfig::federation`).
    pub federation_config: FederationConfig,
    /// Query tracing settings (synced from `MeridiasBeaconConfig::tracing`).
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

impl Default for MeridiasBeaconRegistry {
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
            field_resolvers: BTreeMap::new(),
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

impl fmt::Debug for MeridiasBeaconRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MeridiasBeaconRegistry")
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
            .field(
                "field_resolvers",
                &self.field_resolvers.keys().collect::<Vec<_>>(),
            )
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
