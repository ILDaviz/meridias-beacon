//! Executable GraphQL schema wrapper, `ResolveInfo`, and resolver/middleware/error-handler wiring.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use apollo_compiler::Schema;
use apollo_compiler::ast::Directive;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::{DiagnosticList, Valid};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::ast::{ASTBuilder, DocumentAST};
use crate::auth::{
    AuthGuard, AuthenticatedUser, AuthenticationErrorHandler, AuthorizationErrorHandler,
    GraphQLPolicy, GuardRegistry, PolicyRegistry, RequestAuthCache,
};
use crate::cache::{CacheKeyAndTags, CacheKeyAndTagsGenerator, QueryCache};
use crate::config::{
    FederationConfig, MeridiasBeaconConfig, NamespacesConfig, OrderByConfig, PaginationConfig,
    SecurityConfig, TracingConfig, WhereConditionsConfig,
};
use crate::directives::contracts::{ComplexityResolverDirective, FieldMiddleware, TypeResolver};
use crate::directives::mock::MockResolverService;
use crate::directives::soft_deletes::SoftDeletesManipulator;
use crate::directives::void::VoidManipulator;
use crate::directives::types::{ClientDirective, DetectDeprecatedUsage, ScalarDirective};
use crate::error::{MeridiasBeaconError, Result};
use crate::events::LifecycleEventBus;
use crate::order_by::OrderByManipulator;
use crate::pagination::PaginationManipulator;
use crate::provider::{EventDispatcherFn, MeridiasBeaconRegistry};
use crate::scalars::{EnumRegistry, GraphQLEnum, GraphQLScalar, LaravelEnumType, ScalarRegistry};
use crate::validation::{
    AsyncValidationRule, CacheableValidationRulesProvider, QueryValidationContext,
    QueryValidationRule, RateLimiterConfig, RateLimiterRegistry, ThrottleContext, ValidationEngine,
    ValidationRulesProvider, Validator, ValidatorRegistry,
};
use crate::where_conditions::{
    Operator, WhereConditionNode, WhereConditionsHandler, WhereConditionsHandlerCallback,
    WhereConditionsManipulator, WhereDoesntHaveConditionsManipulator, WhereHasConditionsManipulator,
};
use crate::auth::WhereAuthDirective;

use super::ResolvedValue;
use super::arguments::ArgumentSet;
use super::context::{GraphQLContext, ResolverProvider, UserGraphQLContext};
use super::error_handler::{ErrorHandler, ReportingErrorHandler};
use super::introspection::IntrospectionFilter;

#[cfg(feature = "database")]
use crate::orm::{ModelBinding, ModelRegistry};
#[cfg(feature = "subscriptions")]
use crate::subscriptions::SubscriptionService;
#[cfg(feature = "async-mutations")]
use crate::async_mutations::AsyncMutationQueue;
#[cfg(feature = "global-id")]
use crate::global_id::{Base64GlobalId, GlobalId, NodeRegistry};
#[cfg(feature = "federation")]
use crate::federation::EntityResolverProvider;
#[cfg(feature = "search")]
use crate::search::SearchRegistry;
#[cfg(feature = "feature-flags")]
use crate::feature_flags::FeatureFlagRegistry;
#[cfg(feature = "tracing")]
use crate::tracing::TracingDriver;

/// Boxed future returned by an execution-level field resolver.
pub type BoxFieldFuture<'a> = Pin<Box<dyn Future<Output = Result<ResolvedValue>> + Send + 'a>>;

/// Argument map coerced from GraphQL query arguments and variables.
pub type ArgumentMap = BTreeMap<String, JsonValue>;

/// Pre-evaluated `@whereAuth` and `@canQuery` filters applied to ORM `QuerySpec`s.
#[derive(Debug, Clone, Default)]
pub(crate) struct QueryAuthContext {
    pub(crate) where_auth_user_id: Option<String>,
    pub(crate) where_auth_directive: Option<WhereAuthDirective>,
    pub(crate) can_query_conditions: Vec<WhereConditionNode>,
}

/// Context passed to a field resolver during GraphQL execution.
#[derive(Debug, Clone)]
pub struct ResolveInfo {
    /// GraphQL parent type name (e.g. `"Query"` or `"Post"`).
    pub parent_type: String,
    /// GraphQL field name in SDL.
    pub field_name: String,
    /// GraphQL return type string (e.g. `"[Post!]!"`).
    pub return_type: String,
    /// Execution path from the root operation.
    pub path: Vec<JsonValue>,
    /// Direct child field names requested in this field's selection set.
    pub selection_fields: Vec<String>,
    /// Coerced operation variable values.
    pub variable_values: JsonMap<String, JsonValue>,
    /// Structured recursive argument tree preserving SDL directives.
    pub argument_set: ArgumentSet,
    /// Coerced field arguments (exact SDL argument names, or `@rename`d Rust names).
    pub args: ArgumentMap,
    /// Client-side directives attached to this executable field selection.
    pub client_directives: Vec<ClientDirective>,
    /// Models resolved via `@bind` on arguments of this field (when `database` is enabled).
    #[cfg(feature = "database")]
    pub bound_models: BTreeMap<String, ModelBinding>,
    /// Shared execution context (`HttpGraphQLContext` or `UserGraphQLContext`).
    pub context: Arc<dyn GraphQLContext>,
}

impl ResolveInfo {
    /// Creates a minimal [`ResolveInfo`] for programmatic resolver invocations or tests.
    #[must_use]
    pub fn simple(
        parent_type: impl Into<String>,
        field_name: impl Into<String>,
        args: ArgumentMap,
    ) -> Self {
        Self {
            parent_type: parent_type.into(),
            field_name: field_name.into(),
            return_type: String::new(),
            path: Vec::new(),
            selection_fields: Vec::new(),
            variable_values: JsonMap::new(),
            argument_set: ArgumentSet::new(),
            args,
            client_directives: Vec::new(),
            #[cfg(feature = "database")]
            bound_models: BTreeMap::new(),
            context: Arc::new(UserGraphQLContext::new()),
        }
    }

    /// Returns a single resolved `@bind` model instance for argument `name`, if present.
    #[cfg(feature = "database")]
    #[must_use]
    pub fn bound_model(&self, name: &str) -> Option<&Arc<dyn super::GraphQLObject>> {
        self.bound_models
            .get(name)
            .and_then(ModelBinding::as_single)
    }

    /// Returns the list of resolved `@bind` model instances for list argument `name`.
    #[cfg(feature = "database")]
    #[must_use]
    pub fn bound_many(&self, name: &str) -> &[Arc<dyn super::GraphQLObject>] {
        self.bound_models
            .get(name)
            .map_or(&[], ModelBinding::as_many)
    }
}

/// Async field resolver callback returning a hybrid [`ResolvedValue`].
pub type FieldResolverFn =
    Arc<dyn Fn(ResolvedValue, ResolveInfo) -> BoxFieldFuture<'static> + Send + Sync + 'static>;

/// Precomputed schema-wide presence flags so leaf field execution skips
/// O(schema/directive) checks when a feature directive is never used anywhere in the SDL.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SchemaFastFlags {
    pub(crate) has_visibility_directives: bool,
    pub(crate) has_feature_directives: bool,
    pub(crate) has_global_id_directives: bool,
    pub(crate) has_tracing_directives: bool,
    pub(crate) has_cache_control_directives: bool,
    pub(crate) has_object_guard_directives: bool,
    pub(crate) has_object_namespace_directives: bool,
    pub(crate) has_complexity_directives: bool,
    pub(crate) has_select_directive: bool,
}

