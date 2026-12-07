//! Ergonomic inline test schema helpers (`UsesTestSchema` & `TestSchemaProvider`).

use std::collections::BTreeMap;
use std::future::Future;

use laravel::Application;
use serde_json::Value as JsonValue;

use crate::config::MeridiasBeaconConfig;
use crate::directives::contracts::FieldMiddleware;
use crate::directives::mock::MockResolverService;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{ErrorHandler, ExecutableSchema};
use crate::provider::{
    MeridiasBeaconServiceProvider, RegisteredDirective, RegisteredModel, RegisteredPolicy,
    RegisteredScalar,
};
use crate::schema::{SchemaBuilder, SchemaSourceProvider};

/// In-memory test [`SchemaSourceProvider`] and fluent test application builder.
///
/// Supports single inline SDL strings as well as additional virtual `#import` files,
/// explicit resolver/model/policy/directive/scalar registrations, and direct
/// conversion into a [`MeridiasBeaconServiceProvider`], [`laravel::Application`], or
/// [`ExecutableSchema`].
#[derive(Clone)]
pub struct TestSchemaProvider {
    root_path: String,
    files: BTreeMap<String, String>,
    provider: MeridiasBeaconServiceProvider,
}

impl std::fmt::Debug for TestSchemaProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestSchemaProvider")
            .field("root_path", &self.root_path)
            .field("files", &self.files.keys().collect::<Vec<_>>())
            .field("provider", &self.provider)
            .finish()
    }
}

impl TestSchemaProvider {
    /// Creates a new [`TestSchemaProvider`] from an inline GraphQL SDL string.
    #[must_use]
    pub fn new(sdl: impl Into<String>) -> Self {
        let sdl = sdl.into();
        let root_path = "schema.graphql".to_owned();
        let mut files = BTreeMap::new();
        files.insert(root_path.clone(), sdl.clone());
        Self {
            root_path,
            files,
            provider: MeridiasBeaconServiceProvider::new().schema_sdl(sdl),
        }
    }

    /// Adds a virtual `.graphql` file for testing `#import` directives with inline schemas.
    #[must_use]
    pub fn with_file(mut self, path: impl Into<String>, sdl: impl Into<String>) -> Self {
        let normalized = path.into().replace('\\', "/");
        self.files.insert(normalized, sdl.into());
        self
    }

    /// Registers a named async resolver callback on the underlying provider.
    #[must_use]
    pub fn with_resolver<F, Fut>(mut self, name: impl Into<String>, resolver: F) -> Self
    where
        F: Fn(JsonValue) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<JsonValue>> + Send + 'static,
    {
        self.provider = self.provider.register_resolver(name, resolver);
        self
    }

    /// Explicitly registers a model on the underlying provider.
    #[must_use]
    pub fn register_model<M: RegisteredModel>(mut self) -> Self {
        self.provider = self.provider.register_model::<M>();
        self
    }

    /// Explicitly registers a policy on the underlying provider.
    #[must_use]
    pub fn register_policy<P: RegisteredPolicy>(mut self) -> Self {
        self.provider = self.provider.register_policy::<P>();
        self
    }

    /// Explicitly registers a custom directive on the underlying provider.
    #[must_use]
    pub fn register_directive<D: RegisteredDirective>(mut self) -> Self {
        self.provider = self.provider.register_directive::<D>();
        self
    }

    /// Explicitly registers a custom scalar on the underlying provider.
    #[must_use]
    pub fn register_scalar<S: RegisteredScalar>(mut self) -> Self {
        self.provider = self.provider.register_scalar::<S>();
        self
    }

    /// Applies a custom [`MeridiasBeaconConfig`] to the underlying provider.
    #[must_use]
    pub fn with_config(mut self, config: MeridiasBeaconConfig) -> Self {
        self.provider = self.provider.with_config(config);
        self
    }

    /// Attaches a shared [`MockResolverService`] to the underlying provider.
    #[must_use]
    pub fn with_mocks(mut self, mocks: MockResolverService) -> Self {
        self.provider = self.provider.with_mocks(mocks);
        self
    }

