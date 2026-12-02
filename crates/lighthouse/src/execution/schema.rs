//! Executable GraphQL schema wrapper, `ResolveInfo`, and resolver/middleware/error-handler wiring.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use apollo_compiler::Schema;
use apollo_compiler::ast::Directive;
use apollo_compiler::validation::{DiagnosticList, Valid};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::contracts::FieldMiddleware;
use crate::directives::mock::MockResolverService;
use crate::error::{LighthouseError, Result};
use crate::events::LifecycleEventBus;
use crate::provider::LighthouseRegistry;

use super::ResolvedValue;
use super::arguments::ArgumentSet;
use super::context::{GraphQLContext, ResolverProvider, UserGraphQLContext};
use super::error_handler::ErrorHandler;
use super::introspection::IntrospectionFilter;

#[cfg(feature = "database")]
use crate::orm::ModelRegistry;

/// Boxed future returned by an execution-level field resolver.
pub type BoxFieldFuture<'a> = Pin<Box<dyn Future<Output = Result<ResolvedValue>> + Send + 'a>>;

/// Argument map coerced from GraphQL query arguments and variables.
pub type ArgumentMap = BTreeMap<String, JsonValue>;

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
            context: Arc::new(UserGraphQLContext::new()),
        }
    }
}

/// Async field resolver callback returning a hybrid [`ResolvedValue`].
pub type FieldResolverFn =
    Arc<dyn Fn(ResolvedValue, ResolveInfo) -> BoxFieldFuture<'static> + Send + Sync + 'static>;

/// Compiled and validated GraphQL executable schema backed by `apollo-compiler 1.33.1`.
#[derive(Clone)]
pub struct ExecutableSchema {
    schema: Valid<Schema>,
    resolvers: ResolverProvider,
    mocks: MockResolverService,
    events: LifecycleEventBus,
    field_middlewares: Vec<Arc<dyn FieldMiddleware>>,
    directive_middlewares: BTreeMap<String, Vec<Arc<dyn FieldMiddleware>>>,
    error_handlers: Vec<Arc<dyn ErrorHandler>>,
    introspection_filter: IntrospectionFilter,
    #[cfg(feature = "database")]
    models: ModelRegistry,
}

impl fmt::Debug for ExecutableSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut dbg = f.debug_struct("ExecutableSchema");
        dbg.field("types_count", &self.schema.types.len())
            .field("resolvers", &self.resolvers.keys())
            .field("mocks", &self.mocks)
            .field("field_middlewares_count", &self.field_middlewares.len())
            .field("error_handlers_count", &self.error_handlers.len());
        #[cfg(feature = "database")]
        dbg.field("models_count", &self.models.len());
        dbg.finish()
    }
}

impl ExecutableSchema {
    /// Wraps an already-validated `apollo_compiler::Schema` together with resolvers,
    /// mocks, events, field middlewares, and ORM models from `registry`.
    #[must_use]
    pub fn from_valid_schema(schema: Valid<Schema>, registry: &LighthouseRegistry) -> Self {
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

        Self {
            schema,
            resolvers: ResolverProvider::from_registry(registry),
            mocks: registry.mocks.clone(),
            events: registry.events.clone(),
            field_middlewares: registry.field_middlewares.clone(),
            directive_middlewares,
            error_handlers: registry.error_handlers.clone(),
            introspection_filter: IntrospectionFilter::new(),
            #[cfg(feature = "database")]
            models: ModelRegistry::from_lighthouse_registry(registry),
        }
    }

    /// Parses and validates an SDL string together with Lighthouse's built-in
    /// [`crate::DEFAULT_SCHEMA`], wiring resolvers and ORM models from `registry`.
    pub fn from_sdl(sdl: &str, registry: &LighthouseRegistry) -> Result<Self> {
        let schema = parse_and_validate_sdl(sdl)?;
        Ok(Self::from_valid_schema(schema, registry))
    }

    /// Parses and validates an SDL string without a [`LighthouseRegistry`]
    /// (useful for unit tests; auto-discovers ORM models via `inventory` when `database` is enabled).
    pub fn parse(sdl: &str) -> Result<Self> {
        let schema = parse_and_validate_sdl(sdl)?;
        Ok(Self {
            schema,
            resolvers: ResolverProvider::new(),
            mocks: MockResolverService::new(),
            events: LifecycleEventBus::new(),
            field_middlewares: Vec::new(),
            directive_middlewares: BTreeMap::new(),
            error_handlers: Vec::new(),
            introspection_filter: IntrospectionFilter::new(),
            #[cfg(feature = "database")]
            models: ModelRegistry::from_inventory(),
        })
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

/// Parses and validates SDL combined with `crate::DEFAULT_SCHEMA`.
pub fn parse_and_validate_sdl(user_sdl: &str) -> Result<Valid<Schema>> {
    let schema = Schema::builder()
        .parse(crate::DEFAULT_SCHEMA, "default-schema.graphql")
        .parse(user_sdl, "schema.graphql")
        .build()
        .map_err(|with_errs| diagnostics_to_schema_error(&with_errs.errors))?;

    schema
        .validate()
        .map_err(|with_errs| diagnostics_to_schema_error(&with_errs.errors))
}

fn diagnostics_to_schema_error(errors: &DiagnosticList) -> LighthouseError {
    if let Some(first) = errors.iter().next() {
        let gql_err = first.to_json();
        let (line, column) = gql_err
            .locations
            .first()
            .map_or((None, None), |loc| (Some(loc.line), Some(loc.column)));
        return LighthouseError::schema_syntax(gql_err.message, line, column);
    }
    LighthouseError::definition("Unknown schema compilation error")
}

/// Helper to read a string argument from an AST directive (e.g. `@rename(attribute: "...")`).
#[must_use]
pub fn directive_string_arg(directive: &Directive, arg_name: &str) -> Option<String> {
    directive
        .specified_argument_by_name(arg_name)
        .and_then(|val| val.as_str())
        .map(str::to_owned)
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
