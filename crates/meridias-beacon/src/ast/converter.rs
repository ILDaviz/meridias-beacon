//! Recursive GraphQL type node conversion contracts and implementations.

use apollo_compiler::Schema;
use apollo_compiler::ast;
use apollo_compiler::schema::ExtendedType;

use crate::error::{MeridiasBeaconError, Result};

/// Recursive representation produced by [`TypeNodeConverter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConvertedType {
    /// Non-null wrapper (`T!`).
    NonNull(Box<ConvertedType>),
    /// List wrapper (`[T]`).
    List(Box<ConvertedType>),
    /// Named leaf/composite type, optionally carrying its resolved schema definition.
    Named {
        /// GraphQL named type identifier.
        name: String,
        /// Resolved schema type definition when present in the schema.
        definition: Option<ExtendedType>,
    },
}

impl ConvertedType {
    /// Returns `true` if the outermost wrapper is non-null.
    #[must_use]
    pub fn is_non_null(&self) -> bool {
        matches!(self, Self::NonNull(_))
    }

    /// Returns `true` if the outermost (possibly non-null) wrapper is a list.
    #[must_use]
    pub fn is_list(&self) -> bool {
        match self {
            Self::List(_) => true,
            Self::NonNull(inner) => inner.is_list(),
            Self::Named { .. } => false,
        }
    }

    /// Returns the innermost named type identifier.
    #[must_use]
    pub fn named_type(&self) -> &str {
        match self {
            Self::NonNull(inner) | Self::List(inner) => inner.named_type(),
            Self::Named { name, .. } => name,
        }
    }

    /// Returns the resolved schema definition of the innermost named type, if available.
    #[must_use]
    pub fn definition(&self) -> Option<&ExtendedType> {
        match self {
            Self::NonNull(inner) | Self::List(inner) => inner.definition(),
            Self::Named { definition, .. } => definition.as_ref(),
        }
    }

    /// Formats the converted type back into GraphQL SDL syntax.
    #[must_use]
    pub fn to_sdl(&self) -> String {
        match self {
            Self::NonNull(inner) => format!("{}!", inner.to_sdl()),
            Self::List(inner) => format!("[{}]", inner.to_sdl()),
            Self::Named { name, .. } => name.clone(),
        }
    }
}

/// Converts AST [`ast::Type`] nodes into a target representation recursively.
///
/// Mirrors `Nuwave\Lighthouse\Schema\AST\TypeNodeConverter`.
pub trait TypeNodeConverter {
    /// Target output type produced by conversion.
    type Output;

    /// Recursively converts `ty` by delegating to `named_type`, `list_of`, and `non_null`.
    fn convert(&self, ty: &ast::Type) -> Result<Self::Output> {
        match ty {
            ast::Type::Named(name) => self.named_type(name.as_str()),
            ast::Type::NonNullNamed(name) => {
                let inner = self.named_type(name.as_str())?;
                self.non_null(inner)
            }
            ast::Type::List(inner) => {
                let inner = self.convert(inner)?;
                self.list_of(inner)
            }
            ast::Type::NonNullList(inner) => {
                let inner = self.convert(inner)?;
                let list = self.list_of(inner)?;
                self.non_null(list)
            }
        }
    }

    /// Wraps `inner` as a non-null type.
    fn non_null(&self, inner: Self::Output) -> Result<Self::Output>;

    /// Wraps `inner` as a list type.
    fn list_of(&self, inner: Self::Output) -> Result<Self::Output>;

    /// Resolves a named GraphQL type by `name`.
    fn named_type(&self, name: &str) -> Result<Self::Output>;
}

/// Strict [`TypeNodeConverter`] backed by an executable/compiled `apollo_compiler::Schema`.
///
/// Fails with [`MeridiasBeaconError::Definition`] when a referenced named type is absent.
#[derive(Debug, Clone)]
pub struct ExecutableTypeNodeConverter<'a> {
    schema: &'a Schema,
}

impl<'a> ExecutableTypeNodeConverter<'a> {
    /// Creates a converter resolving types against `schema`.
    #[must_use]
    pub fn new(schema: &'a Schema) -> Self {
        Self { schema }
    }
}

impl TypeNodeConverter for ExecutableTypeNodeConverter<'_> {
    type Output = ConvertedType;

    fn non_null(&self, inner: Self::Output) -> Result<Self::Output> {
        Ok(ConvertedType::NonNull(Box::new(inner)))
    }

    fn list_of(&self, inner: Self::Output) -> Result<Self::Output> {
        Ok(ConvertedType::List(Box::new(inner)))
    }

    fn named_type(&self, name: &str) -> Result<Self::Output> {
        let def = self.schema.types.get(name).ok_or_else(|| {
            MeridiasBeaconError::definition(format!(
                "Type `{name}` is not defined in the executable schema"
            ))
        })?;
        Ok(ConvertedType::Named {
            name: name.to_owned(),
            definition: Some(def.clone()),
        })
    }
}

/// Permissive [`TypeNodeConverter`] that falls back to an unresolved named placeholder
/// when a type is not yet registered in the schema (useful during AST manipulation).
#[derive(Debug, Clone, Default)]
pub struct FallbackTypeNodeConverter<'a> {
    schema: Option<&'a Schema>,
}

impl<'a> FallbackTypeNodeConverter<'a> {
    /// Creates a fallback converter with no schema lookup (always produces unresolved named nodes).
    #[must_use]
    pub fn new() -> Self {
        Self { schema: None }
    }

    /// Creates a fallback converter that checks `schema` first and falls back when absent.
    #[must_use]
    pub fn with_schema(schema: &'a Schema) -> Self {
        Self {
            schema: Some(schema),
        }
    }
}

impl TypeNodeConverter for FallbackTypeNodeConverter<'_> {
    type Output = ConvertedType;

    fn non_null(&self, inner: Self::Output) -> Result<Self::Output> {
        Ok(ConvertedType::NonNull(Box::new(inner)))
    }

    fn list_of(&self, inner: Self::Output) -> Result<Self::Output> {
        Ok(ConvertedType::List(Box::new(inner)))
    }

    fn named_type(&self, name: &str) -> Result<Self::Output> {
        let definition = self
            .schema
            .and_then(|schema| schema.types.get(name))
            .cloned();
        Ok(ConvertedType::Named {
            name: name.to_owned(),
            definition,
        })
    }
}
