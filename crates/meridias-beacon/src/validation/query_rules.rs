//! Query security validation rules (`ProvidesValidationRules`,
//! `ProvidesCacheableValidationRules`, `ValidationRulesProvider`,
//! `CacheableValidationRulesProvider`, `MaxQueryDepthRule`, `MaxQueryComplexityRule`,
//! `DisableIntrospectionRule`, and `@complexity`).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;

use apollo_compiler::ast::{self, OperationType};
use apollo_compiler::executable::{Field, Selection, SelectionSet};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::{ExecutableDocument, Schema};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::config::SecurityConfig;
use crate::directives::{ComplexityResolverDirective, Directive};
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::arguments::ast_value_to_json;

/// SDL definition of `@complexity`.
pub const COMPLEXITY_DIRECTIVE_SDL: &str =
    "directive @complexity(resolver: String, cost: Int) on FIELD_DEFINITION";

/// Built-in `@complexity` directive customizing per-field query complexity.
#[derive(Debug, Clone, Default)]
pub struct ComplexityDirective {
    /// Optional registered [`ComplexityResolverDirective`] name.
    pub resolver: Option<String>,
    /// Optional static complexity cost (defaults to `1` when omitted).
    pub cost: Option<usize>,
}

impl ComplexityDirective {
    /// Parses a `@complexity` SDL directive node.
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        let mut resolver = None;
        let mut cost = None;

        for arg in &directive.arguments {
            match arg.name.as_str() {
                "resolver" => {
                    if let Some(s) = arg.value.as_str() {
                        resolver = Some(s.to_owned());
                    }
                }
                "cost" => match arg.value.as_ref() {
                    ast::Value::Int(i) => {
                        let parsed = i.as_str().parse::<isize>().map_err(|err| {
                            MeridiasBeaconError::directive(format!(
                                "invalid @complexity(cost) integer `{}`: {err}",
                                i.as_str()
                            ))
                        })?;
                        if parsed < 0 {
                            return Err(MeridiasBeaconError::directive(
                                "@complexity(cost) must be non-negative",
                            ));
                        }
                        cost = Some(parsed as usize);
                    }
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@complexity(cost) expects an Int, got {other:?}"
                        )));
                    }
                },
                _ => {}
            }
        }

        Ok(Self { resolver, cost })
    }
}

impl Directive for ComplexityDirective {
    fn name(&self) -> &str {
        "complexity"
    }

    fn definition(&self) -> &str {
        COMPLEXITY_DIRECTIVE_SDL
    }
}

impl ComplexityResolverDirective for ComplexityDirective {
    fn complexity(
        &self,
        child_complexity: usize,
        _args: &BTreeMap<String, JsonValue>,
    ) -> Result<usize> {
        let base = self.cost.unwrap_or(1);
        Ok(base.saturating_add(child_complexity))
    }
}

/// Read-only context passed to every [`QueryValidationRule`].
pub struct QueryValidationContext<'a> {
    /// Validated GraphQL schema.
    pub schema: &'a Schema,
    /// Parsed executable query document.
    pub document: &'a ExecutableDocument,
    /// Optional selected operation name (`None` validates the anonymous or all operations).
    pub operation_name: Option<&'a str>,
    /// Coerced or raw variable values for the current request.
    pub variables: &'a JsonMap<String, JsonValue>,
    /// Registered custom `@complexity(resolver: "...")` implementations.
    pub complexity_resolvers: &'a BTreeMap<String, Arc<dyn ComplexityResolverDirective>>,
}