impl SchemaFastFlags {
    fn compute(schema: &Schema) -> Self {
        let mut flags = Self::default();
        for ty in schema.types.values() {
            let td = ty.directives();
            if td.has("hide") || td.has("show") {
                flags.has_visibility_directives = true;
            }
            if td.has("feature") {
                flags.has_feature_directives = true;
            }
            if td.has("tracing") {
                flags.has_tracing_directives = true;
            }
            if td.has("cacheControl") {
                flags.has_cache_control_directives = true;
            }
            if td.has("guard") {
                flags.has_object_guard_directives = true;
            }
            if td.has("namespace") || td.has("namespaced") {
                flags.has_object_namespace_directives = true;
            }
            if td.has("select") {
                flags.has_select_directive = true;
            }
            match ty {
                ExtendedType::Object(obj) => {
                    for f in obj.fields.values() {
                        if f.directives.has("hide") || f.directives.has("show") {
                            flags.has_visibility_directives = true;
                        }
                        if f.directives.has("feature")
                            || f.arguments.iter().any(|a| a.directives.has("feature"))
                        {
                            flags.has_feature_directives = true;
                        }
                        if f.directives.has("globalId") {
                            flags.has_global_id_directives = true;
                        }
                        if f.directives.has("tracing") {
                            flags.has_tracing_directives = true;
                        }
                        if f.directives.has("cacheControl") {
                            flags.has_cache_control_directives = true;
                        }
                        if f.directives.has("complexity") {
                            flags.has_complexity_directives = true;
                        }
                        if f.directives.has("select") {
                            flags.has_select_directive = true;
                        }
                    }
                }
                ExtendedType::Interface(iface) => {
                    for f in iface.fields.values() {
                        if f.directives.has("hide") || f.directives.has("show") {
                            flags.has_visibility_directives = true;
                        }
                        if f.directives.has("feature")
                            || f.arguments.iter().any(|a| a.directives.has("feature"))
                        {
                            flags.has_feature_directives = true;
                        }
                        if f.directives.has("globalId") {
                            flags.has_global_id_directives = true;
                        }
                        if f.directives.has("tracing") {
                            flags.has_tracing_directives = true;
                        }
                        if f.directives.has("cacheControl") {
                            flags.has_cache_control_directives = true;
                        }
                        if f.directives.has("complexity") {
                            flags.has_complexity_directives = true;
                        }
                        if f.directives.has("select") {
                            flags.has_select_directive = true;
                        }
                    }
                }
                _ => {}
            }
        }
        flags
    }
}

/// Compiled and validated GraphQL executable schema backed by `apollo-compiler 1.33.1`.
#[derive(Clone)]
pub struct ExecutableSchema {
    schema: Valid<Schema>,
    resolvers: ResolverProvider,
    scalars: ScalarRegistry,
    enums: EnumRegistry,
    type_resolvers: BTreeMap<String, Arc<dyn TypeResolver>>,
    event_dispatchers: BTreeMap<String, EventDispatcherFn>,
    app_env: String,
    upload_local_root: Option<PathBuf>,
    namespaces: NamespacesConfig,
    namespaces_overridden: bool,
    pagination: PaginationConfig,
    pagination_overridden: bool,
    batchload_relations: bool,
    transactional_mutations: bool,
    transactional_mutations_overridden: bool,
    metadata: BTreeMap<String, JsonValue>,
    where_conditions_config: WhereConditionsConfig,
    where_conditions_overridden: bool,
    order_by_config: OrderByConfig,
    order_by_overridden: bool,
    where_operator: Option<Arc<dyn Operator>>,
    where_conditions_handlers: BTreeMap<String, WhereConditionsHandlerCallback>,
    mocks: MockResolverService,
    events: LifecycleEventBus,
    deprecated_usage: DetectDeprecatedUsage,
    security: SecurityConfig,
    complexity_resolvers: BTreeMap<String, Arc<dyn ComplexityResolverDirective>>,
    rate_limiters: RateLimiterRegistry,
    validators: ValidatorRegistry,
    async_validation_rules: BTreeMap<String, Arc<dyn AsyncValidationRule>>,
    validation_engine: ValidationEngine,
    validation_rules: Vec<Arc<dyn QueryValidationRule>>,
    field_middlewares: Vec<Arc<dyn FieldMiddleware>>,
    directive_middlewares: BTreeMap<String, Vec<Arc<dyn FieldMiddleware>>>,
    error_handlers: Vec<Arc<dyn ErrorHandler>>,
    introspection_filter: IntrospectionFilter,
    guards: GuardRegistry,
    guards_overridden: bool,
    policies: PolicyRegistry,
    query_cache: QueryCache,
    cache_key_generator: Arc<dyn CacheKeyAndTags>,
    schema_fingerprint: String,
    schema_flags: SchemaFastFlags,
    #[cfg(feature = "database")]
    custom_select_override: bool,
    #[cfg(feature = "subscriptions")]
    subscription_service: SubscriptionService,
    #[cfg(feature = "async-mutations")]
    async_mutation_queue: AsyncMutationQueue,
    federation_config: FederationConfig,
    tracing_config: TracingConfig,
    #[cfg(feature = "global-id")]
    global_id: Arc<dyn GlobalId>,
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
    #[cfg(feature = "database")]
    models: ModelRegistry,
}

impl fmt::Debug for ExecutableSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut dbg = f.debug_struct("ExecutableSchema");
        dbg.field("types_count", &self.schema.types.len())
            .field("resolvers", &self.resolvers.keys())
            .field("scalars_count", &self.scalars.len())
            .field("enums_count", &self.enums.len())
            .field(
                "type_resolvers",
                &self.type_resolvers.keys().collect::<Vec<_>>(),
            )
            .field(
                "event_dispatchers",
                &self.event_dispatchers.keys().collect::<Vec<_>>(),
            )
            .field("app_env", &self.app_env)
            .field("mocks", &self.mocks)
            .field("deprecated_usage", &self.deprecated_usage)
            .field("security", &self.security)
            .field(
                "complexity_resolvers",
                &self.complexity_resolvers.keys().collect::<Vec<_>>(),
            )
            .field("rate_limiters", &self.rate_limiters)
            .field("validators", &self.validators)
            .field(
                "async_validation_rules",
                &self.async_validation_rules.keys().collect::<Vec<_>>(),
            )
            .field("validation_rules_count", &self.validation_rules.len())
            .field("field_middlewares_count", &self.field_middlewares.len())
            .field("error_handlers_count", &self.error_handlers.len())
            .field("where_conditions_config", &self.where_conditions_config)
            .field("order_by_config", &self.order_by_config)
            .field(
                "where_conditions_handlers",
                &self.where_conditions_handlers.keys().collect::<Vec<_>>(),
            )
            .field("guards", &self.guards)
            .field("policies", &self.policies)
            .field("query_cache", &self.query_cache)
            .field("cache_key_generator", &self.cache_key_generator)
            .field("schema_fingerprint", &self.schema_fingerprint);
        #[cfg(feature = "database")]
        dbg.field("models_count", &self.models.len());
        dbg.finish()
    }
}

