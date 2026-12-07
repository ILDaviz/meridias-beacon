//! Typed directive descriptors and AST parsers for all 9 Fase 9 authentication
//! and authorization directives: `@guard`, `@auth`, `@whereAuth`, `@can`,
//! `@canFind`, `@canModel`, `@canQuery`, `@canResolved`, and `@canRoot`.

use std::collections::BTreeMap;

use apollo_compiler::ast;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::Directive;
use crate::error::{MeridiasBeaconError, Result};
use crate::scalars::ast_literal_to_json;

/// SDL definition of `@guard`.
pub const GUARD_DIRECTIVE_SDL: &str =
    "directive @guard(with: [String!]) on FIELD_DEFINITION | OBJECT";
/// SDL definition of `@auth`.
pub const AUTH_DIRECTIVE_SDL: &str = "directive @auth(guard: String) on FIELD_DEFINITION";
/// SDL definition of `@whereAuth`.
pub const WHERE_AUTH_DIRECTIVE_SDL: &str =
    "directive @whereAuth(relation: String, column: String, guard: String) on FIELD_DEFINITION";
/// SDL definition of `@can`.
pub const CAN_DIRECTIVE_SDL: &str = "directive @can(ability: String!, model: String, find: String, injectArgs: Boolean = false, args: Mixed, query: Boolean = false) repeatable on FIELD_DEFINITION";
/// SDL definition of `@canFind`.
pub const CAN_FIND_DIRECTIVE_SDL: &str = "directive @canFind(ability: String!, find: String, model: String, injectArgs: Boolean = false, args: Mixed) repeatable on FIELD_DEFINITION";
/// SDL definition of `@canModel`.
pub const CAN_MODEL_DIRECTIVE_SDL: &str = "directive @canModel(ability: String!, model: String, injectArgs: Boolean = false, args: Mixed) repeatable on FIELD_DEFINITION";
/// SDL definition of `@canQuery`.
pub const CAN_QUERY_DIRECTIVE_SDL: &str = "directive @canQuery(ability: String!, model: String, injectArgs: Boolean = false, args: Mixed) repeatable on FIELD_DEFINITION";
/// SDL definition of `@canResolved`.
pub const CAN_RESOLVED_DIRECTIVE_SDL: &str = "directive @canResolved(ability: String!, model: String, injectArgs: Boolean = false, args: Mixed) repeatable on FIELD_DEFINITION";
/// SDL definition of `@canRoot`.
pub const CAN_ROOT_DIRECTIVE_SDL: &str = "directive @canRoot(ability: String!, model: String, injectArgs: Boolean = false, args: Mixed) repeatable on FIELD_DEFINITION";

/// Parsed `@guard(with: [...])` directive configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuardDirective {
    /// Explicit guard names to check; empty means use `MeridiasBeaconConfig::guards`.
    pub with: Vec<String>,
}

impl GuardDirective {
    /// Parses a `@guard` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        let with = extract_string_list_arg(dir, "with")?;
        Ok(Self { with })
    }
}

impl Directive for GuardDirective {
    fn name(&self) -> &str {
        "guard"
    }

    fn definition(&self) -> &str {
        GUARD_DIRECTIVE_SDL
    }
}

/// Parsed `@auth(guard: "...")` directive configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthDirective {
    /// Optional explicit guard name.
    pub guard: Option<String>,
}

impl AuthDirective {
    /// Parses an `@auth` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        Ok(Self {
            guard: extract_string_arg(dir, "guard")?,
        })
    }
}

impl Directive for AuthDirective {
    fn name(&self) -> &str {
        "auth"
    }

    fn definition(&self) -> &str {
        AUTH_DIRECTIVE_SDL
    }
}

/// Parsed `@whereAuth(relation: "...", column: "...", guard: "...")` directive configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhereAuthDirective {
    /// Optional relation name linking the queried model to the authenticated user.
    pub relation: Option<String>,
    /// Optional column name holding the authenticated user's ID (defaults to `"user_id"` when `relation` is `None`).
    pub column: Option<String>,
    /// Optional guard name.
    pub guard: Option<String>,
}

impl WhereAuthDirective {
    /// Parses a `@whereAuth` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        Ok(Self {
            relation: extract_string_arg(dir, "relation")?,
            column: extract_string_arg(dir, "column")?,
            guard: extract_string_arg(dir, "guard")?,
        })
    }
}

impl Directive for WhereAuthDirective {
    fn name(&self) -> &str {
        "whereAuth"
    }

    fn definition(&self) -> &str {
        WHERE_AUTH_DIRECTIVE_SDL
    }
}