impl fmt::Debug for QueryValidationContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueryValidationContext")
            .field("operation_name", &self.operation_name)
            .field("variables_count", &self.variables.len())
            .field(
                "complexity_resolvers",
                &self.complexity_resolvers.keys().collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

static EMPTY_JSON_MAP: std::sync::LazyLock<JsonMap<String, JsonValue>> =
    std::sync::LazyLock::new(JsonMap::new);
static EMPTY_COMPLEXITY_RESOLVERS: std::sync::LazyLock<
    BTreeMap<String, Arc<dyn ComplexityResolverDirective>>,
> = std::sync::LazyLock::new(BTreeMap::new);

impl<'a> QueryValidationContext<'a> {
    /// Creates a [`QueryValidationContext`] with empty variables and no custom complexity resolvers.
    #[must_use]
    pub fn new(schema: &'a Schema, document: &'a ExecutableDocument) -> Self {
        Self {
            schema,
            document,
            operation_name: None,
            variables: &EMPTY_JSON_MAP,
            complexity_resolvers: &EMPTY_COMPLEXITY_RESOLVERS,
        }
    }

    /// Sets the target operation name to validate.
    #[must_use]
    pub fn with_operation_name(mut self, operation_name: Option<&'a str>) -> Self {
        self.operation_name = operation_name;
        self
    }

    /// Attaches GraphQL request variables (used by dynamic complexity resolvers).
    #[must_use]
    pub fn with_variables(mut self, variables: &'a JsonMap<String, JsonValue>) -> Self {
        self.variables = variables;
        self
    }

    /// Attaches custom `@complexity(resolver: "...")` resolvers.
    #[must_use]
    pub fn with_complexity_resolvers(
        mut self,
        resolvers: &'a BTreeMap<String, Arc<dyn ComplexityResolverDirective>>,
    ) -> Self {
        self.complexity_resolvers = resolvers;
        self
    }

    /// Returns the operations targeted by `operation_name` (or all operations if `None`).
    #[must_use]
    pub fn target_operations(&self) -> Vec<&'a apollo_compiler::executable::Operation> {
        if let Some(name) = self.operation_name {
            return self
                .document
                .operations
                .named
                .get(name)
                .map(|op| vec![op.as_ref()])
                .unwrap_or_default();
        }

        let mut ops = Vec::new();
        if let Some(anon) = &self.document.operations.anonymous {
            ops.push(anon.as_ref());
        }
        for op in self.document.operations.named.values() {
            ops.push(op.as_ref());
        }
        ops
    }
}

/// A GraphQL query validation rule executed before field resolution.
pub trait QueryValidationRule: Send + Sync + fmt::Debug {
    /// Unique diagnostic name of this rule.
    fn name(&self) -> &str;

    /// Returns `true` when the rule's outcome depends only on the query AST (not request variables)
    /// and can therefore be cached alongside parsed query documents.
    fn is_cacheable(&self) -> bool {
        true
    }

    /// Validates the executable query document in `ctx`.
    fn validate(&self, ctx: &QueryValidationContext<'_>) -> Result<()>;
}

/// Provides per-execution GraphQL query validation rules (matching Lighthouse's
/// `ProvidesValidationRules`).
pub trait ProvidesValidationRules: Send + Sync + fmt::Debug {
    /// Returns the list of [`QueryValidationRule`]s to evaluate for a GraphQL operation.
    fn validation_rules(&self) -> Vec<Arc<dyn QueryValidationRule>>;
}

/// Provides cacheable GraphQL query validation rules that depend only on the query AST
/// (matching Lighthouse's `ProvidesCacheableValidationRules`).
pub trait ProvidesCacheableValidationRules: Send + Sync + fmt::Debug {
    /// Returns the list of cacheable [`QueryValidationRule`]s.
    fn cacheable_validation_rules(&self) -> Vec<Arc<dyn QueryValidationRule>>;
}

/// Rejects queries whose selection nesting depth exceeds `max_depth` (`0` disables the check).
///
/// Depth follows `webonyx/graphql-php` / `nuwave/lighthouse` semantics:
/// - Root scalar fields (`{ ping }`) have depth `0`.
/// - One nested selection level (`{ user { id } }`) has depth `1`.
/// - Two nested levels (`{ user { posts { title } } }`) have depth `2`.
/// - Introspection meta-fields (`__schema`, `__type`, `__typename`) are excluded from depth limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxQueryDepthRule {
    /// Maximum permitted nesting depth (`0` = unlimited).
    pub max_depth: usize,
}

impl MaxQueryDepthRule {
    /// Creates a new [`MaxQueryDepthRule`].
    #[must_use]
    pub const fn new(max_depth: usize) -> Self {
        Self { max_depth }
    }

    /// Computes the maximum selection depth of the targeted operations in `ctx`.
    #[must_use]
    pub fn measure(&self, ctx: &QueryValidationContext<'_>) -> usize {
        ctx.target_operations()
            .into_iter()
            .map(|op| self.selection_set_depth(ctx.document, &op.selection_set, &mut HashSet::new()))
            .max()
            .unwrap_or(0)
    }

