//! Apollo Federation subgraph schema validation (`FederationSchemaValidator`).

use std::collections::{BTreeMap, HashSet};

use apollo_compiler::Schema;
use apollo_compiler::ast::{Directive, OperationType, Type as AstType};
use apollo_compiler::schema::{Component, ExtendedType};
use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};

use super::directives::{
    CacheTagDirective, ComposeDirective, ContextDirective, CostDirective,
    FEDERATION_V2_DIRECTIVE_NAMES, FromContextDirective, KeyDirective, LinkDirective,
    ListSizeDirective, OverrideDirective, PolicyDirective, ProvidesDirective, RequiresDirective,
    RequiresScopesDirective, TagDirective,
};
use super::helper::{FederationHelper, FieldSet};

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
    /// `@composeDirective`, `@interfaceObject`, and import-gated Federation v2 directives)
    /// across `schema`.
    pub fn validate(&self, schema: &Schema) -> Result<()> {
        self.validate_with_metadata(schema, None)
    }

    /// Validates Federation directives across `schema`, using optional document `metadata`
    /// to identify app-defined directives across `ASTCache` round-trips.
    pub fn validate_with_metadata(
        &self,
        schema: &Schema,
        metadata: Option<&BTreeMap<String, JsonValue>>,
    ) -> Result<()> {
        validate_schema_directives(schema)?;

        let imported_v2: HashSet<String> = FederationHelper::imported_v2_directives(schema)
            .into_iter()
            .collect();
        let app_defined = FederationHelper::app_defined_directives(schema, metadata);
        validate_imported_v2_directives(schema, &imported_v2, &app_defined)?;

        let root_names = collect_root_type_names(schema);

        for (type_name, ty) in &schema.types {
            if ty.is_built_in() {
                continue;
            }
            let type_str = type_name.as_str();
            let is_root = root_names.iter().any(|r| r == type_str);

            match ty {
                ExtendedType::Object(obj) => {
                    validate_object_federation(schema, type_str, obj, is_root, &imported_v2)?;
                }
                ExtendedType::Interface(iface) => {
                    validate_interface_federation(schema, type_str, iface, &imported_v2)?;
                }
                ExtendedType::InputObject(input) => {
                    validate_input_object_federation(type_str, input, &imported_v2)?;
                }
                ExtendedType::Enum(e) => {
                    validate_directive_list_tags(&e.directives.0, type_str)?;
                    validate_v2_component_directives(&e.directives.0, type_str, &imported_v2)?;
                    for (val_name, val) in &e.values {
                        let coord = format!("{type_str}.{val_name}");
                        validate_ast_directive_tags(&val.directives, &coord)?;
                        validate_v2_ast_directives(&val.directives, &coord, &imported_v2)?;
                    }
                }
                ExtendedType::Scalar(s) => {
                    validate_directive_list_tags(&s.directives.0, type_str)?;
                    validate_v2_component_directives(&s.directives.0, type_str, &imported_v2)?;
                }
                ExtendedType::Union(u) => {
                    validate_directive_list_tags(&u.directives.0, type_str)?;
                    validate_v2_component_directives(&u.directives.0, type_str, &imported_v2)?;
                }
            }
        }

        for (dir_name, dir_def) in &schema.directive_definitions {
            if !app_defined.contains(dir_name.as_str()) {
                continue;
            }
            for arg in &dir_def.arguments {
                let coord = format!("@{dir_name}({}:)", arg.name);
                validate_ast_directive_tags(&arg.directives, &coord)?;
                validate_v2_ast_directives(&arg.directives, &coord, &imported_v2)?;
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
    imported_v2: &HashSet<String>,
) -> Result<()> {
    validate_directive_list_tags(&obj.directives.0, type_name)?;
    validate_v2_component_directives(&obj.directives.0, type_name, imported_v2)?;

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
            imported_v2,
        )?;
    }

    Ok(())
}

