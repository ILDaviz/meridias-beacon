//! GraphQL specification and Lighthouse-specific schema validation.

use apollo_compiler::Schema;
use apollo_compiler::ast::Directive;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;

use crate::ast::{ASTHelper, DocumentAST};
use crate::directives::arguments::{SanitizeDirective, SanitizeMode};
use crate::error::{MeridiasBeaconError, Result};
use crate::order_by::OrderByManipulator;
use crate::pagination::PaginationType;
use crate::validation::{
    ComplexityDirective, RulesDirective, RulesForArrayDirective, ThrottleDirective,
    ValidatorDirective,
};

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
        crate::select::SelectValidator::new().validate(&valid, locator)?;
        #[cfg(feature = "federation")]
        crate::federation::FederationSchemaValidator::new()
            .validate_with_metadata(&valid, Some(&document.metadata))?;
        Ok(valid)
    }
}

fn validate_root_query(schema: &Schema) -> Result<()> {
    let Some(query_type_name) = schema.root_operation(RootType::Query.to_operation_type()) else {
        return Err(MeridiasBeaconError::definition(
            "Schema must define a root `Query` operation type",
        ));
    };

    match schema.types.get(query_type_name) {
        Some(ExtendedType::Object(_)) => Ok(()),
        _ => Err(MeridiasBeaconError::definition(format!(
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
                    } else if dir.name == "guard" {
                        validate_non_empty_present_string_list(&dir.node, "with", type_name.as_str())?;
                    } else if dir.name == "cacheControl" {
                        validate_cache_control_directive(&dir.node, type_name.as_str())?;
                    } else if dir.name == "node" {
                        validate_non_empty_optional_string(&dir.node, "resolver", type_name.as_str())?;
                        validate_non_empty_optional_string(&dir.node, "model", type_name.as_str())?;
                    } else if dir.name == "feature" {
                        validate_non_empty_required_string(&dir.node, "name", type_name.as_str())?;
                    }
                }

                for (field_name, field) in &obj.fields {
                    let coord = format!("{type_name}.{field_name}");
                    for dir in &field.directives {
                        check_directive_known(schema, locator, dir, &coord)?;
                        validate_field_directive(schema, dir, &field.ty, &coord)?;
                    }

                    #[cfg(feature = "database")]
                    crate::orm::bind::validation::validate_field_bindings(field, None)?;

                    for arg in &field.arguments {
                        let arg_coord = format!("{coord}({}:)", arg.name);
                        for dir in &arg.directives {
                            check_directive_known(schema, locator, dir, &arg_coord)?;
                            validate_arg_or_input_directive(schema, dir, &arg.ty, &arg_coord)?;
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
                    } else if dir.name == "cacheControl" {
                        validate_cache_control_directive(&dir.node, type_name.as_str())?;
                    } else if dir.name == "feature" {
                        validate_non_empty_required_string(&dir.node, "name", type_name.as_str())?;
                    }
                }
                for (field_name, field) in &iface.fields {
                    let coord = format!("{type_name}.{field_name}");
                    for dir in &field.directives {
                        check_directive_known(schema, locator, dir, &coord)?;
                        validate_field_directive(schema, dir, &field.ty, &coord)?;
                    }
                    for arg in &field.arguments {
                        let arg_coord = format!("{coord}({}:)", arg.name);
                        for dir in &arg.directives {
                            check_directive_known(schema, locator, dir, &arg_coord)?;
                            validate_arg_or_input_directive(schema, dir, &arg.ty, &arg_coord)?;
                        }
                    }
                }
            }
            ExtendedType::InputObject(input) => {
                for dir in &input.directives.0 {
                    check_directive_known(schema, locator, &dir.node, type_name.as_str())?;
                    if dir.name == "sanitize" {
                        validate_sanitize_directive(&dir.node, type_name.as_str())?;
                    } else if dir.name == "validator" {
                        validate_validator_directive(&dir.node, type_name.as_str())?;
                    } else if dir.name == "feature" {
                        validate_non_empty_required_string(&dir.node, "name", type_name.as_str())?;
                    }
                }
                for (field_name, field) in &input.fields {
                    let coord = format!("{type_name}.{field_name}");
                    for dir in &field.directives {
                        check_directive_known(schema, locator, dir, &coord)?;
                        validate_arg_or_input_directive(schema, dir, &field.ty, &coord)?;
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
                    } else if dir.name == "feature" {
                        validate_non_empty_required_string(&dir.node, "name", type_name.as_str())?;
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
                    } else if dir.name == "cacheControl" {
                        validate_cache_control_directive(&dir.node, type_name.as_str())?;
                    } else if dir.name == "feature" {
                        validate_non_empty_required_string(&dir.node, "name", type_name.as_str())?;
                    }
                }
            }
            ExtendedType::Enum(e) => {
                for dir in &e.directives.0 {
                    check_directive_known(schema, locator, &dir.node, type_name.as_str())?;
                    if dir.name == "feature" {
                        validate_non_empty_required_string(&dir.node, "name", type_name.as_str())?;
                    }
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
        return Err(MeridiasBeaconError::directive(format!(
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
        "complexity" => validate_complexity_directive(dir, coord),
        "throttle" => validate_throttle_directive(dir, coord),
        "validator" => validate_validator_directive(dir, coord),
        "all" => {
            validate_non_empty_optional_string(dir, "model", coord)?;
            validate_non_empty_string_list(dir, "scopes", coord)?;
            if !ASTHelper::is_list(field_ty) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@all on `{coord}` requires a list return type (e.g. `[Post!]!`)"
                )));
            }
            validate_object_return_type(schema, field_ty, "@all", coord)
        }
        "find" | "first" => {
            validate_non_empty_optional_string(dir, "model", coord)?;
            validate_non_empty_string_list(dir, "scopes", coord)?;
            if ASTHelper::is_list(field_ty) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@{} on `{coord}` cannot return a list type",
                    dir.name
                )));
            }
            validate_object_return_type(schema, field_ty, &format!("@{}", dir.name), coord)
        }
        "count" => validate_count_directive(dir, field_ty, coord),
        "aggregate" => validate_aggregate_directive(dir, field_ty, coord),
        "paginate" => validate_paginate_directive(schema, dir, field_ty, coord),
        "belongsTo" | "hasOne" | "hasOneThrough" | "morphOne" => {
            validate_singular_relation_directive(schema, dir, field_ty, coord, true)
        }
        "morphTo" => validate_singular_relation_directive(schema, dir, field_ty, coord, false),
        "hasMany" | "belongsToMany" | "hasManyThrough" | "morphMany" | "morphToMany"
        | "morphedByMany" => validate_collection_relation_directive(schema, dir, field_ty, coord),
        "with" | "withCount" | "withRelation" => {
            validate_non_empty_required_string(dir, "relation", coord)?;
            validate_non_empty_string_list(dir, "scopes", coord)
        }
        "lazyLoad" => validate_required_non_empty_string_list(dir, "relations", coord),
        "scope" => validate_non_empty_required_string(dir, "name", coord),
        "builder" => validate_non_empty_required_string(dir, "method", coord),
        "withoutGlobalScopes" => validate_non_empty_string_list(dir, "exclude", coord),
        "where" => {
            validate_non_empty_required_string(dir, "key", coord)?;
            validate_where_directive_args(dir, coord)
        }
        "bind" => validate_bind_directive_args(dir, coord),
        "create" | "update" | "upsert" => validate_single_model_mutation_directive(schema, dir, field_ty, coord),
        "createMany" | "updateMany" | "upsertMany" => {
            validate_many_model_mutation_directive(schema, dir, field_ty, coord)
        }
        "delete" => {
            validate_non_empty_optional_string(dir, "model", coord)?;
            validate_non_empty_optional_string(dir, "relation", coord)?;
            validate_object_return_type(schema, field_ty, "@delete", coord)
        }
        "restore" | "forceDelete" => {
            validate_non_empty_optional_string(dir, "model", coord)?;
            validate_object_return_type(schema, field_ty, &format!("@{}", dir.name), coord)
        }
        "softDeletes" | "void" => Ok(()),
        "guard" => validate_non_empty_present_string_list(dir, "with", coord),
        "auth" => validate_non_empty_optional_string(dir, "guard", coord),
        "whereAuth" => {
            validate_non_empty_optional_string(dir, "relation", coord)?;
            validate_non_empty_optional_string(dir, "column", coord)?;
            validate_non_empty_optional_string(dir, "guard", coord)
        }
        "can" => {
            validate_non_empty_required_string(dir, "ability", coord)?;
            validate_non_empty_optional_string(dir, "model", coord)?;
            validate_non_empty_optional_string(dir, "find", coord)
        }
        "canFind" => {
            validate_non_empty_required_string(dir, "ability", coord)?;
            validate_non_empty_optional_string(dir, "find", coord)?;
            validate_non_empty_optional_string(dir, "model", coord)
        }
        "canModel" | "canQuery" | "canResolved" | "canRoot" => {
            validate_non_empty_required_string(dir, "ability", coord)?;
            validate_non_empty_optional_string(dir, "model", coord)
        }
        "cache" => {
            validate_non_negative_optional_int(dir, "maxAge", coord)?;
            validate_non_empty_string_list(dir, "tags", coord)
        }
        "cacheKey" => {
            if ASTHelper::is_list(field_ty) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@cacheKey on `{coord}` cannot be placed on a list field"
                )));
            }
            let named = ASTHelper::unwrap_named_type(field_ty);
            match schema.types.get(named) {
                Some(ExtendedType::Scalar(_)) => Ok(()),
                _ => Err(MeridiasBeaconError::directive(format!(
                    "@cacheKey on `{coord}` must return a scalar type (e.g. `ID!`, `String!`, `Int!`), found `{named}`"
                ))),
            }
        }
        "clearCache" => {
            validate_non_empty_required_string(dir, "type", coord)?;
            validate_non_empty_optional_string(dir, "field", coord)?;
            validate_non_empty_string_list(dir, "tags", coord)?;
            crate::cache::ClearCacheDirective::from_ast(dir).map(|_| ())
        }
        "cacheControl" => validate_cache_control_directive(dir, coord),
        "subscription" => {
            let sub_root = schema
                .root_operation(apollo_compiler::ast::OperationType::Subscription)
                .map_or("Subscription", |n| n.as_str());
            let parent_ty = coord.split('.').next().unwrap_or("");
            if parent_ty != sub_root {
                return Err(MeridiasBeaconError::directive(format!(
                    "@subscription on `{coord}` may only be used on the `{sub_root}` root type"
                )));
            }
            validate_non_empty_optional_string(dir, "class", coord)
        }
        "broadcast" => {
            let mut_root = schema
                .root_operation(apollo_compiler::ast::OperationType::Mutation)
                .map_or("Mutation", |n| n.as_str());
            let parent_ty = coord.split('.').next().unwrap_or("");
            if parent_ty != mut_root {
                return Err(MeridiasBeaconError::directive(format!(
                    "@broadcast on `{coord}` may only be used on the `{mut_root}` root type"
                )));
            }
            validate_non_empty_required_string(dir, "subscription", coord)
        }
        "async" => {
            let mut_root = schema
                .root_operation(apollo_compiler::ast::OperationType::Mutation)
                .map_or("Mutation", |n| n.as_str());
            let parent_ty = coord.split('.').next().unwrap_or("");
            if parent_ty != mut_root {
                return Err(MeridiasBeaconError::directive(format!(
                    "@async on `{coord}` may only be used on the `{mut_root}` root type"
                )));
            }
            validate_non_empty_optional_string(dir, "queue", coord)
        }
        "globalId" => validate_global_id_decode_arg(dir, coord),
        "scoutBuilder" => validate_non_empty_required_string(dir, "method", coord),
        "feature" => validate_non_empty_required_string(dir, "name", coord),
        "tracing" => Ok(()),
        _ => Ok(()),
    }
}

