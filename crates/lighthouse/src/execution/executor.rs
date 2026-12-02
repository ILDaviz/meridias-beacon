//! Spec-compliant async GraphQL query & mutation executor supporting variables,
//! fragments, `@include`/`@skip`, introspection, middleware chains, `@mock`, and batched queries.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use apollo_compiler::ast::{DirectiveList, NamedType, OperationType};
use apollo_compiler::executable::{Field, Selection, SelectionSet};
use apollo_compiler::request::coerce_variable_values;
use apollo_compiler::response::JsonMap as ApolloJsonMap;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use apollo_compiler::{ExecutableDocument, Schema};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::contracts::{FieldMiddleware, FieldValue, NextField};
use crate::directives::mock::MockDirective;
use crate::error::{LighthouseError, Result};
use crate::events::{
    BuildExtensionsResponse, EndExecution, ManipulateResult, StartExecution, dispatch,
    with_event_bus,
};

use super::arguments::{ArgumentSet, ArgumentSetFactory, ast_value_to_json};
use super::context::{GraphQLContext, UserGraphQLContext};
use super::error_handler::{ErrorPool, GraphQLErrorItem, GraphQLLocation};
use super::introspection::execute_introspection;
use super::response::{BatchResponse, ExtensionsResponse, GraphQLResponse, SingleResponse};
use super::schema::{ArgumentMap, ExecutableSchema, ResolveInfo, directive_string_arg};
use super::value::{Resolved, ResolvedValue};

#[cfg(feature = "database")]
use super::schema::directive_string_list_arg;
#[cfg(feature = "database")]
use crate::orm::ModelFilter;

/// Boxed future used for recursive selection-set execution.
type BoxExecFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Normalized single GraphQL execution request payload.
#[derive(Debug, Clone, Default)]
pub struct ExecutionRequest {
    /// Executable GraphQL query or mutation document string.
    pub query: String,
    /// Optional operation name when the document defines multiple operations.
    pub operation_name: Option<String>,
    /// Optional raw variable values JSON map.
    pub variables: Option<JsonMap<String, JsonValue>>,
}

impl ExecutionRequest {
    /// Creates an [`ExecutionRequest`] for a query string.
    #[must_use]
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            operation_name: None,
            variables: None,
        }
    }

    /// Sets the `operationName` to execute.
    #[must_use]
    pub fn with_operation_name(mut self, name: impl Into<String>) -> Self {
        self.operation_name = Some(name.into());
        self
    }

    /// Sets the `variables` JSON map.
    #[must_use]
    pub fn with_variables(mut self, variables: JsonMap<String, JsonValue>) -> Self {
        self.variables = Some(variables);
        self
    }
}

/// Executes a GraphQL query against an [`ExecutableSchema`] using a default [`UserGraphQLContext`].
pub async fn execute_query(
    schema: &ExecutableSchema,
    query: &str,
    operation_name: Option<&str>,
    variables: Option<JsonMap<String, JsonValue>>,
    debug: bool,
) -> GraphQLResponse {
    let request = ExecutionRequest {
        query: query.to_owned(),
        operation_name: operation_name.map(str::to_owned),
        variables,
    };
    execute_query_with_context(schema, &request, Arc::new(UserGraphQLContext::new()), debug).await
}

/// Executes a single GraphQL query or mutation with an explicit [`GraphQLContext`].
pub async fn execute_query_with_context(
    schema: &ExecutableSchema,
    request: &ExecutionRequest,
    context: Arc<dyn GraphQLContext>,
    debug: bool,
) -> SingleResponse {
    let bus = schema.events().clone();
    with_event_bus(bus, async move {
        execute_inner(schema, request, context, debug).await
    })
    .await
}

/// Executes a batch of GraphQL operations sequentially with a shared [`GraphQLContext`].
pub async fn execute_batch(
    schema: &ExecutableSchema,
    requests: &[ExecutionRequest],
    context: Arc<dyn GraphQLContext>,
    debug: bool,
) -> BatchResponse {
    let mut responses = Vec::with_capacity(requests.len());
    for req in requests {
        responses.push(execute_query_with_context(schema, req, Arc::clone(&context), debug).await);
    }
    BatchResponse::new(responses)
}

