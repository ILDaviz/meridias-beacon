//! Directives `@globalId` and `@node` for Relay Global Object Identification.

use apollo_compiler::ast;
use serde_json::Value as JsonValue;

use crate::ast::ASTHelper;
use crate::directives::Directive;
use crate::error::{MeridiasBeaconError, Result};

use super::GlobalId;

/// SDL definition for `@globalId`.
pub const GLOBAL_ID_DIRECTIVE_SDL: &str = r#"
directive @globalId(
    decode: String
) on FIELD_DEFINITION | ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION
"#;

/// SDL definition for `@node`.
pub const NODE_DIRECTIVE_SDL: &str = r#"
directive @node(
    resolver: String
    model: String
) on OBJECT
"#;

/// Decoding mode configured via `@globalId(decode: ...)` on arguments and input fields.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum GlobalIdDecodeMode {
    /// Return only the decoded local ID (default, matching Lighthouse's `"ID"`).
    #[default]
    Id,
    /// Return only the decoded GraphQL type name (`"TYPE"`).
    Type,
    /// Return a 2-element JSON array `[type_name, id]` (`"ARRAY"`).
    Array,
}

impl GlobalIdDecodeMode {
    /// Parses a `@globalId(decode: ...)` mode string (`"TYPE"`, `"ID"`, or `"ARRAY"`).
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "ID" => Ok(Self::Id),
            "TYPE" => Ok(Self::Type),
            "ARRAY" => Ok(Self::Array),
            other => Err(MeridiasBeaconError::directive(format!(
                "Invalid `@globalId(decode: \"{other}\")`: expected `\"ID\"`, `\"TYPE\"`, or `\"ARRAY\"`."
            ))),
        }
    }

    /// Returns the canonical uppercase SDL mode name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Id => "ID",
            Self::Type => "TYPE",
            Self::Array => "ARRAY",
        }
    }
}

/// Parsed `@globalId(decode: String)` directive.
///
/// - On a `FIELD_DEFINITION`: encodes the resolved scalar/list ID value with `parent_type`.
/// - On an `ARGUMENT_DEFINITION` or `INPUT_FIELD_DEFINITION`: decodes incoming global ID(s)
///   according to [`GlobalIdDecodeMode`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GlobalIdDirective {
    /// Decoding mode used when `@globalId` annotates an argument or input field.
    pub decode: GlobalIdDecodeMode,
}

impl GlobalIdDirective {
    /// Parses a `@globalId` directive from an AST directive node.
    pub fn from_directive(directive: &ast::Directive) -> Result<Self> {
        let decode = match ASTHelper::directive_arg_string(directive, "decode") {
            Some(raw) => GlobalIdDecodeMode::parse(&raw)?,
            None => GlobalIdDecodeMode::Id,
        };
        Ok(Self { decode })
    }

    /// Encodes a resolved field value (scalar or list) as a Relay global ID for `parent_type`.
    pub fn encode_field_value(
        &self,
        codec: &dyn GlobalId,
        parent_type: &str,
        value: &JsonValue,
    ) -> Result<JsonValue> {
        match value {
            JsonValue::Null => Ok(JsonValue::Null),
            JsonValue::String(id) => Ok(JsonValue::String(codec.encode(parent_type, id))),
            JsonValue::Number(num) => Ok(JsonValue::String(
                codec.encode(parent_type, &num.to_string()),
            )),
            JsonValue::Array(items) => {
                let mut encoded = Vec::with_capacity(items.len());
                for item in items {
                    encoded.push(self.encode_field_value(codec, parent_type, item)?);
                }
                Ok(JsonValue::Array(encoded))
            }
            other => Err(MeridiasBeaconError::Execution(format!(
                "`@globalId` on `{parent_type}` expected a String, Number, or list of IDs, got {other}."
            ))),
        }
    }

    /// Decodes an incoming argument or input field value (scalar or list) using `self.decode`.
    pub fn decode_arg_value(
        &self,
        codec: &dyn GlobalId,
        value: &JsonValue,
    ) -> Result<JsonValue> {
        match value {
            JsonValue::Null => Ok(JsonValue::Null),
            JsonValue::String(raw) => {
                let (ty, id) = codec.decode(raw)?;
                Ok(match self.decode {
                    GlobalIdDecodeMode::Id => JsonValue::String(id),
                    GlobalIdDecodeMode::Type => JsonValue::String(ty),
                    GlobalIdDecodeMode::Array => {
                        JsonValue::Array(vec![JsonValue::String(ty), JsonValue::String(id)])
                    }
                })
            }
            JsonValue::Array(items) => {
                let mut decoded = Vec::with_capacity(items.len());
                for item in items {
                    decoded.push(self.decode_arg_value(codec, item)?);
                }
                Ok(JsonValue::Array(decoded))
            }
            other => Err(MeridiasBeaconError::Execution(format!(
                "`@globalId` argument expected a base64 String or list of Strings, got {other}."
            ))),
        }
    }
}

impl Directive for GlobalIdDirective {
    fn name(&self) -> &'static str {
        "globalId"
    }

    fn definition(&self) -> &'static str {
        GLOBAL_ID_DIRECTIVE_SDL
    }
}

/// Parsed `@node(resolver: String, model: String)` directive on an `OBJECT` type.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct NodeDirective {
    /// Optional explicit custom resolver name registered in [`super::NodeRegistry`].
    pub resolver: Option<String>,
    /// Optional explicit ORM model name (defaults to the GraphQL type name).
    pub model: Option<String>,
}

impl NodeDirective {
    /// Parses a `@node` directive from an AST directive node.
    #[must_use]
    pub fn from_directive(directive: &ast::Directive) -> Self {
        Self {
            resolver: ASTHelper::directive_arg_string(directive, "resolver"),
            model: ASTHelper::directive_arg_string(directive, "model"),
        }
    }
}

impl Directive for NodeDirective {
    fn name(&self) -> &'static str {
        "node"
    }

    fn definition(&self) -> &'static str {
        NODE_DIRECTIVE_SDL
    }
}
