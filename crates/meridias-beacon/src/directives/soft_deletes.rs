//! Soft-delete directives (`@softDeletes`, `@trashed`), [`TrashedMode`], and
//! [`SoftDeletesManipulator`] (available regardless of the `database` feature).

use std::sync::Arc;

use apollo_compiler::ast::{self, InputValueDefinition};
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::{Name, Node};

use crate::ast::{ASTBuilder, DocumentAST, FieldManipulator};
use crate::directives::contracts::{ArgDirective, Directive};
use crate::error::{MeridiasBeaconError, Result};

/// SDL definition of `@softDeletes`.
pub const SOFT_DELETES_DIRECTIVE_SDL: &str = "directive @softDeletes on FIELD_DEFINITION";

/// SDL definition of `@trashed`.
pub const TRASHED_DIRECTIVE_SDL: &str =
    "directive @trashed on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// Soft-delete visibility filter matching GraphQL `enum Trashed { ONLY WITH WITHOUT }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TrashedMode {
    /// Exclude soft-deleted rows (`deleted_at IS NULL`, the default).
    #[default]
    Without,
    /// Include both active and soft-deleted rows (no `deleted_at` filter).
    With,
    /// Return only soft-deleted rows (`deleted_at IS NOT NULL`).
    Only,
}

impl TrashedMode {
    /// Parses a GraphQL `Trashed` enum value (`ONLY`, `WITH`, `WITHOUT`).
    pub fn from_graphql_name(name: &str) -> Result<Self> {
        match name.trim().to_ascii_uppercase().as_str() {
            "ONLY" => Ok(Self::Only),
            "WITH" => Ok(Self::With),
            "WITHOUT" => Ok(Self::Without),
            other => Err(MeridiasBeaconError::directive(format!(
                "Unknown Trashed value `{other}`; expected ONLY, WITH, or WITHOUT."
            ))),
        }
    }

    /// Returns the GraphQL enum literal name (`"ONLY"`, `"WITH"`, or `"WITHOUT"`).
    #[must_use]
    pub const fn as_graphql_name(self) -> &'static str {
        match self {
            Self::Only => "ONLY",
            Self::With => "WITH",
            Self::Without => "WITHOUT",
        }
    }
}

/// Built-in `@softDeletes` field directive automatically adding a `trashed: Trashed` argument.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SoftDeletesDirective;

impl Directive for SoftDeletesDirective {
    fn name(&self) -> &str {
        "softDeletes"
    }

    fn definition(&self) -> &str {
        SOFT_DELETES_DIRECTIVE_SDL
    }
}

/// Built-in `@trashed` argument directive controlling soft-delete filtering (`ONLY`, `WITH`, `WITHOUT`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrashedDirective;

impl Directive for TrashedDirective {
    fn name(&self) -> &str {
        "trashed"
    }

    fn definition(&self) -> &str {
        TRASHED_DIRECTIVE_SDL
    }
}

impl ArgDirective for TrashedDirective {}

/// AST manipulator adding `trashed: Trashed @trashed` to any field annotated with `@softDeletes`
/// (if a `trashed` argument is not already present).
#[derive(Debug, Clone, Copy, Default)]
pub struct SoftDeletesManipulator;

impl SoftDeletesManipulator {
    /// Creates a new [`SoftDeletesManipulator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Registers this manipulator on an [`ASTBuilder`] for `"softDeletes"`.
    pub fn register_on_builder(self, builder: &mut ASTBuilder) {
        builder.register_field_manipulator("softDeletes", Arc::new(self));
    }

    /// Adds `trashed: Trashed @trashed` to `parent_type.field_name` when `@softDeletes` is present.
    pub fn transform_field(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
    ) -> Result<()> {
        let should_add = {
            let Some(ty) = document.schema().types.get(parent_type) else {
                return Ok(());
            };
            let field = match ty {
                ExtendedType::Object(obj) => obj.fields.get(field_name).map(|f| &f.node),
                ExtendedType::Interface(iface) => iface.fields.get(field_name).map(|f| &f.node),
                _ => None,
            };
            let Some(field) = field else {
                return Ok(());
            };
            field.directives.has("softDeletes")
                && !field.arguments.iter().any(|arg| arg.name == "trashed")
        };

        if !should_add {
            return Ok(());
        }

        let mut directives = ast::DirectiveList::new();
        directives.push(Node::new(ast::Directive {
            name: Name::new("trashed").expect("valid trashed directive name"),
            arguments: Vec::new(),
        }));

        let arg_def = InputValueDefinition {
            description: Some(Node::new_str(
                "Allows to filter if trashed elements should be fetched.",
            )),
            name: Name::new("trashed").expect("valid trashed arg name"),
            ty: Node::new(ast::Type::Named(
                Name::new("Trashed").expect("valid Trashed type name"),
            )),
            default_value: None,
            directives,
        };

        document.add_argument_to_field(parent_type, field_name, arg_def)
    }
}

impl FieldManipulator for SoftDeletesManipulator {
    fn manipulate_field(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
    ) -> Result<()> {
        self.transform_field(document, parent_type, field_name)
    }
}
