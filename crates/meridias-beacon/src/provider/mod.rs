//! Laravel service provider, fluent registration builder, and `inventory` auto-discovery.

mod builder;
mod discovery;
mod registry;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

#[cfg(feature = "async-mutations")]
use crate::async_mutations::AsyncMutationQueue;
use crate::auth::{AuthGuard, GateCallback, GraphQLPolicy, QueryPolicyCallback};
use crate::cache::{CacheKeyAndTags, QueryCache};
use crate::config::{
    FederationConfig, MeridiasBeaconConfig, OrderByConfig, PaginationConfig, SecurityConfig,
    SubscriptionsConfig, TracingConfig, WhereConditionsConfig,
};
use crate::directives::{
    ComplexityResolverDirective, FieldMiddleware, MockResolverService, TypeResolver,
};
use crate::events::LifecycleEventBus;
use crate::execution::ErrorHandler;
#[cfg(feature = "feature-flags")]
use crate::feature_flags::FeatureFlagRegistry;
#[cfg(feature = "federation")]
use crate::federation::EntityResolverProvider;
#[cfg(feature = "global-id")]
use crate::global_id::{GlobalId, NodeRegistry};
use crate::scalars::{GraphQLEnum, GraphQLScalar};
#[cfg(feature = "search")]
use crate::search::SearchRegistry;
#[cfg(feature = "subscriptions")]
use crate::subscriptions::{GraphQLSubscription, SubscriptionBroadcaster, SubscriptionStorage};
#[cfg(feature = "tracing")]
use crate::tracing::TracingDriver;
use crate::validation::{AsyncValidationRule, QueryValidationRule, RateLimiterRegistry, Validator};
use crate::where_conditions::{Operator, WhereConditionsHandlerCallback};

pub use discovery::{
    BoxResolverFuture, DirectiveRegistration, FieldResolverRegistration, ModelRegistration,
    PolicyRegistration, ResolverCallback, ResolverRegistration, ScalarRegistration,
    SubscriptionRegistration, ValidatorRegistration,
};
pub use registry::{
    BoxEventFuture, ComponentEntry, EventDispatcherFn, MeridiasBeaconRegistry, RegisteredDirective,
    RegisteredModel, RegisteredPolicy, RegisteredScalar,
};