async fn execute_inner(
    schema: &ExecutableSchema,
    request: &ExecutionRequest,
    context: Arc<dyn GraphQLContext>,
    debug: bool,
) -> SingleResponse {
    let doc = match ExecutableDocument::parse_and_validate(
        schema.schema(),
        &request.query,
        "query.graphql",
    ) {
        Ok(valid) => valid,
        Err(with_errs) => {
            let errors = with_errs
                .errors
                .iter()
                .map(|diag| {
                    let gql = diag.to_json();
                    let mut extensions = JsonMap::new();
                    extensions.insert(
                        "category".to_owned(),
                        JsonValue::String("graphql".to_owned()),
                    );
                    GraphQLErrorItem {
                        message: gql.message,
                        locations: gql.locations.into_iter().map(Into::into).collect(),
                        path: Vec::new(),
                        extensions,
                    }
                })
                .collect();
            return GraphQLResponse::from_errors(errors);
        }
    };

    let operation = match doc.operations.get(request.operation_name.as_deref()) {
        Ok(op) => op,
        Err(req_err) => {
            let gql = req_err.to_graphql_error(&doc.sources);
            let mut extensions = JsonMap::new();
            extensions.insert(
                "category".to_owned(),
                JsonValue::String("graphql".to_owned()),
            );
            return GraphQLResponse::from_errors(vec![GraphQLErrorItem {
                message: gql.message,
                locations: gql.locations.into_iter().map(Into::into).collect(),
                path: Vec::new(),
                extensions,
            }]);
        }
    };

    if matches!(operation.operation_type, OperationType::Subscription) {
        let pool = ErrorPool::new();
        pool.record(
            &LighthouseError::Execution(
                "Subscription operations cannot be executed via execute_query".to_owned(),
            ),
            Vec::new(),
            Vec::new(),
            schema.error_handlers(),
            debug,
        );
        return GraphQLResponse::from_errors(pool.take_all());
    }

    let raw_vars_json = JsonValue::Object(request.variables.clone().unwrap_or_default());
    let apollo_vars_in: ApolloJsonMap = match serde_json::from_value(raw_vars_json) {
        Ok(v) => v,
        Err(err) => {
            let pool = ErrorPool::new();
            pool.record(
                &LighthouseError::Json(err),
                Vec::new(),
                Vec::new(),
                schema.error_handlers(),
                debug,
            );
            return GraphQLResponse::from_errors(pool.take_all());
        }
    };

    let coerced_vars = match coerce_variable_values(schema.schema(), operation, &apollo_vars_in) {
        Ok(vars) => vars,
        Err(req_err) => {
            let gql = req_err.to_graphql_error(&doc.sources);
            let mut extensions = JsonMap::new();
            extensions.insert(
                "category".to_owned(),
                JsonValue::String("graphql".to_owned()),
            );
            return GraphQLResponse::from_errors(vec![GraphQLErrorItem {
                message: gql.message,
                locations: gql.locations.into_iter().map(Into::into).collect(),
                path: Vec::new(),
                extensions,
            }]);
        }
    };

    let coerced_vars_json: JsonMap<String, JsonValue> =
        serde_json::to_value(coerced_vars.as_ref())
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();

    let op_type_str = match operation.operation_type {
        OperationType::Query => "query",
        OperationType::Mutation => "mutation",
        OperationType::Subscription => "subscription",
    };

    let _ = dispatch(StartExecution {
        operation_name: operation.name.as_ref().map(|n| n.as_str().to_owned()),
        operation_type: op_type_str.to_owned(),
        query: request.query.clone(),
    })
    .await;

    let intro = execute_introspection(
        schema.schema(),
        &doc,
        operation,
        &coerced_vars,
        schema.introspection_filter(),
    );
    if intro.is_request_error {
        let _ = dispatch(EndExecution { has_errors: true }).await;
        return GraphQLResponse::from_errors(intro.errors);
    }

    let root_value = ResolvedValue::Map(BTreeMap::new());
    let error_pool = ErrorPool::new();
    for err in intro.errors {
        error_pool.push_raw(err);
    }

    let data = execute_selection_set(
        schema,
        &doc,
        &operation.selection_set,
        &root_value,
        &coerced_vars_json,
        &intro.fields,
        &context,
        Vec::new(),
        &error_pool,
        debug,
    )
    .await;

    let errors = error_pool.take_all();
    let has_errors = !errors.is_empty();

    let extensions_resp = ExtensionsResponse::new();
    let _ = dispatch(BuildExtensionsResponse {
        extension_keys: extensions_resp.extensions.keys().cloned().collect(),
    })
    .await;

    let mut response = SingleResponse {
        data: Some(data),
        errors,
        extensions: JsonMap::new(),
    };
    extensions_resp.apply_to(&mut response);

    let _ = dispatch(ManipulateResult { has_errors }).await;
    let _ = dispatch(EndExecution { has_errors }).await;

    response
}