fn validate_arg_or_input_directive(
    schema: &Schema,
    dir: &Directive,
    ty: &apollo_compiler::ast::Type,
    coord: &str,
) -> Result<()> {
    match dir.name.as_str() {
        "rename" => validate_non_empty_required_string(dir, "attribute", coord),
        "eq" | "neq" | "whereBetween" | "whereNotBetween" | "whereJsonContains" => {
            validate_non_empty_optional_string(dir, "key", coord)
        }
        "in" | "notIn" => {
            validate_non_empty_optional_string(dir, "key", coord)?;
            if !ASTHelper::is_list(ty) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@{} on `{coord}` requires a list type",
                    dir.name
                )));
            }
            Ok(())
        }
        "like" => {
            validate_non_empty_optional_string(dir, "key", coord)?;
            validate_non_empty_optional_string(dir, "template", coord)
        }
        "where" => {
            validate_non_empty_optional_string(dir, "key", coord)?;
            validate_where_directive_args(dir, coord)
        }
        "whereNull" | "whereNotNull" => {
            validate_non_empty_optional_string(dir, "key", coord)?;
            if ASTHelper::is_list(ty) || ASTHelper::unwrap_named_type(ty) != "Boolean" {
                return Err(MeridiasBeaconError::directive(format!(
                    "@{} on `{coord}` requires a Boolean type",
                    dir.name
                )));
            }
            Ok(())
        }
        "limit" => {
            if ASTHelper::is_list(ty) || ASTHelper::unwrap_named_type(ty) != "Int" {
                return Err(MeridiasBeaconError::directive(format!(
                    "@limit on `{coord}` requires an Int type"
                )));
            }
            Ok(())
        }
        "scope" => validate_non_empty_optional_string(dir, "name", coord),
        "builder" => validate_non_empty_required_string(dir, "method", coord),
        "bind" => validate_bind_directive_args(dir, coord),
        "create" | "update" | "upsert" | "delete" => {
            validate_non_empty_optional_string(dir, "model", coord)?;
            validate_non_empty_optional_string(dir, "relation", coord)
        }
        "createMany" | "updateMany" | "upsertMany" => {
            validate_non_empty_optional_string(dir, "model", coord)?;
            validate_non_empty_optional_string(dir, "relation", coord)?;
            if !ASTHelper::is_list(ty) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@{} on `{coord}` requires a list input type",
                    dir.name
                )));
            }
            Ok(())
        }
        "trashed" => {
            if ASTHelper::is_list(ty) || ASTHelper::unwrap_named_type(ty) != "Trashed" {
                return Err(MeridiasBeaconError::directive(format!(
                    "@trashed on `{coord}` requires the `Trashed` enum type"
                )));
            }
            Ok(())
        }
        "whereConditions" => validate_where_conditions_directive(schema, dir, coord, false),
        "whereHasConditions" | "whereDoesntHaveConditions" => {
            validate_where_conditions_directive(schema, dir, coord, true)
        }
        "orderBy" => validate_order_by_directive(schema, dir, coord),
        "upload" => validate_non_empty_optional_string(dir, "disk", coord),
        "sanitize" => validate_sanitize_directive(dir, coord),
        "rules" => {
            validate_non_empty_optional_string(dir, "attribute", coord)?;
            let parsed = RulesDirective::from_ast(dir)?;
            if parsed.apply.is_empty() || parsed.apply.iter().any(|r| r.trim().is_empty()) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@rules(apply) on `{coord}` must contain at least one non-empty rule"
                )));
            }
            Ok(())
        }
        "rulesForArray" => {
            if !ASTHelper::is_list(ty) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@rulesForArray on `{coord}` requires a list type"
                )));
            }
            validate_non_empty_optional_string(dir, "attribute", coord)?;
            let parsed = RulesForArrayDirective::from_ast(dir)?;
            if parsed.apply.is_empty() || parsed.apply.iter().any(|r| r.trim().is_empty()) {
                return Err(MeridiasBeaconError::directive(format!(
                    "@rulesForArray(apply) on `{coord}` must contain at least one non-empty rule"
                )));
            }
            Ok(())
        }
        "globalId" => validate_global_id_decode_arg(dir, coord),
        "search" => validate_non_empty_optional_string(dir, "within", coord),
        "scoutBuilder" => validate_non_empty_required_string(dir, "method", coord),
        "feature" => validate_non_empty_required_string(dir, "name", coord),
        _ => Ok(()),
    }
}