impl ExecutableSchema {
    /// Wraps an already-validated `apollo_compiler::Schema` together with resolvers,
    /// scalars, enums, type resolvers, event dispatchers, mocks, events, field middlewares,
    /// error handlers, and ORM models from `registry`.
    #[must_use]
    pub fn from_valid_schema(schema: Valid<Schema>, registry: &MeridiasBeaconRegistry) -> Self {
        let mut directive_middlewares: BTreeMap<String, Vec<Arc<dyn FieldMiddleware>>> =
            BTreeMap::new();
        for (name, component) in &registry.directives {
            if let Some(meta) = &component.metadata
                && let Some(mw) = meta.downcast_ref::<Arc<dyn FieldMiddleware>>()
            {
                directive_middlewares
                    .entry(name.clone())
                    .or_default()
                    .push(Arc::clone(mw));
            }
        }

        let mut enums = EnumRegistry::from_meridias_beacon_registry(registry);
        register_sdl_enums(&schema, &mut enums);

        let introspection_filter = IntrospectionFilter::new().with_app_env(registry.app_env.clone());
        let validators = ValidatorRegistry::from_registry(registry);
        let async_validation_rules = registry.async_validation_rules.clone();
        let validation_engine = build_validation_engine(&validators, &async_validation_rules);

        let mut guards = GuardRegistry::with_default_guards(registry.guards.clone());
        for guard in registry.auth_guards.values() {
            guards.register(Arc::clone(guard));
        }
        let guards_overridden =
            !registry.guards.is_empty() && registry.guards != vec!["web".to_owned()];
        let policies = PolicyRegistry::from_meridias_beacon_registry(registry);
        let schema_fingerprint = compute_schema_fingerprint(&schema);
        let schema_flags = SchemaFastFlags::compute(&schema);
        #[cfg(feature = "database")]
        let custom_select_override = registry.directives.contains_key("select")
            || inventory::iter::<crate::provider::DirectiveRegistration>()
                .any(|reg| reg.name == "select");

        Self {
            schema,
            resolvers: ResolverProvider::from_registry(registry),
            scalars: ScalarRegistry::from_meridias_beacon_registry(registry),
            enums,
            type_resolvers: registry.type_resolvers.clone(),
            event_dispatchers: registry.event_dispatchers.clone(),
            app_env: registry.app_env.clone(),
            upload_local_root: registry.upload_local_root.clone(),
            namespaces: NamespacesConfig::default(),
            namespaces_overridden: false,
            pagination: registry.pagination.clone(),
            pagination_overridden: false,
            batchload_relations: registry.batchload_relations,
            transactional_mutations: registry.transactional_mutations,
            transactional_mutations_overridden: false,
            metadata: BTreeMap::new(),
            where_conditions_config: registry.where_conditions.clone(),
            where_conditions_overridden: false,
            order_by_config: registry.order_by.clone(),
            order_by_overridden: false,
            where_operator: registry.where_operator.clone(),
            where_conditions_handlers: registry.where_conditions_handlers.clone(),
            mocks: registry.mocks.clone(),
            events: registry.events.clone(),
            deprecated_usage: DetectDeprecatedUsage::new(),
            security: registry.security.clone(),
            complexity_resolvers: registry.complexity_resolvers.clone(),
            rate_limiters: registry.rate_limiters.clone(),
            validators,
            async_validation_rules,
            validation_engine,
            validation_rules: registry.validation_rules.clone(),
            field_middlewares: registry.field_middlewares.clone(),
            directive_middlewares,
            error_handlers: registry.error_handlers.clone(),
            introspection_filter,
            guards,
            guards_overridden,
            policies,
            query_cache: registry.query_cache.clone(),
            cache_key_generator: Arc::clone(&registry.cache_key_generator),
            schema_fingerprint,
            schema_flags,
            #[cfg(feature = "database")]
            custom_select_override,
            #[cfg(feature = "subscriptions")]
            subscription_service: SubscriptionService::from_config_and_registry(
                &registry.subscriptions_config,
                registry,
            ),
            #[cfg(feature = "async-mutations")]
            async_mutation_queue: registry.async_mutation_queue.clone(),
            federation_config: registry.federation_config.clone(),
            tracing_config: registry.tracing_config.clone(),
            #[cfg(feature = "global-id")]
            global_id: Arc::clone(&registry.global_id),
            #[cfg(feature = "global-id")]
            node_registry: registry.node_registry.clone(),
            #[cfg(feature = "federation")]
            entity_resolvers: registry.entity_resolvers.clone(),
            #[cfg(feature = "search")]
            search_registry: registry.search_registry.clone(),
            #[cfg(feature = "feature-flags")]
            feature_flags: registry.feature_flags.clone(),
            #[cfg(feature = "tracing")]
            tracing_driver: registry.tracing_driver.clone(),
            #[cfg(feature = "database")]
            models: ModelRegistry::from_meridias_beacon_registry(registry),
        }
    }

    /// Parses and validates an SDL string together with Lighthouse's built-in
    /// [`crate::DEFAULT_SCHEMA`], wiring resolvers and ORM models from `registry`.
    pub fn from_sdl(sdl: &str, registry: &MeridiasBeaconRegistry) -> Result<Self> {
        let schema = parse_and_validate_sdl(sdl)?;
        Ok(Self::from_valid_schema(schema, registry))
    }

    /// Parses and validates an SDL string without a [`MeridiasBeaconRegistry`]
    /// (useful for unit tests; auto-discovers ORM models, scalars, enums, and validators via `inventory`).
    pub fn parse(sdl: &str) -> Result<Self> {
        let (schema, metadata) = parse_and_validate_document(sdl)?;
        let mut enums = EnumRegistry::from_inventory();
        register_sdl_enums(&schema, &mut enums);
        let validators = ValidatorRegistry::from_inventory();
        let async_validation_rules = BTreeMap::new();
        let validation_engine = build_validation_engine(&validators, &async_validation_rules);
        let schema_fingerprint = compute_schema_fingerprint(&schema);
        let schema_flags = SchemaFastFlags::compute(&schema);

        Ok(Self {
            schema,
            resolvers: ResolverProvider::new(),
            scalars: ScalarRegistry::from_inventory(),
            enums,
            type_resolvers: BTreeMap::new(),
            event_dispatchers: BTreeMap::new(),
            app_env: "local".to_owned(),
            upload_local_root: None,
            namespaces: NamespacesConfig::default(),
            namespaces_overridden: false,
            pagination: PaginationConfig::default(),
            pagination_overridden: false,
            batchload_relations: true,
            transactional_mutations: true,
            transactional_mutations_overridden: false,
            metadata,
            where_conditions_config: WhereConditionsConfig::default(),
            where_conditions_overridden: false,
            order_by_config: OrderByConfig::default(),
            order_by_overridden: false,
            where_operator: None,
            where_conditions_handlers: BTreeMap::new(),
            mocks: MockResolverService::new(),
            events: LifecycleEventBus::new(),
            deprecated_usage: DetectDeprecatedUsage::new(),
            security: SecurityConfig::default(),
            complexity_resolvers: BTreeMap::new(),
            rate_limiters: RateLimiterRegistry::new(),
            validators,
            async_validation_rules,
            validation_engine,
            validation_rules: Vec::new(),
            field_middlewares: Vec::new(),
            directive_middlewares: BTreeMap::new(),
            error_handlers: vec![
                Arc::new(AuthenticationErrorHandler::new()),
                Arc::new(AuthorizationErrorHandler::new()),
                Arc::new(ReportingErrorHandler::new()),
            ],
            introspection_filter: IntrospectionFilter::new().with_app_env("local"),
            guards: GuardRegistry::new(),
            guards_overridden: false,
            policies: PolicyRegistry::from_inventory(),
            query_cache: QueryCache::default(),
            cache_key_generator: Arc::new(CacheKeyAndTagsGenerator::new()),
            schema_fingerprint,
            schema_flags,
            #[cfg(feature = "database")]
            custom_select_override: false,
            #[cfg(feature = "subscriptions")]
            subscription_service: SubscriptionService::from_config_and_registry(
                &crate::config::SubscriptionsConfig::default(),
                &MeridiasBeaconRegistry::default(),
            ),
            #[cfg(feature = "async-mutations")]
            async_mutation_queue: AsyncMutationQueue::new(),
            federation_config: FederationConfig::default(),
            tracing_config: TracingConfig::default(),
            #[cfg(feature = "global-id")]
            global_id: Arc::new(Base64GlobalId),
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
            #[cfg(feature = "database")]
            models: ModelRegistry::from_inventory(),
        })
    }

