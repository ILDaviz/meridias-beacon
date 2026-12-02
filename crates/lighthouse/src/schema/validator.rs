//! GraphQL specification and Lighthouse-specific schema validation.

use apollo_compiler::Schema;
use apollo_compiler::ast::Directive;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;

use crate::ast::{ASTHelper, DocumentAST};
use crate::directives::arguments::{SanitizeDirective, SanitizeMode};
use crate::error::{LighthouseError, Result};

use super::directive_locator::DirectiveLocator;
use super::root_type::RootType;

/// Validates a [`DocumentAST`] against both the GraphQL specification (via `apollo-compiler`)
/// and Lighthouse-specific schema rules.
#[derive(Debug, Default, Clone, Copy)]
pub struct SchemaValidator;

impl SchemaValidator {
    /// Creates a new [`SchemaValidator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Validates `document` using GraphQL spec rules and Lighthouse's built-in rules.
    pub fn validate(&self, document: &DocumentAST) -> Result<Valid<Schema>> {
        self.validate_with_locator(document, None)
    }

    /// Validates `document` using GraphQL spec rules, Lighthouse rules, and optional
    /// [`DirectiveLocator`] awareness for custom directives.
    pub fn validate_with_locator(
        &self,
        document: &DocumentAST,
        locator: Option<&DirectiveLocator>,
    ) -> Result<Valid<Schema>> {
        let valid = document.validate()?;
        validate_root_query(&valid)?;
        validate_lighthouse_directives(&valid, locator)?;
        Ok(valid)
    }
}

fn validate_root_query(schema: &Schema) -> Result<()> {
    let Some(query_type_name) = schema.root_operation(RootType::Query.to_operation_type()) else {
        return Err(LighthouseError::definition(
            "Schema must define a root `Query` operation type",
        ));
    };

    match schema.types.get(query_type_name) {
        Some(ExtendedType::Object(_)) => Ok(()),
        _ => Err(LighthouseError::definition(format!(
            "Root query type `{query_type_name}` must be a GraphQL object type"
        ))),
    }
}