fn validate_global_id_decode_arg(dir: &Directive, coord: &str) -> Result<()> {
    if let Some(raw) = ASTHelper::directive_arg_string(dir, "decode") {
        let upper = raw.trim().to_ascii_uppercase();
        if !matches!(upper.as_str(), "ID" | "TYPE" | "ARRAY") {
            return Err(MeridiasBeaconError::directive(format!(
                "Invalid @globalId(decode: \"{raw}\") on `{coord}`: expected `\"ID\"`, `\"TYPE\"`, or `\"ARRAY\"`"
            )));
        }
    }
    Ok(())
}

fn validate_count_directive(
    dir: &Directive,
    field_ty: &apollo_compiler::ast::Type,
    coord: &str,
) -> Result<()> {
    validate_non_empty_optional_string(dir, "model", coord)?;
    validate_non_empty_optional_string(dir, "relation", coord)?;
    validate_non_empty_string_list(dir, "scopes", coord)?;
    if ASTHelper::is_list(field_ty) {
        return Err(MeridiasBeaconError::directive(format!(
            "@count on `{coord}` cannot return a list type"
        )));
    }
    let has_target = ASTHelper::directive_arg_string(dir, "model").is_some()
        || ASTHelper::directive_arg_string(dir, "relation").is_some();
    if !has_target {
        return Err(MeridiasBeaconError::directive(format!(
            "@count on `{coord}` requires a `model` or `relation` argument"
        )));
    }
    Ok(())
}

