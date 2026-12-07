//! `@async` directive definition and AST parser.

use apollo_compiler::ast;

use crate::ast::ASTHelper;
use crate::directives::contracts::Directive;
use crate::error::{MeridiasBeaconError, Result};

/// SDL definition of `@async`.
pub const ASYNC_DIRECTIVE_SDL: &str = "directive @async(queue: String) on FIELD_DEFINITION";

/// Parsed `@async(queue: String)` directive on a GraphQL `Mutation` field.
///
/// Mirrors `Nuwave\Lighthouse\Async\AsyncDirective`: when applied to a mutation
/// field, the mutation is serialized into an [`AsyncMutation`](super::AsyncMutation)
/// job, dispatched onto `laravel::queue` / [`AsyncMutationQueue`](super::AsyncMutationQueue),
/// and the GraphQL field immediately resolves to `true`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AsyncDirective {
    /// Optional target queue name specified via `@async(queue: "...")`.
    pub queue: Option<String>,
}

impl AsyncDirective {
    /// Creates a new [`AsyncDirective`] with an optional target queue name.
    #[must_use]
    pub fn new(queue: Option<String>) -> Self {
        Self { queue }
    }

    /// Creates an [`AsyncDirective`] targeting a specific queue name.
    #[must_use]
    pub fn with_queue(queue: impl Into<String>) -> Self {
        Self {
            queue: Some(queue.into()),
        }
    }

    /// Parses an `@async` directive application from an AST node.
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Directive`] when the `queue` argument is not a
    /// non-empty `String` (or `Null`).
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        let mut queue: Option<String> = None;

        for arg in &directive.arguments {
            if arg.name.as_str() == "queue" {
                match arg.value.as_ref() {
                    ast::Value::String(s) if !s.is_empty() => queue = Some(s.clone()),
                    ast::Value::String(_) => {
                        return Err(MeridiasBeaconError::directive(
                            "@async(queue) must be a non-empty String when provided",
                        ));
                    }
                    ast::Value::Null => queue = None,
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@async(queue) expects a String, got {other:?}"
                        )));
                    }
                }
            }
        }

        Ok(Self { queue })
    }

    /// Extracts `@async` from a field definition in the schema AST, if present.
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Directive`] if `@async` is present with invalid arguments.
    pub fn from_field(field: &ast::FieldDefinition) -> Result<Option<Self>> {
        match ASTHelper::find_directive(&field.directives, "async") {
            Some(dir) => Self::from_ast(dir).map(Some),
            None => Ok(None),
        }
    }

    /// Extracts `@async` from a schema `DirectiveList`, if present.
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Directive`] if `@async` is present with invalid arguments.
    pub fn from_directives(directives: &apollo_compiler::schema::DirectiveList) -> Result<Option<Self>> {
        match directives.get("async") {
            Some(dir) => Self::from_ast(dir).map(Some),
            None => Ok(None),
        }
    }

    /// Returns the configured target queue name, if any.
    #[must_use]
    pub fn queue_name(&self) -> Option<&str> {
        self.queue.as_deref()
    }
}

impl Directive for AsyncDirective {
    fn name(&self) -> &str {
        "async"
    }

    fn definition(&self) -> &str {
        ASYNC_DIRECTIVE_SDL
    }
}
