//! Full GraphQL spec introspection (`__schema`, `__type`, `__typename`, `@deprecated`)
//! backed by `apollo_compiler::introspection`, with visibility filtering for hidden types/fields.

use std::collections::HashSet;

use apollo_compiler::ast;
use apollo_compiler::executable::Operation;
use apollo_compiler::introspection::{check_max_depth, partial_execute};
use apollo_compiler::response::JsonMap as ApolloJsonMap;
use apollo_compiler::schema::{DirectiveList as SchemaDirectiveList, ExtendedType};
use apollo_compiler::validation::Valid;
use apollo_compiler::{ExecutableDocument, Node, Schema};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::types::{HideDirective, ShowDirective};

use super::error_handler::GraphQLErrorItem;

/// Visibility filter excluding hidden types or fields from GraphQL introspection.
#[derive(Debug, Clone, Default)]
pub struct IntrospectionFilter {
    /// Exact type names to hide from `__schema` and `__type`.
    pub hidden_types: HashSet<String>,
    /// Exact `"ParentType.fieldName"` coordinates to hide from `__Type.fields`.
    pub hidden_fields: HashSet<String>,
    /// Exact `(parent_type, field_name, arg_name)` arguments to hide from `__Field.args`.
    pub hidden_arguments: HashSet<(String, String, String)>,
    /// Exact `(input_type, field_name)` input fields to hide from `__Type.inputFields`.
    pub hidden_input_fields: HashSet<(String, String)>,
    /// Active application environment used to evaluate `@hide(env: ...)` and `@show(env: ...)`.
    pub app_env: Option<String>,
}

impl IntrospectionFilter {
    /// Creates an empty [`IntrospectionFilter`] (all schema types/fields visible).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures the active environment name for `@hide` / `@show` evaluation.
    #[must_use]
    pub fn with_app_env(mut self, env: impl Into<String>) -> Self {
        self.app_env = Some(env.into());
        self
    }

    /// Hides a GraphQL type from introspection.
    pub fn hide_type(&mut self, type_name: impl Into<String>) {
        self.hidden_types.insert(type_name.into());
    }

    /// Hides a specific `"TypeName.fieldName"` field from introspection.
    pub fn hide_field(&mut self, type_name: &str, field_name: &str) {
        self.hidden_fields
            .insert(format!("{type_name}.{field_name}"));
    }

    /// Returns `true` if any types or fields are hidden (either explicitly or via `@hide`/`@show`).
    #[must_use]
    pub fn is_active(&self, schema: &Schema) -> bool {
        if !self.hidden_types.is_empty()
            || !self.hidden_fields.is_empty()
            || !self.hidden_arguments.is_empty()
            || !self.hidden_input_fields.is_empty()
        {
            return true;
        }
        has_visibility_directives(schema)
    }

    /// Merges `@feature` visibility exclusions into this [`IntrospectionFilter`].
    #[cfg(feature = "feature-flags")]
    pub fn apply_feature_visibility(&mut self, visibility: &crate::feature_flags::FeatureVisibility) {
        for ty in &visibility.hidden_types {
            self.hidden_types.insert(ty.clone());
        }
        for (ty, field) in &visibility.hidden_fields {
            self.hidden_fields.insert(format!("{ty}.{field}"));
        }
        for coord in &visibility.hidden_arguments {
            self.hidden_arguments.insert(coord.clone());
        }
        for coord in &visibility.hidden_input_fields {
            self.hidden_input_fields.insert(coord.clone());
        }
    }