fn validate_aggregate_directive(
    dir: &Directive,
    field_ty: &apollo_compiler::ast::Type,
    coord: &str,
) -> Result<()> {
    validate_non_empty_optional_string(dir, "model", coord)?;
    validate_non_empty_optional_string(dir, "relation", coord)?;
    validate_non_empty_required_string(dir, "column", coord)?;
    validate_non_empty_string_list(dir, "scopes", coord)?;
    if ASTHelper::is_list(field_ty) {
        return Err(MeridiasBeaconError::directive(format!(
            "@aggregate on `{coord}` cannot return a list type"
        )));
    }
    let has_target = ASTHelper::directive_arg_string(dir, "model").is_some()
        || ASTHelper::directive_arg_string(dir, "relation").is_some();
    if !has_target {
        return Err(MeridiasBeaconError::directive(format!(
            "@aggregate on `{coord}` requires a `model` or `relation` argument"
        )));
    }
    let fn_val = dir.specified_argument_by_name("function").and_then(|v| match v.as_ref() {
        apollo_compiler::ast::Value::Enum(name) => Some(name.as_str().to_owned()),
        apollo_compiler::ast::Value::String(s) => Some(s.to_string()),
        _ => None,
    });
    match fn_val.as_deref().map(str::to_ascii_uppercase).as_deref() {
        Some("COUNT" | "SUM" | "AVG" | "MIN" | "MAX") => Ok(()),
        Some(other) => Err(MeridiasBeaconError::directive(format!(
            "@aggregate(function) on `{coord}` has unsupported function `{other}`"
        ))),
        None => Err(MeridiasBeaconError::directive(format!(
            "@aggregate on `{coord}` requires a `function` argument"
        ))),
    }
}