    /// Registers a global [`FieldMiddleware`] on the underlying provider.
    #[must_use]
    pub fn register_field_middleware<M: FieldMiddleware + 'static>(mut self, middleware: M) -> Self {
        self.provider = self.provider.register_field_middleware(middleware);
        self
    }

    /// Registers an [`ErrorHandler`] on the underlying provider.
    #[must_use]
    pub fn register_error_handler<H: ErrorHandler + 'static>(mut self, handler: H) -> Self {
        self.provider = self.provider.register_error_handler(handler);
        self
    }

    /// Enables or disables `inventory` auto-discovery.
    #[must_use]
    pub fn auto_discovery(mut self, enabled: bool) -> Self {
        self.provider = self.provider.auto_discovery(enabled);
        self
    }

    /// Converts this helper into a configured [`MeridiasBeaconServiceProvider`].
    #[must_use]
    pub fn into_provider(self) -> MeridiasBeaconServiceProvider {
        self.provider
    }

    /// Builds a test [`laravel::Application`] wired with this schema provider.
    #[must_use]
    pub fn into_application(self) -> Application {
        let provider = self.provider;
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(|providers| {
                providers.add(provider);
            })
            .create()
    }

    /// Compiles this test schema directly into an [`ExecutableSchema`] without booting HTTP.
    pub fn build_schema(&self) -> Result<ExecutableSchema> {
        let registry = self.provider.build_registry();
        SchemaBuilder::new(std::sync::Arc::new(self.clone()))
            .with_registry(registry)
            .build_sync()
    }
}

impl SchemaSourceProvider for TestSchemaProvider {
    fn root_path(&self) -> &str {
        &self.root_path
    }

    fn read(&self, path: &str) -> Result<String> {
        let normalized = path.replace('\\', "/");
        self.files.get(&normalized).cloned().ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "Test schema file `{normalized}` not found in TestSchemaProvider"
            ))
        })
    }

    fn exists(&self, path: &str) -> bool {
        let normalized = path.replace('\\', "/");
        self.files.contains_key(&normalized)
    }

    fn resolve_glob(&self, pattern: &str) -> Result<Vec<String>> {
        let normalized = pattern.replace('\\', "/");
        let matcher = glob::Pattern::new(&normalized).map_err(|err| {
            MeridiasBeaconError::definition(format!(
                "Invalid glob pattern `{normalized}` in TestSchemaProvider: {err}"
            ))
        })?;
        let mut matches: Vec<String> = self
            .files
            .keys()
            .filter(|path| matcher.matches(path))
            .cloned()
            .collect();
        matches.sort();
        Ok(matches)
    }
}

/// Concise helper for spinning up test schemas and applications in `#[laravel::test]`.
///
/// Mirrors `Nuwave\Lighthouse\Testing\UsesTestSchema`.
#[derive(Debug, Default, Clone, Copy)]
pub struct UsesTestSchema;

impl UsesTestSchema {
    /// Creates a [`TestSchemaProvider`] builder from an inline SDL string.
    #[must_use]
    pub fn provider(sdl: impl Into<String>) -> TestSchemaProvider {
        TestSchemaProvider::new(sdl)
    }

    /// Creates a [`laravel::Application`] configured with an inline SDL string.
    #[must_use]
    pub fn app(sdl: impl Into<String>) -> Application {
        TestSchemaProvider::new(sdl).into_application()
    }

    /// Creates a [`laravel::Application`] configured with an inline SDL string and a
    /// provider customizer callback.
    #[must_use]
    pub fn app_with(
        sdl: impl Into<String>,
        configure: impl FnOnce(MeridiasBeaconServiceProvider) -> MeridiasBeaconServiceProvider,
    ) -> Application {
        let provider = configure(MeridiasBeaconServiceProvider::new().schema_sdl(sdl));
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(|providers| {
                providers.add(provider);
            })
            .create()
    }

    /// Compiles an inline SDL string directly into an [`ExecutableSchema`].
    pub fn schema(sdl: impl Into<String>) -> Result<ExecutableSchema> {
        TestSchemaProvider::new(sdl).build_schema()
    }
}
