//! `@defer` directive parsing on fragment spreads, inline fragments, and fields.

use apollo_compiler::ast;
use apollo_compiler::executable::Selection;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::contracts::Directive;
use crate::error::{MeridiasBeaconError, Result};

/// SDL definition of `@defer`.
pub const DEFER_DIRECTIVE_SDL: &str =
    "directive @defer(if: Boolean = true, label: String) on FRAGMENT_SPREAD | INLINE_FRAGMENT | FIELD";

/// Parsed `@defer(if: Boolean = true, label: String)` client directive.
///
/// Mirrors `Nuwave\Lighthouse\Defer\DeferrableDirective` and the GraphQL
/// Incremental Delivery specification. When `if: false` is supplied (either
/// literally or via operation variables), [`Self::is_deferred`] returns `false`
/// and execution falls back to eager resolution in the initial payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferrableDirective {
    /// Whether deferral is active (`true` by default; `false` forces eager resolution).
    pub if_condition: bool,
    /// Optional client-supplied label forwarded on incremental chunks.
    pub label: Option<String>,
}

impl Default for DeferrableDirective {
    fn default() -> Self {
        Self {
            if_condition: true,
            label: None,
        }
    }
}

impl DeferrableDirective {
    /// Creates a new [`DeferrableDirective`].
    #[must_use]
    pub fn new(if_condition: bool, label: Option<String>) -> Self {
        Self {
            if_condition,
            label,
        }
    }

    /// Creates an active [`DeferrableDirective`] with an optional `label`.
    #[must_use]
    pub fn active(label: Option<String>) -> Self {
        Self {
            if_condition: true,
            label,
        }
    }

    /// Returns `true` when this selection should be deferred (`if: true`).
    ///
    /// Returns `false` when `@defer(if: false)` triggers eager fallback.
    #[must_use]
    pub const fn is_deferred(&self) -> bool {
        self.if_condition
    }

    /// Returns the optional `@defer(label: ...)` value.
    #[must_use]
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Parses a `@defer` directive from an executable AST node, resolving any variable
    /// references against `variables`.
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Directive`] when `if` is not a `Boolean` or `label` is
    /// not a `String` (or `Null`).
    pub fn from_ast(
        directive: &ast::Directive,
        variables: Option<&JsonMap<String, JsonValue>>,
    ) -> Result<Self> {
        let mut if_condition = true;
        let mut label: Option<String> = None;

        if let Some(if_val) = directive.specified_argument_by_name("if") {
            if_condition = resolve_bool_arg(if_val, variables)?;
        }

        if let Some(label_val) = directive.specified_argument_by_name("label") {
            label = resolve_optional_string_arg(label_val, variables)?;
        }

        Ok(Self {
            if_condition,
            label,
        })
    }

    /// Inspects a [`ast::DirectiveList`] for `@defer`, returning `Ok(None)` if absent.
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Directive`] if `@defer` has invalid arguments.
    pub fn from_directives(
        directives: &ast::DirectiveList,
        variables: Option<&JsonMap<String, JsonValue>>,
    ) -> Result<Option<Self>> {
        match directives.get("defer") {
            Some(dir) => Self::from_ast(dir, variables).map(Some),
            None => Ok(None),
        }
    }

    /// Inspects an executable [`Selection`] (field, inline fragment, or fragment spread)
    /// for `@defer`, returning `Ok(None)` if absent.
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Directive`] if `@defer` has invalid arguments.
    pub fn from_selection(
        selection: &Selection,
        variables: Option<&JsonMap<String, JsonValue>>,
    ) -> Result<Option<Self>> {
        let directives = match selection {
            Selection::Field(field) => &field.directives,
            Selection::InlineFragment(inline) => &inline.directives,
            Selection::FragmentSpread(spread) => &spread.directives,
        };
        Self::from_directives(directives, variables)
    }

    /// Returns `true` when `selection` carries an active `@defer` (`if: true`).
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Directive`] if `@defer` has invalid arguments.
    pub fn is_selection_deferred(
        selection: &Selection,
        variables: Option<&JsonMap<String, JsonValue>>,
    ) -> Result<bool> {
        Ok(Self::from_selection(selection, variables)?.is_some_and(|d| d.is_deferred()))
    }
}

impl Directive for DeferrableDirective {
    fn name(&self) -> &str {
        "defer"
    }

    fn definition(&self) -> &str {
        DEFER_DIRECTIVE_SDL
    }
}

fn resolve_bool_arg(
    val: &ast::Value,
    variables: Option<&JsonMap<String, JsonValue>>,
) -> Result<bool> {
    match val {
        ast::Value::Boolean(b) => Ok(*b),
        ast::Value::Variable(var) => {
            let var_val = variables
                .and_then(|vars| vars.get(var.as_str()))
                .ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "@defer(if) variable `${}` was not provided",
                        var.as_str()
                    ))
                })?;
            var_val.as_bool().ok_or_else(|| {
                MeridiasBeaconError::directive(format!(
                    "@defer(if) variable `${}` must be a Boolean, got {var_val}",
                    var.as_str()
                ))
            })
        }
        other => Err(MeridiasBeaconError::directive(format!(
            "@defer(if) expects a Boolean, got {other:?}"
        ))),
    }
}

fn resolve_optional_string_arg(
    val: &ast::Value,
    variables: Option<&JsonMap<String, JsonValue>>,
) -> Result<Option<String>> {
    match val {
        ast::Value::String(s) => Ok(Some(s.clone())),
        ast::Value::Null => Ok(None),
        ast::Value::Variable(var) => match variables.and_then(|vars| vars.get(var.as_str())) {
            None | Some(JsonValue::Null) => Ok(None),
            Some(JsonValue::String(s)) => Ok(Some(s.clone())),
            Some(other) => Err(MeridiasBeaconError::directive(format!(
                "@defer(label) variable `${}` must be a String, got {other}",
                var.as_str()
            ))),
        },
        other => Err(MeridiasBeaconError::directive(format!(
            "@defer(label) expects a String, got {other:?}"
        ))),
    }
}
