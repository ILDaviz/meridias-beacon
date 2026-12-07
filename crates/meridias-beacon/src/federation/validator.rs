//! Apollo Federation subgraph schema validation (`FederationSchemaValidator`).

use apollo_compiler::Schema;
use apollo_compiler::ast::{Directive, OperationType, Type as AstType};
use apollo_compiler::schema::{Component, ExtendedType};

use crate::error::{MeridiasBeaconError, Result};

use super::directives::{
    ComposeDirective, KeyDirective, LinkDirective, OverrideDirective, ProvidesDirective,
    RequiresDirective, TagDirective,
};
use super::helper::FieldSet;

/// Validates Apollo Federation v1 & v2 directive usage and `FieldSet` references on a `Schema`.
#[derive(Debug, Default, Clone, Copy)]
pub struct FederationSchemaValidator;

impl FederationSchemaValidator {
    /// Creates a new [`FederationSchemaValidator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Validates Federation directives (`@key`, `@external`, `@requires`, `@provides`,
    /// `@extends`, `@shareable`, `@inaccessible`, `@override`, `@tag`, `@link`,
    /// `@composeDirective`, `@interfaceObject`) across `schema`.
    pub fn validate(&self, schema: &Schema) -> Result<()> {
        validate_schema_directives(schema)?;

        let root_names = collect_root_type_names(schema);

        for (type_name, ty) in &schema.types {
            if ty.is_built_in() {
                continue;
            }
            let type_str = type_name.as_str();
            let is_root = root_names.iter().any(|r| r == type_str);

            match ty {
                ExtendedType::Object(obj) => {
                    validate_object_federation(schema, type_str, obj, is_root)?;
                }
                ExtendedType::Interface(iface) => {
                    validate_interface_federation(schema, type_str, iface)?;
                }
                ExtendedType::InputObject(input) => {
                    validate_input_object_federation(type_str, input)?;
                }
                ExtendedType::Enum(e) => {
                    validate_directive_list_tags(&e.directives.0, type_str)?;
                    for (val_name, val) in &e.values {
                        let coord = format!("{type_str}.{val_name}");
                        validate_ast_directive_tags(&val.directives, &coord)?;
                    }
                }
                ExtendedType::Scalar(s) => {
                    validate_directive_list_tags(&s.directives.0, type_str)?;
                }
                ExtendedType::Union(u) => {
                    validate_directive_list_tags(&u.directives.0, type_str)?;
                }
            }
        }

        Ok(())
    }
}