fn validate_interface_federation(
    schema: &Schema,
    type_name: &str,
    iface: &apollo_compiler::schema::InterfaceType,
    imported_v2: &HashSet<String>,
) -> Result<()> {
    validate_directive_list_tags(&iface.directives.0, type_name)?;
    validate_v2_component_directives(&iface.directives.0, type_name, imported_v2)?;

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
            imported_v2,
        )?;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_field_federation(
    schema: &Schema,
    parent_type: &str,
    coord: &str,
    field: &Component<apollo_compiler::ast::FieldDefinition>,
    parent_is_root: bool,
    parent_is_external: bool,
    parent_is_inaccessible: bool,
    imported_v2: &HashSet<String>,
) -> Result<()> {
    validate_ast_directive_tags(&field.directives, coord)?;
    validate_v2_ast_directives(&field.directives, coord, imported_v2)?;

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
        validate_v2_ast_directives(&arg.directives, &arg_coord, imported_v2)?;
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
    imported_v2: &HashSet<String>,
) -> Result<()> {
    validate_directive_list_tags(&input.directives.0, type_name)?;
    validate_v2_component_directives(&input.directives.0, type_name, imported_v2)?;
    let input_is_inaccessible = input.directives.has("inaccessible");

    for (field_name, field) in &input.fields {
        let coord = format!("{type_name}.{field_name}");
        validate_ast_directive_tags(&field.directives, &coord)?;
        validate_v2_ast_directives(&field.directives, &coord, imported_v2)?;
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

fn check_v2_import(
    dir: &Directive,
    coord: &str,
    imported_v2: &HashSet<String>,
    app_defined: &HashSet<String>,
) -> Result<()> {
    let name = dir.name.as_str();
    if FEDERATION_V2_DIRECTIVE_NAMES.contains(&name)
        && !imported_v2.contains(name)
        && !app_defined.contains(name)
    {
        return Err(MeridiasBeaconError::directive(format!(
            "The federation directive @{name} is used on `{coord}` but not imported, so it would be missing from the subgraph schema. Add \"@{name}\" to the import argument of @link with a federation v2 url."
        )));
    }
    Ok(())
}

fn validate_imported_v2_directives(
    schema: &Schema,
    imported_v2: &HashSet<String>,
    app_defined: &HashSet<String>,
) -> Result<()> {
    if FEDERATION_V2_DIRECTIVE_NAMES
        .iter()
        .all(|name| imported_v2.contains(*name))
    {
        return Ok(());
    }

    for dir in &schema.schema_definition.directives.0 {
        check_v2_import(&dir.node, "schema", imported_v2, app_defined)?;
    }

    for (type_name, ty) in &schema.types {
        if ty.is_built_in() {
            continue;
        }
        let type_str = type_name.as_str();
        for dir in ty.directives() {
            check_v2_import(dir, type_str, imported_v2, app_defined)?;
        }
        match ty {
            ExtendedType::Object(obj) => {
                for (field_name, field) in &obj.fields {
                    let coord = format!("{type_str}.{field_name}");
                    for dir in &field.directives {
                        check_v2_import(dir, &coord, imported_v2, app_defined)?;
                    }
                    for arg in &field.arguments {
                        let arg_coord = format!("{coord}({}:)", arg.name);
                        for dir in &arg.directives {
                            check_v2_import(dir, &arg_coord, imported_v2, app_defined)?;
                        }
                    }
                }
            }
            ExtendedType::Interface(iface) => {
                for (field_name, field) in &iface.fields {
                    let coord = format!("{type_str}.{field_name}");
                    for dir in &field.directives {
                        check_v2_import(dir, &coord, imported_v2, app_defined)?;
                    }
                    for arg in &field.arguments {
                        let arg_coord = format!("{coord}({}:)", arg.name);
                        for dir in &arg.directives {
                            check_v2_import(dir, &arg_coord, imported_v2, app_defined)?;
                        }
                    }
                }
            }
            ExtendedType::Enum(e) => {
                for (val_name, val) in &e.values {
                    let coord = format!("{type_str}.{val_name}");
                    for dir in &val.directives {
                        check_v2_import(dir, &coord, imported_v2, app_defined)?;
                    }
                }
            }
            ExtendedType::InputObject(input) => {
                for (field_name, field) in &input.fields {
                    let coord = format!("{type_str}.{field_name}");
                    for dir in &field.directives {
                        check_v2_import(dir, &coord, imported_v2, app_defined)?;
                    }
                }
            }
            ExtendedType::Scalar(_) | ExtendedType::Union(_) => {}
        }
    }

    for (dir_name, dir_def) in &schema.directive_definitions {
        if !app_defined.contains(dir_name.as_str()) {
            continue;
        }
        for arg in &dir_def.arguments {
            let coord = format!("@{dir_name}({}:)", arg.name);
            for dir in &arg.directives {
                check_v2_import(dir, &coord, imported_v2, app_defined)?;
            }
        }
    }

    Ok(())
}

fn validate_v2_component_directives(
    directives: &[Component<Directive>],
    coord: &str,
    imported_v2: &HashSet<String>,
) -> Result<()> {
    for dir in directives {
        validate_single_v2_directive(&dir.node, coord, imported_v2)?;
    }
    Ok(())
}

fn validate_v2_ast_directives(
    directives: &apollo_compiler::ast::DirectiveList,
    coord: &str,
    imported_v2: &HashSet<String>,
) -> Result<()> {
    for dir in directives {
        validate_single_v2_directive(dir, coord, imported_v2)?;
    }
    Ok(())
}

fn validate_single_v2_directive(
    dir: &Directive,
    coord: &str,
    imported_v2: &HashSet<String>,
) -> Result<()> {
    let name = dir.name.as_str();
    if !imported_v2.contains(name) {
        return Ok(());
    }
    let map_err = |err: MeridiasBeaconError| {
        MeridiasBeaconError::directive(format!("Invalid @{name} on `{coord}`: {err}"))
    };
    match name {
        "requiresScopes" => RequiresScopesDirective::from_ast(dir)
            .map(|_| ())
            .map_err(map_err),
        "policy" => PolicyDirective::from_ast(dir).map(|_| ()).map_err(map_err),
        "context" => ContextDirective::from_ast(dir).map(|_| ()).map_err(map_err),
        "fromContext" => FromContextDirective::from_ast(dir)
            .map(|_| ())
            .map_err(map_err),
        "cost" => CostDirective::from_ast(dir).map(|_| ()).map_err(map_err),
        "listSize" => ListSizeDirective::from_ast(dir)
            .map(|_| ())
            .map_err(map_err),
        "cacheTag" => CacheTagDirective::from_ast(dir)
            .map(|_| ())
            .map_err(map_err),
        _ => Ok(()),
    }
}