fn validate_bind_directive_args(dir: &Directive, coord: &str) -> Result<()> {
    validate_non_empty_optional_string(dir, "model", coord)?;
    validate_non_empty_optional_string(dir, "find", coord)?;
    if let Some(col_name) = ASTHelper::directive_arg_string(dir, "column") {
        let mut chars = col_name.chars();
        let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err(MeridiasBeaconError::directive(format!(
                "@bind argument `column` on `{coord}` has invalid SQL identifier `{col_name}`"
            )));
        }
    }
    Ok(())
}

fn validate_where_directive_args(dir: &Directive, coord: &str) -> Result<()> {
    if let Some(op) = ASTHelper::directive_arg_string(dir, "operator") {
        let normalized = op.trim().to_ascii_lowercase();
        if !matches!(
            normalized.as_str(),
            "=" | "==" | "!=" | "<>" | ">" | ">=" | "<" | "<=" | "like" | "ilike" | "not like" | "not_like" | "in" | "not in" | "not_in"
        ) {
            return Err(MeridiasBeaconError::directive(format!(
                "Unsupported @where operator `{op}` on `{coord}`"
            )));
        }
    }
    if let Some(clause) = ASTHelper::directive_arg_string(dir, "clause") {
        let normalized = clause.trim().to_ascii_lowercase();
        if !matches!(
            normalized.as_str(),
            "where"
                | "orwhere"
                | "wherenull"
                | "wherenotnull"
                | "wherejsoncontains"
                | "wherein"
                | "wherenotin"
                | "wherebetween"
                | "wherenotbetween"
        ) {
            return Err(MeridiasBeaconError::directive(format!(
                "Unsupported @where clause `{clause}` on `{coord}`"
            )));
        }
    }
    Ok(())
}

fn validate_non_empty_present_string_list(
    dir: &Directive,
    arg_name: &str,
    coord: &str,
) -> Result<()> {
    validate_non_empty_string_list(dir, arg_name, coord)?;
    if let Some(val) = dir.specified_argument_by_name(arg_name)
        && let Some(items) = val.as_list()
        && items.is_empty()
    {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} argument `{arg_name}` on `{coord}` cannot be empty",
            dir.name
        )));
    }
    Ok(())
}

fn validate_non_empty_string_list(dir: &Directive, arg_name: &str, coord: &str) -> Result<()> {
    let Some(val) = dir.specified_argument_by_name(arg_name) else {
        return Ok(());
    };
    let Some(items) = val.as_list() else {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} argument `{arg_name}` on `{coord}` must be a list of strings",
            dir.name
        )));
    };
    for item in items {
        if item.as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(MeridiasBeaconError::directive(format!(
                "@{} argument `{arg_name}` entries on `{coord}` cannot be empty",
                dir.name
            )));
        }
    }
    Ok(())
}

fn validate_required_non_empty_string_list(
    dir: &Directive,
    arg_name: &str,
    coord: &str,
) -> Result<()> {
    let Some(val) = dir.specified_argument_by_name(arg_name) else {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} on `{coord}` requires a non-empty `{arg_name}` list",
            dir.name
        )));
    };
    let Some(items) = val.as_list() else {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} argument `{arg_name}` on `{coord}` must be a list of strings",
            dir.name
        )));
    };
    if items.is_empty() {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} argument `{arg_name}` on `{coord}` cannot be empty",
            dir.name
        )));
    }
    for item in items {
        if item.as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(MeridiasBeaconError::directive(format!(
                "@{} argument `{arg_name}` entries on `{coord}` cannot be empty",
                dir.name
            )));
        }
    }
    Ok(())
}

