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

use crate::config::LighthouseConfig;
use crate::directives::{FieldMiddleware, MockResolverService};
use crate::error::Result;
use crate::events::LifecycleEventBus;
use crate::execution::ErrorHandler;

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
#[derive(Clone, Default)]
pub struct LighthouseRegistry {
    /// Optional inline schema SDL override (used by tests or `include_schema!`).
    pub inline_schema: Option<String>,
    /// Registered models keyed by exact name.
    pub models: BTreeMap<String, ComponentEntry>,
    /// Registered policies keyed by exact name.
    pub policies: BTreeMap<String, ComponentEntry>,
    /// Registered directives keyed by exact name.
    pub directives: BTreeMap<String, ComponentEntry>,
    /// Registered scalars keyed by exact name.
    pub scalars: BTreeMap<String, ComponentEntry>,
    /// Registered resolvers keyed by exact name.
    pub resolvers: BTreeMap<String, ResolverCallback>,
    /// Registered validators keyed by exact name.
    pub validators: BTreeMap<String, ComponentEntry>,
    /// Registered subscriptions keyed by exact name.
    pub subscriptions: BTreeMap<String, ComponentEntry>,
    /// Shared `@mock` resolver service.
    pub mocks: MockResolverService,
    /// Shared lifecycle event bus/recorder.
    pub events: LifecycleEventBus,
    /// Explicitly registered global field middleware chain.
    pub field_middlewares: Vec<Arc<dyn FieldMiddleware>>,
    /// Explicitly registered GraphQL error handlers.
    pub error_handlers: Vec<Arc<dyn ErrorHandler>>,
}

impl fmt::Debug for LighthouseRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LighthouseRegistry")
            .field("has_inline_schema", &self.inline_schema.is_some())
            .field("models", &self.models.keys().collect::<Vec<_>>())
            .field("policies", &self.policies.keys().collect::<Vec<_>>())
            .field("directives", &self.directives.keys().collect::<Vec<_>>())
            .field("scalars", &self.scalars.keys().collect::<Vec<_>>())
            .field("resolvers", &self.resolvers.keys().collect::<Vec<_>>())
            .field("validators", &self.validators.keys().collect::<Vec<_>>())
            .field("subscriptions", &self.subscriptions.keys().collect::<Vec<_>>())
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
    auto_discovery: bool,
    models: Vec<ComponentEntry>,
    policies: Vec<ComponentEntry>,
    directives: Vec<ComponentEntry>,
    scalars: Vec<ComponentEntry>,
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
            auto_discovery: true,
            models: Vec::new(),
            policies: Vec::new(),
            directives: Vec::new(),
            scalars: Vec::new(),
            resolvers: BTreeMap::new(),
            mocks: MockResolverService::new(),
            events: LifecycleEventBus::new(),
            field_middlewares: Vec::new(),
            error_handlers: Vec::new(),
        }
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
    }

    fn register(&self, app: &mut Registrar) {
        let registry = self.build_registry();
        app.instance(registry.mocks.clone());
        app.instance(registry.events.clone());
        crate::http::register_graphql_endpoint(app, &registry);
        app.instance(registry);
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let _registry = app.resolve::<LighthouseRegistry>().await?;
        Ok(())
    }
}
