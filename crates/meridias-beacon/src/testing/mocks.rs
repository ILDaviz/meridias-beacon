//! Mock resolver helpers (`MocksResolvers`, `MockableResolver`, and `MockResolverService`)
//! for testing `@mock` fields.

use std::future::Future;

use laravel::Application;
use serde_json::Value as JsonValue;

use crate::directives::contracts::FieldValue;
pub use crate::directives::mock::{MockCall, MockDirective, MockResolverFn, MockResolverService};
use crate::error::Result;
use crate::execution::ResolvedValue;

/// Fluent handle for configuring and asserting invocations on a `@mock(key: "...")` field.
///
/// Mirrors `Nuwave\Lighthouse\Testing\MockableResolver`.
#[derive(Debug, Clone)]
pub struct MockableResolver {
    service: MockResolverService,
    key: String,
}

impl MockableResolver {
    /// Creates a [`MockableResolver`] bound to `service` and `key`.
    #[must_use]
    pub fn new(service: MockResolverService, key: impl Into<String>) -> Self {
        Self {
            service,
            key: key.into(),
        }
    }

    /// Creates a [`MockableResolver`] from a borrowed [`MockResolverService`].
    #[must_use]
    pub fn on(service: &MockResolverService, key: impl Into<String>) -> Self {
        Self::new(service.clone(), key)
    }

    /// Returns the mock key (e.g. `"default"`).
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Returns a reference to the backing [`MockResolverService`].
    #[must_use]
    pub fn service(&self) -> &MockResolverService {
        &self.service
    }

    /// Configures this mock to return a static [`ResolvedValue`].
    #[must_use]
    pub fn returns(self, value: impl Into<ResolvedValue>) -> Self {
        self.service.register_value(&self.key, value);
        self
    }

    /// Configures this mock to return a static JSON value.
    #[must_use]
    pub fn returns_json(self, value: JsonValue) -> Self {
        self.service.register_json(&self.key, value);
        self
    }

    /// Configures this mock with an async resolver callback receiving [`FieldValue`].
    #[must_use]
    pub fn with<F, Fut>(self, resolver: F) -> Self
    where
        F: Fn(FieldValue) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        self.service.register(&self.key, resolver);
        self
    }

    /// Configures this mock with a synchronous resolver callback receiving [`FieldValue`].
    #[must_use]
    pub fn with_sync<F>(self, resolver: F) -> Self
    where
        F: Fn(FieldValue) -> Result<ResolvedValue> + Send + Sync + 'static,
    {
        self.service.register(&self.key, move |field| {
            let out = resolver(field);
            async move { out }
        });
        self
    }

    /// Returns all recorded invocations for this mock key.
    #[must_use]
    pub fn calls(&self) -> Vec<MockCall> {
        self.service.calls_for(&self.key)
    }

    /// Returns the number of times this mock key was invoked.
    #[must_use]
    pub fn call_count(&self) -> usize {
        self.calls().len()
    }

    /// Clears recorded invocations for all keys on the backing service.
    pub fn clear_calls(&self) -> &Self {
        self.service.clear_calls();
        self
    }

    /// Asserts that this mock key was invoked at least once.
    #[track_caller]
    pub fn assert_called(&self) -> &Self {
        let count = self.call_count();
        assert!(
            count > 0,
            "expected @mock(key: \"{}\") to be called at least once, but it was never called",
            self.key
        );
        self
    }

    /// Asserts that this mock key was never invoked.
    #[track_caller]
    pub fn assert_not_called(&self) -> &Self {
        let count = self.call_count();
        assert_eq!(
            count, 0,
            "expected @mock(key: \"{}\") not to be called, but it was called {count} time(s)",
            self.key
        );
        self
    }

    /// Asserts that this mock key was invoked exactly `expected` times.
    #[track_caller]
    pub fn assert_called_times(&self, expected: usize) -> &Self {
        let actual = self.call_count();
        assert_eq!(
            actual, expected,
            "expected @mock(key: \"{}\") to be called {expected} time(s), but it was called {actual} time(s)",
            self.key
        );
        self
    }
}

