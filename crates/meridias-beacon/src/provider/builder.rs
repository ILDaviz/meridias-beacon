//! Fluent builder methods on [`MeridiasBeaconServiceProvider`].

use std::any::{Any, TypeId};
#[cfg(feature = "database")]
use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

#[cfg(feature = "async-mutations")]
use crate::async_mutations::AsyncMutationQueue;
use crate::auth::{
    AuthGuard, AuthenticatedUser, BoxAccessFuture, BoxGuardFuture, BoxQueryAuthFuture,
    FnAuthGuard, GraphQLPolicy,
};
use crate::cache::{CacheKeyAndTags, QueryCache};
use crate::config::{
    FederationConfig, MeridiasBeaconConfig, OrderByConfig, PaginationConfig, SecurityConfig,
    SubscriptionsConfig, TracingConfig, WhereConditionsConfig,
};
use crate::directives::{ComplexityResolverDirective, FieldMiddleware, TypeResolver};
use crate::error::Result;
use crate::events::LifecycleEventBus;
use crate::execution::{ErrorHandler, ResolvedValue};
#[cfg(feature = "federation")]
use crate::federation::{BatchedEntityResolver, EntityResolver};
#[cfg(feature = "global-id")]
use crate::global_id::{GlobalId, NodeResolverFn};
use crate::scalars::{GraphQLEnum, GraphQLScalar};
#[cfg(feature = "search")]
use crate::search::{ScoutEnhancer, SearchEngineAdapter, SearchQuery};
#[cfg(feature = "subscriptions")]
use crate::subscriptions::{
    GraphQLSubscription, RegisteredSubscription, SubscriptionBroadcaster, SubscriptionStorage,
};
#[cfg(feature = "tracing")]
use crate::tracing::TracingDriver;
use crate::validation::{
    AsyncValidationRule, QueryValidationRule, RateLimiterConfig, RegisteredValidator,
    ThrottleContext, Validator,
};
use crate::where_conditions::{Operator, WhereConditionNode, WhereConditionsDirectiveConfig};

use super::MeridiasBeaconServiceProvider;
use super::registry::{
    ComponentEntry, RegisteredDirective, RegisteredModel, RegisteredPolicy, RegisteredScalar,
};

impl MeridiasBeaconServiceProvider {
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

    /// Attaches a shared [`MockResolverService`](crate::directives::MockResolverService) (useful in tests with `@mock`).
    #[must_use]
    pub fn with_mocks(mut self, mocks: crate::directives::MockResolverService) -> Self {
        self.mocks = mocks;
        self
    }

    /// Returns a reference to this provider's [`MockResolverService`](crate::directives::MockResolverService).
    #[must_use]
    pub fn mocks(&self) -> &crate::directives::MockResolverService {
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

    /// Sets the `.graphql` schema file path on [`MeridiasBeaconConfig::schema_path`].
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

    /// Replaces the default [`MeridiasBeaconConfig`] prior to application `with_config` callbacks.
    #[must_use]
    pub fn with_config(mut self, config: MeridiasBeaconConfig) -> Self {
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

    /// Explicitly registers (or overrides) a GraphQL [`Validator`] type (typically derived via `#[meridias_beacon::validator]`).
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
    /// `@whereHasConditions(handler: "...")` / `@whereDoesntHaveConditions(handler: "...")` callback.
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

    /// Explicitly registers a [`RegisteredSubscription`] type `S` (usually annotated with `#[meridias_beacon::subscription]`).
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

    /// Overrides the Relay [`GlobalId`] encoder/decoder (defaults to [`Base64GlobalId`](crate::global_id::Base64GlobalId)).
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

    /// Explicitly registers (or overrides) a context-aware async field resolver receiving
    /// the parent [`ResolvedValue`] and [`ResolveInfo`](crate::execution::ResolveInfo).
    #[must_use]
    pub fn register_field_resolver<F, Fut>(
        mut self,
        name: impl Into<String>,
        resolver: F,
    ) -> Self
    where
        F: Fn(ResolvedValue, crate::execution::ResolveInfo) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        self.field_resolvers.insert(
            name.into(),
            Arc::new(move |root, info| Box::pin(resolver(root, info))),
        );
        self
    }
}
