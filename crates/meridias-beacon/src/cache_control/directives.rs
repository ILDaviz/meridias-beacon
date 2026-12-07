//! `@cacheControl` directive parsing and `CacheControlScope` definition.

use apollo_compiler::Node;
use apollo_compiler::ast;
use apollo_compiler::schema::{DirectiveList as SchemaDirectiveList, ExtendedType};
use serde::{Deserialize, Serialize};

use crate::ast::ASTHelper;
use crate::directives::Directive;
use crate::error::{MeridiasBeaconError, Result};

/// SDL definition of `@cacheControl`.
pub const CACHE_CONTROL_DIRECTIVE_SDL: &str = "directive @cacheControl(maxAge: Int, scope: CacheControlScope, inheritMaxAge: Boolean = false) on FIELD_DEFINITION | OBJECT | INTERFACE | UNION";

/// HTTP `Cache-Control` visibility scope declared via `@cacheControl(scope: ...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CacheControlScope {
    /// Response may be cached by shared/public caches (`public`).
    Public,
    /// Response is specific to a single user/client (`private`).
    Private,
}

impl CacheControlScope {
    /// Parses a [`CacheControlScope`] from an SDL AST enum or string literal value.
    pub fn from_ast_value(value: &ast::Value) -> Result<Self> {
        let raw = match value {
            ast::Value::Enum(name) => name.as_str(),
            ast::Value::String(s) => s.as_str(),
            other => {
                return Err(MeridiasBeaconError::directive(format!(
                    "@cacheControl(scope) expects `PUBLIC` or `PRIVATE`, got {other:?}"
                )));
            }
        };

        match raw.to_ascii_uppercase().as_str() {
            "PUBLIC" => Ok(Self::Public),
            "PRIVATE" => Ok(Self::Private),
            _ => Err(MeridiasBeaconError::directive(format!(
                "invalid @cacheControl(scope) `{raw}`; expected `PUBLIC` or `PRIVATE`"
            ))),
        }
    }

    /// Returns the lowercase HTTP header directive token (`"public"` or `"private"`).
    #[must_use]
    pub const fn as_http_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Private => "private",
        }
    }

    /// Returns the GraphQL SDL enum variant name (`"PUBLIC"` or `"PRIVATE"`).
    #[must_use]
    pub const fn as_graphql_str(self) -> &'static str {
        match self {
            Self::Public => "PUBLIC",
            Self::Private => "PRIVATE",
        }
    }

    /// Combines two scopes using strictest-wins semantics (`Private` overrides `Public`).
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Private, _) | (_, Self::Private) => Self::Private,
            (Self::Public, Self::Public) => Self::Public,
        }
    }
}

/// Parsed `@cacheControl(maxAge, scope, inheritMaxAge)` directive descriptor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheControlDirective {
    /// Maximum cache lifetime in seconds.
    pub max_age: Option<u64>,
    /// Optional cache visibility scope (`PUBLIC` or `PRIVATE`).
    pub scope: Option<CacheControlScope>,
    /// Whether this node inherits `maxAge` from its parent field/type.
    pub inherit_max_age: bool,
}

impl CacheControlDirective {
    /// Parses a `@cacheControl` directive application from the schema AST.
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        let mut out = Self::default();

        for arg in &directive.arguments {
            match arg.name.as_str() {
                "maxAge" => match arg.value.as_ref() {
                    ast::Value::Int(i) => {
                        let parsed = i.as_str().parse::<i64>().map_err(|err| {
                            MeridiasBeaconError::directive(format!(
                                "invalid @cacheControl(maxAge) `{}`: {err}",
                                i.as_str()
                            ))
                        })?;
                        if parsed < 0 {
                            return Err(MeridiasBeaconError::directive(
                                "@cacheControl(maxAge) must be non-negative",
                            ));
                        }
                        out.max_age = Some(u64::try_from(parsed).unwrap_or(u64::MAX));
                    }
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@cacheControl(maxAge) expects an Int, got {other:?}"
                        )));
                    }
                },
                "scope" => match arg.value.as_ref() {
                    ast::Value::Null => {}
                    other => {
                        out.scope = Some(CacheControlScope::from_ast_value(other)?);
                    }
                },
                "inheritMaxAge" => match arg.value.as_ref() {
                    ast::Value::Boolean(b) => out.inherit_max_age = *b,
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@cacheControl(inheritMaxAge) expects a Boolean, got {other:?}"
                        )));
                    }
                },
                _ => {}
            }
        }

        Ok(out)
    }

    /// Extracts `@cacheControl` from an AST directive slice if present.
    pub fn from_directives(directives: &[Node<ast::Directive>]) -> Result<Option<Self>> {
        match ASTHelper::find_directive(directives, "cacheControl") {
            Some(dir) => Self::from_ast(dir).map(Some),
            None => Ok(None),
        }
    }

    /// Extracts `@cacheControl` from a schema `DirectiveList` (supporting extensions) if present.
    pub fn from_schema_directives(directives: &SchemaDirectiveList) -> Result<Option<Self>> {
        match ASTHelper::find_schema_directive(directives, "cacheControl") {
            Some(dir) => Self::from_ast(&dir.node).map(Some),
            None => Ok(None),
        }
    }

    /// Extracts `@cacheControl` from a schema object, interface, or union type if present.
    pub fn from_extended_type(ty: &ExtendedType) -> Result<Option<Self>> {
        match ty {
            ExtendedType::Object(obj) => Self::from_schema_directives(&obj.directives),
            ExtendedType::Interface(iface) => Self::from_schema_directives(&iface.directives),
            ExtendedType::Union(union_ty) => Self::from_schema_directives(&union_ty.directives),
            _ => Ok(None),
        }
    }

    /// Extracts `@cacheControl` from an SDL field definition if present.
    pub fn from_field(field: &ast::FieldDefinition) -> Result<Option<Self>> {
        Self::from_directives(&field.directives)
    }
}

impl Directive for CacheControlDirective {
    fn name(&self) -> &str {
        "cacheControl"
    }

    fn definition(&self) -> &str {
        CACHE_CONTROL_DIRECTIVE_SDL
    }
}
