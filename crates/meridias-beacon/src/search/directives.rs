//! Directives `@search` and `@scoutBuilder` for Laravel Scout / `laravel::search`.

use apollo_compiler::ast;

use crate::ast::ASTHelper;
use crate::directives::Directive;
use crate::error::{MeridiasBeaconError, Result};

/// SDL definition for `@search`.
pub const SEARCH_DIRECTIVE_SDL: &str = r#"
directive @search(
    within: String
) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION
"#;

/// SDL definition for `@scoutBuilder`.
pub const SCOUT_BUILDER_DIRECTIVE_SDL: &str = r#"
directive @scoutBuilder(
    method: String!
) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION | FIELD_DEFINITION
"#;

/// Parsed `@search(within: String)` directive.
///
/// Mirrors `Nuwave\Lighthouse\Scout\SearchDirective`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SearchDirective {
    /// Optional explicit index name overriding the model's default search index.
    pub within: Option<String>,
}

impl SearchDirective {
    /// Parses a `@search` directive from an AST directive node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        Self {
            within: ASTHelper::directive_arg_string(directive, "within"),
        }
    }
}

impl Directive for SearchDirective {
    fn name(&self) -> &'static str {
        "search"
    }

    fn definition(&self) -> &'static str {
        SEARCH_DIRECTIVE_SDL
    }
}

/// Parsed `@scoutBuilder(method: String!)` directive.
///
/// Mirrors `Nuwave\Lighthouse\Scout\ScoutBuilderDirective`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScoutBuilderDirective {
    /// Exact registered [`super::ScoutEnhancer`] method/handler name.
    pub method: String,
}

impl ScoutBuilderDirective {
    /// Parses a `@scoutBuilder` directive from an AST directive node.
    pub fn from_directive(directive: &ast::Directive) -> Result<Self> {
        let method = ASTHelper::directive_arg_string(directive, "method").ok_or_else(|| {
            MeridiasBeaconError::directive("`@scoutBuilder` requires a non-empty `method` argument.")
        })?;
        if method.trim().is_empty() {
            return Err(MeridiasBeaconError::directive(
                "`@scoutBuilder(method: ...)` must not be empty.",
            ));
        }
        Ok(Self { method })
    }
}

impl Directive for ScoutBuilderDirective {
    fn name(&self) -> &'static str {
        "scoutBuilder"
    }

    fn definition(&self) -> &'static str {
        SCOUT_BUILDER_DIRECTIVE_SDL
    }
}