fn validate_paginate_directive(
    schema: &Schema,
    dir: &Directive,
    field_ty: &apollo_compiler::ast::Type,
    coord: &str,
) -> Result<()> {
    validate_non_empty_optional_string(dir, "model", coord)?;
    validate_non_empty_optional_string(dir, "builder", coord)?;
    validate_non_empty_optional_string(dir, "edgeType", coord)?;
    validate_non_empty_string_list(dir, "scopes", coord)?;
    validate_pagination_args_on_directive(dir, coord)?;
    validate_paginated_or_list_object_return_type(
        schema,
        field_ty,
        true,
        "@paginate",
        coord,
    )
}

fn validate_singular_relation_directive(
    schema: &Schema,
    dir: &Directive,
    field_ty: &apollo_compiler::ast::Type,
    coord: &str,
    allow_scopes: bool,
) -> Result<()> {
    validate_non_empty_optional_string(dir, "relation", coord)?;
    if allow_scopes {
        validate_non_empty_string_list(dir, "scopes", coord)?;
    }
    if ASTHelper::is_list(field_ty) {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} on `{coord}` cannot return a list type",
            dir.name
        )));
    }
    validate_object_return_type(schema, field_ty, &format!("@{}", dir.name), coord)
}

fn validate_collection_relation_directive(
    schema: &Schema,
    dir: &Directive,
    field_ty: &apollo_compiler::ast::Type,
    coord: &str,
) -> Result<()> {
    validate_non_empty_optional_string(dir, "relation", coord)?;
    validate_non_empty_optional_string(dir, "edgeType", coord)?;
    validate_non_empty_string_list(dir, "scopes", coord)?;
    let has_pagination_type = validate_pagination_args_on_directive(dir, coord)?;
    validate_paginated_or_list_object_return_type(
        schema,
        field_ty,
        has_pagination_type,
        &format!("@{}", dir.name),
        coord,
    )
}

fn validate_pagination_args_on_directive(dir: &Directive, coord: &str) -> Result<bool> {
    let mut has_type = false;
    if let Some(ty_val) = dir.specified_argument_by_name("type") {
        has_type = true;
        let raw = match ty_val.as_ref() {
            apollo_compiler::ast::Value::Enum(name) => Some(name.as_str().to_owned()),
            apollo_compiler::ast::Value::String(s) => Some(s.to_string()),
            apollo_compiler::ast::Value::Null => {
                has_type = false;
                None
            }
            _ => {
                return Err(MeridiasBeaconError::directive(format!(
                    "@{} `type` argument on `{coord}` must be a PaginationType",
                    dir.name
                )));
            }
        };
        if let Some(name) = raw {
            PaginationType::from_graphql_name(&name)?;
        }
    }

    let mut default_count = None;
    let mut max_count = None;
    for (arg_name, min_val) in [("defaultCount", 0_i64), ("maxCount", 1_i64)] {
        if let Some(val) = dir.specified_argument_by_name(arg_name) {
            match val.as_ref() {
                apollo_compiler::ast::Value::Int(i) => {
                    let parsed = i.as_str().parse::<i64>().map_err(|err| {
                        MeridiasBeaconError::directive(format!(
                            "Invalid `{arg_name}` integer on `@{}` ({coord}): {err}",
                            dir.name
                        ))
                    })?;
                    if parsed < min_val {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@{} `{arg_name}` on `{coord}` must be >= {min_val}",
                            dir.name
                        )));
                    }
                    if arg_name == "defaultCount" {
                        default_count = Some(parsed);
                    } else {
                        max_count = Some(parsed);
                    }
                }
                apollo_compiler::ast::Value::Null => {}
                other => {
                    return Err(MeridiasBeaconError::directive(format!(
                        "@{} `{arg_name}` on `{coord}` expects an Int, got {other:?}",
                        dir.name
                    )));
                }
            }
        }
    }

    if let (Some(def), Some(max)) = (default_count, max_count)
        && def > max
    {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} `defaultCount` ({def}) on `{coord}` cannot exceed `maxCount` ({max})",
            dir.name
        )));
    }

    if let Some(au_val) = dir.specified_argument_by_name("allowUnlimited") {
        let allow_unlimited = match au_val.as_ref() {
            apollo_compiler::ast::Value::Boolean(b) => Some(*b),
            apollo_compiler::ast::Value::Null => None,
            other => {
                return Err(MeridiasBeaconError::directive(format!(
                    "@{} `allowUnlimited` on `{coord}` expects a Boolean, got {other:?}",
                    dir.name
                )));
            }
        };
        if allow_unlimited == Some(true)
            && let Some(max) = max_count
        {
            return Err(MeridiasBeaconError::directive(format!(
                "Can not allow unlimited results on `{coord}` when the maximum count is {max}. Set either `allowUnlimited: false` or `maxCount: null`."
            )));
        }
    }

    if let Some(cm_val) = dir.specified_argument_by_name("cursorMode") {
        let raw = match cm_val.as_ref() {
            apollo_compiler::ast::Value::Enum(name) => Some(name.as_str().to_owned()),
            apollo_compiler::ast::Value::String(s) => Some(s.to_string()),
            apollo_compiler::ast::Value::Null => None,
            _ => {
                return Err(MeridiasBeaconError::directive(format!(
                    "@{} `cursorMode` argument on `{coord}` must be a CursorMode (OFFSET or KEYSET)",
                    dir.name
                )));
            }
        };
        if let Some(name) = raw {
            crate::pagination::CursorMode::from_graphql_name(&name)?;
        }
    }

    Ok(has_type)
}