    #[cfg(feature = "database")]
    pub(crate) const fn uses_select_projection(&self) -> bool {
        self.schema_flags.has_select_directive && !self.custom_select_override
    }

    #[cfg(feature = "database")]
    pub(crate) const fn has_custom_select_override(&self) -> bool {
        self.custom_select_override
    }

    /// Registers a custom async field resolver by key (e.g. `"Query.hello"` or `"hello"`).
    pub fn register_resolver<F, Fut>(&mut self, name: impl Into<String>, resolver: F)
    where
        F: Fn(ResolvedValue, ResolveInfo) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        self.resolvers.register(name, resolver);
    }

    /// Returns a reference to the [`ResolverProvider`].
    #[must_use]
    pub fn resolvers(&self) -> &ResolverProvider {
        &self.resolvers
    }

    /// Registers a [`GraphQLScalar`] under its own name.
    pub fn register_scalar(&mut self, scalar: Arc<dyn GraphQLScalar>) {
        self.scalars.register(scalar);
    }

    /// Registers a [`GraphQLScalar`] under an explicit SDL or `@scalar(class: ...)` name.
    pub fn register_scalar_under(&mut self, name: impl Into<String>, scalar: Arc<dyn GraphQLScalar>) {
        self.scalars.register_under(name, scalar);
    }

    /// Returns the [`ScalarRegistry`].
    #[must_use]
    pub fn scalars(&self) -> &ScalarRegistry {
        &self.scalars
    }

    /// Returns a mutable reference to the [`ScalarRegistry`].
    pub fn scalars_mut(&mut self) -> &mut ScalarRegistry {
        &mut self.scalars
    }

    /// Resolves the [`GraphQLScalar`] implementation for an SDL scalar type name,
    /// honoring `@scalar(class: ...)` if present on the scalar definition.
    #[must_use]
    pub fn scalar_for(&self, sdl_scalar_name: &str) -> Option<&Arc<dyn GraphQLScalar>> {
        if let Some(ExtendedType::Scalar(scalar_def)) = self.schema.types.get(sdl_scalar_name)
            && let Some(dir) = scalar_def.directives.get("scalar")
            && let Some(scalar_dir) = ScalarDirective::from_directive(&dir.node)
            && let Some(impl_ref) = self.scalars.get(&scalar_dir.class)
        {
            return Some(impl_ref);
        }
        self.scalars.get(sdl_scalar_name)
    }

    /// Registers a [`GraphQLEnum`] mapping.
    pub fn register_enum(&mut self, enum_type: Arc<dyn GraphQLEnum>) {
        self.enums.register(enum_type);
    }

    /// Returns the [`EnumRegistry`].
    #[must_use]
    pub fn enums(&self) -> &EnumRegistry {
        &self.enums
    }

    /// Returns a mutable reference to the [`EnumRegistry`].
    pub fn enums_mut(&mut self) -> &mut EnumRegistry {
        &mut self.enums
    }

    /// Registers a custom [`TypeResolver`] under `name` (for `@interface` / `@union`).
    pub fn register_type_resolver(
        &mut self,
        name: impl Into<String>,
        resolver: Arc<dyn TypeResolver>,
    ) {
        self.type_resolvers.insert(name.into(), resolver);
    }

    /// Returns the registered custom [`TypeResolver`]s.
    #[must_use]
    pub fn type_resolvers(&self) -> &BTreeMap<String, Arc<dyn TypeResolver>> {
        &self.type_resolvers
    }

    /// Registers an async `@event(dispatch: "...")` callback under `name`.
    pub fn register_event_dispatcher<F, Fut>(
        &mut self,
        name: impl Into<String>,
        dispatcher: F,
    ) where
        F: Fn(ResolvedValue, JsonValue) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.event_dispatchers.insert(
            name.into(),
            Arc::new(move |val, args| Box::pin(dispatcher(val, args))),
        );
    }

    /// Returns all registered `@event` dispatchers.
    #[must_use]
    pub fn event_dispatchers(&self) -> &BTreeMap<String, EventDispatcherFn> {
        &self.event_dispatchers
    }

    /// Sets the active application environment name for `@hide` / `@show` visibility checks.
    pub fn set_app_env(&mut self, app_env: impl Into<String>) {
        let env = app_env.into();
        self.app_env = env.clone();
        self.introspection_filter.app_env = Some(env);
    }

    /// Returns the active application environment name.
    #[must_use]
    pub fn app_env(&self) -> &str {
        &self.app_env
    }

    /// Configures a local filesystem root override for `@upload` (useful in standalone tests).
    pub fn set_upload_local_root(&mut self, root: impl Into<PathBuf>) {
        self.upload_local_root = Some(root.into());
    }

    /// Returns the configured local filesystem root override for `@upload`, if any.
    #[must_use]
    pub fn upload_local_root(&self) -> Option<&PathBuf> {
        self.upload_local_root.as_ref()
    }

    /// Overrides the [`NamespacesConfig`] used by `@namespaced`.
    pub fn set_namespaces(&mut self, namespaces: NamespacesConfig) {
        self.namespaces = namespaces;
        self.namespaces_overridden = true;
    }

    /// Returns the effective [`NamespacesConfig`] (falling back to the active Laravel app's
    /// `MeridiasBeaconConfig::namespaces` when not explicitly overridden).
    #[must_use]
    pub fn effective_namespaces(&self) -> Cow<'_, NamespacesConfig> {
        if !self.namespaces_overridden
            && laravel::context::Context::current().is_some()
            && let Some(cfg) = laravel::config().get::<MeridiasBeaconConfig>()
        {
            return Cow::Owned(cfg.namespaces.clone());
        }
        Cow::Borrowed(&self.namespaces)
    }

    /// Overrides the [`PaginationConfig`] used by `@paginate` and paginated relations.
    pub fn set_pagination(&mut self, pagination: PaginationConfig) {
        self.pagination = pagination;
        self.pagination_overridden = true;
    }

    /// Returns the configured [`PaginationConfig`].
    #[must_use]
    pub const fn pagination(&self) -> &PaginationConfig {
        &self.pagination
    }

    /// Returns the effective [`PaginationConfig`] (falling back to the active Laravel app's
    /// `MeridiasBeaconConfig::pagination` when not explicitly overridden).
    #[must_use]
    pub fn effective_pagination(&self) -> Cow<'_, PaginationConfig> {
        if !self.pagination_overridden
            && laravel::context::Context::current().is_some()
            && let Some(cfg) = laravel::config().get::<MeridiasBeaconConfig>()
        {
            return Cow::Owned(cfg.pagination.clone());
        }
        Cow::Borrowed(&self.pagination)
    }

    /// Sets whether anti-N+1 relation cohort batching is enabled for this schema.
    pub fn set_batchload_relations(&mut self, enabled: bool) {
        self.batchload_relations = enabled;
    }

    /// Returns whether anti-N+1 relation cohort batching is enabled.
    #[must_use]
    pub fn effective_batchload_relations(&self) -> bool {
        if self.batchload_relations
            && laravel::context::Context::current().is_some()
            && let Some(cfg) = laravel::config().get::<MeridiasBeaconConfig>()
        {
            return cfg.batchload_relations;
        }
        self.batchload_relations
    }

    /// Sets whether ORM mutation directives run inside a database transaction.
    pub fn set_transactional_mutations(&mut self, enabled: bool) {
        self.transactional_mutations = enabled;
        self.transactional_mutations_overridden = true;
    }

    /// Returns whether transactional mutations are enabled on this schema.
    #[must_use]
    pub const fn transactional_mutations(&self) -> bool {
        self.transactional_mutations
    }

    /// Returns whether ORM mutation directives should run inside a database transaction
    /// (falling back to the active Laravel app's `MeridiasBeaconConfig::transactional_mutations`
    /// when not explicitly overridden).
    #[must_use]
    pub fn effective_transactional_mutations(&self) -> bool {
        if !self.transactional_mutations_overridden
            && laravel::context::Context::current().is_some()
            && let Some(cfg) = laravel::config().get::<MeridiasBeaconConfig>()
        {
            return cfg.transactional_mutations;
        }
        self.transactional_mutations
    }

    /// Returns the [`DetectDeprecatedUsage`] collector recording `@deprecated` usages.
    #[must_use]
    pub fn deprecated_usage(&self) -> &DetectDeprecatedUsage {
        &self.deprecated_usage
    }

    /// Returns the active [`SecurityConfig`].
    #[must_use]
    pub const fn security(&self) -> &SecurityConfig {
        &self.security
    }

    /// Replaces the active [`SecurityConfig`].
    pub fn set_security(&mut self, security: SecurityConfig) {
        self.security = security;
    }

    /// Builds a [`ValidationRulesProvider`] configured from [`Self::security`] and registered custom rules.
    #[must_use]
    pub fn validation_rules_provider(&self) -> ValidationRulesProvider {
        let mut provider = ValidationRulesProvider::from_security(self.security.clone());
        for rule in &self.validation_rules {
            provider = provider.with_rule(SharedQueryRule(Arc::clone(rule)));
        }
        provider
    }

    /// Builds a [`CacheableValidationRulesProvider`] configured from [`Self::security`] and cacheable custom rules.
    #[must_use]
    pub fn cacheable_validation_rules_provider(&self) -> CacheableValidationRulesProvider {
        let mut provider = CacheableValidationRulesProvider::from_security(self.security.clone());
        for rule in &self.validation_rules {
            provider = provider.with_rule(SharedQueryRule(Arc::clone(rule)));
        }
        provider
    }

    /// Returns registered custom [`QueryValidationRule`]s without cloning or allocating.
    #[must_use]
    pub(crate) fn custom_validation_rules(&self) -> &[Arc<dyn QueryValidationRule>] {
        &self.validation_rules
    }

    /// Returns precomputed schema-wide directive presence flags for hot-path execution.
    #[must_use]
    pub(crate) const fn fast_flags(&self) -> SchemaFastFlags {
        self.schema_flags
    }

    /// Appends a custom [`QueryValidationRule`].
    pub fn register_validation_rule(&mut self, rule: Arc<dyn QueryValidationRule>) {
        self.validation_rules.push(rule);
    }

    /// Registers a custom [`ComplexityResolverDirective`] under `name` (`@complexity(resolver: "...")`).
    pub fn register_complexity_resolver(
        &mut self,
        name: impl Into<String>,
        resolver: Arc<dyn ComplexityResolverDirective>,
    ) {
        self.complexity_resolvers.insert(name.into(), resolver);
    }

    /// Returns registered [`ComplexityResolverDirective`]s.
    #[must_use]
    pub fn complexity_resolvers(&self) -> &BTreeMap<String, Arc<dyn ComplexityResolverDirective>> {
        &self.complexity_resolvers
    }

    /// Registers a dynamic named rate limiter for `@throttle(name: "...")`.
    pub fn register_rate_limiter<F>(&mut self, name: impl Into<String>, limiter: F)
    where
        F: Fn(&ThrottleContext<'_>) -> Option<RateLimiterConfig> + Send + Sync + 'static,
    {
        self.rate_limiters.register(name, limiter);
    }

    /// Registers a fixed-window named rate limiter (`max_attempts` per `decay_seconds`).
    pub fn register_fixed_rate_limiter(
        &mut self,
        name: impl Into<String>,
        max_attempts: u32,
        decay_seconds: u64,
    ) {
        self.rate_limiters
            .register_fixed(name, max_attempts, decay_seconds);
    }

    /// Replaces the schema AST manipulation metadata map (populated by `SchemaBuilder`).
    pub fn set_metadata(&mut self, metadata: BTreeMap<String, JsonValue>) {
        self.metadata = metadata;
    }

    /// Returns metadata recorded during AST manipulation (`@whereConditions`, `@orderBy`, etc.).
    #[must_use]
    pub fn metadata(&self) -> &BTreeMap<String, JsonValue> {
        &self.metadata
    }

    /// Overrides the [`WhereConditionsConfig`] used when evaluating `@whereConditions`.
    pub fn set_where_conditions_config(&mut self, config: WhereConditionsConfig) {
        self.where_conditions_config = config;
        self.where_conditions_overridden = true;
    }

    /// Returns the effective [`WhereConditionsConfig`].
    #[must_use]
    pub fn effective_where_conditions_config(&self) -> Cow<'_, WhereConditionsConfig> {
        if !self.where_conditions_overridden
            && laravel::context::Context::current().is_some()
            && let Some(cfg) = laravel::config().get::<MeridiasBeaconConfig>()
        {
            return Cow::Owned(cfg.where_conditions.clone());
        }
        Cow::Borrowed(&self.where_conditions_config)
    }

    /// Overrides the [`OrderByConfig`] used by `@orderBy`.
    pub fn set_order_by_config(&mut self, config: OrderByConfig) {
        self.order_by_config = config;
        self.order_by_overridden = true;
    }

    /// Returns the effective [`OrderByConfig`].
    #[must_use]
    pub fn effective_order_by_config(&self) -> Cow<'_, OrderByConfig> {
        if !self.order_by_overridden
            && laravel::context::Context::current().is_some()
            && let Some(cfg) = laravel::config().get::<MeridiasBeaconConfig>()
        {
            return Cow::Owned(cfg.order_by.clone());
        }
        Cow::Borrowed(&self.order_by_config)
    }

    /// Registers a custom [`Operator`] implementation for `@whereConditions` / `@whereHasConditions`.
    pub fn register_where_operator(&mut self, operator: Arc<dyn Operator>) {
        self.where_operator = Some(operator);
    }

    /// Registers a named custom `@whereConditions(handler: "...")` callback.
    pub fn register_where_conditions_handler(
        &mut self,
        name: impl Into<String>,
        handler: WhereConditionsHandlerCallback,
    ) {
        self.where_conditions_handlers.insert(name.into(), handler);
    }

    /// Returns a [`WhereConditionsHandler`] configured from this schema's settings and custom operator.
    pub fn where_conditions_handler(&self) -> Result<WhereConditionsHandler> {
        let cfg = self.effective_where_conditions_config();
        WhereConditionsHandler::from_config(&cfg, self.where_operator.clone())
    }

    /// Returns a registered custom `@whereConditions(handler: "...")` callback by name.
    #[must_use]
    pub fn where_conditions_handler_callback(
        &self,
        name: &str,
    ) -> Option<&WhereConditionsHandlerCallback> {
        self.where_conditions_handlers.get(name)
    }

    /// Returns all registered custom `@whereConditions` handler callbacks.
    #[must_use]
    pub fn where_conditions_handlers(&self) -> &BTreeMap<String, WhereConditionsHandlerCallback> {
        &self.where_conditions_handlers
    }

    /// Returns the [`RateLimiterRegistry`].
    #[must_use]
    pub fn rate_limiters(&self) -> &RateLimiterRegistry {
        &self.rate_limiters
    }

    /// Returns a mutable reference to the [`RateLimiterRegistry`].
    pub fn rate_limiters_mut(&mut self) -> &mut RateLimiterRegistry {
        &mut self.rate_limiters
    }

    /// Registers (or overrides) a [`Validator`] under `name` (`@validator(class: "...")`).
    pub fn register_validator(&mut self, name: impl Into<String>, validator: Arc<dyn Validator>) {
        self.validators.register(name, validator);
        self.validation_engine =
            build_validation_engine(&self.validators, &self.async_validation_rules);
    }

    /// Returns the [`ValidatorRegistry`].
    #[must_use]
    pub fn validators(&self) -> &ValidatorRegistry {
        &self.validators
    }

    /// Registers a custom named [`AsyncValidationRule`] for `@rules(apply: ["..."])`.
    pub fn register_async_validation_rule(&mut self, rule: Arc<dyn AsyncValidationRule>) {
        self.async_validation_rules
            .insert(rule.name().to_owned(), rule);
        self.validation_engine =
            build_validation_engine(&self.validators, &self.async_validation_rules);
    }

    /// Returns the configured [`ValidationEngine`].
    #[must_use]
    pub const fn validation_engine(&self) -> &ValidationEngine {
        &self.validation_engine
    }

    /// Appends a global [`FieldMiddleware`] to the execution pipeline.
    pub fn register_field_middleware(&mut self, middleware: Arc<dyn FieldMiddleware>) {
        self.field_middlewares.push(middleware);
    }

    /// Attaches a [`FieldMiddleware`] to fields carrying `@<directive_name>`.
    pub fn register_directive_middleware(
        &mut self,
        directive_name: impl Into<String>,
        middleware: Arc<dyn FieldMiddleware>,
    ) {
        self.directive_middlewares
            .entry(directive_name.into())
            .or_default()
            .push(middleware);
    }

    /// Returns global [`FieldMiddleware`]s.
    #[must_use]
    pub fn field_middlewares(&self) -> &[Arc<dyn FieldMiddleware>] {
        &self.field_middlewares
    }

    /// Returns [`FieldMiddleware`]s attached to a specific directive name.
    #[must_use]
    pub fn directive_middlewares(&self, directive_name: &str) -> &[Arc<dyn FieldMiddleware>] {
        self.directive_middlewares
            .get(directive_name)
            .map_or(&[], Vec::as_slice)
    }

    /// Appends an [`ErrorHandler`] to the execution error pipeline.
    pub fn register_error_handler(&mut self, handler: Arc<dyn ErrorHandler>) {
        self.error_handlers.push(handler);
    }

    /// Replaces the active [`ErrorHandler`] pipeline.
    pub fn set_error_handlers(&mut self, handlers: Vec<Arc<dyn ErrorHandler>>) {
        self.error_handlers = handlers;
    }

    /// Returns the active [`ErrorHandler`] pipeline.
    #[must_use]
    pub fn error_handlers(&self) -> &[Arc<dyn ErrorHandler>] {
        &self.error_handlers
    }

    /// Returns the active [`GuardRegistry`].
    #[must_use]
    pub const fn guards(&self) -> &GuardRegistry {
        &self.guards
    }

    /// Returns a mutable reference to the active [`GuardRegistry`].
    pub fn guards_mut(&mut self) -> &mut GuardRegistry {
        self.guards_overridden = true;
        &mut self.guards
    }

    /// Registers an [`AuthGuard`] on this executable schema.
    pub fn register_guard(&mut self, guard: Arc<dyn AuthGuard>) {
        self.guards.register(guard);
    }

    /// Overrides the default guard names checked by `@guard` without `with: [...]`.
    pub fn set_default_guards(&mut self, guards: Vec<String>) {
        self.guards_overridden = true;
        self.guards.set_default_guards(guards);
    }

    /// Authenticates `ctx` against `requested_guards`, falling back to `MeridiasBeaconConfig::guards`
    /// when `requested_guards` is omitted and default guards were not explicitly overridden.
    pub async fn authenticate_for_guards(
        &self,
        ctx: &dyn GraphQLContext,
        requested_guards: Option<&[String]>,
    ) -> Result<Option<AuthenticatedUser>> {
        self.authenticate_for_guards_cached(ctx, requested_guards, None)
            .await
    }

    /// Authenticates `ctx` against `requested_guards` using an optional per-request [`RequestAuthCache`].
    pub(crate) async fn authenticate_for_guards_cached(
        &self,
        ctx: &dyn GraphQLContext,
        requested_guards: Option<&[String]>,
        cache: Option<&RequestAuthCache>,
    ) -> Result<Option<AuthenticatedUser>> {
        if let Some(list) = requested_guards
            && !list.is_empty()
        {
            return self.guards.authenticate_cached(ctx, Some(list), cache).await;
        }
        if !self.guards_overridden
            && laravel::context::Context::current().is_some()
            && let Some(cfg) = laravel::config().get::<MeridiasBeaconConfig>()
            && !cfg.guards.is_empty()
        {
            return self
                .guards
                .authenticate_cached(ctx, Some(&cfg.guards), cache)
                .await;
        }
        self.guards.authenticate_cached(ctx, None, cache).await
    }

    /// Returns the active [`PolicyRegistry`].
    #[must_use]
    pub const fn policies(&self) -> &PolicyRegistry {
        &self.policies
    }

    /// Returns a mutable reference to the active [`PolicyRegistry`].
    pub fn policies_mut(&mut self) -> &mut PolicyRegistry {
        &mut self.policies
    }

    /// Registers a [`GraphQLPolicy`] on this executable schema.
    pub fn register_policy(&mut self, policy: Arc<dyn GraphQLPolicy>) {
        self.policies.register_policy(policy);
    }

    /// Returns the shared [`QueryCache`].
    #[must_use]
    pub const fn query_cache(&self) -> &QueryCache {
        &self.query_cache
    }

    /// Replaces the [`QueryCache`] on this executable schema.
    pub fn set_query_cache(&mut self, query_cache: QueryCache) {
        self.query_cache = query_cache;
    }

    /// Returns the active [`CacheKeyAndTags`] generator.
    #[must_use]
    pub fn cache_key_generator(&self) -> &Arc<dyn CacheKeyAndTags> {
        &self.cache_key_generator
    }

    /// Replaces the [`CacheKeyAndTags`] generator on this executable schema.
    pub fn set_cache_key_generator(&mut self, generator: Arc<dyn CacheKeyAndTags>) {
        self.cache_key_generator = generator;
    }

    /// Returns the deterministic fingerprint of the compiled SDL schema.
    #[must_use]
    pub fn schema_fingerprint(&self) -> &str {
        &self.schema_fingerprint
    }

    /// Returns the active [`SubscriptionService`].
    #[cfg(feature = "subscriptions")]
    #[must_use]
    pub const fn subscription_service(&self) -> &SubscriptionService {
        &self.subscription_service
    }

    /// Replaces the active [`SubscriptionService`] on this executable schema.
    #[cfg(feature = "subscriptions")]
    pub fn set_subscription_service(&mut self, service: SubscriptionService) {
        self.subscription_service = service;
    }

    /// Returns the active [`AsyncMutationQueue`].
    #[cfg(feature = "async-mutations")]
    #[must_use]
    pub const fn async_mutation_queue(&self) -> &AsyncMutationQueue {
        &self.async_mutation_queue
    }

    /// Replaces the active [`AsyncMutationQueue`] on this executable schema.
    #[cfg(feature = "async-mutations")]
    pub fn set_async_mutation_queue(&mut self, queue: AsyncMutationQueue) {
        self.async_mutation_queue = queue;
    }

    /// Returns the active [`FederationConfig`].
    #[must_use]
    pub const fn federation_config(&self) -> &FederationConfig {
        &self.federation_config
    }

    /// Replaces the active [`FederationConfig`].
    pub fn set_federation_config(&mut self, config: FederationConfig) {
        self.federation_config = config;
    }

    /// Returns the active [`TracingConfig`].
    #[must_use]
    pub const fn tracing_config(&self) -> &TracingConfig {
        &self.tracing_config
    }

    /// Replaces the active [`TracingConfig`].
    pub fn set_tracing_config(&mut self, config: TracingConfig) {
        self.tracing_config = config;
    }

    /// Returns the active Relay [`GlobalId`] codec.
    #[cfg(feature = "global-id")]
    #[must_use]
    pub fn global_id(&self) -> &Arc<dyn GlobalId> {
        &self.global_id
    }

    /// Replaces the active Relay [`GlobalId`] codec.
    #[cfg(feature = "global-id")]
    pub fn set_global_id(&mut self, codec: Arc<dyn GlobalId>) {
        self.global_id = codec;
    }

    /// Returns the active Relay [`NodeRegistry`].
    #[cfg(feature = "global-id")]
    #[must_use]
    pub const fn node_registry(&self) -> &NodeRegistry {
        &self.node_registry
    }

    /// Returns a mutable reference to the active Relay [`NodeRegistry`].
    #[cfg(feature = "global-id")]
    pub fn node_registry_mut(&mut self) -> &mut NodeRegistry {
        &mut self.node_registry
    }

    /// Replaces the active Relay [`NodeRegistry`].
    #[cfg(feature = "global-id")]
    pub fn set_node_registry(&mut self, registry: NodeRegistry) {
        self.node_registry = registry;
    }

    /// Returns the active Apollo Federation [`EntityResolverProvider`].
    #[cfg(feature = "federation")]
    #[must_use]
    pub const fn entity_resolvers(&self) -> &EntityResolverProvider {
        &self.entity_resolvers
    }

    /// Returns a mutable reference to the active [`EntityResolverProvider`].
    #[cfg(feature = "federation")]
    pub fn entity_resolvers_mut(&mut self) -> &mut EntityResolverProvider {
        &mut self.entity_resolvers
    }

    /// Replaces the active [`EntityResolverProvider`].
    #[cfg(feature = "federation")]
    pub fn set_entity_resolvers(&mut self, provider: EntityResolverProvider) {
        self.entity_resolvers = provider;
    }

    /// Returns the active [`SearchRegistry`].
    #[cfg(feature = "search")]
    #[must_use]
    pub const fn search_registry(&self) -> &SearchRegistry {
        &self.search_registry
    }

    /// Returns a mutable reference to the active [`SearchRegistry`].
    #[cfg(feature = "search")]
    pub fn search_registry_mut(&mut self) -> &mut SearchRegistry {
        &mut self.search_registry
    }

    /// Replaces the active [`SearchRegistry`].
    #[cfg(feature = "search")]
    pub fn set_search_registry(&mut self, registry: SearchRegistry) {
        self.search_registry = registry;
    }

    /// Returns the active [`FeatureFlagRegistry`].
    #[cfg(feature = "feature-flags")]
    #[must_use]
    pub const fn feature_flags(&self) -> &FeatureFlagRegistry {
        &self.feature_flags
    }

    /// Returns a mutable reference to the active [`FeatureFlagRegistry`].
    #[cfg(feature = "feature-flags")]
    pub fn feature_flags_mut(&mut self) -> &mut FeatureFlagRegistry {
        &mut self.feature_flags
    }

    /// Replaces the active [`FeatureFlagRegistry`].
    #[cfg(feature = "feature-flags")]
    pub fn set_feature_flags(&mut self, flags: FeatureFlagRegistry) {
        self.feature_flags = flags;
    }

    /// Returns the optional explicit [`TracingDriver`] override.
    #[cfg(feature = "tracing")]
    #[must_use]
    pub fn tracing_driver(&self) -> Option<&Arc<dyn TracingDriver>> {
        self.tracing_driver.as_ref()
    }

    /// Sets or clears the explicit [`TracingDriver`] override.
    #[cfg(feature = "tracing")]
    pub fn set_tracing_driver(&mut self, driver: Option<Arc<dyn TracingDriver>>) {
        self.tracing_driver = driver;
    }

    /// Returns the shared [`MockResolverService`].
    #[must_use]
    pub fn mocks(&self) -> &MockResolverService {
        &self.mocks
    }

    /// Returns a mutable reference to the shared [`MockResolverService`].
    pub fn mocks_mut(&mut self) -> &mut MockResolverService {
        &mut self.mocks
    }

    /// Replaces the [`MockResolverService`] on this schema.
    pub fn set_mocks(&mut self, mocks: MockResolverService) {
        self.mocks = mocks;
    }

    /// Returns the [`LifecycleEventBus`] associated with this schema.
    #[must_use]
    pub fn events(&self) -> &LifecycleEventBus {
        &self.events
    }

    /// Replaces the [`LifecycleEventBus`] on this schema.
    pub fn set_events(&mut self, events: LifecycleEventBus) {
        self.events = events;
    }

    /// Hides a type from GraphQL introspection (`__schema` / `__type`).
    pub fn hide_type(&mut self, type_name: impl Into<String>) {
        self.introspection_filter.hide_type(type_name);
    }

    /// Hides a field coordinate from GraphQL introspection (`__Type.fields`).
    pub fn hide_field(&mut self, type_name: &str, field_name: &str) {
        self.introspection_filter.hide_field(type_name, field_name);
    }

    /// Returns the active [`IntrospectionFilter`].
    #[must_use]
    pub fn introspection_filter(&self) -> &IntrospectionFilter {
        &self.introspection_filter
    }

    /// Returns a reference to the validated `apollo-compiler` schema.
    #[must_use]
    pub fn schema(&self) -> &Valid<Schema> {
        &self.schema
    }

    /// Mutates the underlying `Schema` using `apollo_compiler::Node::make_mut` Copy-on-Write
    /// semantics and re-validates it.
    pub fn transform_schema(
        &mut self,
        transform: impl FnOnce(&mut Schema) -> Result<()>,
    ) -> Result<()> {
        let mut inner = self.schema.clone().into_inner();
        transform(&mut inner)?;
        self.schema = inner
            .validate()
            .map_err(|with_errs| diagnostics_to_schema_error(&with_errs.errors))?;
        self.schema_flags = SchemaFastFlags::compute(&self.schema);
        Ok(())
    }

    /// Looks up a registered field resolver by exact name or `"ParentType.fieldName"` coordinate.
    #[must_use]
    pub fn find_resolver(&self, parent_type: &str, field_name: &str) -> Option<&FieldResolverFn> {
        self.resolvers.provide(parent_type, field_name)
    }

    /// Returns the ORM model registry when the `database` feature is enabled.
    #[cfg(feature = "database")]
    #[must_use]
    pub fn models(&self) -> &ModelRegistry {
        &self.models
    }

    /// Returns a mutable reference to the ORM model registry when the `database` is enabled.
    #[cfg(feature = "database")]
    pub fn models_mut(&mut self) -> &mut ModelRegistry {
        &mut self.models
    }
}

