//! Apollo Federation v1 & v2 directive descriptors (`@key`, `@external`, `@requires`,
//! `@provides`, `@extends`, `@shareable`, `@inaccessible`, `@override`, `@tag`, `@link`,
//! `@composeDirective`, `@interfaceObject`).

use std::sync::Arc;

use apollo_compiler::ast;

use crate::directives::contracts::Directive;
use crate::error::{MeridiasBeaconError, Result};

/// SDL definition of `@key`.
pub const KEY_DIRECTIVE_SDL: &str =
    "directive @key(fields: String!, resolvable: Boolean = true) repeatable on OBJECT | INTERFACE";

/// SDL definition of `@external`.
pub const EXTERNAL_DIRECTIVE_SDL: &str = "directive @external on FIELD_DEFINITION | OBJECT";

/// SDL definition of `@requires`.
pub const REQUIRES_DIRECTIVE_SDL: &str = "directive @requires(fields: String!) on FIELD_DEFINITION";

/// SDL definition of `@provides`.
pub const PROVIDES_DIRECTIVE_SDL: &str = "directive @provides(fields: String!) on FIELD_DEFINITION";

/// SDL definition of `@extends`.
pub const EXTENDS_DIRECTIVE_SDL: &str = "directive @extends on OBJECT | INTERFACE";

/// SDL definition of `@shareable`.
pub const SHAREABLE_DIRECTIVE_SDL: &str =
    "directive @shareable repeatable on OBJECT | FIELD_DEFINITION";

/// SDL definition of `@inaccessible`.
pub const INACCESSIBLE_DIRECTIVE_SDL: &str = "directive @inaccessible on FIELD_DEFINITION | OBJECT | INTERFACE | UNION | ARGUMENT_DEFINITION | SCALAR | ENUM | ENUM_VALUE | INPUT_OBJECT | INPUT_FIELD_DEFINITION";

/// SDL definition of `@override`.
pub const OVERRIDE_DIRECTIVE_SDL: &str =
    "directive @override(from: String!, label: String) on FIELD_DEFINITION";

/// SDL definition of `@tag`.
pub const TAG_DIRECTIVE_SDL: &str = "directive @tag(name: String!) repeatable on FIELD_DEFINITION | OBJECT | INTERFACE | UNION | ARGUMENT_DEFINITION | SCALAR | ENUM | ENUM_VALUE | INPUT_OBJECT | INPUT_FIELD_DEFINITION";

/// SDL definition of `@link`.
pub const LINK_DIRECTIVE_SDL: &str = "directive @link(url: String!, as: String, for: link__Purpose, import: [link__Import]) repeatable on SCHEMA";

/// SDL definition of `@composeDirective`.
pub const COMPOSE_DIRECTIVE_SDL: &str =
    "directive @composeDirective(name: String!) repeatable on SCHEMA";

/// SDL definition of `@interfaceObject`.
pub const INTERFACE_OBJECT_DIRECTIVE_SDL: &str = "directive @interfaceObject on OBJECT";

/// All 12 Apollo Federation v1 & v2 directive names (without leading `@`).
pub const FEDERATION_DIRECTIVE_NAMES: &[&str] = &[
    "key",
    "external",
    "requires",
    "provides",
    "extends",
    "shareable",
    "inaccessible",
    "override",
    "tag",
    "link",
    "composeDirective",
    "interfaceObject",
];

/// Federation v1 directive names (without leading `@`).
pub const FEDERATION_V1_DIRECTIVE_NAMES: &[&str] =
    &["key", "external", "requires", "provides", "extends"];

/// Federation v2-only directive names whose presence indicates a Federation v2 subgraph.
pub const FEDERATION_V2_ONLY_DIRECTIVE_NAMES: &[&str] = &[
    "shareable",
    "inaccessible",
    "override",
    "link",
    "composeDirective",
    "interfaceObject",
];

/// Returns `true` if `name` (without `@`) is one of the 12 Apollo Federation directives.
#[must_use]
pub fn is_federation_directive(name: &str) -> bool {
    FEDERATION_DIRECTIVE_NAMES.contains(&name)
}

