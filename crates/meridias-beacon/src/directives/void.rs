//! Built-in `@void` directive, `enum Void { VOID }` unit type, and [`VoidManipulator`].
//!
//! Unifies mutations and fields that complete without a meaningful return value
//! (see <https://github.com/graphql/graphql-spec/issues/906> and `nuwave/lighthouse#1992`).

use std::sync::Arc;

use apollo_compiler::{Name, Schema, ast};
use async_trait::async_trait;
use serde_json::Value as JsonValue;

use crate::ast::{ASTBuilder, DocumentAST, FieldManipulator};
use crate::directives::contracts::{Directive, FieldMiddleware, FieldValue, NextField};
use crate::error::Result;
use crate::execution::ResolvedValue;

/// GraphQL type name for the unit enum returned by `@void` fields.
pub const VOID_ENUM_NAME: &str = "Void";

/// Singular GraphQL enum literal returned by `@void` fields.
pub const VOID_ENUM_VALUE: &str = "VOID";

/// SDL definition of `enum Void { VOID }`.
pub const VOID_ENUM_SDL: &str = r#""""
Returned by fields that complete without a value.

It is a [unit type](https://en.wikipedia.org/wiki/Unit_type), so it has only one value.
"""
enum Void {
    "The field completed successfully."
    VOID
}"#;

/// SDL definition of `@void`.
pub const VOID_DIRECTIVE_SDL: &str = r#""""
Mark a field that returns no value.

The return type of the field will be changed to `Void!`, defined as `enum Void { VOID }`.
Whatever result is returned from the resolver will be replaced with `VOID`.
"""
directive @void on FIELD_DEFINITION"#;

/// Built-in `@void` field directive.
///
/// Paired with [`VoidManipulator`] (which rewrites the field's return type to `Void!`),
/// this directive executes the underlying resolver and replaces any successful result
/// with the singular `VOID` enum value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VoidDirective;

impl Directive for VoidDirective {
    fn name(&self) -> &str {
        "void"
    }

    fn definition(&self) -> &str {
        VOID_DIRECTIVE_SDL
    }
}

#[async_trait]
impl FieldMiddleware for VoidDirective {
    async fn handle_field(
        &self,
        field: FieldValue,
        next: NextField<'_>,
    ) -> Result<ResolvedValue> {
        let _ = next.run(field).await?;
        Ok(ResolvedValue::Scalar(JsonValue::String(
            VOID_ENUM_VALUE.to_owned(),
        )))
    }
}

/// AST manipulator that rewrites the return type of any field annotated with `@void`
/// to `Void!` and ensures `enum Void { VOID }` is present in the schema if no `Void`
/// type has already been declared.
#[derive(Debug, Clone, Copy, Default)]
pub struct VoidManipulator;

impl VoidManipulator {
    /// Creates a new [`VoidManipulator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Registers this manipulator on an [`ASTBuilder`] for `"void"`.
    pub fn register_on_builder(self, builder: &mut ASTBuilder) {
        builder.register_field_manipulator("void", Arc::new(self));
    }

    /// Rewrites `parent_type.field_name`'s return type to `Void!` when `@void` is present.
    pub fn transform_field(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
    ) -> Result<()> {
        let has_void = {
            let Some(ty) = document.schema().types.get(parent_type) else {
                return Ok(());
            };
            let field = match ty {
                apollo_compiler::schema::ExtendedType::Object(obj) => {
                    obj.fields.get(field_name).map(|f| &f.node)
                }
                apollo_compiler::schema::ExtendedType::Interface(iface) => {
                    iface.fields.get(field_name).map(|f| &f.node)
                }
                _ => None,
            };
            field.is_some_and(|f| f.directives.has("void"))
        };

        if !has_void {
            return Ok(());
        }

        if !document.schema().types.contains_key(VOID_ENUM_NAME) {
            let enum_schema = Schema::parse(VOID_ENUM_SDL, "void.graphql")
                .map_err(|with_errs| crate::ast::document::diagnostics_to_error(&with_errs.errors))?;
            if let Some(def) = enum_schema.types.get(VOID_ENUM_NAME) {
                document.set_type_definition(def.clone());
            }
        }

        let void_ty = ast::Type::NonNullNamed(Name::new(VOID_ENUM_NAME).expect("valid Void name"));
        document.set_field_return_type(parent_type, field_name, void_ty)
    }
}

impl FieldManipulator for VoidManipulator {
    fn manipulate_field(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
    ) -> Result<()> {
        self.transform_field(document, parent_type, field_name)
    }
}