#[allow(clippy::too_many_arguments)]
fn execute_selection_set<'a>(
    schema: &'a ExecutableSchema,
    doc: &'a Valid<ExecutableDocument>,
    selection_set: &'a SelectionSet,
    parent: &'a ResolvedValue,
    variables: &'a JsonMap<String, JsonValue>,
    introspection_root_fields: &'a JsonMap<String, JsonValue>,
    context: &'a Arc<dyn GraphQLContext>,
    path: Vec<JsonValue>,
    error_pool: &'a ErrorPool,
    debug: bool,
) -> BoxExecFuture<'a, JsonValue> {
    Box::pin(async move {
        let runtime_type = parent_type_name(parent, &selection_set.ty);
        let mut fields = Vec::new();
        collect_fields(
            schema.schema(),
            doc,
            selection_set,
            runtime_type,
            variables,
            &mut fields,
        );

        let mut map = JsonMap::new();
        for field in fields {
            let response_key = field.response_key().as_str().to_owned();
            let mut field_path = path.clone();
            field_path.push(JsonValue::String(response_key.clone()));

            if path.is_empty() && matches!(field.name.as_str(), "__schema" | "__type") {
                if let Some(val) = introspection_root_fields.get(&response_key) {
                    map.insert(response_key, val.clone());
                } else {
                    map.insert(response_key, JsonValue::Null);
                }
                continue;
            }

            if field.name == "__typename" {
                map.insert(response_key, JsonValue::String(runtime_type.to_owned()));
                continue;
            }

            let locations = field_location(doc, field);
            let resolved = match resolve_field_with_middleware(
                schema,
                &selection_set.ty,
                field,
                parent,
                variables,
                context,
                &field_path,
            )
            .await
            {
                Ok(val) => val,
                Err(err) => {
                    error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
                    map.insert(response_key, JsonValue::Null);
                    continue;
                }
            };

            let completed = complete_value(
                schema,
                doc,
                field,
                &resolved,
                variables,
                context,
                field_path,
                error_pool,
                debug,
            )
            .await;
            map.insert(response_key, completed);
        }

        JsonValue::Object(map)
    })
}

#[allow(clippy::too_many_arguments)]
fn complete_value<'a>(
    schema: &'a ExecutableSchema,
    doc: &'a Valid<ExecutableDocument>,
    field: &'a Field,
    value: &'a ResolvedValue,
    variables: &'a JsonMap<String, JsonValue>,
    context: &'a Arc<dyn GraphQLContext>,
    path: Vec<JsonValue>,
    error_pool: &'a ErrorPool,
    debug: bool,
) -> BoxExecFuture<'a, JsonValue> {
    Box::pin(async move {
        match value {
            ResolvedValue::Null => JsonValue::Null,
            ResolvedValue::Scalar(v) => v.clone(),
            ResolvedValue::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let mut item_path = path.clone();
                    item_path.push(JsonValue::from(idx));
                    let completed = complete_value(
                        schema,
                        doc,
                        field,
                        item,
                        variables,
                        context,
                        item_path,
                        error_pool,
                        debug,
                    )
                    .await;
                    out.push(completed);
                }
                JsonValue::Array(out)
            }
            ResolvedValue::Map(_) | ResolvedValue::Object(_) => {
                if field.selection_set.selections.is_empty() {
                    value.into_scalar_json()
                } else {
                    let empty_intro = JsonMap::new();
                    execute_selection_set(
                        schema,
                        doc,
                        &field.selection_set,
                        value,
                        variables,
                        &empty_intro,
                        context,
                        path,
                        error_pool,
                        debug,
                    )
                    .await
                }
            }
        }
    })
}