/// Returns descriptors for all 12 Apollo Federation v1 & v2 directives.
#[must_use]
pub fn all_federation_directives() -> Vec<Arc<dyn Directive>> {
    vec![
        Arc::new(KeyDirective::default()),
        Arc::new(ExternalDirective),
        Arc::new(RequiresDirective::default()),
        Arc::new(ProvidesDirective::default()),
        Arc::new(ExtendsDirective),
        Arc::new(ShareableDirective),
        Arc::new(InaccessibleDirective),
        Arc::new(OverrideDirective::default()),
        Arc::new(TagDirective::default()),
        Arc::new(LinkDirective::default()),
        Arc::new(ComposeDirective::default()),
        Arc::new(InterfaceObjectDirective),
    ]
}

/// Apollo Federation `@key(fields: String!, resolvable: Boolean = true)` directive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyDirective {
    /// Selection-set string identifying the entity's primary key fields.
    pub fields: String,
    /// Whether this subgraph can resolve entities using this key (`true` by default).
    pub resolvable: bool,
}

impl Default for KeyDirective {
    fn default() -> Self {
        Self {
            fields: String::new(),
            resolvable: true,
        }
    }
}

impl KeyDirective {
    /// Creates a resolvable [`KeyDirective`] for `fields`.
    #[must_use]
    pub fn new(fields: impl Into<String>) -> Self {
        Self {
            fields: fields.into(),
            resolvable: true,
        }
    }

    /// Parses a [`KeyDirective`] from an AST directive application.
    pub fn from_ast(dir: &ast::Directive) -> Result<Self> {
        let fields = required_non_empty_string_arg(dir, "fields", "@key")?;
        let resolvable = dir
            .specified_argument_by_name("resolvable")
            .and_then(|v| v.to_bool())
            .unwrap_or(true);
        Ok(Self { fields, resolvable })
    }

    /// Parses a [`KeyDirective`] if valid, returning `None` otherwise.
    #[must_use]
    pub fn from_directive(dir: &ast::Directive) -> Option<Self> {
        Self::from_ast(dir).ok()
    }
}

impl Directive for KeyDirective {
    fn name(&self) -> &str {
        "key"
    }

    fn definition(&self) -> &str {
        KEY_DIRECTIVE_SDL
    }
}

/// Apollo Federation `@external` directive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExternalDirective;

impl Directive for ExternalDirective {
    fn name(&self) -> &str {
        "external"
    }

    fn definition(&self) -> &str {
        EXTERNAL_DIRECTIVE_SDL
    }
}

/// Apollo Federation `@requires(fields: String!)` directive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequiresDirective {
    /// External field selection set required by the subgraph to compute this field.
    pub fields: String,
}

impl RequiresDirective {
    /// Creates a [`RequiresDirective`] for `fields`.
    #[must_use]
    pub fn new(fields: impl Into<String>) -> Self {
        Self {
            fields: fields.into(),
        }
    }

    /// Parses a [`RequiresDirective`] from an AST directive application.
    pub fn from_ast(dir: &ast::Directive) -> Result<Self> {
        let fields = required_non_empty_string_arg(dir, "fields", "@requires")?;
        Ok(Self { fields })
    }

    /// Parses a [`RequiresDirective`] if valid, returning `None` otherwise.
    #[must_use]
    pub fn from_directive(dir: &ast::Directive) -> Option<Self> {
        Self::from_ast(dir).ok()
    }
}

impl Directive for RequiresDirective {
    fn name(&self) -> &str {
        "requires"
    }

    fn definition(&self) -> &str {
        REQUIRES_DIRECTIVE_SDL
    }
}

/// Apollo Federation `@provides(fields: String!)` directive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProvidesDirective {
    /// External subfields resolved directly by this field.
    pub fields: String,
}