fn validate_lighthouse_directives(
    schema: &Schema,
    locator: Option<&DirectiveLocator>,
) -> Result<()> {
    for (type_name, ty) in &schema.types {
        if type_name.as_str().starts_with("__") {
            continue;
        }

        match ty {
            ExtendedType::Object(obj) => {
                for dir in &obj.directives.0 {
                    check_directive_known(schema, locator, &dir.node, type_name.as_str())?;
                    if dir.name == "model" {
                        validate_non_empty_optional_string(&dir.node, "class", type_name.as_str())?;
                    }
                }

                for (field_name, field) in &obj.fields {
                    let coord = format!("{type_name}.{field_name}");
                    for dir in &field.directives {
                        check_directive_known(schema, locator, dir, &coord)?;
                        validate_field_directive(schema, dir, &field.ty, &coord)?;
                    }

                    for arg in &field.arguments {
                        let arg_coord = format!("{coord}({}:)", arg.name);
                        for dir in &arg.directives {
                            check_directive_known(schema, locator, dir, &arg_coord)?;
                            validate_arg_or_input_directive(dir, &arg_coord)?;
                        }
                    }
                }
            }
            ExtendedType::Interface(iface) => {
                for dir in &iface.directives.0 {
                    check_directive_known(schema, locator, &dir.node, type_name.as_str())?;
                    if dir.name == "interface" {
                        validate_non_empty_required_string(
                            &dir.node,
                            "resolveType",
                            type_name.as_str(),
                        )?;
                    }
                }
                for (field_name, field) in &iface.fields {
                    let coord = format!("{type_name}.{field_name}");
                    for dir in &field.directives {
                        check_directive_known(schema, locator, dir, &coord)?;
                    }
                    for arg in &field.arguments {
                        let arg_coord = format!("{coord}({}:)", arg.name);
                        for dir in &arg.directives {
                            check_directive_known(schema, locator, dir, &arg_coord)?;
                            validate_arg_or_input_directive(dir, &arg_coord)?;
                        }
                    }
                }
            }
            ExtendedType::InputObject(input) => {
                for dir in &input.directives.0 {
                    check_directive_known(schema, locator, &dir.node, type_name.as_str())?;
                    if dir.name == "sanitize" {
                        validate_sanitize_directive(&dir.node, type_name.as_str())?;
                    }
                }
                for (field_name, field) in &input.fields {
                    let coord = format!("{type_name}.{field_name}");
                    for dir in &field.directives {
                        check_directive_known(schema, locator, dir, &coord)?;
                        validate_arg_or_input_directive(dir, &coord)?;
                    }
                }
            }
            ExtendedType::Scalar(s) => {
                for dir in &s.directives.0 {
                    check_directive_known(schema, locator, &dir.node, type_name.as_str())?;
                    if dir.name == "scalar" {
                        validate_non_empty_required_string(
                            &dir.node,
                            "class",
                            type_name.as_str(),
                        )?;
                    }
                }
            }
            ExtendedType::Union(u) => {
                for dir in &u.directives.0 {
                    check_directive_known(schema, locator, &dir.node, type_name.as_str())?;
                    if dir.name == "union" {
                        validate_non_empty_required_string(
                            &dir.node,
                            "resolveType",
                            type_name.as_str(),
                        )?;
                    }
                }
            }
            ExtendedType::Enum(e) => {
                for dir in &e.directives.0 {
                    check_directive_known(schema, locator, &dir.node, type_name.as_str())?;
                }
                for (val_name, val) in &e.values {
                    let coord = format!("{type_name}.{val_name}");
                    for dir in &val.directives {
                        check_directive_known(schema, locator, dir, &coord)?;
                        if dir.name == "enum" {
                            validate_non_empty_required_string(dir, "value", &coord)?;
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

fn check_directive_known(
    schema: &Schema,
    locator: Option<&DirectiveLocator>,
    dir: &Directive,
    location: &str,
) -> Result<()> {
    let name = dir.name.as_str();
    let known_in_schema = schema.directive_definitions.contains_key(name);
    let known_in_locator = locator.is_some_and(|loc| loc.contains(name));
    if !known_in_schema && !known_in_locator {
        return Err(LighthouseError::directive(format!(
            "Unknown directive `@{name}` on `{location}`"
        )));
    }
    Ok(())
}

fn validate_field_directive(
    schema: &Schema,
    dir: &Directive,
    field_ty: &apollo_compiler::ast::Type,
    coord: &str,
) -> Result<()> {
    match dir.name.as_str() {
        "rename" => validate_non_empty_required_string(dir, "attribute", coord),
        "field" => validate_non_empty_required_string(dir, "resolver", coord),
        "method" => validate_non_empty_required_string(dir, "name", coord),
        "event" => validate_non_empty_required_string(dir, "dispatch", coord),
        "inject" => validate_non_empty_required_string(dir, "context", coord),
        "sanitize" => validate_sanitize_directive(dir, coord),
        "all" => {
            validate_non_empty_optional_string(dir, "model", coord)?;
            if !ASTHelper::is_list(field_ty) {
                return Err(LighthouseError::directive(format!(
                    "@all on `{coord}` requires a list return type (e.g. `[Post!]!`)"
                )));
            }
            validate_object_return_type(schema, field_ty, "@all", coord)
        }
        "find" | "first" => {
            validate_non_empty_optional_string(dir, "model", coord)?;
            if ASTHelper::is_list(field_ty) {
                return Err(LighthouseError::directive(format!(
                    "@{} on `{coord}` cannot return a list type",
                    dir.name
                )));
            }
            validate_object_return_type(schema, field_ty, &format!("@{}", dir.name), coord)
        }
        _ => Ok(()),
    }
}

fn validate_arg_or_input_directive(dir: &Directive, coord: &str) -> Result<()> {
    match dir.name.as_str() {
        "rename" => validate_non_empty_required_string(dir, "attribute", coord),
        "eq" => validate_non_empty_optional_string(dir, "key", coord),
        "upload" => validate_non_empty_optional_string(dir, "disk", coord),
        "sanitize" => validate_sanitize_directive(dir, coord),
        _ => Ok(()),
    }
}

fn validate_sanitize_directive(dir: &Directive, coord: &str) -> Result<()> {
    let parsed = SanitizeDirective::from_directive(dir);
    if let SanitizeMode::Custom(other) = parsed.mode {
        return Err(LighthouseError::directive(format!(
            "Unsupported @sanitize mode `{other}` on `{coord}`"
        )));
    }
    Ok(())
}

fn validate_object_return_type(
    schema: &Schema,
    field_ty: &apollo_compiler::ast::Type,
    directive_label: &str,
    coord: &str,
) -> Result<()> {
    let named = ASTHelper::unwrap_named_type(field_ty);
    match schema.types.get(named) {
        Some(ExtendedType::Object(_) | ExtendedType::Interface(_) | ExtendedType::Union(_)) => {
            Ok(())
        }
        _ => Err(LighthouseError::directive(format!(
            "{directive_label} on `{coord}` must return an object type, found `{named}`"
        ))),
    }
}

fn validate_non_empty_required_string(
    dir: &Directive,
    arg_name: &str,
    coord: &str,
) -> Result<()> {
    match ASTHelper::directive_arg_string(dir, arg_name) {
        Some(val) if !val.trim().is_empty() => Ok(()),
        _ => Err(LighthouseError::directive(format!(
            "@{} on `{coord}` requires a non-empty `{arg_name}` string argument",
            dir.name
        ))),
    }
}

fn validate_non_empty_optional_string(
    dir: &Directive,
    arg_name: &str,
    coord: &str,
) -> Result<()> {
    if let Some(val) = ASTHelper::directive_arg_string(dir, arg_name)
        && val.trim().is_empty()
    {
        return Err(LighthouseError::directive(format!(
            "@{} argument `{arg_name}` on `{coord}` cannot be empty",
            dir.name
        )));
    }
    Ok(())
}