    fn selection_set_depth<'a>(
        &self,
        document: &'a ExecutableDocument,
        selection_set: &'a SelectionSet,
        visited_fragments: &mut HashSet<&'a str>,
    ) -> usize {
        let mut max_depth = 0usize;

        for selection in &selection_set.selections {
            let depth = match selection {
                Selection::Field(field) => {
                    if is_introspection_field(field.name.as_str())
                        || field.selection_set.is_empty()
                    {
                        0
                    } else {
                        1 + self.selection_set_depth(
                            document,
                            &field.selection_set,
                            visited_fragments,
                        )
                    }
                }
                Selection::InlineFragment(inline) => {
                    self.selection_set_depth(document, &inline.selection_set, visited_fragments)
                }
                Selection::FragmentSpread(spread) => {
                    let frag_name = spread.fragment_name.as_str();
                    if !visited_fragments.insert(frag_name) {
                        0
                    } else {
                        let d = document
                            .fragments
                            .get(frag_name)
                            .map(|frag| {
                                self.selection_set_depth(
                                    document,
                                    &frag.selection_set,
                                    visited_fragments,
                                )
                            })
                            .unwrap_or(0);
                        visited_fragments.remove(frag_name);
                        d
                    }
                }
            };

            if depth > max_depth {
                max_depth = depth;
            }
        }

        max_depth
    }
}

impl QueryValidationRule for MaxQueryDepthRule {
    fn name(&self) -> &str {
        "MaxQueryDepth"
    }

    fn is_cacheable(&self) -> bool {
        true
    }

    fn validate(&self, ctx: &QueryValidationContext<'_>) -> Result<()> {
        if self.max_depth == 0 {
            return Ok(());
        }

        let depth = self.measure(ctx);
        if depth > self.max_depth {
            return Err(MeridiasBeaconError::Execution(format!(
                "Max query depth should be {} but got {}.",
                self.max_depth, depth
            )));
        }

        Ok(())
    }
}

/// Rejects queries whose computed complexity exceeds `max_complexity` (`0` disables the check).
///
/// By default each non-introspection field contributes `1 + child_complexity`.
/// Fields annotated with `@complexity(cost: N)` contribute `N + child_complexity`,
/// and fields annotated with `@complexity(resolver: "...")` delegate to the registered
/// [`ComplexityResolverDirective`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaxQueryComplexityRule {
    /// Maximum permitted complexity score (`0` = unlimited).
    pub max_complexity: usize,
}

impl MaxQueryComplexityRule {
    /// Creates a new [`MaxQueryComplexityRule`].
    #[must_use]
    pub const fn new(max_complexity: usize) -> Self {
        Self { max_complexity }
    }

    /// Computes the total query complexity for the targeted operations in `ctx`.
    pub fn calculate(&self, ctx: &QueryValidationContext<'_>) -> Result<usize> {
        let mut max_score = 0usize;
        for op in ctx.target_operations() {
            let root_type = root_type_name(ctx.schema, op.operation_type);
            let score = self.selection_set_complexity(
                ctx,
                root_type.as_deref(),
                &op.selection_set,
                &mut HashSet::new(),
            )?;
            if score > max_score {
                max_score = score;
            }
        }
        Ok(max_score)
    }