impl ProvidesDirective {
    /// Creates a [`ProvidesDirective`] for `fields`.
    #[must_use]
    pub fn new(fields: impl Into<String>) -> Self {
        Self {
            fields: fields.into(),
        }
    }

    /// Parses a [`ProvidesDirective`] from an AST directive application.
    pub fn from_ast(dir: &ast::Directive) -> Result<Self> {
        let fields = required_non_empty_string_arg(dir, "fields", "@provides")?;
        Ok(Self { fields })
    }

    /// Parses a [`ProvidesDirective`] if valid, returning `None` otherwise.
    #[must_use]
    pub fn from_directive(dir: &ast::Directive) -> Option<Self> {
        Self::from_ast(dir).ok()
    }
}

impl Directive for ProvidesDirective {
    fn name(&self) -> &str {
        "provides"
    }

    fn definition(&self) -> &str {
        PROVIDES_DIRECTIVE_SDL
    }
}

/// Apollo Federation `@extends` directive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtendsDirective;

impl Directive for ExtendsDirective {
    fn name(&self) -> &str {
        "extends"
    }

    fn definition(&self) -> &str {
        EXTENDS_DIRECTIVE_SDL
    }
}

/// Apollo Federation v2 `@shareable` directive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShareableDirective;

impl Directive for ShareableDirective {
    fn name(&self) -> &str {
        "shareable"
    }

    fn definition(&self) -> &str {
        SHAREABLE_DIRECTIVE_SDL
    }
}

/// Apollo Federation v2 `@inaccessible` directive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InaccessibleDirective;

impl Directive for InaccessibleDirective {
    fn name(&self) -> &str {
        "inaccessible"
    }

    fn definition(&self) -> &str {
        INACCESSIBLE_DIRECTIVE_SDL
    }
}

/// Apollo Federation v2 `@override(from: String!, label: String)` directive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverrideDirective {
    /// Name of the subgraph whose field ownership is being migrated.
    pub from: String,
    /// Optional progressive-override label.
    pub label: Option<String>,
}

impl OverrideDirective {
    /// Creates an [`OverrideDirective`] migrating from subgraph `from`.
    #[must_use]
    pub fn new(from: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            label: None,
        }
    }

    /// Parses an [`OverrideDirective`] from an AST directive application.
    pub fn from_ast(dir: &ast::Directive) -> Result<Self> {
        let from = required_non_empty_string_arg(dir, "from", "@override")?;
        let label = optional_string_arg(dir, "label");
        Ok(Self { from, label })
    }

    /// Parses an [`OverrideDirective`] if valid, returning `None` otherwise.
    #[must_use]
    pub fn from_directive(dir: &ast::Directive) -> Option<Self> {
        Self::from_ast(dir).ok()
    }
}

impl Directive for OverrideDirective {
    fn name(&self) -> &str {
        "override"
    }

    fn definition(&self) -> &str {
        OVERRIDE_DIRECTIVE_SDL
    }
}

/// Apollo Federation `@tag(name: String!)` metadata directive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagDirective {
    /// Tag name attached to the schema element.
    pub name: String,
}

impl TagDirective {
    /// Creates a [`TagDirective`] with tag `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }

    /// Parses a [`TagDirective`] from an AST directive application.
    pub fn from_ast(dir: &ast::Directive) -> Result<Self> {
        let name = required_non_empty_string_arg(dir, "name", "@tag")?;
        Ok(Self { name })
    }

    /// Parses a [`TagDirective`] if valid, returning `None` otherwise.
    #[must_use]
    pub fn from_directive(dir: &ast::Directive) -> Option<Self> {
        Self::from_ast(dir).ok()
    }
}

impl Directive for TagDirective {
    fn name(&self) -> &str {
        "tag"
    }

    fn definition(&self) -> &str {
        TAG_DIRECTIVE_SDL
    }
}

/// GraphQL `@link(for: ...)` purpose enum (`SECURITY` or `EXECUTION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkPurpose {
    /// `SECURITY` features provide metadata necessary to securely resolve fields.
    Security,
    /// `EXECUTION` features provide metadata necessary for operation execution.
    Execution,
}