    /// Produces a filtered [`Valid<Schema>`] with hidden types, fields, input fields,
    /// and enum values removed.
    #[must_use]
    pub fn filter_schema(&self, schema: &Valid<Schema>) -> Valid<Schema> {
        if !self.is_active(schema) {
            return schema.clone();
        }

        let env = self.app_env.as_deref().unwrap_or("local");
        let mut cloned = schema.as_ref().clone();
        let mut removed_types: HashSet<String> = self.hidden_types.clone();

        cloned.types.retain(|name, ty| {
            if self.hidden_types.contains(name.as_str()) {
                return false;
            }
            if !is_schema_element_visible(ty.directives(), env) {
                removed_types.insert(name.as_str().to_owned());
                return false;
            }
            true
        });

        let type_names: Vec<_> = cloned.types.keys().cloned().collect();
        for ty_name in type_names {
            let ty_str = ty_name.as_str().to_owned();
            if let Some(ty) = cloned.types.get_mut(&ty_name) {
                match ty {
                    ExtendedType::Object(node) => {
                        let obj = node.make_mut();
                        obj.fields.retain(|field_name, field| {
                            let coord = format!("{ty_str}.{field_name}");
                            !self.hidden_fields.contains(&coord)
                                && is_ast_element_visible(&field.directives, env)
                                && !removed_types.contains(field.ty.inner_named_type().as_str())
                        });
                        for (field_name, field) in &mut obj.fields {
                            let field_str = field_name.as_str().to_owned();
                            let f = field.make_mut();
                            f.arguments.retain(|arg| {
                                !self.hidden_arguments.contains(&(
                                    ty_str.clone(),
                                    field_str.clone(),
                                    arg.name.as_str().to_owned(),
                                )) && !removed_types.contains(arg.ty.inner_named_type().as_str())
                            });
                        }
                    }
                    ExtendedType::Interface(node) => {
                        let iface = node.make_mut();
                        iface.fields.retain(|field_name, field| {
                            let coord = format!("{ty_str}.{field_name}");
                            !self.hidden_fields.contains(&coord)
                                && is_ast_element_visible(&field.directives, env)
                                && !removed_types.contains(field.ty.inner_named_type().as_str())
                        });
                        for (field_name, field) in &mut iface.fields {
                            let field_str = field_name.as_str().to_owned();
                            let f = field.make_mut();
                            f.arguments.retain(|arg| {
                                !self.hidden_arguments.contains(&(
                                    ty_str.clone(),
                                    field_str.clone(),
                                    arg.name.as_str().to_owned(),
                                )) && !removed_types.contains(arg.ty.inner_named_type().as_str())
                            });
                        }
                    }
                    ExtendedType::Enum(node) => {
                        let enum_ty = node.make_mut();
                        enum_ty
                            .values
                            .retain(|_, val| is_ast_element_visible(&val.directives, env));
                    }
                    ExtendedType::InputObject(node) => {
                        let input = node.make_mut();
                        input.fields.retain(|field_name, field| {
                            !self
                                .hidden_input_fields
                                .contains(&(ty_str.clone(), field_name.as_str().to_owned()))
                                && is_ast_element_visible(&field.directives, env)
                                && !removed_types.contains(field.ty.inner_named_type().as_str())
                        });
                    }
                    ExtendedType::Union(node) => {
                        let u = node.make_mut();
                        u.members
                            .retain(|member| !removed_types.contains(member.name.as_str()));
                    }
                    ExtendedType::Scalar(_) => {}
                }
            }
        }

        Valid::assume_valid(cloned)
    }
}

/// Evaluates `@hide` / `@show` visibility on a slice of AST directives in `app_env`.
///
/// A `@hide` directive with an empty `env` list hides unconditionally (backwards-compatible
/// with schemas declaring `directive @hide on ...` without arguments).
#[must_use]
pub fn is_ast_element_visible(directives: &[Node<ast::Directive>], app_env: &str) -> bool {
    eval_visibility(directives.iter().map(|d| &**d), app_env)
}

/// Evaluates `@hide` / `@show` visibility on a schema `DirectiveList` in `app_env`.
#[must_use]
pub fn is_schema_element_visible(directives: &SchemaDirectiveList, app_env: &str) -> bool {
    eval_visibility(directives.iter().map(|d| &*d.node), app_env)
}

fn eval_visibility<'a>(directives: impl Iterator<Item = &'a ast::Directive>, app_env: &str) -> bool {
    let mut has_show = false;
    let mut show_matched = false;

    for dir in directives {
        match dir.name.as_str() {
            "hide" => {
                let hide = HideDirective::from_directive(dir);
                if hide.env.is_empty() || hide.hides_in(app_env) {
                    return false;
                }
            }
            "show" => {
                has_show = true;
                if ShowDirective::from_directive(dir).shows_in(app_env) {
                    show_matched = true;
                }
            }
            _ => {}
        }
    }

    !has_show || show_matched
}