async fn resolve_field_with_middleware(
    schema: &ExecutableSchema,
    parent_type: &NamedType,
    field: &Field,
    parent: &ResolvedValue,
    variables: &JsonMap<String, JsonValue>,
    context: &Arc<dyn GraphQLContext>,
    path: &[JsonValue],
) -> Result<ResolvedValue> {
    let argument_set = build_renamed_argument_set(schema.schema(), field, variables)?;
    let args = argument_set.to_value_map();

    let mut middlewares: Vec<Arc<dyn FieldMiddleware>> = schema.field_middlewares().to_vec();
    for dir in &field.definition.directives {
        middlewares.extend(
            schema
                .directive_middlewares(dir.name.as_str())
                .iter()
                .cloned(),
        );
    }

    if middlewares.is_empty() {
        return resolve_terminal_field(
            schema,
            parent_type,
            field,
            parent,
            argument_set,
            args,
            variables,
            context,
            path,
        )
        .await
        .resolve()
        .await;
    }

    let mut field_value = FieldValue::new(
        parent.clone(),
        parent_type.as_str(),
        field.name.as_str(),
        args,
    )
    .with_context(Arc::new(Arc::clone(context)));

    if let Some(first_dir) = field.definition.directives.first() {
        field_value = field_value.with_directive(first_dir.as_ref().clone());
    }

    let info_template = ResolveInfo {
        parent_type: parent_type.to_string(),
        field_name: field.name.to_string(),
        return_type: field.ty().to_string(),
        path: path.to_vec(),
        selection_fields: field
            .selection_set
            .fields()
            .map(|f| f.name.as_str().to_owned())
            .collect(),
        variable_values: variables.clone(),
        argument_set,
        args: field_value.args.clone(),
        context: Arc::clone(context),
    };

    run_middleware_chain(
        &middlewares,
        field_value,
        schema,
        parent_type,
        field,
        info_template,
    )
    .await
}

fn run_middleware_chain<'a>(
    middlewares: &'a [Arc<dyn FieldMiddleware>],
    field_value: FieldValue,
    schema: &'a ExecutableSchema,
    parent_type: &'a NamedType,
    field: &'a Field,
    mut info_template: ResolveInfo,
) -> BoxExecFuture<'a, Result<ResolvedValue>> {
    Box::pin(async move {
        if let Some((first, rest)) = middlewares.split_first() {
            let next = NextField::new(move |fv| {
                run_middleware_chain(rest, fv, schema, parent_type, field, info_template)
            });
            first.handle_field(field_value, next).await
        } else {
            info_template.args = field_value.args.clone();
            resolve_terminal_field(
                schema,
                parent_type,
                field,
                &field_value.root,
                info_template.argument_set.clone(),
                field_value.args,
                &info_template.variable_values,
                &info_template.context,
                &info_template.path,
            )
            .await
            .resolve()
            .await
        }
    })
}