impl LinkPurpose {
    /// Parses a `link__Purpose` enum name (`SECURITY` or `EXECUTION`).
    pub fn from_graphql_name(name: &str) -> Result<Self> {
        match name.trim() {
            "SECURITY" => Ok(Self::Security),
            "EXECUTION" => Ok(Self::Execution),
            other => Err(MeridiasBeaconError::directive(format!(
                "Invalid link__Purpose `{other}`; expected `SECURITY` or `EXECUTION`"
            ))),
        }
    }

    /// Returns the GraphQL enum literal (`"SECURITY"` or `"EXECUTION"`).
    #[must_use]
    pub const fn as_graphql_name(self) -> &'static str {
        match self {
            Self::Security => "SECURITY",
            Self::Execution => "EXECUTION",
        }
    }
}

/// Parsed entry from `@link(import: [...])`, supporting both `"@key"` and `{ name: "@key", as: "@myKey" }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkImport {
    /// Imported symbol name (e.g. `"@key"` or `"FieldSet"`).
    pub name: String,
    /// Optional local alias (e.g. `"@myKey"`).
    pub alias: Option<String>,
}

impl LinkImport {
    /// Creates a [`LinkImport`] without an alias.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            alias: None,
        }
    }

    /// Creates a [`LinkImport`] with an explicit local alias.
    #[must_use]
    pub fn with_alias(name: impl Into<String>, alias: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            alias: Some(alias.into()),
        }
    }

    /// Parses a [`LinkImport`] from an AST literal value (`String` or `{ name: ..., as: ... }`).
    pub fn from_ast_value(value: &ast::Value) -> Result<Self> {
        match value {
            ast::Value::String(s) => {
                let name = s.trim().to_owned();
                if name.is_empty() {
                    return Err(MeridiasBeaconError::directive(
                        "@link `import` entries must not be empty",
                    ));
                }
                Ok(Self { name, alias: None })
            }
            ast::Value::Object(fields) => {
                let mut name: Option<String> = None;
                let mut alias: Option<String> = None;
                for (k, v) in fields {
                    match k.as_str() {
                        "name" => {
                            let s = v.as_str().ok_or_else(|| {
                                MeridiasBeaconError::directive(
                                    "@link `import` object `name` must be a String",
                                )
                            })?;
                            name = Some(s.trim().to_owned());
                        }
                        "as" => {
                            if !v.is_null() {
                                let s = v.as_str().ok_or_else(|| {
                                    MeridiasBeaconError::directive(
                                        "@link `import` object `as` must be a String",
                                    )
                                })?;
                                let trimmed = s.trim();
                                if trimmed.is_empty() {
                                    return Err(MeridiasBeaconError::directive(
                                        "@link `import` object `as` must not be empty",
                                    ));
                                }
                                alias = Some(trimmed.to_owned());
                            }
                        }
                        other => {
                            return Err(MeridiasBeaconError::directive(format!(
                                "Unexpected field `{other}` in @link `import` entry; expected `name` and optional `as`"
                            )));
                        }
                    }
                }
                let name = name.filter(|n| !n.is_empty()).ok_or_else(|| {
                    MeridiasBeaconError::directive(
                        "@link `import` object entry requires a non-empty `name` field",
                    )
                })?;
                Ok(Self { name, alias })
            }
            _ => Err(MeridiasBeaconError::directive(
                "@link `import` entries must be strings or `{ name, as }` objects",
            )),
        }
    }
}

/// Apollo Federation v2 `@link(url: String!, as: String, for: link__Purpose, import: [link__Import])` directive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkDirective {
    /// Linked specification URL (e.g. `"https://specs.apollo.dev/federation/v2.0"`).
    pub url: String,
    /// Optional prefix alias assigned via `as: "..."`.
    pub as_alias: Option<String>,
    /// Optional link purpose (`SECURITY` or `EXECUTION`).
    pub purpose: Option<LinkPurpose>,
    /// Symbols imported from the linked spec.
    pub import: Vec<LinkImport>,
}