/// Parsed `@can(...)` directive configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CanDirective {
    /// Required policy ability / gate name.
    pub ability: String,
    /// Optional model/policy name override.
    pub model: Option<String>,
    /// Optional argument name holding the primary key to look up.
    pub find: Option<String>,
    /// Whether to inject GraphQL field arguments into the policy check.
    pub inject_args: bool,
    /// Static extra arguments forwarded to the policy check.
    pub args: Option<JsonValue>,
    /// Whether to execute this check as a `@canQuery`-style query filter.
    pub query: bool,
}

impl CanDirective {
    /// Parses a `@can` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        Ok(Self {
            ability: require_string_arg(dir, "ability")?,
            model: extract_string_arg(dir, "model")?,
            find: extract_string_arg(dir, "find")?,
            inject_args: extract_bool_arg(dir, "injectArgs")?.unwrap_or(false),
            args: extract_json_arg(dir, "args")?,
            query: extract_bool_arg(dir, "query")?.unwrap_or(false),
        })
    }
}

impl Directive for CanDirective {
    fn name(&self) -> &str {
        "can"
    }

    fn definition(&self) -> &str {
        CAN_DIRECTIVE_SDL
    }
}

/// Parsed `@canFind(...)` directive configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CanFindDirective {
    /// Required policy ability name.
    pub ability: String,
    /// Argument name holding the primary key (defaults to `"id"`).
    pub find: Option<String>,
    /// Optional model/policy name override.
    pub model: Option<String>,
    /// Whether to inject GraphQL field arguments into the policy check.
    pub inject_args: bool,
    /// Static extra arguments forwarded to the policy check.
    pub args: Option<JsonValue>,
}

impl CanFindDirective {
    /// Parses a `@canFind` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        Ok(Self {
            ability: require_string_arg(dir, "ability")?,
            find: extract_string_arg(dir, "find")?,
            model: extract_string_arg(dir, "model")?,
            inject_args: extract_bool_arg(dir, "injectArgs")?.unwrap_or(false),
            args: extract_json_arg(dir, "args")?,
        })
    }
}

impl Directive for CanFindDirective {
    fn name(&self) -> &str {
        "canFind"
    }

    fn definition(&self) -> &str {
        CAN_FIND_DIRECTIVE_SDL
    }
}

/// Parsed `@canModel(...)` directive configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CanModelDirective {
    /// Required policy ability name.
    pub ability: String,
    /// Optional model/policy name override.
    pub model: Option<String>,
    /// Whether to inject GraphQL field arguments into the policy check.
    pub inject_args: bool,
    /// Static extra arguments forwarded to the policy check.
    pub args: Option<JsonValue>,
}

impl CanModelDirective {
    /// Parses a `@canModel` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        Ok(Self {
            ability: require_string_arg(dir, "ability")?,
            model: extract_string_arg(dir, "model")?,
            inject_args: extract_bool_arg(dir, "injectArgs")?.unwrap_or(false),
            args: extract_json_arg(dir, "args")?,
        })
    }
}

impl Directive for CanModelDirective {
    fn name(&self) -> &str {
        "canModel"
    }

    fn definition(&self) -> &str {
        CAN_MODEL_DIRECTIVE_SDL
    }
}

/// Parsed `@canQuery(...)` directive configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CanQueryDirective {
    /// Required policy ability name.
    pub ability: String,
    /// Optional model/policy name override.
    pub model: Option<String>,
    /// Whether to inject GraphQL field arguments into the policy check.
    pub inject_args: bool,
    /// Static extra arguments forwarded to the policy check.
    pub args: Option<JsonValue>,
}

impl CanQueryDirective {
    /// Parses a `@canQuery` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        Ok(Self {
            ability: require_string_arg(dir, "ability")?,
            model: extract_string_arg(dir, "model")?,
            inject_args: extract_bool_arg(dir, "injectArgs")?.unwrap_or(false),
            args: extract_json_arg(dir, "args")?,
        })
    }
}

impl Directive for CanQueryDirective {
    fn name(&self) -> &str {
        "canQuery"
    }

    fn definition(&self) -> &str {
        CAN_QUERY_DIRECTIVE_SDL
    }
}

/// Parsed `@canResolved(...)` directive configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CanResolvedDirective {
    /// Required policy ability name.
    pub ability: String,
    /// Optional model/policy name override.
    pub model: Option<String>,
    /// Whether to inject GraphQL field arguments into the policy check.
    pub inject_args: bool,
    /// Static extra arguments forwarded to the policy check.
    pub args: Option<JsonValue>,
}

impl CanResolvedDirective {
    /// Parses a `@canResolved` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        Ok(Self {
            ability: require_string_arg(dir, "ability")?,
            model: extract_string_arg(dir, "model")?,
            inject_args: extract_bool_arg(dir, "injectArgs")?.unwrap_or(false),
            args: extract_json_arg(dir, "args")?,
        })
    }
}

impl Directive for CanResolvedDirective {
    fn name(&self) -> &str {
        "canResolved"
    }

