//! Directive `@tracing` for GraphQL field and object execution tracing.

use crate::directives::Directive;

/// SDL definition for `@tracing`.
pub const TRACING_DIRECTIVE_SDL: &str = r#"
directive @tracing on FIELD_DEFINITION | OBJECT
"#;

/// Marker directive `@tracing` opting a field or object into execution tracing.
///
/// Mirrors `Nuwave\Lighthouse\Tracing\TracingDirective`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TracingDirective;

impl TracingDirective {
    /// Creates a new [`TracingDirective`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Directive for TracingDirective {
    fn name(&self) -> &'static str {
        "tracing"
    }

    fn definition(&self) -> &'static str {
        TRACING_DIRECTIVE_SDL
    }
}