/// Laravel service provider for `meridias-beacon`.
///
/// Integrates GraphQL configuration, component discovery/registration, and
/// HTTP route mounting with `laravel::Application`.
#[derive(Clone)]
pub struct MeridiasBeaconServiceProvider {
    pub(super) schema_path: Option<PathBuf>,
    pub(super) inline_schema: Option<String>,
    pub(super) config_override: Option<MeridiasBeaconConfig>,
    pub(super) security_override: Option<SecurityConfig>,
    pub(super) pagination_override: Option<PaginationConfig>,
    pub(super) batchload_relations_override: Option<bool>,
    pub(super) transactional_mutations_override: Option<bool>,
    pub(super) where_conditions_override: Option<WhereConditionsConfig>,
    pub(super) order_by_override: Option<OrderByConfig>,
    pub(super) where_operator: Option<Arc<dyn Operator>>,
    pub(super) where_conditions_handlers: BTreeMap<String, WhereConditionsHandlerCallback>,
    pub(super) guards_override: Option<Vec<String>>,
    pub(super) auth_guards: BTreeMap<String, Arc<dyn AuthGuard>>,
    pub(super) policy_instances: BTreeMap<String, Arc<dyn GraphQLPolicy>>,
    pub(super) gates: BTreeMap<String, GateCallback>,
    pub(super) query_policies: BTreeMap<(String, String), QueryPolicyCallback>,
    pub(super) query_cache_override: Option<QueryCache>,
    pub(super) cache_key_generator: Option<Arc<dyn CacheKeyAndTags>>,
    pub(super) subscriptions_override: Option<SubscriptionsConfig>,
    pub(super) subscriptions: Vec<ComponentEntry>,
    #[cfg(feature = "subscriptions")]
    pub(super) subscription_instances: BTreeMap<String, Arc<dyn GraphQLSubscription>>,
    #[cfg(feature = "subscriptions")]
    pub(super) subscription_broadcaster: Option<Arc<dyn SubscriptionBroadcaster>>,
    #[cfg(feature = "subscriptions")]
    pub(super) subscription_storage: Option<Arc<dyn SubscriptionStorage>>,
    #[cfg(feature = "async-mutations")]
    pub(super) async_mutation_queue: Option<AsyncMutationQueue>,
    pub(super) federation_override: Option<FederationConfig>,
    pub(super) tracing_override: Option<TracingConfig>,
    #[cfg(feature = "global-id")]
    pub(super) global_id: Option<Arc<dyn GlobalId>>,
    #[cfg(feature = "global-id")]
    pub(super) node_registry: NodeRegistry,
    #[cfg(feature = "federation")]
    pub(super) entity_resolvers: EntityResolverProvider,
    #[cfg(feature = "search")]
    pub(super) search_registry: SearchRegistry,
    #[cfg(feature = "feature-flags")]
    pub(super) feature_flags: FeatureFlagRegistry,
    #[cfg(feature = "tracing")]
    pub(super) tracing_driver: Option<Arc<dyn TracingDriver>>,
    pub(super) app_env_override: Option<String>,
    pub(super) upload_local_root: Option<PathBuf>,
    pub(super) auto_discovery: bool,
    pub(super) models: Vec<ComponentEntry>,
    #[cfg(feature = "database")]
    pub(super) model_scopes: BTreeMap<String, BTreeMap<String, crate::orm::ErasedScopeCallback>>,
    #[cfg(feature = "database")]
    pub(super) model_global_scopes:
        BTreeMap<String, BTreeMap<String, crate::orm::ErasedGlobalScopeCallback>>,
    #[cfg(feature = "database")]
    pub(super) model_builders: BTreeMap<String, BTreeMap<String, crate::orm::ErasedBuilderCallback>>,
    #[cfg(feature = "database")]
    pub(super) model_relations: BTreeMap<String, BTreeMap<String, crate::orm::RelationSpec>>,
    #[cfg(feature = "database")]
    pub(super) morph_map: BTreeMap<String, String>,
    #[cfg(feature = "database")]
    pub(super) paginated_builders: BTreeMap<String, crate::orm::PaginatedBuilderFn>,
    pub(super) policies: Vec<ComponentEntry>,
    pub(super) directives: Vec<ComponentEntry>,
    pub(super) scalars: Vec<ComponentEntry>,
    pub(super) validators: Vec<ComponentEntry>,
    pub(super) validator_instances: BTreeMap<String, Arc<dyn Validator>>,
    pub(super) complexity_resolvers: BTreeMap<String, Arc<dyn ComplexityResolverDirective>>,
    pub(super) rate_limiters: RateLimiterRegistry,
    pub(super) async_validation_rules: BTreeMap<String, Arc<dyn AsyncValidationRule>>,
    pub(super) validation_rules: Vec<Arc<dyn QueryValidationRule>>,
    pub(super) scalar_instances: BTreeMap<String, Arc<dyn GraphQLScalar>>,
    pub(super) enums: BTreeMap<String, Arc<dyn GraphQLEnum>>,
    pub(super) type_resolvers: BTreeMap<String, Arc<dyn TypeResolver>>,
    pub(super) event_dispatchers: BTreeMap<String, EventDispatcherFn>,
    pub(super) resolvers: BTreeMap<String, ResolverCallback>,
    pub(super) field_resolvers: BTreeMap<String, crate::execution::FieldResolverFn>,
    pub(super) mocks: MockResolverService,
    pub(super) events: LifecycleEventBus,
    pub(super) field_middlewares: Vec<Arc<dyn FieldMiddleware>>,
    pub(super) error_handlers: Vec<Arc<dyn ErrorHandler>>,
}

impl Default for MeridiasBeaconServiceProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MeridiasBeaconServiceProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MeridiasBeaconServiceProvider")
            .field("schema_path", &self.schema_path)
            .field("has_inline_schema", &self.inline_schema.is_some())
            .field("has_config_override", &self.config_override.is_some())
            .field("auto_discovery", &self.auto_discovery)
            .field("models_count", &self.models.len())
            .field("policies_count", &self.policies.len())
            .field("directives_count", &self.directives.len())
            .field("scalars_count", &self.scalars.len())
            .field("resolvers_count", &self.resolvers.len())
            .field("field_resolvers_count", &self.field_resolvers.len())
            .finish()
    }
}

