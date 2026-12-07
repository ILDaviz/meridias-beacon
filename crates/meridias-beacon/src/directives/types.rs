//! Fase 3 type, field, namespace, visibility, deprecation, and client directives.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use apollo_compiler::Node;
use apollo_compiler::ast;
use apollo_compiler::schema::DirectiveList as SchemaDirectiveList;
use serde_json::Value as JsonValue;

use crate::ast::ASTHelper;
use crate::directives::contracts::Directive;
use crate::scalars::ast_literal_to_json;

/// `@scalar(class: String!)` directive binding a GraphQL scalar to a Rust scalar implementation.
#[derive(Debug, Clone, Default)]
pub struct ScalarDirective {
    /// Registered scalar class/struct identifier.
    pub class: String,
}

impl ScalarDirective {
    /// Extracts [`ScalarDirective`] from an AST `@scalar` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Option<Self> {
        ASTHelper::directive_arg_string(directive, "class").map(|class| Self { class })
    }
}

impl Directive for ScalarDirective {
    fn name(&self) -> &str {
        "scalar"
    }

    fn definition(&self) -> &str {
        r#"directive @scalar(class: String!) on SCALAR"#
    }
}

/// `@enum(value: String!)` directive mapping a GraphQL enum member to an internal value.
#[derive(Debug, Clone, Default)]
pub struct EnumDirective {
    /// Internal string value represented by the enum member.
    pub value: String,
}

impl EnumDirective {
    /// Extracts [`EnumDirective`] from an AST `@enum` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Option<Self> {
        ASTHelper::directive_arg_string(directive, "value").map(|value| Self { value })
    }
}

impl Directive for EnumDirective {
    fn name(&self) -> &str {
        "enum"
    }

    fn definition(&self) -> &str {
        r#"directive @enum(value: String!) on ENUM_VALUE"#
    }
}

/// `@interface(resolveType: String!)` directive binding a custom `TypeResolver` to an interface.
#[derive(Debug, Clone, Default)]
pub struct InterfaceDirective {
    /// Registered type resolver name.
    pub resolve_type: String,
}

impl InterfaceDirective {
    /// Extracts [`InterfaceDirective`] from an AST `@interface` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Option<Self> {
        ASTHelper::directive_arg_string(directive, "resolveType")
            .map(|resolve_type| Self { resolve_type })
    }
}

impl Directive for InterfaceDirective {
    fn name(&self) -> &str {
        "interface"
    }

    fn definition(&self) -> &str {
        r#"directive @interface(resolveType: String!) on INTERFACE"#
    }
}

/// `@union(resolveType: String!)` directive binding a custom `TypeResolver` to a union.
#[derive(Debug, Clone, Default)]
pub struct UnionDirective {
    /// Registered type resolver name.
    pub resolve_type: String,
}

impl UnionDirective {
    /// Extracts [`UnionDirective`] from an AST `@union` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Option<Self> {
        ASTHelper::directive_arg_string(directive, "resolveType")
            .map(|resolve_type| Self { resolve_type })
    }
}

impl Directive for UnionDirective {
    fn name(&self) -> &str {
        "union"
    }

    fn definition(&self) -> &str {
        r#"directive @union(resolveType: String!) on UNION"#
    }
}

/// `@field(resolver: String!)` directive binding a field to a named resolver.
#[derive(Debug, Clone, Default)]
pub struct FieldDirective {
    /// Registered resolver key.
    pub resolver: String,
}

impl FieldDirective {
    /// Extracts [`FieldDirective`] from an AST `@field` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Option<Self> {
        ASTHelper::directive_arg_string(directive, "resolver").map(|resolver| Self { resolver })
    }
}

impl Directive for FieldDirective {
    fn name(&self) -> &str {
        "field"
    }

    fn definition(&self) -> &str {
        r#"directive @field(resolver: String!) on FIELD_DEFINITION"#
    }
}

/// `@method(name: String!)` directive invoking a method on the parent `GraphQLObject`.
#[derive(Debug, Clone, Default)]
pub struct MethodDirective {
    /// Exact Rust method name to invoke on the parent object.
    pub method_name: String,
}

impl MethodDirective {
    /// Extracts [`MethodDirective`] from an AST `@method` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Option<Self> {
        ASTHelper::directive_arg_string(directive, "name").map(|method_name| Self { method_name })
    }
}

impl Directive for MethodDirective {
    fn name(&self) -> &str {
        "method"
    }

    fn definition(&self) -> &str {
        r#"directive @method(name: String!) on FIELD_DEFINITION"#
    }
}

/// `@event(dispatch: String!)` directive dispatching an application event after field resolution.
#[derive(Debug, Clone, Default)]
pub struct EventDirective {
    /// Registered event key to dispatch.
    pub dispatch: String,
}

impl EventDirective {
    /// Extracts [`EventDirective`] from an AST `@event` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Option<Self> {
        ASTHelper::directive_arg_string(directive, "dispatch").map(|dispatch| Self { dispatch })
    }
}

impl Directive for EventDirective {
    fn name(&self) -> &str {
        "event"
    }