fn has_visibility_directives(schema: &Schema) -> bool {
    for ty in schema.types.values() {
        if ty.directives().has("hide") || ty.directives().has("show") {
            return true;
        }
        match ty {
            ExtendedType::Object(obj) => {
                if obj
                    .fields
                    .values()
                    .any(|f| f.directives.has("hide") || f.directives.has("show"))
                {
                    return true;
                }
            }
            ExtendedType::Interface(iface) => {
                if iface
                    .fields
                    .values()
                    .any(|f| f.directives.has("hide") || f.directives.has("show"))
                {
                    return true;
                }
            }
            ExtendedType::Enum(enum_ty) => {
                if enum_ty
                    .values
                    .values()
                    .any(|v| v.directives.has("hide") || v.directives.has("show"))
                {
                    return true;
                }
            }
            ExtendedType::InputObject(input) => {
                if input
                    .fields
                    .values()
                    .any(|f| f.directives.has("hide") || f.directives.has("show"))
                {
                    return true;
                }
            }
            ExtendedType::Scalar(_) | ExtendedType::Union(_) => {}
        }
    }
    false
}

/// Result of executing `__schema` / `__type` introspection root fields on an operation.
#[derive(Debug, Clone, Default)]
pub struct IntrospectionPartialResult {
    /// Introspection root fields resolved by `apollo-compiler`, keyed by response key.
    pub fields: JsonMap<String, JsonValue>,
    /// Any request or introspection errors raised during depth checks or execution.
    pub errors: Vec<GraphQLErrorItem>,
    /// `true` when `check_max_depth` or a request-level introspection error aborted the request.
    pub is_request_error: bool,
}

/// Executes `__schema` and `__type` introspection fields for `operation` (if present).
#[must_use]
pub fn execute_introspection(
    schema: &Valid<Schema>,
    doc: &Valid<ExecutableDocument>,
    operation: &Operation,
    apollo_vars: &Valid<ApolloJsonMap>,
    filter: &IntrospectionFilter,
) -> IntrospectionPartialResult {
    let has_schema_introspection = operation
        .root_fields(doc)
        .any(|f| matches!(f.name.as_str(), "__schema" | "__type"));

    if !has_schema_introspection {
        return IntrospectionPartialResult::default();
    }

    if let Err(req_err) = check_max_depth(doc, operation) {
        let gql = req_err.to_graphql_error(&doc.sources);
        let mut extensions = JsonMap::new();
        extensions.insert(
            "category".to_owned(),
            JsonValue::String("graphql".to_owned()),
        );
        return IntrospectionPartialResult {
            fields: JsonMap::new(),
            errors: vec![GraphQLErrorItem {
                message: gql.message,
                locations: gql.locations.into_iter().map(Into::into).collect(),
                path: Vec::new(),
                extensions,
            }],
            is_request_error: true,
        };
    }

    let effective_schema = filter.filter_schema(schema);
    let implementers = effective_schema.implementers_map();

    match partial_execute(&effective_schema, &implementers, doc, operation, apollo_vars) {
        Ok(resp) => {
            let fields = resp
                .data
                .and_then(|d| serde_json::to_value(d).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();

            let errors = resp
                .errors
                .into_iter()
                .map(|err| {
                    let mut extensions = serde_json::to_value(err.extensions)
                        .ok()
                        .and_then(|v| v.as_object().cloned())
                        .unwrap_or_default();
                    extensions
                        .entry("category".to_owned())
                        .or_insert_with(|| JsonValue::String("graphql".to_owned()));
                    let path = err
                        .path
                        .into_iter()
                        .filter_map(|seg| serde_json::to_value(seg).ok())
                        .collect();
                    GraphQLErrorItem {
                        message: err.message,
                        locations: err.locations.into_iter().map(Into::into).collect(),
                        path,
                        extensions,
                    }
                })
                .collect();

            IntrospectionPartialResult {
                fields,
                errors,
                is_request_error: false,
            }
        }
        Err(req_err) => {
            let gql = req_err.to_graphql_error(&doc.sources);
            let mut extensions = JsonMap::new();
            extensions.insert(
                "category".to_owned(),
                JsonValue::String("graphql".to_owned()),
            );
            IntrospectionPartialResult {
                fields: JsonMap::new(),
                errors: vec![GraphQLErrorItem {
                    message: gql.message,
                    locations: gql.locations.into_iter().map(Into::into).collect(),
                    path: Vec::new(),
                    extensions,
                }],
                is_request_error: true,
            }
        }
    }
}