#[allow(clippy::too_many_arguments)]
async fn resolve_terminal_field(
    schema: &ExecutableSchema,
    parent_type: &NamedType,
    field: &Field,
    parent: &ResolvedValue,
    argument_set: ArgumentSet,
    args: ArgumentMap,
    variables: &JsonMap<String, JsonValue>,
    context: &Arc<dyn GraphQLContext>,
    path: &[JsonValue],
) -> Resolved {
    // 1. `@mock` directive takes precedence when present (testing support)
    if let Some(mock_dir) = field.definition.directives.get("mock") {
        let key = MockDirective::extract_key(mock_dir);
        let fv = FieldValue::new(
            parent.clone(),
            parent_type.as_str(),
            field.name.as_str(),
            args,
        )
        .with_directive(mock_dir.as_ref().clone())
        .with_context(Arc::new(Arc::clone(context)));
        return Resolved::sync(schema.mocks().invoke(&key, fv).await);
    }

    let make_info = |args_map: ArgumentMap| ResolveInfo {
        parent_type: parent_type.to_string(),
        field_name: field.name.to_string(),
        return_type: field.ty().to_string(),
        path: path.to_vec(),
        selection_fields: field
            .selection_set
            .fields()
            .map(|f| f.name.as_str().to_owned())
            .collect(),
        variable_values: variables.clone(),
        argument_set: argument_set.clone(),
        args: args_map,
        context: Arc::clone(context),
    };

    // 2. Explicit `@field(resolver: "...")` directive
    if let Some(field_dir) = field.definition.directives.get("field")
        && let Some(resolver_name) = directive_string_arg(field_dir, "resolver")
    {
        let Some(resolver) = schema.find_resolver(parent_type.as_str(), &resolver_name) else {
            return Resolved::sync(Err(LighthouseError::directive(format!(
                "Resolver `{resolver_name}` referenced by @field on `{}.{}` is not registered",
                parent_type, field.name
            ))));
        };
        let info = make_info(args);
        return Resolved::sync(resolver(parent.clone(), info).await);
    }

    // 3. `@all` ORM directive
    if let Some(all_dir) = field.definition.directives.get("all") {
        return Resolved::sync(resolve_all_directive(schema, field, all_dir, &args).await);
    }

    // 4. Registered custom resolver by coordinate (`Type.field`) or field name
    if let Some(resolver) = schema.find_resolver(parent_type.as_str(), field.name.as_str()) {
        let info = make_info(args);
        return Resolved::sync(resolver(parent.clone(), info).await);
    }

    // 5. Default property resolution on parent with strict exact name matching
    //    (unless overridden explicitly with `@rename(attribute: "...")`).
    let rust_attr = field
        .definition
        .directives
        .get("rename")
        .and_then(|dir| directive_string_arg(dir, "attribute"))
        .unwrap_or_else(|| field.name.as_str().to_owned());

    let res = match parent {
        ResolvedValue::Object(obj) => match obj.resolve_field(&rust_attr) {
            Ok(Some(val)) => Ok(val),
            Ok(None) => Err(LighthouseError::Execution(format!(
                "Field `{rust_attr}` does not exist on Rust object `{}` (exact match required; use @rename to map differing names)",
                obj.type_name()
            ))),
            Err(err) => Err(err),
        },
        ResolvedValue::Map(map) => Ok(map.get(&rust_attr).cloned().unwrap_or(ResolvedValue::Null)),
        _ => Ok(ResolvedValue::Null),
    };
    Resolved::sync(res)
}

#[cfg(feature = "database")]
async fn resolve_all_directive(
    schema: &ExecutableSchema,
    field: &Field,
    all_dir: &apollo_compiler::ast::Directive,
    args: &ArgumentMap,
) -> Result<ResolvedValue> {
    let model_name = directive_string_arg(all_dir, "model")
        .unwrap_or_else(|| field.ty().inner_named_type().as_str().to_owned());
    let scopes = directive_string_list_arg(all_dir, "scopes");

    let model = schema.models().get(&model_name).ok_or_else(|| {
        LighthouseError::definition(format!(
            "Model `{model_name}` referenced by @all on field `{}` is not registered",
            field.name
        ))
    })?;

    let filters = build_eq_filters(field, args);
    let rows = model.fetch_all(&filters, &scopes).await?;
    Ok(ResolvedValue::List(
        rows.into_iter().map(ResolvedValue::Object).collect(),
    ))
}