#[derive(Debug, Clone)]
struct SharedQueryRule(Arc<dyn QueryValidationRule>);

impl QueryValidationRule for SharedQueryRule {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn is_cacheable(&self) -> bool {
        self.0.is_cacheable()
    }

    fn validate(&self, ctx: &QueryValidationContext<'_>) -> Result<()> {
        self.0.validate(ctx)
    }
}

fn build_validation_engine(
    validators: &ValidatorRegistry,
    async_rules: &BTreeMap<String, Arc<dyn AsyncValidationRule>>,
) -> ValidationEngine {
    let mut engine = ValidationEngine::with_validators(validators.clone());
    for rule in async_rules.values() {
        engine.register_async_rule(Arc::clone(rule));
    }
    engine
}

fn register_sdl_enums(schema: &Schema, enums: &mut EnumRegistry) {
    for (name, ty) in &schema.types {
        if let ExtendedType::Enum(enum_def) = ty
            && enums.get(name.as_str()).is_none()
            && enum_def
                .values
                .values()
                .any(|val| val.directives.has("enum"))
        {
            enums.register(Arc::new(LaravelEnumType::from_schema_enum(enum_def)));
        }
    }
}

/// Parses and validates SDL combined with `crate::DEFAULT_SCHEMA` (user-declared
/// types and directives take precedence over defaults, and [`PaginationManipulator`]
/// expands `@paginate` and paginated collection relations).
fn parse_and_validate_document(
    user_sdl: &str,
) -> Result<(Valid<Schema>, BTreeMap<String, JsonValue>)> {
    let mut document = DocumentAST::from_sdl(user_sdl)?;
    let mut ast_builder = ASTBuilder::new();
    SoftDeletesManipulator::new().register_on_builder(&mut ast_builder);
    VoidManipulator::new().register_on_builder(&mut ast_builder);
    PaginationManipulator::new().register_on_builder(&mut ast_builder);
    WhereConditionsManipulator::new().register_on_builder(&mut ast_builder);
    WhereHasConditionsManipulator::new().register_on_builder(&mut ast_builder);
    WhereDoesntHaveConditionsManipulator::new().register_on_builder(&mut ast_builder);
    OrderByManipulator::new().register_on_builder(&mut ast_builder);
    ast_builder.manipulate(&mut document)?;
    #[cfg(feature = "global-id")]
    let _ = crate::global_id::NodeManipulator::new().manipulate_document(&mut document)?;
    #[cfg(feature = "federation")]
    let _ = crate::federation::ASTManipulator::new().manipulate_if_federated(&mut document)?;
    let metadata = std::mem::take(&mut document.metadata);
    let valid = document.validate()?;
    Ok((valid, metadata))
}