fn validate_paginated_or_list_object_return_type(
    schema: &Schema,
    field_ty: &apollo_compiler::ast::Type,
    allow_paginated_wrapper: bool,
    directive_label: &str,
    coord: &str,
) -> Result<()> {
    if ASTHelper::is_list(field_ty) {
        return validate_object_return_type(schema, field_ty, directive_label, coord);
    }

    if allow_paginated_wrapper {
        let named = ASTHelper::unwrap_named_type(field_ty);
        if (named.ends_with("Paginator")
            || named.ends_with("SimplePaginator")
            || named.ends_with("Connection"))
            && matches!(schema.types.get(named), Some(ExtendedType::Object(_)))
        {
            return Ok(());
        }
    }

    Err(MeridiasBeaconError::directive(format!(
        "{directive_label} on `{coord}` requires a list of object types"
    )))
}

fn validate_complexity_directive(dir: &Directive, coord: &str) -> Result<()> {
    validate_non_empty_optional_string(dir, "resolver", coord)?;
    ComplexityDirective::from_ast(dir)?;
    Ok(())
}

fn validate_throttle_directive(dir: &Directive, coord: &str) -> Result<()> {
    validate_non_empty_optional_string(dir, "name", coord)?;
    ThrottleDirective::from_ast(dir)?;
    Ok(())
}

fn validate_validator_directive(dir: &Directive, coord: &str) -> Result<()> {
    validate_non_empty_optional_string(dir, "class", coord)?;
    ValidatorDirective::from_ast(dir)?;
    Ok(())
}

fn validate_sanitize_directive(dir: &Directive, coord: &str) -> Result<()> {
    let parsed = SanitizeDirective::from_directive(dir);
    if let SanitizeMode::Custom(other) = parsed.mode {
        return Err(MeridiasBeaconError::directive(format!(
            "Unsupported @sanitize mode `{other}` on `{coord}`"
        )));
    }
    Ok(())
}

fn validate_single_model_mutation_directive(
    schema: &Schema,
    dir: &Directive,
    field_ty: &apollo_compiler::ast::Type,
    coord: &str,
) -> Result<()> {
    validate_non_empty_optional_string(dir, "model", coord)?;
    validate_non_empty_optional_string(dir, "relation", coord)?;
    if ASTHelper::is_list(field_ty) {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} on `{coord}` cannot return a list type (use @{}Many for lists)",
            dir.name, dir.name
        )));
    }
    validate_object_return_type(schema, field_ty, &format!("@{}", dir.name), coord)
}

fn validate_many_model_mutation_directive(
    schema: &Schema,
    dir: &Directive,
    field_ty: &apollo_compiler::ast::Type,
    coord: &str,
) -> Result<()> {
    validate_non_empty_optional_string(dir, "model", coord)?;
    validate_non_empty_optional_string(dir, "relation", coord)?;
    if !ASTHelper::is_list(field_ty) {
        return Err(MeridiasBeaconError::directive(format!(
            "@{} on `{coord}` requires a list return type",
            dir.name
        )));
    }
    validate_object_return_type(schema, field_ty, &format!("@{}", dir.name), coord)
}