    fn selection_set_complexity<'a>(
        &self,
        ctx: &QueryValidationContext<'a>,
        parent_type: Option<&str>,
        selection_set: &'a SelectionSet,
        visited_fragments: &mut HashSet<&'a str>,
    ) -> Result<usize> {
        let mut total = 0usize;

        for selection in &selection_set.selections {
            let contribution = match selection {
                Selection::Field(field) => {
                    if is_introspection_field(field.name.as_str()) {
                        0
                    } else {
                        self.field_complexity(ctx, parent_type, field, visited_fragments)?
                    }
                }
                Selection::InlineFragment(inline) => {
                    let target_type = inline
                        .type_condition
                        .as_ref()
                        .map(|n| n.as_str())
                        .or(parent_type);
                    self.selection_set_complexity(
                        ctx,
                        target_type,
                        &inline.selection_set,
                        visited_fragments,
                    )?
                }
                Selection::FragmentSpread(spread) => {
                    let frag_name = spread.fragment_name.as_str();
                    if !visited_fragments.insert(frag_name) {
                        0
                    } else {
                        let score = if let Some(frag) = ctx.document.fragments.get(frag_name) {
                            let target_type = Some(frag.type_condition().as_str());
                            self.selection_set_complexity(
                                ctx,
                                target_type,
                                &frag.selection_set,
                                visited_fragments,
                            )?
                        } else {
                            0
                        };
                        visited_fragments.remove(frag_name);
                        score
                    }
                }
            };

            total = total.saturating_add(contribution);
        }

        Ok(total)
    }

    fn field_complexity<'a>(
        &self,
        ctx: &QueryValidationContext<'a>,
        parent_type: Option<&str>,
        field: &'a Field,
        visited_fragments: &mut HashSet<&'a str>,
    ) -> Result<usize> {
        let field_def = parent_type
            .and_then(|pt| find_field_definition(ctx.schema, pt, field.name.as_str()));

        let child_type = field_def.map(|def| def.ty.inner_named_type().as_str());
        let child_complexity = if field.selection_set.is_empty() {
            0
        } else {
            self.selection_set_complexity(ctx, child_type, &field.selection_set, visited_fragments)?
        };

        if let Some(def) = field_def
            && let Some(dir) = def.directives.get("complexity")
        {
            let complexity_dir = ComplexityDirective::from_ast(dir)?;
            let args = collect_field_args(field, ctx.variables);

            if let Some(resolver_name) = &complexity_dir.resolver {
                let resolver = ctx.complexity_resolvers.get(resolver_name).ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "Complexity resolver `{resolver_name}` is not registered."
                    ))
                })?;
                return resolver.complexity(child_complexity, &args);
            }

            return complexity_dir.complexity(child_complexity, &args);
        }

        if let Some(multiplier) = field_def.and_then(|def| {
            paginated_field_multiplier(def, field, ctx.variables)
        }) {
            return Ok(1usize.saturating_add(child_complexity.saturating_mul(multiplier)));
        }

        Ok(1usize.saturating_add(child_complexity))
    }
}

fn paginated_field_multiplier(
    field_def: &apollo_compiler::ast::FieldDefinition,
    field: &Field,
    variables: &JsonMap<String, JsonValue>,
) -> Option<usize> {
    let is_paginated = field_def.directives.has("paginate")
        || [
            "hasMany",
            "belongsToMany",
            "hasManyThrough",
            "morphMany",
            "morphToMany",
            "morphedByMany",
        ]
        .iter()
        .any(|name| {
            field_def
                .directives
                .get(name)
                .is_some_and(|dir| dir.arguments.iter().any(|arg| arg.name == "type"))
        });

    if !is_paginated {
        return None;
    }

    let args = collect_field_args(field, variables);
    let requested = args
        .get("first")
        .or_else(|| args.get("last"))
        .and_then(JsonValue::as_i64);

    if let Some(count) = requested {
        return Some(usize::try_from(count.max(0)).unwrap_or(usize::MAX));
    }

    // Fall back to the field's SDL default value on `first` (set by PaginationManipulator)
    // or `@paginate(defaultCount: ...)`.
    let default_from_arg = field_def
        .arguments
        .iter()
        .find(|arg| arg.name == "first")
        .and_then(|arg| arg.default_value.as_ref())
        .and_then(|val| ast_value_to_json(val.as_ref(), variables))
        .and_then(|v| v.as_i64());

    let default_from_dir = field_def
        .directives
        .get("paginate")
        .and_then(|dir| dir.arguments.iter().find(|arg| arg.name == "defaultCount"))
        .and_then(|arg| ast_value_to_json(arg.value.as_ref(), variables))
        .and_then(|v| v.as_i64());

    let resolved = default_from_arg.or(default_from_dir).unwrap_or(1);
    Some(usize::try_from(resolved.max(0)).unwrap_or(usize::MAX))
}

impl QueryValidationRule for MaxQueryComplexityRule {
    fn name(&self) -> &str {
        "MaxQueryComplexity"
    }