impl MeridiasBeaconServiceProvider {
    /// Creates a new [`MeridiasBeaconServiceProvider`] with `inventory` auto-discovery enabled.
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
            field_resolvers: BTreeMap::new(),
            mocks: MockResolverService::new(),
            events: LifecycleEventBus::new(),
            field_middlewares: Vec::new(),
            error_handlers: Vec::new(),
        }
    }

    /// Builds the merged [`MeridiasBeaconRegistry`] from `inventory` auto-discovery and
    /// explicit builder registrations (explicit registrations win on name conflicts).
    #[must_use]
    pub fn build_registry(&self) -> MeridiasBeaconRegistry {
        let mut registry = MeridiasBeaconRegistry {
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
            ..MeridiasBeaconRegistry::default()
        };

        if self.auto_discovery {
            discovery::collect_into_registry(&mut registry);
        }

        insert_entries(&mut registry.models, &self.models);
        #[cfg(feature = "database")]
        {
            merge_nested_arc_map(&mut registry.model_scopes, &self.model_scopes);
            merge_nested_arc_map(&mut registry.model_global_scopes, &self.model_global_scopes);
            merge_nested_arc_map(&mut registry.model_builders, &self.model_builders);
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
            extend_arc_map(&mut registry.paginated_builders, &self.paginated_builders);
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

        insert_entries(&mut registry.policies, &self.policies);
        insert_entries(&mut registry.directives, &self.directives);
        insert_entries(&mut registry.scalars, &self.scalars);
        insert_entries(&mut registry.validators, &self.validators);
        extend_arc_map(&mut registry.validator_instances, &self.validator_instances);
        extend_arc_map(&mut registry.complexity_resolvers, &self.complexity_resolvers);
        registry.rate_limiters = self.rate_limiters.clone();
        extend_arc_map(&mut registry.async_validation_rules, &self.async_validation_rules);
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
        extend_arc_map(
            &mut registry.where_conditions_handlers,
            &self.where_conditions_handlers,
        );
        if let Some(guards) = &self.guards_override {
            registry.guards = guards.clone();
        } else if let Some(cfg) = &self.config_override {
            registry.guards = cfg.guards.clone();
        }
        extend_arc_map(&mut registry.auth_guards, &self.auth_guards);
        extend_arc_map(&mut registry.policy_instances, &self.policy_instances);
        extend_arc_map(&mut registry.gates, &self.gates);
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
        insert_entries(&mut registry.subscriptions, &self.subscriptions);
        #[cfg(feature = "subscriptions")]
        {
            extend_arc_map(&mut registry.subscription_instances, &self.subscription_instances);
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
        extend_arc_map(&mut registry.scalar_instances, &self.scalar_instances);
        extend_arc_map(&mut registry.enums, &self.enums);
        extend_arc_map(&mut registry.type_resolvers, &self.type_resolvers);
        extend_arc_map(&mut registry.event_dispatchers, &self.event_dispatchers);
        extend_arc_map(&mut registry.resolvers, &self.resolvers);
        for name in self.resolvers.keys() {
            registry.field_resolvers.remove(name);
        }
        extend_arc_map(&mut registry.field_resolvers, &self.field_resolvers);

        registry
    }
}

fn insert_entries(dst: &mut BTreeMap<String, ComponentEntry>, entries: &[ComponentEntry]) {
    for entry in entries {
        dst.insert(entry.name.clone(), entry.clone());
    }
}

fn extend_arc_map<T: ?Sized>(dst: &mut BTreeMap<String, Arc<T>>, src: &BTreeMap<String, Arc<T>>) {
    for (name, item) in src {
        dst.insert(name.clone(), Arc::clone(item));
    }
}

#[cfg(feature = "database")]
fn merge_nested_arc_map<T: ?Sized>(
    dst: &mut BTreeMap<String, BTreeMap<String, Arc<T>>>,
    src: &BTreeMap<String, BTreeMap<String, Arc<T>>>,
) {
    for (model_name, items) in src {
        dst.entry(model_name.clone())
            .or_default()
            .extend(items.iter().map(|(k, v)| (k.clone(), Arc::clone(v))));
    }
}

impl ServiceProvider for MeridiasBeaconServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);

        if let Some(override_cfg) = &self.config_override {
            config.set(override_cfg.clone());
        }

        let lh = config.section_mut::<MeridiasBeaconConfig>();
        if let Some(schema_path) = &self.schema_path {
            lh.schema_path = schema_path.clone();
        }
        if let Some(security) = &self.security_override {
            lh.security = security.clone();
        }
        if let Some(pagination) = &self.pagination_override {
            lh.pagination = pagination.clone();
        }
        if let Some(batchload) = self.batchload_relations_override {
            lh.batchload_relations = batchload;
        }
        if let Some(transactional) = self.transactional_mutations_override {
            lh.transactional_mutations = transactional;
        }
        if let Some(wc) = &self.where_conditions_override {
            lh.where_conditions = wc.clone();
        }
        if let Some(ob) = &self.order_by_override {
            lh.order_by = ob.clone();
        }
        if let Some(guards) = &self.guards_override {
            lh.guards = guards.clone();
        }
        if let Some(sub_cfg) = &self.subscriptions_override {
            lh.subscriptions = sub_cfg.clone();
        }
        if let Some(fed_cfg) = &self.federation_override {
            lh.federation = fed_cfg.clone();
        }
        if let Some(trace_cfg) = &self.tracing_override {
            lh.tracing = trace_cfg.clone();
        }
    }

    fn register(&self, app: &mut Registrar) {
        let mut registry = self.build_registry();
        if self.app_env_override.is_none() {
            registry.app_env = app.config().app.env.as_str().to_owned();
        }
        let cfg = app.config().section::<MeridiasBeaconConfig>();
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
        let _registry = app.resolve::<MeridiasBeaconRegistry>().await?;
        Ok(())
    }
}