    fn definition(&self) -> &str {
        r#"directive @event(dispatch: String!) on FIELD_DEFINITION"#
    }
}

/// `@namespace(field: String, models: String)` directive setting namespace prefixes.
#[derive(Debug, Clone, Default)]
pub struct NamespaceDirective {
    /// Namespace prefix applied to field resolvers.
    pub field: Option<String>,
    /// Namespace prefix applied to models.
    pub models: Option<String>,
}

impl NamespaceDirective {
    /// Extracts [`NamespaceDirective`] from an AST `@namespace` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        Self {
            field: ASTHelper::directive_arg_string(directive, "field"),
            models: ASTHelper::directive_arg_string(directive, "models"),
        }
    }

    /// Qualifies `resolver_name` with [`Self::field`] prefix when present and not already qualified.
    #[must_use]
    pub fn qualify_field_resolver(&self, resolver_name: &str) -> String {
        match &self.field {
            Some(ns) if !ns.is_empty() && !resolver_name.contains("::") => {
                let trimmed = ns.trim_end_matches("::");
                format!("{trimmed}::{resolver_name}")
            }
            _ => resolver_name.to_owned(),
        }
    }
}

impl Directive for NamespaceDirective {
    fn name(&self) -> &str {
        "namespace"
    }

    fn definition(&self) -> &str {
        r#"directive @namespace(field: String, models: String) on FIELD_DEFINITION | OBJECT"#
    }
}

/// `@namespaced` directive opting a field/type into configured namespace prefix resolution.
#[derive(Debug, Clone, Copy, Default)]
pub struct NamespacedDirective;

impl NamespacedDirective {
    /// Applies a namespace prefix to `target` using `::` separator if `target` is unqualified.
    #[must_use]
    pub fn qualify(namespace: &str, target: &str) -> String {
        let ns = namespace.trim_end_matches("::");
        if ns.is_empty() || target.contains("::") {
            target.to_owned()
        } else {
            format!("{ns}::{target}")
        }
    }
}

impl Directive for NamespacedDirective {
    fn name(&self) -> &str {
        "namespaced"
    }

    fn definition(&self) -> &str {
        r#"directive @namespaced on FIELD_DEFINITION | OBJECT"#
    }
}

/// `@hide(env: [String!]!)` directive hiding schema elements in matching environments.
#[derive(Debug, Clone, Default)]
pub struct HideDirective {
    /// Environments in which the annotated element is hidden.
    pub env: Vec<String>,
}

impl HideDirective {
    /// Extracts [`HideDirective`] from an AST `@hide` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        Self {
            env: ASTHelper::directive_arg_string_list(directive, "env").unwrap_or_default(),
        }
    }

    /// Returns `true` if `app_env` matches any environment in [`Self::env`].
    #[must_use]
    pub fn hides_in(&self, app_env: &str) -> bool {
        self.env.iter().any(|e| e == app_env)
    }
}

impl Directive for HideDirective {
    fn name(&self) -> &str {
        "hide"
    }

    fn definition(&self) -> &str {
        r#"directive @hide(env: [String!]!) repeatable on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION | FIELD_DEFINITION | OBJECT | INTERFACE | UNION | ENUM | INPUT_OBJECT | SCALAR"#
    }
}

/// `@show(env: [String!]!)` directive showing schema elements only in matching environments.
#[derive(Debug, Clone, Default)]
pub struct ShowDirective {
    /// Environments in which the annotated element is visible.
    pub env: Vec<String>,
}

impl ShowDirective {
    /// Extracts [`ShowDirective`] from an AST `@show` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        Self {
            env: ASTHelper::directive_arg_string_list(directive, "env").unwrap_or_default(),
        }
    }

    /// Returns `true` if `app_env` matches any environment in [`Self::env`].
    #[must_use]
    pub fn shows_in(&self, app_env: &str) -> bool {
        self.env.iter().any(|e| e == app_env)
    }
}

impl Directive for ShowDirective {
    fn name(&self) -> &str {
        "show"
    }

    fn definition(&self) -> &str {
        r#"directive @show(env: [String!]!) repeatable on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION | FIELD_DEFINITION | OBJECT | INTERFACE | UNION | ENUM | INPUT_OBJECT | SCALAR"#
    }
}

/// Evaluates `@hide` and `@show` visibility for an AST directive slice in `app_env`.
#[must_use]
pub fn is_visible_in_env(directives: &[Node<ast::Directive>], app_env: &str) -> bool {
    eval_visibility_directives(directives.iter().map(|d| &**d), app_env)
}

/// Evaluates `@hide` and `@show` visibility for a schema `DirectiveList` in `app_env`.
#[must_use]
pub fn is_schema_visible_in_env(directives: &SchemaDirectiveList, app_env: &str) -> bool {
    eval_visibility_directives(directives.iter().map(|d| &*d.node), app_env)
}

