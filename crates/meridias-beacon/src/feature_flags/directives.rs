//! Directive `@feature(name: String!, enabled: Boolean = true)` for feature-flag gating.

use apollo_compiler::ast;
use apollo_compiler::schema::DirectiveList as SchemaDirectiveList;
use apollo_compiler::Node;

use crate::ast::ASTHelper;
use crate::directives::Directive;
use crate::error::{MeridiasBeaconError, Result};

/// SDL definition for `@feature`.
pub const FEATURE_DIRECTIVE_SDL: &str = r#"
directive @feature(
    name: String!
    enabled: Boolean = true
) repeatable on FIELD_DEFINITION | OBJECT | INTERFACE | UNION | INPUT_OBJECT | ENUM | SCALAR | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION
"#;

/// Parsed `@feature(name: String!, enabled: Boolean = true)` directive.
///
/// Mirrors Laravel Pennant / `laravel::feature` GraphQL gating: when `enabled == true`
/// (the default), the annotated schema element is visible/accessible only when the feature
/// flag is active; when `enabled == false`, it is visible/accessible only when the flag is inactive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureDirective {
    /// Exact feature flag name (registered in [`super::FeatureFlagRegistry`] or `laravel::feature`).
    pub name: String,
    /// Required state for access (`true` = require active, `false` = require inactive).
    pub enabled: bool,
}

impl FeatureDirective {
    /// Parses a `@feature` directive from an AST directive node.
    pub fn from_directive(directive: &ast::Directive) -> Result<Self> {
        let name = ASTHelper::directive_arg_string(directive, "name").ok_or_else(|| {
            MeridiasBeaconError::directive("`@feature` requires a non-empty `name` argument.")
        })?;
        if name.trim().is_empty() {
            return Err(MeridiasBeaconError::directive(
                "`@feature(name: ...)` must not be empty.",
            ));
        }
        let enabled = ASTHelper::directive_arg_bool(directive, "enabled").unwrap_or(true);
        Ok(Self { name, enabled })
    }

    /// Parses all `@feature` directives from an AST directive slice.
    pub fn from_directives(directives: &[Node<ast::Directive>]) -> Result<Vec<Self>> {
        ASTHelper::find_directives(directives, "feature")
            .into_iter()
            .map(|dir| Self::from_directive(dir))
            .collect()
    }

    /// Parses all `@feature` directives from a schema [`SchemaDirectiveList`].
    pub fn from_schema_directives(directives: &SchemaDirectiveList) -> Result<Vec<Self>> {
        ASTHelper::find_schema_directives(directives, "feature")
            .into_iter()
            .map(|dir| Self::from_directive(dir))
            .collect()
    }

    /// Returns `true` when the observed flag state satisfies this directive's `enabled` expectation.
    #[must_use]
    pub const fn matches(&self, is_active: bool) -> bool {
        is_active == self.enabled
    }
}

impl Directive for FeatureDirective {
    fn name(&self) -> &'static str {
        "feature"
    }

    fn definition(&self) -> &'static str {
        FEATURE_DIRECTIVE_SDL
    }
}