/// Parses and validates SDL combined with `crate::DEFAULT_SCHEMA` (user-declared
/// types and directives take precedence over defaults, and Fase 6-8 manipulators
/// expand `@softDeletes`, `@paginate`, `@whereConditions`, `@whereHasConditions`,
/// `@whereDoesntHaveConditions`, and `@orderBy`).
pub fn parse_and_validate_sdl(user_sdl: &str) -> Result<Valid<Schema>> {
    parse_and_validate_document(user_sdl).map(|(valid, _)| valid)
}

fn diagnostics_to_schema_error(errors: &DiagnosticList) -> MeridiasBeaconError {
    if let Some(first) = errors.iter().next() {
        let gql_err = first.to_json();
        let (line, column) = gql_err
            .locations
            .first()
            .map_or((None, None), |loc| (Some(loc.line), Some(loc.column)));
        return MeridiasBeaconError::schema_syntax(gql_err.message, line, column);
    }
    MeridiasBeaconError::definition("Unknown schema compilation error")
}

/// Helper to read a string argument from an AST directive (e.g. `@rename(attribute: "...")`).
#[must_use]
pub fn directive_string_arg(directive: &Directive, arg_name: &str) -> Option<String> {
    directive
        .specified_argument_by_name(arg_name)
        .and_then(|val| val.as_str())
        .map(str::to_owned)
}