    fn is_cacheable(&self) -> bool {
        // Complexity may depend on request variables passed to custom complexity resolvers.
        false
    }

    fn validate(&self, ctx: &QueryValidationContext<'_>) -> Result<()> {
        if self.max_complexity == 0 {
            return Ok(());
        }

        let complexity = self.calculate(ctx)?;
        if complexity > self.max_complexity {
            return Err(MeridiasBeaconError::Execution(format!(
                "Max query complexity should be {} but got {}.",
                self.max_complexity, complexity
            )));
        }

        Ok(())
    }
}

/// Rejects GraphQL introspection fields (`__schema` and `__type`) when enabled.
///
/// `__typename` remains allowed, matching `webonyx/graphql-php` and `nuwave/lighthouse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisableIntrospectionRule {
    /// Whether introspection is disabled (`true` rejects `__schema` / `__type`).
    pub disabled: bool,
}

impl DisableIntrospectionRule {
    /// Creates a new [`DisableIntrospectionRule`].
    #[must_use]
    pub const fn new(disabled: bool) -> Self {
        Self { disabled }
    }

    fn check_selection_set<'a>(
        &self,
        document: &'a ExecutableDocument,
        selection_set: &'a SelectionSet,
        visited_fragments: &mut HashSet<&'a str>,
    ) -> Result<()> {
        for selection in &selection_set.selections {
            match selection {
                Selection::Field(field) => {
                    let name = field.name.as_str();
                    if name == "__schema" || name == "__type" {
                        return Err(MeridiasBeaconError::Execution(
                            "GraphQL introspection is not allowed, but the query contained __schema or __type."
                                .to_owned(),
                        ));
                    }
                    if !field.selection_set.is_empty() {
                        self.check_selection_set(
                            document,
                            &field.selection_set,
                            visited_fragments,
                        )?;
                    }
                }
                Selection::InlineFragment(inline) => {
                    self.check_selection_set(
                        document,
                        &inline.selection_set,
                        visited_fragments,
                    )?;
                }
                Selection::FragmentSpread(spread) => {
                    let frag_name = spread.fragment_name.as_str();
                    if visited_fragments.insert(frag_name) {
                        if let Some(frag) = document.fragments.get(frag_name) {
                            self.check_selection_set(
                                document,
                                &frag.selection_set,
                                visited_fragments,
                            )?;
                        }
                        visited_fragments.remove(frag_name);
                    }
                }
            }
        }
        Ok(())
    }
}

impl QueryValidationRule for DisableIntrospectionRule {
    fn name(&self) -> &str {
        "DisableIntrospection"
    }

    fn is_cacheable(&self) -> bool {
        true
    }

    fn validate(&self, ctx: &QueryValidationContext<'_>) -> Result<()> {
        if !self.disabled {
            return Ok(());
        }

        for op in ctx.target_operations() {
            self.check_selection_set(ctx.document, &op.selection_set, &mut HashSet::new())?;
        }
        Ok(())
    }
}

/// Default provider building security [`QueryValidationRule`]s from [`SecurityConfig`].
#[derive(Debug, Clone, Default)]
pub struct ValidationRulesProvider {
    security: SecurityConfig,
    extra_rules: Vec<Arc<dyn QueryValidationRule>>,
}

impl ValidationRulesProvider {
    /// Creates a provider configured from `security`.
    #[must_use]
    pub fn from_security(security: SecurityConfig) -> Self {
        Self {
            security,
            extra_rules: Vec::new(),
        }
    }

    /// Appends a custom [`QueryValidationRule`].
    #[must_use]
    pub fn with_rule(mut self, rule: impl QueryValidationRule + 'static) -> Self {
        self.extra_rules.push(Arc::new(rule));
        self
    }

    /// Returns the active [`SecurityConfig`].
    #[must_use]
    pub const fn security(&self) -> &SecurityConfig {
        &self.security
    }

    /// Runs all validation rules against `ctx`, returning on the first failure.
    pub fn validate(&self, ctx: &QueryValidationContext<'_>) -> Result<()> {
        for rule in self.validation_rules() {
            rule.validate(ctx)?;
        }
        Ok(())
    }
}