#[cfg(not(feature = "database"))]
async fn resolve_all_directive(
    _schema: &ExecutableSchema,
    field: &Field,
    _all_dir: &apollo_compiler::ast::Directive,
    _args: &ArgumentMap,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@all on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

#[cfg(feature = "database")]
fn build_eq_filters(field: &Field, args: &ArgumentMap) -> Vec<ModelFilter> {
    let mut filters = Vec::new();
    for arg_def in &field.definition.arguments {
        let arg_name = arg_def.name.as_str();
        let effective_key = arg_def
            .directives
            .get("rename")
            .and_then(|dir| directive_string_arg(dir, "attribute"))
            .unwrap_or_else(|| arg_name.to_owned());

        let Some(val) = args.get(&effective_key) else {
            continue;
        };

        if let Some(eq_dir) = arg_def.directives.get("eq") {
            let column = directive_string_arg(eq_dir, "key").unwrap_or(effective_key);
            filters.push(ModelFilter::Eq {
                column,
                value: val.clone(),
            });
        }
    }
    filters
}

fn build_renamed_argument_set(
    schema: &Schema,
    field: &Field,
    variables: &JsonMap<String, JsonValue>,
) -> Result<ArgumentSet> {
    let mut set = ArgumentSetFactory::from_field(schema, field, variables)?;
    let renames: Vec<(String, String)> = field
        .definition
        .arguments
        .iter()
        .filter_map(|arg_def| {
            let dir = arg_def.directives.get("rename")?;
            let target = directive_string_arg(dir, "attribute")?;
            Some((arg_def.name.as_str().to_owned(), target))
        })
        .collect();

    for (from, to) in renames {
        set.rename(&from, to);
    }
    Ok(set)
}

fn collect_fields<'doc>(
    schema: &Schema,
    doc: &'doc Valid<ExecutableDocument>,
    selection_set: &'doc SelectionSet,
    runtime_type: &str,
    variables: &JsonMap<String, JsonValue>,
    out: &mut Vec<&'doc apollo_compiler::Node<Field>>,
) {
    for selection in &selection_set.selections {
        match selection {
            Selection::Field(field) => {
                if should_include(&field.directives, variables) {
                    out.push(field);
                }
            }
            Selection::InlineFragment(inline) => {
                if !should_include(&inline.directives, variables) {
                    continue;
                }
                if inline
                    .type_condition
                    .as_ref()
                    .is_none_or(|cond| type_matches_condition(schema, runtime_type, cond.as_str()))
                {
                    collect_fields(
                        schema,
                        doc,
                        &inline.selection_set,
                        runtime_type,
                        variables,
                        out,
                    );
                }
            }
            Selection::FragmentSpread(spread) => {
                if !should_include(&spread.directives, variables) {
                    continue;
                }
                if let Some(frag) = doc.fragments.get(&spread.fragment_name)
                    && type_matches_condition(schema, runtime_type, frag.selection_set.ty.as_str())
                {
                    collect_fields(
                        schema,
                        doc,
                        &frag.selection_set,
                        runtime_type,
                        variables,
                        out,
                    );
                }
            }
        }
    }
}

fn should_include(directives: &DirectiveList, variables: &JsonMap<String, JsonValue>) -> bool {
    if let Some(skip) = directives.get("skip")
        && directive_bool_arg(skip, "if", variables) == Some(true)
    {
        return false;
    }
    if let Some(include) = directives.get("include")
        && directive_bool_arg(include, "if", variables) == Some(false)
    {
        return false;
    }
    true
}

fn directive_bool_arg(
    dir: &apollo_compiler::ast::Directive,
    arg_name: &str,
    variables: &JsonMap<String, JsonValue>,
) -> Option<bool> {
    let val = dir.specified_argument_by_name(arg_name)?;
    ast_value_to_json(val, variables)?.as_bool()
}

fn type_matches_condition(schema: &Schema, runtime_type: &str, condition: &str) -> bool {
    if runtime_type == condition {
        return true;
    }
    if let Some(ExtendedType::Object(obj)) = schema.types.get(runtime_type)
        && obj
            .implements_interfaces
            .iter()
            .any(|iface| iface.name.as_str() == condition)
    {
        return true;
    }
    if let Some(ExtendedType::Union(union_ty)) = schema.types.get(condition)
        && union_ty
            .members
            .iter()
            .any(|member| member.name.as_str() == runtime_type)
    {
        return true;
    }
    false
}

fn parent_type_name<'a>(parent: &'a ResolvedValue, fallback: &'a str) -> &'a str {
    match parent {
        ResolvedValue::Object(obj) => obj.type_name(),
        ResolvedValue::Map(map) => match map.get("__typename") {
            Some(ResolvedValue::Scalar(JsonValue::String(s))) => s.as_str(),
            _ => fallback,
        },
        _ => fallback,
    }
}

fn field_location(doc: &ExecutableDocument, field: &Field) -> Vec<GraphQLLocation> {
    field
        .name
        .location()
        .and_then(|span| span.line_column(&doc.sources))
        .map(GraphQLLocation::from)
        .into_iter()
        .collect()
}
