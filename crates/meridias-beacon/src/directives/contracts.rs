//! Core GraphQL directive contracts matching `nuwave/lighthouse`'s `Support\Contracts`.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use apollo_compiler::ast;
use async_trait::async_trait;
use serde_json::Value as JsonValue;

use crate::error::Result;
use crate::execution::ResolvedValue;

/// Boxed future used by directive middleware and resolver chains.
pub type BoxDirectiveFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Base contract implemented by all GraphQL directives.
pub trait Directive: Send + Sync + fmt::Debug {
    /// Exact SDL directive name without leading `@`.
    fn name(&self) -> &str;

    /// SDL definition string for this directive (e.g. `directive @upper on FIELD_DEFINITION`).
    fn definition(&self) -> &str;
}

/// Contextual field payload passed through [`FieldMiddleware`] and [`FieldResolver`].
#[derive(Debug, Clone)]
pub struct FieldValue {
    /// Resolved parent value for this field.
    pub root: ResolvedValue,
    /// GraphQL parent type name (e.g. `"Query"` or `"Post"`).
    pub parent_type: String,
    /// GraphQL field name in SDL.
    pub field_name: String,
    /// Coerced field arguments (respecting exact match / `@rename`).
    pub args: BTreeMap<String, JsonValue>,
    /// Optional SDL directive node that triggered this middleware/resolver.
    pub directive: Option<ast::Directive>,
    /// Optional type-erased execution context handle (e.g. `Arc<dyn GraphQLContext>`).
    pub context: Option<Arc<dyn Any + Send + Sync>>,
}

impl FieldValue {
    /// Creates a new [`FieldValue`] for `parent_type.field_name`.
    #[must_use]
    pub fn new(
        root: ResolvedValue,
        parent_type: impl Into<String>,
        field_name: impl Into<String>,
        args: BTreeMap<String, JsonValue>,
    ) -> Self {
        Self {
            root,
            parent_type: parent_type.into(),
            field_name: field_name.into(),
            args,
            directive: None,
            context: None,
        }
    }

    /// Attaches the SDL directive AST node to this [`FieldValue`].
    #[must_use]
    pub fn with_directive(mut self, directive: ast::Directive) -> Self {
        self.directive = Some(directive);
        self
    }

    /// Attaches an opaque context handle to this [`FieldValue`].
    #[must_use]
    pub fn with_context(mut self, context: Arc<dyn Any + Send + Sync>) -> Self {
        self.context = Some(context);
        self
    }
}

/// Continuation passed to [`FieldMiddleware::handle_field`].
pub struct NextField<'a> {
    inner: Box<dyn FnOnce(FieldValue) -> BoxDirectiveFuture<'a, ResolvedValue> + Send + 'a>,
}

impl fmt::Debug for NextField<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NextField").finish_non_exhaustive()
    }
}

impl<'a> NextField<'a> {
    /// Wraps an async closure as a [`NextField`] continuation.
    pub fn new<F, Fut>(f: F) -> Self
    where
        F: FnOnce(FieldValue) -> Fut + Send + 'a,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'a,
    {
        Self {
            inner: Box::new(move |field| Box::pin(f(field))),
        }
    }

    /// Invokes the remainder of the field middleware / resolver pipeline.
    pub async fn run(self, field: FieldValue) -> Result<ResolvedValue> {
        (self.inner)(field).await
    }
}

/// Resolves a GraphQL field value directly (terminal resolver in the field pipeline).
#[async_trait]
pub trait FieldResolver: Directive {
    /// Resolves the field described by `field`.
    async fn resolve_field(&self, field: FieldValue) -> Result<ResolvedValue>;
}

/// Provides a [`FieldResolver`] dynamically for a schema field.
pub trait ProvidesResolver: Send + Sync + fmt::Debug {
    /// Returns the [`FieldResolver`] responsible for resolving the target field.
    fn resolve_field_provider(&self) -> Arc<dyn FieldResolver>;
}

/// Middleware wrapping a field's resolution (`NextField` chain).
#[async_trait]
pub trait FieldMiddleware: Directive {
    /// Intercepts field resolution, optionally transforming inputs/outputs or short-circuiting.
    async fn handle_field(
        &self,
        field: FieldValue,
        next: NextField<'_>,
    ) -> Result<ResolvedValue>;
}

/// Value wrapper passed through [`TypeMiddleware`] chains.
#[derive(Debug, Clone)]
pub struct TypeValue {
    /// GraphQL type name being resolved or intercepted.
    pub type_name: String,
    /// Runtime value associated with the type.
    pub value: ResolvedValue,
    /// Optional SDL directive node applied to the type.
    pub directive: Option<ast::Directive>,
}

/// Continuation passed to [`TypeMiddleware::handle_type`].
pub struct NextType<'a> {
    inner: Box<dyn FnOnce(TypeValue) -> BoxDirectiveFuture<'a, ResolvedValue> + Send + 'a>,
}

