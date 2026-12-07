//! Typed directive descriptors and AST parsers for `@subscription` and `@broadcast`.

use apollo_compiler::ast;

use crate::directives::Directive;
use crate::error::{MeridiasBeaconError, Result};

/// SDL definition of `@subscription`.
pub const SUBSCRIPTION_DIRECTIVE_SDL: &str =
    "directive @subscription(class: String) on FIELD_DEFINITION";

/// SDL definition of `@broadcast`.
pub const BROADCAST_DIRECTIVE_SDL: &str = "directive @broadcast(subscription: String!, shouldQueue: Boolean) repeatable on FIELD_DEFINITION";

/// Parsed `@subscription(class: "...")` directive configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubscriptionDirective {
    /// Optional explicit subscription class/name override (defaults to the field name).
    pub class: Option<String>,
}

impl SubscriptionDirective {
    /// Parses a `@subscription` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        let class = match dir.specified_argument_by_name("class") {
            Some(val) => match val.as_ref() {
                ast::Value::String(s) => Some(s.clone()),
                ast::Value::Null => None,
                _ => {
                    return Err(MeridiasBeaconError::directive(
                        "@subscription: argument `class` must be a string.",
                    ));
                }
            },
            None => None,
        };
        Ok(Self { class })
    }
}

impl Directive for SubscriptionDirective {
    fn name(&self) -> &str {
        "subscription"
    }

    fn definition(&self) -> &str {
        SUBSCRIPTION_DIRECTIVE_SDL
    }
}

/// Parsed `@broadcast(subscription: "...", shouldQueue: ...)` directive configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BroadcastDirective {
    /// Target subscription field/class name to broadcast to.
    pub subscription: String,
    /// Optional override for whether broadcasting is queued onto `laravel::queue`.
    pub should_queue: Option<bool>,
}

impl BroadcastDirective {
    /// Parses a single `@broadcast` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        let subscription = match dir.specified_argument_by_name("subscription") {
            Some(val) => match val.as_ref() {
                ast::Value::String(s) if !s.trim().is_empty() => s.clone(),
                _ => {
                    return Err(MeridiasBeaconError::directive(
                        "@broadcast: argument `subscription` must be a non-empty string.",
                    ));
                }
            },
            None => {
                return Err(MeridiasBeaconError::directive(
                    "@broadcast: required argument `subscription` is missing.",
                ));
            }
        };

        let should_queue = match dir.specified_argument_by_name("shouldQueue") {
            Some(val) => match val.as_ref() {
                ast::Value::Boolean(b) => Some(*b),
                ast::Value::Null => None,
                _ => {
                    return Err(MeridiasBeaconError::directive(
                        "@broadcast: argument `shouldQueue` must be a boolean.",
                    ));
                }
            },
            None => None,
        };

        Ok(Self {
            subscription,
            should_queue,
        })
    }

    /// Parses all repeatable `@broadcast` directives attached to a field's directive list.
    pub fn from_directives(directives: &ast::DirectiveList) -> Result<Vec<Self>> {
        let mut out = Vec::new();
        for dir in directives.get_all("broadcast") {
            out.push(Self::from_directive(dir)?);
        }
        Ok(out)
    }
}

impl Directive for BroadcastDirective {
    fn name(&self) -> &str {
        "broadcast"
    }

    fn definition(&self) -> &str {
        BROADCAST_DIRECTIVE_SDL
    }
}