/// Extension trait for registering and asserting `@mock` resolvers in tests.
///
/// Mirrors `Nuwave\Lighthouse\Testing\MocksResolvers`.
pub trait MocksResolvers {
    /// Resolves the shared [`MockResolverService`].
    fn mock_service(&self) -> impl Future<Output = MockResolverService> + Send;

    /// Returns a [`MockableResolver`] handle for `key`.
    fn mock_resolver(&self, key: impl Into<String> + Send) -> impl Future<Output = MockableResolver> + Send;

    /// Returns a [`MockableResolver`] handle for the default `@mock` key (`"default"`).
    fn mock_default_resolver(&self) -> impl Future<Output = MockableResolver> + Send;

    /// Registers a static JSON response for `key` and returns its [`MockableResolver`] handle.
    fn mock_resolver_json(
        &self,
        key: impl Into<String> + Send,
        value: JsonValue,
    ) -> impl Future<Output = MockableResolver> + Send;

    /// Registers an async resolver callback for `key` and returns its [`MockableResolver`] handle.
    fn mock_resolver_with<F, Fut>(
        &self,
        key: impl Into<String> + Send,
        resolver: F,
    ) -> impl Future<Output = MockableResolver> + Send
    where
        F: Fn(FieldValue) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static;
}

impl MocksResolvers for Application {
    fn mock_service(&self) -> impl Future<Output = MockResolverService> + Send {
        let app = self.clone();
        async move { (*app.resolve::<MockResolverService>().await).clone() }
    }

    fn mock_resolver(
        &self,
        key: impl Into<String> + Send,
    ) -> impl Future<Output = MockableResolver> + Send {
        let app = self.clone();
        let key = key.into();
        async move {
            let service = (*app.resolve::<MockResolverService>().await).clone();
            MockableResolver::new(service, key)
        }
    }

    fn mock_default_resolver(&self) -> impl Future<Output = MockableResolver> + Send {
        self.mock_resolver("default")
    }

    fn mock_resolver_json(
        &self,
        key: impl Into<String> + Send,
        value: JsonValue,
    ) -> impl Future<Output = MockableResolver> + Send {
        let app = self.clone();
        let key = key.into();
        async move {
            let service = (*app.resolve::<MockResolverService>().await).clone();
            MockableResolver::new(service, key).returns_json(value)
        }
    }

    fn mock_resolver_with<F, Fut>(
        &self,
        key: impl Into<String> + Send,
        resolver: F,
    ) -> impl Future<Output = MockableResolver> + Send
    where
        F: Fn(FieldValue) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        let app = self.clone();
        let key = key.into();
        async move {
            let service = (*app.resolve::<MockResolverService>().await).clone();
            MockableResolver::new(service, key).with(resolver)
        }
    }
}

impl MocksResolvers for MockResolverService {
    fn mock_service(&self) -> impl Future<Output = MockResolverService> + Send {
        let service = self.clone();
        async move { service }
    }

    fn mock_resolver(
        &self,
        key: impl Into<String> + Send,
    ) -> impl Future<Output = MockableResolver> + Send {
        let service = self.clone();
        let key = key.into();
        async move { MockableResolver::new(service, key) }
    }

    fn mock_default_resolver(&self) -> impl Future<Output = MockableResolver> + Send {
        self.mock_resolver("default")
    }

    fn mock_resolver_json(
        &self,
        key: impl Into<String> + Send,
        value: JsonValue,
    ) -> impl Future<Output = MockableResolver> + Send {
        let service = self.clone();
        let key = key.into();
        async move { MockableResolver::new(service, key).returns_json(value) }
    }

    fn mock_resolver_with<F, Fut>(
        &self,
        key: impl Into<String> + Send,
        resolver: F,
    ) -> impl Future<Output = MockableResolver> + Send
    where
        F: Fn(FieldValue) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        let service = self.clone();
        let key = key.into();
        async move { MockableResolver::new(service, key).with(resolver) }
    }
}