impl fmt::Debug for NextType<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NextType").finish_non_exhaustive()
    }
}

impl<'a> NextType<'a> {
    /// Wraps an async closure as a [`NextType`] continuation.
    pub fn new<F, Fut>(f: F) -> Self
    where
        F: FnOnce(TypeValue) -> Fut + Send + 'a,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'a,
    {
        Self {
            inner: Box::new(move |value| Box::pin(f(value))),
        }
    }

    /// Invokes the remainder of the type middleware chain.
    pub async fn run(self, value: TypeValue) -> Result<ResolvedValue> {
        (self.inner)(value).await
    }
}

/// Resolves concrete GraphQL object type names for abstract `interface` or `union` types.
#[async_trait]
pub trait TypeResolver: Directive {
    /// Returns the concrete GraphQL object type name for `value`, or `None` if unresolved.
    async fn resolve_type(&self, value: &ResolvedValue, type_name: &str)
    -> Result<Option<String>>;
}

/// Middleware wrapping type-level resolution.
#[async_trait]
pub trait TypeMiddleware: Directive {
    /// Intercepts type resolution via `next`.
    async fn handle_type(&self, value: TypeValue, next: NextType<'_>) -> Result<ResolvedValue>;
}

/// Base contract for directives applied to individual argument or input-field values.
pub trait ArgDirective: Directive {}

/// Marker contract for directives applied to a list argument as a whole (e.g. `@rulesForArray`).
pub trait ArgDirectiveForArray: Directive {}

/// Transforms an argument value before validation and resolution (e.g. `@trim`, `@hash`).
pub trait ArgTransformerDirective: ArgDirective {
    /// Transforms `value` and returns the updated value.
    fn transform(&self, value: JsonValue) -> Result<JsonValue>;
}

/// Sanitizes an argument value (e.g. `@sanitize`).
pub trait ArgSanitizerDirective: ArgDirective {
    /// Sanitizes `value` and returns the cleaned value.
    fn sanitize(&self, value: JsonValue) -> Result<JsonValue>;
}

/// Traverses nested argument structures recursively during argument processing.
#[async_trait]
pub trait ArgTraversalDirective: ArgDirective {
    /// Processes the value at `path` during argument traversal.
    async fn traverse_argument(&self, path: &str, value: JsonValue) -> Result<JsonValue>;
}

/// Transforms a field's full argument map before execution (e.g. `@spread`, `@nest`, `@renameArgs`).
pub trait TransformArgsDirective: Directive {
    /// Transforms the coerced argument map and returns the updated map.
    fn transform_args(&self, args: BTreeMap<String, JsonValue>)
    -> Result<BTreeMap<String, JsonValue>>;
}

/// Applies query builder constraints for an argument (e.g. `@eq`, `@neq`, `@where`).
pub trait ArgBuilderDirective: ArgDirective {
    /// Applies a constraint to a type-erased ORM query builder state.
    fn handle_builder(&self, builder: &mut dyn Any, value: &JsonValue) -> Result<()>;
}

/// Resolves or mutates a model using an argument value (e.g. nested mutations).
#[async_trait]
pub trait ArgResolver: ArgDirective {
    /// Applies argument resolution against a type-erased model or mutation payload.
    async fn resolve_arg(&self, model: &mut dyn Any, value: &JsonValue) -> Result<()>;
}

/// Save-lifecycle-aware argument resolver (runs hooks before and after model persistence).
#[async_trait]
pub trait SaveAwareArgResolver: ArgDirective {
    /// Runs before the parent model is saved.
    async fn before_save(&self, model: &mut dyn Any, value: &JsonValue) -> Result<()>;

    /// Runs after the parent model has been saved (so its primary key is available).
    async fn after_save(&self, model: &mut dyn Any, value: &JsonValue) -> Result<()>;
}

/// Hook allowing argument resolvers/directives to inspect or adjust arguments prior to save.
pub trait PreSaveArgumentsAware: Send + Sync + fmt::Debug {
    /// Mutates `args` before model persistence begins.
    fn pre_save_arguments(&self, args: &mut BTreeMap<String, JsonValue>) -> Result<()>;
}

/// Enhances a database query builder at the field level (e.g. `@scope`, `@builder`, `@orderBy`).
pub trait FieldBuilderDirective: Directive {
    /// Mutates a type-erased query builder using the field's arguments.
    fn handle_field_builder(
        &self,
        builder: &mut dyn Any,
        args: &BTreeMap<String, JsonValue>,
    ) -> Result<()>;
}

/// Computes custom query complexity for a field (backing `@complexity`).
pub trait ComplexityResolverDirective: Directive {
    /// Returns the total complexity score given `child_complexity` and field `args`.
    fn complexity(
        &self,
        child_complexity: usize,
        args: &BTreeMap<String, JsonValue>,
    ) -> Result<usize>;
}
