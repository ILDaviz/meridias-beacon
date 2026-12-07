//! `@mock` directive and shared [`MockResolverService`] for GraphQL testing.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, RwLock};

use apollo_compiler::ast;
use async_trait::async_trait;
use serde_json::Value as JsonValue;

use crate::ast::ASTHelper;
use crate::directives::contracts::{BoxDirectiveFuture, Directive, FieldResolver, FieldValue};
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::ResolvedValue;

/// Type-erased async mock resolver callback stored in [`MockResolverService`].
pub type MockResolverFn =
    Arc<dyn Fn(FieldValue) -> BoxDirectiveFuture<'static, ResolvedValue> + Send + Sync + 'static>;

/// Recorded invocation of a `@mock` field resolver.
#[derive(Debug, Clone, PartialEq)]
pub struct MockCall {
    /// Mock key specified in `@mock(key: "...")` (defaults to `"default"`).
    pub key: String,
    /// GraphQL parent type name.
    pub parent_type: String,
    /// GraphQL field name.
    pub field_name: String,
    /// Coerced field arguments passed to the mocked field.
    pub args: BTreeMap<String, JsonValue>,
}

#[derive(Default)]
struct MockState {
    resolvers: BTreeMap<String, MockResolverFn>,
    calls: Vec<MockCall>,
}

/// Thread-safe registry of mock field resolvers keyed by `@mock(key: "...")`.
///
/// Shared between [`MeridiasBeaconRegistry`](crate::provider::MeridiasBeaconRegistry),
/// the GraphQL executor, and the testing helpers in `meridias_beacon::testing`.
#[derive(Clone, Default)]
pub struct MockResolverService {
    state: Arc<RwLock<MockState>>,
}

impl std::fmt::Debug for MockResolverService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("MockResolverService")
            .field("keys", &guard.resolvers.keys().collect::<Vec<_>>())
            .field("calls_count", &guard.calls.len())
            .finish()
    }
}

impl MockResolverService {
    /// Creates an empty [`MockResolverService`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an async mock callback under `key` (default key in `@mock` is `"default"`).
    pub fn register<F, Fut>(&self, key: impl Into<String>, resolver: F)
    where
        F: Fn(FieldValue) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        let cb: MockResolverFn = Arc::new(move |field| Box::pin(resolver(field)));
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resolvers
            .insert(key.into(), cb);
    }

    /// Registers a static [`ResolvedValue`] return value under `key`.
    pub fn register_value(&self, key: impl Into<String>, value: impl Into<ResolvedValue>) {
        let val = value.into();
        self.register(key, move |_| {
            let val = val.clone();
            async move { Ok(val) }
        });
    }

    /// Registers a static JSON return value under `key`.
    pub fn register_json(&self, key: impl Into<String>, value: JsonValue) {
        self.register_value(key, ResolvedValue::from_json(value));
    }

    /// Returns `true` if a mock callback is registered for `key`.
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resolvers
            .contains_key(key)
    }

    /// Records the call and invokes the mock callback registered for `key`.
    pub async fn invoke(&self, key: &str, field: FieldValue) -> Result<ResolvedValue> {
        let callback = {
            let mut guard = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.calls.push(MockCall {
                key: key.to_owned(),
                parent_type: field.parent_type.clone(),
                field_name: field.field_name.clone(),
                args: field.args.clone(),
            });
            guard.resolvers.get(key).cloned()
        };

        let Some(cb) = callback else {
            return Err(MeridiasBeaconError::definition(format!(
                "No mock resolver registered for @mock(key: \"{key}\") on `{}.{}`",
                field.parent_type, field.field_name
            )));
        };

        cb(field).await
    }

    /// Returns all recorded [`MockCall`]s across all keys.
    #[must_use]
    pub fn calls(&self) -> Vec<MockCall> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .calls
            .clone()
    }

    /// Returns all recorded [`MockCall`]s matching `key`.
    #[must_use]
    pub fn calls_for(&self, key: &str) -> Vec<MockCall> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .calls
            .iter()
            .filter(|call| call.key == key)
            .cloned()
            .collect()
    }

    /// Clears all registered mock resolvers and recorded calls.
    pub fn clear(&self) {
        let mut guard = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.resolvers.clear();
        guard.calls.clear();
    }

    /// Clears only recorded calls while keeping registered mock callbacks intact.
    pub fn clear_calls(&self) {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .calls
            .clear();
    }
}

/// Built-in `@mock` directive resolving fields via [`MockResolverService`].
#[derive(Debug, Clone, Default)]
pub struct MockDirective {
    service: MockResolverService,
}

impl MockDirective {
    /// Creates a [`MockDirective`] backed by `service`.
    #[must_use]
    pub fn new(service: MockResolverService) -> Self {
        Self { service }
    }

    /// Extracts the `@mock(key: "...")` key from an AST directive node (defaulting to `"default"`).
    #[must_use]
    pub fn extract_key(directive: &ast::Directive) -> String {
        ASTHelper::directive_arg_string(directive, "key").unwrap_or_else(|| "default".to_owned())
    }
}

impl Directive for MockDirective {
    fn name(&self) -> &str {
        "mock"
    }

    fn definition(&self) -> &str {
        r#"directive @mock(key: String = "default") on FIELD_DEFINITION"#
    }
}

#[async_trait]
impl FieldResolver for MockDirective {
    async fn resolve_field(&self, field: FieldValue) -> Result<ResolvedValue> {
        let key = field
            .directive
            .as_ref()
            .map_or_else(|| "default".to_owned(), Self::extract_key);
        self.service.invoke(&key, field).await
    }
}