impl LinkDirective {
    /// Creates a [`LinkDirective`] targeting `url`.
    #[must_use]
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            as_alias: None,
            purpose: None,
            import: Vec::new(),
        }
    }

    /// Parses a [`LinkDirective`] from an AST directive application.
    pub fn from_ast(dir: &ast::Directive) -> Result<Self> {
        let url = required_non_empty_string_arg(dir, "url", "@link")?;
        let as_alias = optional_string_arg(dir, "as");
        let purpose = if let Some(val) = dir.specified_argument_by_name("for") {
            match &**val {
                ast::Value::Enum(name) => Some(LinkPurpose::from_graphql_name(name.as_str())?),
                ast::Value::String(s) => Some(LinkPurpose::from_graphql_name(s.as_str())?),
                ast::Value::Null => None,
                _ => {
                    return Err(MeridiasBeaconError::directive(
                        "@link `for` argument must be `SECURITY` or `EXECUTION`",
                    ));
                }
            }
        } else {
            None
        };

        let mut import = Vec::new();
        if let Some(val) = dir.specified_argument_by_name("import") {
            match &**val {
                ast::Value::List(items) => {
                    for item in items {
                        import.push(LinkImport::from_ast_value(item)?);
                    }
                }
                ast::Value::Null => {}
                other => {
                    import.push(LinkImport::from_ast_value(other)?);
                }
            }
        }

        Ok(Self {
            url,
            as_alias,
            purpose,
            import,
        })
    }

    /// Parses a [`LinkDirective`] if valid, returning `None` otherwise.
    #[must_use]
    pub fn from_directive(dir: &ast::Directive) -> Option<Self> {
        Self::from_ast(dir).ok()
    }

    /// Returns `true` if this `@link` targets an Apollo Federation specification URL.
    #[must_use]
    pub fn is_federation_spec(&self) -> bool {
        self.url.contains("specs.apollo.dev/federation/")
    }
}

impl Directive for LinkDirective {
    fn name(&self) -> &str {
        "link"
    }

    fn definition(&self) -> &str {
        LINK_DIRECTIVE_SDL
    }
}

/// Apollo Federation v2 `@composeDirective(name: String!)` directive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposeDirective {
    /// Custom directive name (e.g. `"@custom"`).
    pub name: String,
}

impl ComposeDirective {
    /// Creates a [`ComposeDirective`] for `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }

    /// Parses a [`ComposeDirective`] from an AST directive application.
    pub fn from_ast(dir: &ast::Directive) -> Result<Self> {
        let name = required_non_empty_string_arg(dir, "name", "@composeDirective")?;
        Ok(Self { name })
    }

    /// Parses a [`ComposeDirective`] if valid, returning `None` otherwise.
    #[must_use]
    pub fn from_directive(dir: &ast::Directive) -> Option<Self> {
        Self::from_ast(dir).ok()
    }
}

impl Directive for ComposeDirective {
    fn name(&self) -> &str {
        "composeDirective"
    }

    fn definition(&self) -> &str {
        COMPOSE_DIRECTIVE_SDL
    }
}

/// Apollo Federation v2 `@interfaceObject` directive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InterfaceObjectDirective;

impl Directive for InterfaceObjectDirective {
    fn name(&self) -> &str {
        "interfaceObject"
    }

    fn definition(&self) -> &str {
        INTERFACE_OBJECT_DIRECTIVE_SDL
    }
}

fn required_non_empty_string_arg(
    dir: &ast::Directive,
    arg_name: &str,
    directive_label: &str,
) -> Result<String> {
    let val = dir
        .specified_argument_by_name(arg_name)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            MeridiasBeaconError::directive(format!(
                "{directive_label} requires a non-empty `{arg_name}` string argument"
            ))
        })?;
    Ok(val.to_owned())
}

fn optional_string_arg(dir: &ast::Directive, arg_name: &str) -> Option<String> {
    dir.specified_argument_by_name(arg_name)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