fn validate_schema_directives(schema: &Schema) -> Result<()> {
    for dir in &schema.schema_definition.directives.0 {
        match dir.name.as_str() {
            "link" => {
                LinkDirective::from_ast(&dir.node)?;
            }
            "composeDirective" => {
                let comp = ComposeDirective::from_ast(&dir.node)?;
                let target_name = comp.name.trim_start_matches('@');
                if target_name.is_empty() || !schema.directive_definitions.contains_key(target_name)
                {
                    return Err(MeridiasBeaconError::directive(format!(
                        "@composeDirective(name: \"{}\") references undefined directive `{}`",
                        comp.name, comp.name
                    )));
                }
            }
            "tag" => {
                TagDirective::from_ast(&dir.node)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn collect_root_type_names(schema: &Schema) -> Vec<String> {
    let mut names = Vec::new();
    for op in [
        OperationType::Query,
        OperationType::Mutation,
        OperationType::Subscription,
    ] {
        if let Some(name) = schema.root_operation(op) {
            names.push(name.as_str().to_owned());
        }
    }
    for fallback in ["Query", "Mutation", "Subscription"] {
        if !names.iter().any(|n| n == fallback) && schema.types.contains_key(fallback) {
            names.push(fallback.to_owned());
        }
    }
    names
}

fn validate_object_federation(
    schema: &Schema,
    type_name: &str,
    obj: &apollo_compiler::schema::ObjectType,
    is_root: bool,
) -> Result<()> {
    validate_directive_list_tags(&obj.directives.0, type_name)?;

    if is_root && obj.directives.has("inaccessible") {
        return Err(MeridiasBeaconError::directive(format!(
            "Root operation type `{type_name}` cannot be marked @inaccessible"
        )));
    }

    let has_interface_object = obj.directives.has("interfaceObject");
    let has_extends = obj.directives.has("extends");
    let has_key = obj.directives.has("key");

    if has_interface_object {
        if !has_key {
            return Err(MeridiasBeaconError::directive(format!(
                "@interfaceObject type `{type_name}` must declare at least one @key directive"
            )));
        }
        if has_extends {
            return Err(MeridiasBeaconError::directive(format!(
                "@interfaceObject type `{type_name}` cannot also be annotated with @extends"
            )));
        }
    }

    for dir in obj.directives.get_all("key") {
        let key = KeyDirective::from_ast(&dir.node)?;
        let field_set = FieldSet::parse(&key.fields).map_err(|err| {
            MeridiasBeaconError::directive(format!(
                "Invalid @key(fields: \"{}\") on `{type_name}`: {err}",
                key.fields
            ))
        })?;
        validate_field_set_against_type(schema, type_name, &field_set, "@key")?;
    }

    let type_is_inaccessible = obj.directives.has("inaccessible");
    let type_is_external = obj.directives.has("external");

    for (field_name, field) in &obj.fields {
        let coord = format!("{type_name}.{field_name}");
        validate_field_federation(
            schema,
            type_name,
            &coord,
            field,
            is_root,
            type_is_external,
            type_is_inaccessible,
        )?;
    }

    Ok(())
}

fn validate_interface_federation(
    schema: &Schema,
    type_name: &str,
    iface: &apollo_compiler::schema::InterfaceType,
) -> Result<()> {
    validate_directive_list_tags(&iface.directives.0, type_name)?;

    for dir in iface.directives.get_all("key") {
        let key = KeyDirective::from_ast(&dir.node)?;
        let field_set = FieldSet::parse(&key.fields).map_err(|err| {
            MeridiasBeaconError::directive(format!(
                "Invalid @key(fields: \"{}\") on interface `{type_name}`: {err}",
                key.fields
            ))
        })?;
        validate_field_set_against_type(schema, type_name, &field_set, "@key")?;
    }

    let type_is_inaccessible = iface.directives.has("inaccessible");
    for (field_name, field) in &iface.fields {
        let coord = format!("{type_name}.{field_name}");
        validate_field_federation(
            schema,
            type_name,
            &coord,
            field,
            false,
            false,
            type_is_inaccessible,
        )?;
    }

    Ok(())
}

fn validate_field_federation(
    schema: &Schema,
    parent_type: &str,
    coord: &str,
    field: &Component<apollo_compiler::ast::FieldDefinition>,
    parent_is_root: bool,
    parent_is_external: bool,
    parent_is_inaccessible: bool,
) -> Result<()> {
    validate_ast_directive_tags(&field.directives, coord)?;

    let field_is_external = field.directives.has("external");
    let field_is_override = field.directives.has("override");
    let field_is_requires = field.directives.has("requires");
    let field_is_inaccessible = parent_is_inaccessible || field.directives.has("inaccessible");

    if parent_is_root && field_is_external {
        return Err(MeridiasBeaconError::directive(format!(
            "Root operation field `{coord}` cannot be marked @external"
        )));
    }
    if parent_is_root && field_is_requires {
        return Err(MeridiasBeaconError::directive(format!(
            "Root operation field `{coord}` cannot use @requires"
        )));
    }
    if field_is_external && field_is_override {
        return Err(MeridiasBeaconError::directive(format!(
            "Field `{coord}` cannot combine @external and @override"
        )));
    }
    if field_is_external && field_is_requires {
        return Err(MeridiasBeaconError::directive(format!(
            "Field `{coord}` cannot combine @external and @requires"
        )));
    }

    if let Some(dir) = field.directives.get("override") {
        let _ = OverrideDirective::from_ast(dir)?;
    }

    if let Some(dir) = field.directives.get("requires") {
        let req = RequiresDirective::from_ast(dir)?;
        let field_set = FieldSet::parse(&req.fields).map_err(|err| {
            MeridiasBeaconError::directive(format!(
                "Invalid @requires(fields: \"{}\") on `{coord}`: {err}",
                req.fields
            ))
        })?;
        validate_field_set_against_type(schema, parent_type, &field_set, "@requires")?;

        if !parent_is_external {
            for sel in &field_set.fields {
                if !is_field_marked_external(schema, parent_type, &sel.name) {
                    return Err(MeridiasBeaconError::directive(format!(
                        "@requires(fields: \"{}\") on `{coord}` references `{parent_type}.{}` which is not marked @external",
                        req.fields, sel.name
                    )));
                }
            }
        }
    }

    if let Some(dir) = field.directives.get("provides") {
        let prov = ProvidesDirective::from_ast(dir)?;
        let field_set = FieldSet::parse(&prov.fields).map_err(|err| {
            MeridiasBeaconError::directive(format!(
                "Invalid @provides(fields: \"{}\") on `{coord}`: {err}",
                prov.fields
            ))
        })?;
        let return_ty_name = field.ty.inner_named_type().as_str();
        match schema.types.get(return_ty_name) {
            Some(ExtendedType::Object(_) | ExtendedType::Interface(_)) => {}
            _ => {
                return Err(MeridiasBeaconError::directive(format!(
                    "@provides on `{coord}` requires an object or interface return type, found `{return_ty_name}`"
                )));
            }
        }
        validate_field_set_against_type(schema, return_ty_name, &field_set, "@provides")?;
    }

    for arg in &field.arguments {
        let arg_coord = format!("{coord}({}:)", arg.name);
        validate_ast_directive_tags(&arg.directives, &arg_coord)?;
        if !field_is_inaccessible
            && arg.directives.has("inaccessible")
            && is_non_null(&arg.ty)
            && arg.default_value.is_none()
        {
            return Err(MeridiasBeaconError::directive(format!(
                "Required argument `{arg_coord}` on non-@inaccessible field `{coord}` cannot be marked @inaccessible without a default value"
            )));
        }
    }

    Ok(())
}

fn validate_input_object_federation(
    type_name: &str,
    input: &apollo_compiler::schema::InputObjectType,
) -> Result<()> {
    validate_directive_list_tags(&input.directives.0, type_name)?;
    let input_is_inaccessible = input.directives.has("inaccessible");

    for (field_name, field) in &input.fields {
        let coord = format!("{type_name}.{field_name}");
        validate_ast_directive_tags(&field.directives, &coord)?;
        if !input_is_inaccessible
            && field.directives.has("inaccessible")
            && is_non_null(&field.ty)
            && field.default_value.is_none()
        {
            return Err(MeridiasBeaconError::directive(format!(
                "Required input field `{coord}` on non-@inaccessible input `{type_name}` cannot be marked @inaccessible without a default value"
            )));
        }
    }

    Ok(())
}

fn validate_field_set_against_type(
    schema: &Schema,
    type_name: &str,
    field_set: &FieldSet,
    directive_label: &str,
) -> Result<()> {
    let fields_map = match schema.types.get(type_name) {
        Some(ExtendedType::Object(obj)) => &obj.fields,
        Some(ExtendedType::Interface(iface)) => &iface.fields,
        _ => {
            return Err(MeridiasBeaconError::directive(format!(
                "{directive_label} cannot validate fields against non-composite type `{type_name}`"
            )));
        }
    };

    for sel in &field_set.fields {
        let Some(field_def) = fields_map.get(sel.name.as_str()) else {
            return Err(MeridiasBeaconError::directive(format!(
                "{directive_label} references unknown field `{type_name}.{}`",
                sel.name
            )));
        };

        if let Some(sub) = &sel.subfields {
            let nested_type = field_def.ty.inner_named_type().as_str();
            match schema.types.get(nested_type) {
                Some(ExtendedType::Object(_) | ExtendedType::Interface(_)) => {
                    validate_field_set_against_type(schema, nested_type, sub, directive_label)?;
                }
                _ => {
                    return Err(MeridiasBeaconError::directive(format!(
                        "{directive_label} selects subfields on `{type_name}.{}` whose type `{nested_type}` is not an object or interface",
                        sel.name
                    )));
                }
            }
        }
    }

    Ok(())
}

fn is_field_marked_external(schema: &Schema, type_name: &str, field_name: &str) -> bool {
    match schema.types.get(type_name) {
        Some(ExtendedType::Object(obj)) => {
            obj.directives.has("external")
                || obj
                    .fields
                    .get(field_name)
                    .is_some_and(|f| f.directives.has("external"))
        }
        Some(ExtendedType::Interface(iface)) => iface
            .fields
            .get(field_name)
            .is_some_and(|f| f.directives.has("external")),
        _ => false,
    }
}

fn validate_directive_list_tags(directives: &[Component<Directive>], coord: &str) -> Result<()> {
    for dir in directives {
        if dir.name == "tag" {
            let _ = TagDirective::from_ast(&dir.node).map_err(|err| {
                MeridiasBeaconError::directive(format!("Invalid @tag on `{coord}`: {err}"))
            })?;
        }
    }
    Ok(())
}

fn validate_ast_directive_tags(
    directives: &apollo_compiler::ast::DirectiveList,
    coord: &str,
) -> Result<()> {
    for dir in directives.get_all("tag") {
        let _ = TagDirective::from_ast(dir).map_err(|err| {
            MeridiasBeaconError::directive(format!("Invalid @tag on `{coord}`: {err}"))
        })?;
    }
    Ok(())
}

fn is_non_null(ty: &AstType) -> bool {
    matches!(ty, AstType::NonNullNamed(_) | AstType::NonNullList(_))
}
