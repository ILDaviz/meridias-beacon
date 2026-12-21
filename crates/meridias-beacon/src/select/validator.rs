//! Schema-time validation rules for `@select`.

use apollo_compiler::Schema;
use apollo_compiler::ast;
use apollo_compiler::schema::ExtendedType;

use crate::ast::ASTHelper;
use crate::error::{MeridiasBeaconError, Result};
use crate::pagination::PaginationType;
use crate::schema::DirectiveLocator;

use super::columns::{SelectColumns, SelectDirective};

/// Validates `@select` usage across all object types in a compiled schema.
#[derive(Debug, Default, Clone, Copy)]
pub struct SelectValidator;

impl SelectValidator {
    /// Creates a new [`SelectValidator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Validates `@select` directives across `schema`.
    ///
    /// Leaves schemas alone when `locator` overrides `@select` with a custom directive.
    pub fn validate(&self, schema: &Schema, locator: Option<&DirectiveLocator>) -> Result<()> {
        if SelectColumns::has_custom_select_override(locator) {
            return Ok(());
        }

        for (type_name, ty) in &schema.types {
            if type_name.as_str().starts_with("__") {
                continue;
            }
            let ExtendedType::Object(obj) = ty else {
                continue;
            };

            // Validate `@select` argument syntax on the object type itself.
            if let Some(dir) = obj.directives.get("select") {
                SelectDirective::from_ast(&dir.node, type_name.as_str())?;
            }

            let opts_in = SelectColumns::opts_in(schema, type_name.as_str(), locator);

            for (field_name, field) in &obj.fields {
                let field_path = format!("{type_name}.{field_name}");

                // Validate `@select` argument syntax on the field.
                if let Some(dir) = ASTHelper::find_directive(&field.directives, "select") {
                    SelectDirective::from_ast(dir, &field_path)?;
                }

                if opts_in {
                    if !SelectColumns::declares_columns(field, locator) {
                        return Err(MeridiasBeaconError::definition(format!(
                            "Add @select or a relation directive to `{field_path}`, because type `{type_name}` uses @select."
                        )));
                    }

                    if SelectColumns::checks_policy_on_root(field)
                        && !obj.directives.has("select")
                    {
                        return Err(MeridiasBeaconError::definition(format!(
                            "Add @select to type `{type_name}` with the columns its policies need, because `{field_path}` checks a policy against it."
                        )));
                    }
                }

                if SelectColumns::checks_policy_on_resolved(field)
                    && let Some(resolved_ty) = resolved_item_type(schema, field)
                    && SelectColumns::opts_in(schema, resolved_ty, locator)
                    && let Some(ExtendedType::Object(resolved_obj)) = schema.types.get(resolved_ty)
                    && !resolved_obj.directives.has("select")
                {
                    return Err(MeridiasBeaconError::definition(format!(
                        "Add @select to type `{resolved_ty}` with the columns its policies need, because `{field_path}` checks a policy against it."
                    )));
                }
            }
        }

        Ok(())
    }
}

fn resolved_item_type<'a>(schema: &'a Schema, field: &'a ast::FieldDefinition) -> Option<&'a str> {
    let mut current = ASTHelper::unwrap_named_type(&field.ty);
    if !matches!(schema.types.get(current), Some(ExtendedType::Object(_))) {
        return None;
    }

    let items_path: &[&str] = match pagination_type_for_field(field) {
        Some(PaginationType::Paginator | PaginationType::Simple) => &["data"],
        Some(PaginationType::Connection) => &["edges", "node"],
        None => &[],
    };

    for segment in items_path {
        let ExtendedType::Object(obj) = schema.types.get(current)? else {
            return None;
        };
        let next_field = obj.fields.get(*segment)?;
        current = ASTHelper::unwrap_named_type(&next_field.ty);
    }

    matches!(schema.types.get(current), Some(ExtendedType::Object(_))).then_some(current)
}

fn pagination_type_for_field(field: &ast::FieldDefinition) -> Option<PaginationType> {
    for dir in &field.directives {
        let name = dir.name.as_str();
        let type_arg = dir.specified_argument_by_name("type").and_then(|v| match v.as_ref() {
            ast::Value::Enum(e) => Some(e.as_str()),
            ast::Value::String(s) => Some(s.as_str()),
            _ => None,
        });

        if name == "paginate" {
            return PaginationType::from_graphql_name(type_arg.unwrap_or("PAGINATOR")).ok();
        }
        if SelectColumns::is_relation_directive(name)
            && let Some(raw) = type_arg
        {
            return PaginationType::from_graphql_name(raw).ok();
        }
    }
    None
}