fn validate_column_allowlist_and_enum(
    schema: &Schema,
    dir_label: &str,
    columns: Option<&Vec<String>>,
    columns_specified: bool,
    columns_enum: Option<&str>,
    coord: &str,
) -> Result<()> {
    if columns_specified && columns_enum.is_some() {
        return Err(MeridiasBeaconError::directive(format!(
            "{dir_label} on `{coord}` cannot specify both `columns` and `columnsEnum`"
        )));
    }
    if let Some(cols) = columns
        && (cols.is_empty() || cols.iter().any(|c| c.trim().is_empty()))
    {
        return Err(MeridiasBeaconError::directive(format!(
            "{dir_label} `columns` on `{coord}` must contain at least one non-empty column name"
        )));
    }
    if let Some(enum_name) = columns_enum {
        if enum_name.trim().is_empty() {
            return Err(MeridiasBeaconError::directive(format!(
                "{dir_label} `columnsEnum` on `{coord}` cannot be empty"
            )));
        }
        if !matches!(schema.types.get(enum_name), Some(ExtendedType::Enum(_))) {
            return Err(MeridiasBeaconError::directive(format!(
                "{dir_label} on `{coord}` references unknown enum `{enum_name}` in `columnsEnum`"
            )));
        }
    }
    Ok(())
}

fn validate_where_conditions_directive(
    schema: &Schema,
    dir: &Directive,
    coord: &str,
    allow_relation: bool,
) -> Result<()> {
    validate_non_empty_optional_string(dir, "handler", coord)?;
    if allow_relation {
        validate_non_empty_optional_string(dir, "relation", coord)?;
    }

    let columns_specified = dir
        .specified_argument_by_name("columns")
        .is_some_and(|v| !v.is_null());
    let columns = if columns_specified {
        validate_non_empty_string_list(dir, "columns", coord)?;
        ASTHelper::directive_arg_string_list(dir, "columns")
    } else {
        None
    };
    let columns_enum = ASTHelper::directive_arg_string(dir, "columnsEnum");

    validate_column_allowlist_and_enum(
        schema,
        &format!("@{}", dir.name),
        columns.as_ref(),
        columns_specified,
        columns_enum.as_deref(),
        coord,
    )
}

fn validate_order_by_directive(schema: &Schema, dir: &Directive, coord: &str) -> Result<()> {
    let config = OrderByManipulator::parse_directive_config(dir)?;
    let columns_specified = dir
        .specified_argument_by_name("columns")
        .is_some_and(|v| !v.is_null());
    if columns_specified {
        validate_non_empty_string_list(dir, "columns", coord)?;
    }
    validate_column_allowlist_and_enum(
        schema,
        "@orderBy",
        config.columns.as_ref(),
        columns_specified,
        config.columns_enum.as_deref(),
        coord,
    )?;

    for rel in &config.relations {
        if rel.relation.trim().is_empty() {
            return Err(MeridiasBeaconError::directive(format!(
                "@orderBy `relations` entry on `{coord}` requires a non-empty `relation` name"
            )));
        }
        validate_column_allowlist_and_enum(
            schema,
            &format!("@orderBy(relation: \"{}\")", rel.relation),
            rel.columns.as_ref(),
            rel.columns.is_some(),
            rel.columns_enum.as_deref(),
            coord,
        )?;
    }
    Ok(())
}

fn validate_cache_control_directive(dir: &Directive, coord: &str) -> Result<()> {
    validate_non_negative_optional_int(dir, "maxAge", coord)
}

fn validate_non_negative_optional_int(
    dir: &Directive,
    arg_name: &str,
    coord: &str,
) -> Result<()> {
    let Some(val) = dir.specified_argument_by_name(arg_name) else {
        return Ok(());
    };
    match val.as_ref() {
        apollo_compiler::ast::Value::Int(i) => {
            let parsed = i.as_str().parse::<i64>().map_err(|err| {
                MeridiasBeaconError::directive(format!(
                    "Invalid `{arg_name}` integer on `@{}` ({coord}): {err}",
                    dir.name
                ))
            })?;
            if parsed < 0 {
                return Err(MeridiasBeaconError::directive(format!(
                    "@{} `{arg_name}` on `{coord}` must be >= 0",
                    dir.name
                )));
            }
            Ok(())
        }
        apollo_compiler::ast::Value::Null => Ok(()),
        other => Err(MeridiasBeaconError::directive(format!(
            "@{} `{arg_name}` on `{coord}` expects an Int, got {other:?}",
            dir.name
        ))),
    }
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
        _ => Err(MeridiasBeaconError::directive(format!(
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
        _ => Err(MeridiasBeaconError::directive(format!(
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
        return Err(MeridiasBeaconError::directive(format!(
            "@{} argument `{arg_name}` on `{coord}` cannot be empty",
            dir.name
        )));
    }
    Ok(())
}