fn eval_visibility_directives<'a>(
    directives: impl Iterator<Item = &'a ast::Directive>,
    app_env: &str,
) -> bool {
    let mut has_show = false;
    let mut show_matched = false;

    for dir in directives {
        match dir.name.as_str() {
            "hide" => {
                if HideDirective::from_directive(dir).hides_in(app_env) {
                    return false;
                }
            }
            "show" => {
                has_show = true;
                if ShowDirective::from_directive(dir).shows_in(app_env) {
                    show_matched = true;
                }
            }
            _ => {}
        }
    }

    !has_show || show_matched
}

/// Spec `@deprecated(reason: String)` directive wrapper.
#[derive(Debug, Clone, Default)]
pub struct DeprecatedDirective {
    /// Optional deprecation reason string.
    pub reason: Option<String>,
}

impl DeprecatedDirective {
    /// Extracts [`DeprecatedDirective`] from an AST `@deprecated` node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        Self {
            reason: ASTHelper::directive_arg_string(directive, "reason"),
        }
    }
}

impl Directive for DeprecatedDirective {
    fn name(&self) -> &str {
        "deprecated"
    }

    fn definition(&self) -> &str {
        r#"directive @deprecated(reason: String = "No longer supported") on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION | ENUM_VALUE"#
    }
}

/// Kind of schema element flagged with `@deprecated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeprecatedKind {
    /// Object or interface field (`Type.field`).
    Field,
    /// Field argument (`Type.field(arg:)`).
    Argument,
    /// Input object field (`InputType.field`).
    InputField,
    /// Enum value (`EnumType.VALUE`).
    EnumValue,
}

/// Single recorded use of a `@deprecated` schema element during query execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeprecatedUsage {
    /// Schema coordinate (e.g. `"Query.legacyField"` or `"Status.OLD"`).
    pub coordinate: String,
    /// Element kind.
    pub kind: DeprecatedKind,
    /// Optional deprecation reason from `@deprecated(reason: ...)`.
    pub reason: Option<String>,
}

/// Thread-safe collector recording `@deprecated` schema usages during execution.
///
/// Mirrors `Nuwave\Lighthouse\Schema\Directives\DeprecatedDirective` / `DetectDeprecatedUsage`.
#[derive(Clone, Default)]
pub struct DetectDeprecatedUsage {
    usages: Arc<Mutex<Vec<DeprecatedUsage>>>,
}

impl std::fmt::Debug for DetectDeprecatedUsage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .usages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("DetectDeprecatedUsage")
            .field("count", &count)
            .finish()
    }
}

impl DetectDeprecatedUsage {
    /// Creates an empty [`DetectDeprecatedUsage`] tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a deprecated schema element usage (deduplicating identical coordinate + kind).
    pub fn record(&self, usage: DeprecatedUsage) {
        let mut guard = self
            .usages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard
            .iter()
            .any(|u| u.coordinate == usage.coordinate && u.kind == usage.kind)
        {
            guard.push(usage);
        }
    }

    /// Returns a snapshot of all recorded [`DeprecatedUsage`] items.
    #[must_use]
    pub fn usages(&self) -> Vec<DeprecatedUsage> {
        self.usages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns `true` when no deprecated usage has been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.usages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    /// Returns the number of recorded deprecated usages.
    #[must_use]
    pub fn len(&self) -> usize {
        self.usages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Clears all recorded usages.
    pub fn clear(&self) {
        self.usages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

/// Executable AST location where a [`ClientDirective`] was attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientDirectiveLocation {
    /// On an operation (`query @foo { ... }`).
    Operation,
    /// On a field selection (`field @foo`).
    Field,
    /// On a fragment spread (`...Frag @foo`).
    FragmentSpread,
    /// On an inline fragment (`... on User @foo { ... }`).
    InlineFragment,
    /// On a fragment definition (`fragment Frag on User @foo { ... }`).
    FragmentDefinition,
}

/// Inspected client-side directive attached to an executable query AST node.
///
/// Mirrors `Nuwave\Lighthouse\Execution\ClientDirective`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientDirective {
    /// Directive name without leading `@`.
    pub name: String,
    /// Literal/evaluated argument map passed on the directive.
    pub arguments: BTreeMap<String, JsonValue>,
    /// Executable AST node location.
    pub location: ClientDirectiveLocation,
}

impl ClientDirective {
    /// Returns `true` for spec-builtin execution directives (`include`, `skip`).
    #[must_use]
    pub fn is_spec_directive(&self) -> bool {
        matches!(self.name.as_str(), "include" | "skip")
    }
}

/// Extracts [`ClientDirective`] descriptors from an executable AST directive list.
#[must_use]
pub fn extract_client_directives(
    directives: &[Node<ast::Directive>],
    location: ClientDirectiveLocation,
) -> Vec<ClientDirective> {
    directives
        .iter()
        .map(|dir| {
            let mut arguments = BTreeMap::new();
            for arg in &dir.arguments {
                if let Ok(json) = ast_literal_to_json(&arg.value) {
                    arguments.insert(arg.name.as_str().to_owned(), json);
                }
            }
            ClientDirective {
                name: dir.name.as_str().to_owned(),
                arguments,
                location,
            }
        })
        .collect()
}