    fn definition(&self) -> &str {
        CAN_RESOLVED_DIRECTIVE_SDL
    }
}

/// Parsed `@canRoot(...)` directive configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CanRootDirective {
    /// Required policy ability name.
    pub ability: String,
    /// Optional model/policy name override.
    pub model: Option<String>,
    /// Whether to inject GraphQL field arguments into the policy check.
    pub inject_args: bool,
    /// Static extra arguments forwarded to the policy check.
    pub args: Option<JsonValue>,
}

impl CanRootDirective {
    /// Parses a `@canRoot` AST directive.
    pub fn from_directive(dir: &ast::Directive) -> Result<Self> {
        Ok(Self {
            ability: require_string_arg(dir, "ability")?,
            model: extract_string_arg(dir, "model")?,
            inject_args: extract_bool_arg(dir, "injectArgs")?.unwrap_or(false),
            args: extract_json_arg(dir, "args")?,
        })
    }
}

impl Directive for CanRootDirective {
    fn name(&self) -> &str {
        "canRoot"
    }

    fn definition(&self) -> &str {
        CAN_ROOT_DIRECTIVE_SDL
    }
}

/// Builds the JSON payload forwarded to [`crate::auth::PolicyContext::args`] by merging
/// field arguments (when `inject_args == true`) and static `@can*(args: ...)` values.
#[must_use]
pub fn build_policy_args(
    inject_args: bool,
    static_args: Option<&JsonValue>,
    field_args: &BTreeMap<String, JsonValue>,
) -> JsonValue {
    match (inject_args, static_args) {
        (false, None) => JsonValue::Null,
        (false, Some(s)) => s.clone(),
        (true, None) => {
            let mut map = JsonMap::new();
            for (k, v) in field_args {
                map.insert(k.clone(), v.clone());
            }
            JsonValue::Object(map)
        }
        (true, Some(JsonValue::Object(static_map))) => {
            let mut map = JsonMap::new();
            for (k, v) in field_args {
                map.insert(k.clone(), v.clone());
            }
            for (k, v) in static_map {
                map.insert(k.clone(), v.clone());
            }
            JsonValue::Object(map)
        }
        (true, Some(other)) => {
            let mut map = JsonMap::new();
            for (k, v) in field_args {
                map.insert(k.clone(), v.clone());
            }
            map.insert("_args".to_owned(), other.clone());
            JsonValue::Object(map)
        }
    }
}

fn require_string_arg(dir: &ast::Directive, name: &str) -> Result<String> {
    extract_string_arg(dir, name)?.ok_or_else(|| {
        MeridiasBeaconError::directive(format!(
            "@{}: required argument `{name}` is missing.",
            dir.name
        ))
    })
}

fn extract_string_arg(dir: &ast::Directive, name: &str) -> Result<Option<String>> {
    let Some(val) = dir.specified_argument_by_name(name) else {
        return Ok(None);
    };
    match val.as_ref() {
        ast::Value::String(s) => Ok(Some(s.clone())),
        ast::Value::Null => Ok(None),
        _ => Err(MeridiasBeaconError::directive(format!(
            "@{}: argument `{name}` must be a string.",
            dir.name
        ))),
    }
}

fn extract_bool_arg(dir: &ast::Directive, name: &str) -> Result<Option<bool>> {
    let Some(val) = dir.specified_argument_by_name(name) else {
        return Ok(None);
    };
    match val.as_ref() {
        ast::Value::Boolean(b) => Ok(Some(*b)),
        ast::Value::Null => Ok(None),
        _ => Err(MeridiasBeaconError::directive(format!(
            "@{}: argument `{name}` must be a boolean.",
            dir.name
        ))),
    }
}

fn extract_string_list_arg(dir: &ast::Directive, name: &str) -> Result<Vec<String>> {
    let Some(val) = dir.specified_argument_by_name(name) else {
        return Ok(Vec::new());
    };
    match val.as_ref() {
        ast::Value::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(MeridiasBeaconError::directive(format!(
                        "@{}: `{name}` entries must be strings.",
                        dir.name
                    )));
                };
                out.push(s.to_owned());
            }
            Ok(out)
        }
        ast::Value::String(s) => Ok(vec![s.clone()]),
        ast::Value::Null => Ok(Vec::new()),
        _ => Err(MeridiasBeaconError::directive(format!(
            "@{}: argument `{name}` must be a list of strings.",
            dir.name
        ))),
    }
}

fn extract_json_arg(dir: &ast::Directive, name: &str) -> Result<Option<JsonValue>> {
    let Some(val) = dir.specified_argument_by_name(name) else {
        return Ok(None);
    };
    if matches!(val.as_ref(), ast::Value::Null) {
        return Ok(None);
    }
    Ok(Some(ast_literal_to_json(val)?))
}