impl ProvidesValidationRules for ValidationRulesProvider {
    fn validation_rules(&self) -> Vec<Arc<dyn QueryValidationRule>> {
        let mut rules: Vec<Arc<dyn QueryValidationRule>> = Vec::new();
        if self.security.disable_introspection {
            rules.push(Arc::new(DisableIntrospectionRule::new(true)));
        }
        if self.security.max_query_depth > 0 {
            rules.push(Arc::new(MaxQueryDepthRule::new(
                self.security.max_query_depth,
            )));
        }
        if self.security.max_query_complexity > 0 {
            rules.push(Arc::new(MaxQueryComplexityRule::new(
                self.security.max_query_complexity,
            )));
        }
        rules.extend(self.extra_rules.iter().cloned());
        rules
    }
}

/// Provider exposing only cacheable [`QueryValidationRule`]s (those whose result depends
/// purely on the query AST, such as `MaxQueryDepthRule` and `DisableIntrospectionRule`).
#[derive(Debug, Clone, Default)]
pub struct CacheableValidationRulesProvider {
    security: SecurityConfig,
    extra_rules: Vec<Arc<dyn QueryValidationRule>>,
}

impl CacheableValidationRulesProvider {
    /// Creates a cacheable validation rules provider from `security`.
    #[must_use]
    pub fn from_security(security: SecurityConfig) -> Self {
        Self {
            security,
            extra_rules: Vec::new(),
        }
    }

    /// Appends a custom cacheable [`QueryValidationRule`].
    #[must_use]
    pub fn with_rule(mut self, rule: impl QueryValidationRule + 'static) -> Self {
        self.extra_rules.push(Arc::new(rule));
        self
    }

    /// Runs all cacheable validation rules against `ctx`.
    pub fn validate(&self, ctx: &QueryValidationContext<'_>) -> Result<()> {
        for rule in self.cacheable_validation_rules() {
            rule.validate(ctx)?;
        }
        Ok(())
    }
}

impl ProvidesCacheableValidationRules for CacheableValidationRulesProvider {
    fn cacheable_validation_rules(&self) -> Vec<Arc<dyn QueryValidationRule>> {
        let mut rules: Vec<Arc<dyn QueryValidationRule>> = Vec::new();
        if self.security.disable_introspection {
            rules.push(Arc::new(DisableIntrospectionRule::new(true)));
        }
        if self.security.max_query_depth > 0 {
            rules.push(Arc::new(MaxQueryDepthRule::new(
                self.security.max_query_depth,
            )));
        }
        for rule in &self.extra_rules {
            if rule.is_cacheable() {
                rules.push(Arc::clone(rule));
            }
        }
        rules
    }
}

fn is_introspection_field(name: &str) -> bool {
    matches!(name, "__schema" | "__type" | "__typename")
}

fn root_type_name(schema: &Schema, op_type: OperationType) -> Option<String> {
    match op_type {
        OperationType::Query => schema
            .schema_definition
            .query
            .as_ref()
            .map(|n| n.name.as_str().to_owned())
            .or_else(|| Some("Query".to_owned())),
        OperationType::Mutation => schema
            .schema_definition
            .mutation
            .as_ref()
            .map(|n| n.name.as_str().to_owned())
            .or_else(|| Some("Mutation".to_owned())),
        OperationType::Subscription => schema
            .schema_definition
            .subscription
            .as_ref()
            .map(|n| n.name.as_str().to_owned())
            .or_else(|| Some("Subscription".to_owned())),
    }
}

fn find_field_definition<'a>(
    schema: &'a Schema,
    parent_type: &str,
    field_name: &str,
) -> Option<&'a apollo_compiler::Node<ast::FieldDefinition>> {
    match schema.types.get(parent_type)? {
        ExtendedType::Object(obj) => obj.fields.get(field_name).map(|f| &f.node),
        ExtendedType::Interface(iface) => iface.fields.get(field_name).map(|f| &f.node),
        _ => None,
    }
}

fn collect_field_args(
    field: &Field,
    variables: &JsonMap<String, JsonValue>,
) -> BTreeMap<String, JsonValue> {
    let mut map = BTreeMap::new();
    for arg in &field.arguments {
        if let Some(value) = ast_value_to_json(arg.value.as_ref(), variables) {
            map.insert(arg.name.as_str().to_owned(), value);
        }
    }
    map
}