/// Helper to read a boolean argument from an AST directive (e.g. `@find(fail: true)`).
#[must_use]
pub fn directive_bool_arg(directive: &Directive, arg_name: &str) -> Option<bool> {
    directive
        .specified_argument_by_name(arg_name)
        .and_then(|val| val.to_bool())
}

/// Helper to read an enum or string argument from an AST directive (e.g. `@aggregate(function: COUNT)`).
#[must_use]
pub fn directive_enum_or_string_arg(directive: &Directive, arg_name: &str) -> Option<String> {
    let val = directive.specified_argument_by_name(arg_name)?;
    match val.as_ref() {
        apollo_compiler::ast::Value::Enum(name) => Some(name.as_str().to_owned()),
        apollo_compiler::ast::Value::String(s) => Some(s.to_string()),
        _ => None,
    }
}

/// Helper to read a non-negative `usize` argument from an AST directive (e.g. `@paginate(defaultCount: 10)`).
#[must_use]
pub fn directive_usize_arg(directive: &Directive, arg_name: &str) -> Option<usize> {
    let val = directive.specified_argument_by_name(arg_name)?;
    match val.as_ref() {
        apollo_compiler::ast::Value::Int(i) => i.as_str().parse::<usize>().ok(),
        _ => None,
    }
}

/// Helper to read an optional non-negative `usize` directive argument, distinguishing
/// omitted (`None`), explicit `null` (`Some(None)`), and explicit integer (`Some(Some(n))`).
#[must_use]
pub fn directive_optional_usize_arg(directive: &Directive, arg_name: &str) -> Option<Option<usize>> {
    let val = directive.specified_argument_by_name(arg_name)?;
    match val.as_ref() {
        apollo_compiler::ast::Value::Null => Some(None),
        apollo_compiler::ast::Value::Int(i) => i.as_str().parse::<usize>().ok().map(Some),
        _ => None,
    }
}

/// Helper to read a list of string arguments from an AST directive (e.g. `@all(scopes: ["..."])`).
#[must_use]
pub fn directive_string_list_arg(directive: &Directive, arg_name: &str) -> Vec<String> {
    let Some(val) = directive.specified_argument_by_name(arg_name) else {
        return Vec::new();
    };
    let Some(items) = val.as_list() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

fn compute_schema_fingerprint(schema: &Valid<Schema>) -> String {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let rendered = schema.to_string();
    let mut hash = OFFSET_BASIS;
    for &byte in rendered.as_bytes() {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:032x}")
}
