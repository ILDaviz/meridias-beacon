//! Spec-compliant async GraphQL query & mutation executor supporting variables,
//! fragments, `@include`/`@skip`, introspection, middleware chains, `@mock`, batched queries,
//! custom scalars, enums, argument directives, `@method`, `@event`, `@interface`/`@union`,
//! `@namespace`/`@namespaced`, `@hide`/`@show`, `@deprecated` tracking, and `ClientDirective`.

use std::any::Any;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use apollo_compiler::ast::{DirectiveList, NamedType, OperationType, Type as AstType};
use apollo_compiler::executable::{Field, Selection, SelectionSet};
use apollo_compiler::request::coerce_variable_values;
use apollo_compiler::response::JsonMap as ApolloJsonMap;
use apollo_compiler::schema::ExtendedType;
use apollo_compiler::validation::Valid;
use apollo_compiler::{ExecutableDocument, Schema};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::cache_control::CacheControl;
use crate::directives::arguments::{ArgPipelineContext, apply_arg_directives};
use crate::directives::contracts::{FieldMiddleware, FieldValue, NextField};
use crate::directives::mock::MockDirective;
use crate::directives::types::{
    ClientDirectiveLocation, DeprecatedDirective, DeprecatedKind, DeprecatedUsage, EventDirective,
    InterfaceDirective, MethodDirective, NamespaceDirective, NamespacedDirective, UnionDirective,
    extract_client_directives,
};
#[cfg(feature = "tracing")]
use crate::error::ClientSafe;
use crate::error::{LighthouseError, Result};
use crate::events::{
    BuildExtensionsResponse, EndExecution, ManipulateResult, StartExecution, dispatch,
    with_event_bus,
};
use crate::scalars::UploadedFile;
use crate::validation::{QueryValidationContext, ThrottleContext, ThrottleDirective};

use super::arguments::{Argument, ArgumentSet, ArgumentSetFactory, ArgumentType, ast_value_to_json};
use super::auth_cache::{
    apply_cache_control_for_cached_selection, apply_field_cache_control, apply_type_cache_control,
    enforce_can_resolved, enforce_pre_resolution_auth, invalidate_clear_cache,
    prepare_field_cache, resolve_auth_directive, store_cached_field,
};
use super::context::{GraphQLContext, UserGraphQLContext};
use super::error_handler::{ErrorPool, GraphQLErrorItem, GraphQLLocation};
use super::introspection::{
    execute_introspection, is_ast_element_visible, is_schema_element_visible,
};
use super::response::{
    BatchResponse, ExtensionsResponse, GraphQLExecutionResult, GraphQLResponse, SingleResponse,
};
use super::schema::{
    ArgumentMap, ExecutableSchema, FieldResolverFn, QueryAuthContext, ResolveInfo,
    directive_string_arg,
};
use super::value::{Resolved, ResolvedValue};

#[cfg(feature = "database")]
use super::schema::{directive_bool_arg, directive_enum_or_string_arg};
#[cfg(feature = "database")]
use crate::orm::{
    AggregateFunction, BatchLoaderRegistry, ErasedModel, ExistenceAction, ModelBinding,
    ModifyModelExistenceDirective, ResolveNested, TransactionalMutations, resolve_bindings,
};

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
    execute_query_stream_with_context(schema, request, context, debug)
        .await
        .into_single()
}

/// Executes a GraphQL operation with an explicit [`GraphQLContext`], preserving
/// Incremental Delivery (`@defer`) streams when active.
pub async fn execute_query_stream_with_context(
    schema: &ExecutableSchema,
    request: &ExecutionRequest,
    context: Arc<dyn GraphQLContext>,
    debug: bool,
) -> GraphQLExecutionResult {
    let bus = schema.events().clone();
    with_event_bus(bus, async move {
        execute_inner_with_options(schema, request, context, debug, None).await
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

pub(super) async fn execute_inner_with_options(
    schema: &ExecutableSchema,
    request: &ExecutionRequest,
    context: Arc<dyn GraphQLContext>,
    debug: bool,
    broadcast_root: Option<&JsonValue>,
) -> GraphQLExecutionResult {
    let trace = super::phase11::OperationTraceHandle::start(schema, context.as_ref());

    let parse_start = trace.elapsed_ns();
    let doc = match schema.query_cache().get_or_parse_document(
        schema.schema(),
        schema.schema_fingerprint(),
        &request.query,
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
            return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(errors));
        }
    };
    trace.record_parsing(parse_start, trace.elapsed_ns().saturating_sub(parse_start));

    let operation = match doc.operations.get(request.operation_name.as_deref()) {
        Ok(op) => op,
        Err(req_err) => {
            let gql = req_err.to_graphql_error(&doc.sources);
            let mut extensions = JsonMap::new();
            extensions.insert(
                "category".to_owned(),
                JsonValue::String("graphql".to_owned()),
            );
            return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(vec![
                GraphQLErrorItem {
                    message: gql.message,
                    locations: gql.locations.into_iter().map(Into::into).collect(),
                    path: Vec::new(),
                    extensions,
                },
            ]));
        }
    };

    #[cfg(not(feature = "subscriptions"))]
    if matches!(operation.operation_type, OperationType::Subscription) {
        let _ = broadcast_root;
        let pool = ErrorPool::new();
        pool.record(
            &LighthouseError::directive(
                "GraphQL subscriptions require the `subscriptions` feature on `lighthouse`",
            ),
            Vec::new(),
            Vec::new(),
            schema.error_handlers(),
            debug,
        );
        return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(pool.take_all()));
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
            return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(pool.take_all()));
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
            return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(vec![
                GraphQLErrorItem {
                    message: gql.message,
                    locations: gql.locations.into_iter().map(Into::into).collect(),
                    path: Vec::new(),
                    extensions,
                },
            ]));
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

    let val_start = trace.elapsed_ns();
    let query_ctx = QueryValidationContext::new(schema.schema(), &doc)
        .with_operation_name(request.operation_name.as_deref())
        .with_variables(&coerced_vars_json)
        .with_complexity_resolvers(schema.complexity_resolvers());
    if let Err(err) = schema.validation_rules_provider().validate(&query_ctx) {
        trace.record_validation(val_start, trace.elapsed_ns().saturating_sub(val_start));
        let pool = ErrorPool::new();
        pool.record(&err, Vec::new(), Vec::new(), schema.error_handlers(), debug);
        let _ = dispatch(EndExecution { has_errors: true }).await;
        return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(pool.take_all()));
    }
    trace.record_validation(val_start, trace.elapsed_ns().saturating_sub(val_start));

    #[cfg(feature = "subscriptions")]
    if matches!(operation.operation_type, OperationType::Subscription) && broadcast_root.is_none() {
        let response = super::phase10::execute_subscription_handshake(
            schema,
            &doc,
            operation,
            &request.query,
            request.operation_name.as_deref(),
            &coerced_vars_json,
            &context,
            debug,
        )
        .await;
        let has_errors = !response.errors.is_empty();
        let _ = dispatch(ManipulateResult { has_errors }).await;
        let _ = dispatch(EndExecution { has_errors }).await;
        return GraphQLExecutionResult::Single(response);
    }

    #[cfg(feature = "feature-flags")]
    let intro_filter_storage = match super::phase11::effective_introspection_filter(
        schema,
        &doc,
        operation,
        &context,
    )
    .await
    {
        Ok(f) => f,
        Err(err) => {
            let pool = ErrorPool::new();
            pool.record(&err, Vec::new(), Vec::new(), schema.error_handlers(), debug);
            let _ = dispatch(EndExecution { has_errors: true }).await;
            return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(pool.take_all()));
        }
    };
    #[cfg(feature = "feature-flags")]
    let intro_filter = &intro_filter_storage;
    #[cfg(not(feature = "feature-flags"))]
    let intro_filter = schema.introspection_filter();

    let intro = execute_introspection(
        schema.schema(),
        &doc,
        operation,
        &coerced_vars,
        intro_filter,
    );
    if intro.is_request_error {
        let _ = dispatch(EndExecution { has_errors: true }).await;
        return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(intro.errors));
    }

    let root_value = ResolvedValue::Map(BTreeMap::new());
    let error_pool = ErrorPool::new();
    for err in intro.errors {
        error_pool.push_raw(err);
    }

    #[cfg(feature = "database")]
    let batch_registry = schema
        .effective_batchload_relations()
        .then(BatchLoaderRegistry::new);

    let cache_control = CacheControl::new();
    let active_cache_control =
        matches!(operation.operation_type, OperationType::Query).then_some(&cache_control);

    #[cfg(feature = "defer")]
    let mut deferred_tasks = Vec::new();

    let exec_fut = execute_selection_set(
        schema,
        &doc,
        &operation.selection_set,
        &root_value,
        &coerced_vars_json,
        &intro.fields,
        &context,
        Vec::new(),
        &error_pool,
        active_cache_control,
        None,
        #[cfg(feature = "database")]
        batch_registry.as_ref(),
        #[cfg(feature = "defer")]
        Some(&mut deferred_tasks),
        broadcast_root,
        Some(&trace),
        debug,
    );

    #[cfg(feature = "tracing")]
    let data = {
        let op_span = crate::tracing::operation_span(
            op_type_str,
            operation.name.as_ref().map(|n| n.as_str()),
            Some(schema.schema_fingerprint()),
        );
        ::tracing::Instrument::instrument(exec_fut, op_span).await
    };
    #[cfg(not(feature = "tracing"))]
    let data = exec_fut.await;

    let errors = error_pool.take_all();
    let has_errors = !errors.is_empty();
    if has_errors && cache_control.max_age().is_some() {
        cache_control.add_max_age(0);
    }
    let cache_control_header = active_cache_control.and_then(CacheControl::to_header_value);

    let extensions_resp = ExtensionsResponse::new();
    let _ = dispatch(BuildExtensionsResponse {
        extension_keys: extensions_resp.extensions.keys().cloned().collect(),
    })
    .await;

    let mut response = SingleResponse {
        data: Some(data),
        errors,
        extensions: JsonMap::new(),
        cache_control_header,
    };
    extensions_resp.apply_to(&mut response);

    #[cfg(feature = "tracing")]
    if let Err(err) = trace.finish_into_extensions(
        context.request_headers(),
        &mut response.extensions,
        op_type_str,
        operation.name.as_ref().map(|n| n.as_str()),
    ) {
        let pool = ErrorPool::new();
        pool.record(&err, Vec::new(), Vec::new(), schema.error_handlers(), debug);
        response.errors.extend(pool.take_all());
    }

    let _ = dispatch(ManipulateResult { has_errors }).await;
    let _ = dispatch(EndExecution { has_errors }).await;

    #[cfg(feature = "defer")]
    if !deferred_tasks.is_empty() {
        let mut defer = crate::defer::Defer::new();
        for task in deferred_tasks {
            defer.schedule_task(task);
        }
        return GraphQLExecutionResult::Deferred {
            initial: response,
            defer,
        };
    }

    GraphQLExecutionResult::Single(response)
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
    cache_control: Option<&'a CacheControl>,
    parent_max_age: Option<u64>,
    #[cfg(feature = "database")] batch_registry: Option<&'a BatchLoaderRegistry>,
    #[cfg(feature = "defer")] mut deferred_tasks: Option<&'a mut Vec<crate::defer::DeferredTask>>,
    broadcast_root: Option<&'a JsonValue>,
    trace: Option<&'a super::phase11::OperationTraceHandle>,
    debug: bool,
) -> BoxExecFuture<'a, JsonValue> {
    Box::pin(async move {
        let runtime_type = match resolve_runtime_type(schema, &selection_set.ty, parent).await {
            Ok(ty) => ty,
            Err(err) => {
                error_pool.record(&err, path, Vec::new(), schema.error_handlers(), debug);
                return JsonValue::Null;
            }
        };

        let type_max_age = apply_type_cache_control(
            schema,
            selection_set.ty.as_str(),
            &runtime_type,
            cache_control,
            parent_max_age,
        );

        #[cfg(not(feature = "defer"))]
        if let Err(err) = super::phase10::check_selection_set_defer_disabled(doc, selection_set, variables)
        {
            error_pool.record(&err, path, Vec::new(), schema.error_handlers(), debug);
            return JsonValue::Null;
        }

        #[cfg(feature = "defer")]
        let fields = if deferred_tasks.is_some() {
            let mut eager_fields = Vec::new();
            let mut deferred_specs = Vec::new();
            if let Err(err) = super::phase10::collect_fields_with_defer(
                schema.schema(),
                doc,
                selection_set,
                &runtime_type,
                variables,
                &mut eager_fields,
                &mut deferred_specs,
            ) {
                error_pool.record(&err, path, Vec::new(), schema.error_handlers(), debug);
                return JsonValue::Null;
            }
            if !deferred_specs.is_empty()
                && let Some(tasks_out) = deferred_tasks.as_deref_mut()
            {
                super::phase10::schedule_deferred_specs(
                    schema,
                    doc,
                    parent,
                    &runtime_type,
                    variables,
                    context,
                    &path,
                    deferred_specs,
                    debug,
                    tasks_out,
                );
            }
            eager_fields
        } else {
            let mut raw = Vec::new();
            collect_fields(
                schema.schema(),
                doc,
                selection_set,
                &runtime_type,
                variables,
                &mut raw,
            );
            raw.into_iter().cloned().collect()
        };

        #[cfg(not(feature = "defer"))]
        let fields = {
            let mut raw = Vec::new();
            collect_fields(
                schema.schema(),
                doc,
                selection_set,
                &runtime_type,
                variables,
                &mut raw,
            );
            raw
        };

        let mut map = JsonMap::new();
        for field in &fields {
            execute_single_field_into_map(
                schema,
                doc,
                &selection_set.ty,
                &runtime_type,
                field,
                parent,
                variables,
                introspection_root_fields,
                context,
                &path,
                error_pool,
                cache_control,
                type_max_age,
                #[cfg(feature = "database")]
                batch_registry,
                #[cfg(feature = "defer")]
                deferred_tasks.as_deref_mut(),
                broadcast_root,
                trace,
                debug,
                &mut map,
            )
            .await;
        }

        JsonValue::Object(map)
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_single_field_into_map(
    schema: &ExecutableSchema,
    doc: &Valid<ExecutableDocument>,
    parent_selection_ty: &NamedType,
    runtime_type: &str,
    field: &Field,
    parent: &ResolvedValue,
    variables: &JsonMap<String, JsonValue>,
    introspection_root_fields: &JsonMap<String, JsonValue>,
    context: &Arc<dyn GraphQLContext>,
    path: &[JsonValue],
    error_pool: &ErrorPool,
    cache_control: Option<&CacheControl>,
    type_max_age: Option<u64>,
    #[cfg(feature = "database")] batch_registry: Option<&BatchLoaderRegistry>,
    #[cfg(feature = "defer")] deferred_tasks: Option<&mut Vec<crate::defer::DeferredTask>>,
    broadcast_root: Option<&JsonValue>,
    trace: Option<&super::phase11::OperationTraceHandle>,
    debug: bool,
    map: &mut JsonMap<String, JsonValue>,
) {
    let response_key = field.response_key().as_str().to_owned();
    let mut field_path = path.to_vec();
    field_path.push(JsonValue::String(response_key.clone()));

    if path.is_empty() && matches!(field.name.as_str(), "__schema" | "__type") {
        if let Some(val) = introspection_root_fields.get(&response_key) {
            map.insert(response_key, val.clone());
        } else {
            map.insert(response_key, JsonValue::Null);
        }
        return;
    }

    if field.name == "__typename" {
        map.insert(response_key, JsonValue::String(runtime_type.to_owned()));
        return;
    }

    let locations = field_location(doc, field);

    if !is_field_visible(schema, field) {
        let err = LighthouseError::Execution(format!(
            "Field `{parent_selection_ty}.{}` is hidden in environment `{}`",
            field.name,
            schema.app_env()
        ));
        error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
        map.insert(response_key, JsonValue::Null);
        return;
    }

    if let Err(err) =
        super::phase11::enforce_field_feature_flags(schema, runtime_type, field, context).await
    {
        error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
        map.insert(response_key, JsonValue::Null);
        return;
    }

    record_field_deprecation(schema, parent_selection_ty.as_str(), field);

    let field_max_age =
        match apply_field_cache_control(schema, runtime_type, field, cache_control, type_max_age) {
            Ok(v) => v,
            Err(err) => {
                error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
                map.insert(response_key, JsonValue::Null);
                return;
            }
        };

    let argument_set =
        match prepare_field_arguments(schema, runtime_type, field, variables, context.as_ref()).await
        {
            Ok(s) => s,
            Err(err) => {
                error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
                map.insert(response_key, JsonValue::Null);
                return;
            }
        };
    let args = argument_set.to_value_map();

    if let Err(err) =
        check_throttle_and_validation(schema, runtime_type, field, &argument_set, &args, context.as_ref())
            .await
    {
        error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
        map.insert(response_key, JsonValue::Null);
        return;
    }

    let pre_auth = match enforce_pre_resolution_auth(
        schema,
        runtime_type,
        field,
        parent,
        &args,
        context.as_ref(),
    )
    .await
    {
        Ok(auth) => auth,
        Err(err) => {
            error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
            map.insert(response_key, JsonValue::Null);
            return;
        }
    };

    let prepared_cache = match prepare_field_cache(
        schema,
        runtime_type,
        field,
        parent,
        &args,
        pre_auth.auth_user.as_ref(),
        context.as_ref(),
    ) {
        Ok(c) => c,
        Err(err) => {
            error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
            map.insert(response_key, JsonValue::Null);
            return;
        }
    };

    if let Some(ref cache_entry) = prepared_cache {
        match schema.query_cache().get::<JsonValue>(&cache_entry.key).await {
            Ok(Some(cached_json)) => {
                if !field.selection_set.selections.is_empty() {
                    apply_cache_control_for_cached_selection(
                        schema,
                        doc,
                        &field.selection_set,
                        &cached_json,
                        variables,
                        cache_control,
                        field_max_age,
                    );
                }
                map.insert(response_key, cached_json);
                return;
            }
            Ok(None) => {}
            Err(err) => {
                error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
                map.insert(response_key, JsonValue::Null);
                return;
            }
        }
    }

    let resolve_fut = execute_resolved_field_pipeline(
        schema,
        parent_selection_ty,
        runtime_type,
        field,
        parent,
        variables,
        argument_set,
        args,
        pre_auth.query_auth,
        pre_auth.auth_user.as_ref(),
        context,
        &field_path,
        #[cfg(feature = "database")]
        batch_registry,
        broadcast_root,
    );

    #[cfg(feature = "tracing")]
    let resolved_res = {
        let mut _span_guard = trace.and_then(|t| t.start_field_span(schema, runtime_type, field, &field_path));
        let otel_field_span = crate::tracing::field_span(
            runtime_type,
            field.name.as_str(),
            &field.ty().to_string(),
        );
        let out = ::tracing::Instrument::instrument(resolve_fut, otel_field_span.clone()).await;
        if let Err(ref err) = out {
            crate::tracing::record_span_error(
                &otel_field_span,
                err.get_category(),
                &err.to_string(),
            );
            if let Some(g) = _span_guard.take() {
                g.finish_with_error(err.to_string());
            }
        } else if let Some(g) = _span_guard.take() {
            g.finish();
        }
        out
    };
    #[cfg(not(feature = "tracing"))]
    let resolved_res = {
        let _ = trace;
        resolve_fut.await
    };

    let resolved = match resolved_res {
        Ok(val) => val,
        Err(err) => {
            error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
            map.insert(response_key, JsonValue::Null);
            return;
        }
    };

    #[cfg(feature = "database")]
    let resolved = match super::batching::apply_eager_load_directives(
        schema,
        field,
        resolved,
        batch_registry,
    )
    .await
    {
        Ok(val) => val,
        Err(err) => {
            error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
            map.insert(response_key, JsonValue::Null);
            return;
        }
    };

    #[cfg(not(feature = "database"))]
    if !field.definition.directives.has("mock")
        && let Some(eager_dir) = field.definition.directives.iter().find(|d| {
            matches!(
                d.name.as_str(),
                "with" | "withCount" | "withRelation" | "lazyLoad"
            )
        })
    {
        let err = LighthouseError::directive(format!(
            "@{} on field `{}` requires the `database` feature on `lighthouse`",
            eager_dir.name, field.name
        ));
        error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
        map.insert(response_key, JsonValue::Null);
        return;
    }

    #[cfg(feature = "database")]
    if let Some(reg) = batch_registry
        && !field.selection_set.selections.is_empty()
        && let Err(err) = super::batching::prime_selection_cohorts_for_value(
            schema,
            doc,
            &field.selection_set,
            &resolved,
            variables,
            context,
            reg,
        )
        .await
    {
        error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
        map.insert(response_key, JsonValue::Null);
        return;
    }

    let err_before = error_pool.len();
    let completed = complete_value(
        schema,
        doc,
        runtime_type,
        field,
        &resolved,
        variables,
        context,
        field_path.clone(),
        error_pool,
        cache_control,
        field_max_age,
        #[cfg(feature = "database")]
        batch_registry,
        #[cfg(feature = "defer")]
        deferred_tasks,
        broadcast_root,
        trace,
        debug,
    )
    .await;

    if let Some(ref cache_entry) = prepared_cache
        && error_pool.len() == err_before
        && let Err(err) = store_cached_field(
            schema,
            runtime_type,
            field,
            cache_entry,
            &resolved,
            &completed,
        )
        .await
    {
        error_pool.record(&err, field_path, locations, schema.error_handlers(), debug);
        map.insert(response_key, JsonValue::Null);
        return;
    }

    map.insert(response_key, completed);
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_resolved_field_pipeline(
    schema: &ExecutableSchema,
    parent_selection_ty: &NamedType,
    runtime_type: &str,
    field: &Field,
    parent: &ResolvedValue,
    variables: &JsonMap<String, JsonValue>,
    argument_set: ArgumentSet,
    args: ArgumentMap,
    query_auth: QueryAuthContext,
    pre_auth_user: Option<&crate::auth::AuthenticatedUser>,
    context: &Arc<dyn GraphQLContext>,
    field_path: &[JsonValue],
    #[cfg(feature = "database")] batch_registry: Option<&BatchLoaderRegistry>,
    broadcast_root: Option<&JsonValue>,
) -> Result<ResolvedValue> {
    if field.definition.directives.has("async") {
        #[cfg(feature = "async-mutations")]
        if let Some(dispatched) = super::phase10::maybe_dispatch_async_mutation(
            schema,
            runtime_type,
            field,
            parent,
            &args,
            context.as_ref(),
        )
        .await?
        {
            return Ok(dispatched);
        }
        #[cfg(not(feature = "async-mutations"))]
        if !field.definition.directives.has("mock") {
            return Err(LighthouseError::directive(format!(
                "@async on field `{}` requires the `async-mutations` feature on `lighthouse`",
                field.name
            )));
        }
    }

    let resolved = resolve_field_with_middleware(
        schema,
        parent_selection_ty,
        field,
        parent,
        variables,
        argument_set,
        args.clone(),
        query_auth,
        context,
        field_path,
        #[cfg(feature = "database")]
        batch_registry,
        broadcast_root,
    )
    .await?;

    let resolved_user;
    let auth_user = if let Some(u) = pre_auth_user {
        Some(u)
    } else {
        resolved_user = schema
            .authenticate_for_guards(context.as_ref(), None)
            .await
            .ok()
            .flatten();
        resolved_user.as_ref()
    };

    enforce_can_resolved(
        schema,
        runtime_type,
        field,
        &resolved,
        &args,
        auth_user,
        context.as_ref(),
    )
    .await?;

    dispatch_field_events(schema, runtime_type, field, &resolved, &args).await?;
    invalidate_clear_cache(schema, field, &args, &resolved).await?;

    if field.definition.directives.has("broadcast") {
        #[cfg(feature = "subscriptions")]
        super::phase10::broadcast_mutation_field(schema, field, &resolved).await?;
        #[cfg(not(feature = "subscriptions"))]
        if !field.definition.directives.has("mock") {
            return Err(LighthouseError::directive(format!(
                "@broadcast on field `{}` requires the `subscriptions` feature on `lighthouse`",
                field.name
            )));
        }
    }

    Ok(resolved)
}

#[allow(clippy::too_many_arguments)]
fn complete_value<'a>(
    schema: &'a ExecutableSchema,
    doc: &'a Valid<ExecutableDocument>,
    parent_type: &'a str,
    field: &'a Field,
    value: &'a ResolvedValue,
    variables: &'a JsonMap<String, JsonValue>,
    context: &'a Arc<dyn GraphQLContext>,
    path: Vec<JsonValue>,
    error_pool: &'a ErrorPool,
    cache_control: Option<&'a CacheControl>,
    field_max_age: Option<u64>,
    #[cfg(feature = "database")] batch_registry: Option<&'a BatchLoaderRegistry>,
    #[cfg(feature = "defer")] mut deferred_tasks: Option<&'a mut Vec<crate::defer::DeferredTask>>,
    broadcast_root: Option<&'a JsonValue>,
    trace: Option<&'a super::phase11::OperationTraceHandle>,
    debug: bool,
) -> BoxExecFuture<'a, JsonValue> {
    Box::pin(async move {
        match value {
            ResolvedValue::Null => JsonValue::Null,
            ResolvedValue::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let mut item_path = path.clone();
                    item_path.push(JsonValue::from(idx));
                    let completed = complete_value(
                        schema,
                        doc,
                        parent_type,
                        field,
                        item,
                        variables,
                        context,
                        item_path,
                        error_pool,
                        cache_control,
                        field_max_age,
                        #[cfg(feature = "database")]
                        batch_registry,
                        #[cfg(feature = "defer")]
                        deferred_tasks.as_deref_mut(),
                        broadcast_root,
                        trace,
                        debug,
                    )
                    .await;
                    out.push(completed);
                }
                JsonValue::Array(out)
            }
            ResolvedValue::Map(_) | ResolvedValue::Object(_)
                if !field.selection_set.selections.is_empty() =>
            {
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
                    cache_control,
                    field_max_age,
                    #[cfg(feature = "database")]
                    batch_registry,
                    #[cfg(feature = "defer")]
                    deferred_tasks,
                    broadcast_root,
                    trace,
                    debug,
                )
                .await
            }
            leaf => serialize_leaf_value(
                schema,
                parent_type,
                field,
                leaf,
                path,
                doc,
                error_pool,
                debug,
            ),
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn serialize_leaf_value(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    value: &ResolvedValue,
    path: Vec<JsonValue>,
    doc: &ExecutableDocument,
    error_pool: &ErrorPool,
    debug: bool,
) -> JsonValue {
    let inner_type_name = field.ty().inner_named_type().as_str();
    let raw_json = match schema.schema().types.get(inner_type_name) {
        Some(ExtendedType::Scalar(_)) => {
            if let Some(scalar_impl) = schema.scalar_for(inner_type_name) {
                match scalar_impl.serialize(value) {
                    Ok(json) => json,
                    Err(err) => {
                        error_pool.record(
                            &err,
                            path,
                            field_location(doc, field),
                            schema.error_handlers(),
                            debug,
                        );
                        return JsonValue::Null;
                    }
                }
            } else {
                value.into_scalar_json()
            }
        }
        Some(ExtendedType::Enum(_)) => {
            let json = value.into_scalar_json();
            if let Some(enum_impl) = schema.enums().get(inner_type_name)
                && let Some(member) = enum_impl.to_graphql_name(&json)
            {
                JsonValue::String(member.to_owned())
            } else {
                json
            }
        }
        _ => value.into_scalar_json(),
    };

    match super::phase11::encode_global_id_field_value(schema, parent_type, field, raw_json) {
        Ok(val) => val,
        Err(err) => {
            error_pool.record(
                &err,
                path,
                field_location(doc, field),
                schema.error_handlers(),
                debug,
            );
            JsonValue::Null
        }
    }
}

async fn check_throttle_and_validation(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    argument_set: &ArgumentSet,
    args: &ArgumentMap,
    context: &dyn GraphQLContext,
) -> Result<()> {
    for dir in &field.definition.directives {
        if dir.name == "throttle" {
            let throttle_dir = ThrottleDirective::from_ast(dir)?;
            let throttle_ctx = ThrottleContext::from_graphql_context(
                parent_type,
                field.name.as_str(),
                args,
                context,
            )
            .with_prefix(throttle_dir.prefix.as_deref());
            schema
                .rate_limiters()
                .check_and_hit(&throttle_dir, &throttle_ctx)
                .await?;
        }
    }

    schema
        .validation_engine()
        .validate_field(
            parent_type,
            field.name.as_str(),
            &field.definition.directives,
            argument_set,
            Some(schema.schema()),
        )
        .await
}

#[allow(clippy::too_many_arguments)]
async fn resolve_field_with_middleware(
    schema: &ExecutableSchema,
    parent_type: &NamedType,
    field: &Field,
    parent: &ResolvedValue,
    variables: &JsonMap<String, JsonValue>,
    argument_set: ArgumentSet,
    args: ArgumentMap,
    query_auth: QueryAuthContext,
    context: &Arc<dyn GraphQLContext>,
    path: &[JsonValue],
    #[cfg(feature = "database")] batch_registry: Option<&BatchLoaderRegistry>,
    broadcast_root: Option<&JsonValue>,
) -> Result<ResolvedValue> {
    #[cfg(feature = "database")]
    let bound_models = if !field.definition.directives.has("mock") {
        resolve_bindings(&field.definition.directives, &argument_set, schema.models()).await?
    } else {
        BTreeMap::new()
    };

    #[cfg(not(feature = "database"))]
    if !field.definition.directives.has("mock")
        && (field.definition.directives.has("bind")
            || argument_set
                .arguments
                .values()
                .any(|a| a.directive("bind").is_some()))
    {
        return Err(LighthouseError::directive(format!(
            "@bind on field `{}` requires the `database` feature on `lighthouse`",
            field.name
        )));
    }

    let client_directives = extract_client_directives(&field.directives, ClientDirectiveLocation::Field);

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
        resolve_terminal_field(
            schema,
            parent_type,
            field,
            parent,
            argument_set,
            args,
            variables,
            client_directives,
            query_auth,
            #[cfg(feature = "database")]
            bound_models,
            #[cfg(feature = "database")]
            batch_registry,
            context,
            path,
            broadcast_root,
        )
        .await
        .resolve()
        .await
    } else {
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
            client_directives,
            #[cfg(feature = "database")]
            bound_models,
            context: Arc::clone(context),
        };

        run_middleware_chain(
            &middlewares,
            field_value,
            schema,
            parent_type,
            field,
            info_template,
            query_auth,
            #[cfg(feature = "database")]
            batch_registry,
            broadcast_root,
        )
        .await
    }
}

#[allow(clippy::too_many_arguments)]
fn run_middleware_chain<'a>(
    middlewares: &'a [Arc<dyn FieldMiddleware>],
    field_value: FieldValue,
    schema: &'a ExecutableSchema,
    parent_type: &'a NamedType,
    field: &'a Field,
    mut info_template: ResolveInfo,
    query_auth: QueryAuthContext,
    #[cfg(feature = "database")] batch_registry: Option<&'a BatchLoaderRegistry>,
    broadcast_root: Option<&'a JsonValue>,
) -> BoxExecFuture<'a, Result<ResolvedValue>> {
    Box::pin(async move {
        if let Some((first, rest)) = middlewares.split_first() {
            let next = NextField::new(move |fv| {
                run_middleware_chain(
                    rest,
                    fv,
                    schema,
                    parent_type,
                    field,
                    info_template,
                    query_auth,
                    #[cfg(feature = "database")]
                    batch_registry,
                    broadcast_root,
                )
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
                info_template.client_directives.clone(),
                query_auth,
                #[cfg(feature = "database")]
                info_template.bound_models,
                #[cfg(feature = "database")]
                batch_registry,
                &info_template.context,
                &info_template.path,
                broadcast_root,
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
    client_directives: Vec<crate::directives::types::ClientDirective>,
    query_auth: QueryAuthContext,
    #[cfg(feature = "database")] bound_models: BTreeMap<String, ModelBinding>,
    #[cfg(feature = "database")] batch_registry: Option<&BatchLoaderRegistry>,
    context: &Arc<dyn GraphQLContext>,
    path: &[JsonValue],
    broadcast_root: Option<&JsonValue>,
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

    // 1b. Subscription broadcast re-execution delegates `Subscription` root fields to
    // the registered `GraphQLSubscription::resolve(...)` implementation.
    #[cfg(feature = "subscriptions")]
    if let Some(root_json) = broadcast_root {
        let sub_root_name = schema
            .schema()
            .root_operation(OperationType::Subscription)
            .map_or("Subscription", apollo_compiler::Name::as_str);
        if parent_type.as_str() == sub_root_name {
            let sub = match schema
                .subscription_service()
                .resolver_provider()
                .resolve_for_field(&field.definition)
            {
                Ok(s) => s,
                Err(err) => return Resolved::sync(Err(err)),
            };
            let info = ResolveInfo {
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
                args,
                client_directives,
                #[cfg(feature = "database")]
                bound_models,
                context: Arc::clone(context),
            };
            return Resolved::sync(sub.resolve(root_json, &info, context.as_ref()).await);
        }
    }
    #[cfg(not(feature = "subscriptions"))]
    let _ = broadcast_root;

    // 2. `@method(name: "...")` invokes a method on the parent `GraphQLObject`
    if let Some(method_dir) = field.definition.directives.get("method") {
        let Some(parsed) = MethodDirective::from_directive(method_dir) else {
            return Resolved::sync(Err(LighthouseError::directive(format!(
                "@method on `{}.{}` requires a `name` argument",
                parent_type, field.name
            ))));
        };
        let res = match parent {
            ResolvedValue::Object(obj) => {
                match obj.call_method(&parsed.method_name, &argument_set, context.as_ref()) {
                    Ok(Some(val)) => Ok(val),
                    Ok(None) => Err(LighthouseError::Execution(format!(
                        "Method `{}` does not exist on Rust object `{}`",
                        parsed.method_name,
                        obj.type_name()
                    ))),
                    Err(err) => Err(err),
                }
            }
            _ => Err(LighthouseError::Execution(format!(
                "@method(name: \"{}\") on `{}.{}` requires a typed GraphQLObject parent",
                parsed.method_name, parent_type, field.name
            ))),
        };
        return Resolved::sync(res);
    }

    // 2b. `@auth(guard: "...")` returns the currently authenticated user or null
    if let Some(auth_dir) = field.definition.directives.get("auth") {
        return Resolved::sync(resolve_auth_directive(schema, auth_dir, context.as_ref()).await);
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
        client_directives: client_directives.clone(),
        #[cfg(feature = "database")]
        bound_models: bound_models.clone(),
        context: Arc::clone(context),
    };

    // 3. Explicit `@field(resolver: "...")` directive (with `@namespace` / `@namespaced`)
    if let Some(field_dir) = field.definition.directives.get("field")
        && let Some(resolver_name) = directive_string_arg(field_dir, "resolver")
    {
        let Some(resolver) = resolve_namespaced_resolver(schema, parent_type.as_str(), field, &resolver_name) else {
            return Resolved::sync(Err(LighthouseError::directive(format!(
                "Resolver `{resolver_name}` referenced by @field on `{}.{}` is not registered",
                parent_type, field.name
            ))));
        };
        let info = make_info(args);
        return Resolved::sync(resolver(parent.clone(), info).await);
    }

    // 4. Fase 5 & 6 ORM query, pagination, and relation directives
    #[cfg(not(feature = "search"))]
    if let Err(err) = super::phase11::check_search_disabled(field, &argument_set) {
        return Resolved::sync(Err(err));
    }

    if let Some(all_dir) = field.definition.directives.get("all") {
        return Resolved::sync(
            resolve_all_directive(
                schema,
                parent_type.as_str(),
                field,
                all_dir,
                &argument_set,
                &query_auth,
                context.as_ref(),
            )
            .await,
        );
    }
    if let Some(find_dir) = field.definition.directives.get("find") {
        return Resolved::sync(
            resolve_find_directive(
                schema,
                parent_type.as_str(),
                field,
                find_dir,
                &argument_set,
                &query_auth,
            )
            .await,
        );
    }
    if let Some(first_dir) = field.definition.directives.get("first") {
        return Resolved::sync(
            resolve_first_directive(
                schema,
                parent_type.as_str(),
                field,
                first_dir,
                &argument_set,
                &query_auth,
            )
            .await,
        );
    }
    if let Some(count_dir) = field.definition.directives.get("count") {
        return Resolved::sync(
            resolve_count_directive(
                schema,
                parent_type.as_str(),
                field,
                count_dir,
                parent,
                &argument_set,
                &args,
                &query_auth,
                #[cfg(feature = "database")]
                batch_registry,
            )
            .await,
        );
    }
    if let Some(agg_dir) = field.definition.directives.get("aggregate") {
        return Resolved::sync(
            resolve_aggregate_directive(
                schema,
                parent_type.as_str(),
                field,
                agg_dir,
                parent,
                &argument_set,
                &args,
                &query_auth,
                #[cfg(feature = "database")]
                batch_registry,
            )
            .await,
        );
    }
    if let Some(paginate_dir) = field.definition.directives.get("paginate") {
        #[cfg(feature = "database")]
        {
            return Resolved::sync(
                super::batching::resolve_paginate_directive(
                    schema,
                    field,
                    paginate_dir,
                    &argument_set,
                    &args,
                    Some(&query_auth),
                    context.as_ref(),
                )
                .await,
            );
        }
        #[cfg(not(feature = "database"))]
        {
            let _ = paginate_dir;
            return Resolved::sync(Err(LighthouseError::directive(format!(
                "@paginate on field `{}` requires the `database` feature on `lighthouse`",
                field.name
            ))));
        }
    }

    // 4b. Fase 7 ORM mutation & soft-delete existence directives
    #[cfg(feature = "database")]
    {
        if let Some(create_dir) = field.definition.directives.get("create") {
            return Resolved::sync(
                resolve_nested_single_mutation(
                    schema,
                    field,
                    create_dir,
                    &argument_set,
                    SingleMutationKind::Create,
                )
                .await,
            );
        }
        if let Some(create_many_dir) = field.definition.directives.get("createMany") {
            return Resolved::sync(
                resolve_nested_many_mutation(
                    schema,
                    field,
                    create_many_dir,
                    &argument_set,
                    ManyMutationOp::Create,
                )
                .await,
            );
        }
        if let Some(update_dir) = field.definition.directives.get("update") {
            return Resolved::sync(
                resolve_nested_single_mutation(
                    schema,
                    field,
                    update_dir,
                    &argument_set,
                    SingleMutationKind::Update,
                )
                .await,
            );
        }
        if let Some(update_many_dir) = field.definition.directives.get("updateMany") {
            return Resolved::sync(
                resolve_nested_many_mutation(
                    schema,
                    field,
                    update_many_dir,
                    &argument_set,
                    ManyMutationOp::Update,
                )
                .await,
            );
        }
        if let Some(upsert_dir) = field.definition.directives.get("upsert") {
            return Resolved::sync(
                resolve_nested_single_mutation(
                    schema,
                    field,
                    upsert_dir,
                    &argument_set,
                    SingleMutationKind::Upsert,
                )
                .await,
            );
        }
        if let Some(upsert_many_dir) = field.definition.directives.get("upsertMany") {
            return Resolved::sync(
                resolve_nested_many_mutation(
                    schema,
                    field,
                    upsert_many_dir,
                    &argument_set,
                    ManyMutationOp::Upsert,
                )
                .await,
            );
        }
        if let Some(delete_dir) = field.definition.directives.get("delete") {
            return Resolved::sync(
                resolve_existence_directive(
                    schema,
                    field,
                    delete_dir,
                    ExistenceAction::Delete,
                    &args,
                )
                .await,
            );
        }
        if let Some(restore_dir) = field.definition.directives.get("restore") {
            return Resolved::sync(
                resolve_existence_directive(
                    schema,
                    field,
                    restore_dir,
                    ExistenceAction::Restore,
                    &args,
                )
                .await,
            );
        }
        if let Some(force_delete_dir) = field.definition.directives.get("forceDelete") {
            return Resolved::sync(
                resolve_existence_directive(
                    schema,
                    field,
                    force_delete_dir,
                    ExistenceAction::ForceDelete,
                    &args,
                )
                .await,
            );
        }
    }
    #[cfg(not(feature = "database"))]
    if let Some(mut_dir) = field.definition.directives.iter().find(|d| {
        matches!(
            d.name.as_str(),
            "create"
                | "createMany"
                | "update"
                | "updateMany"
                | "upsert"
                | "upsertMany"
                | "delete"
                | "restore"
                | "forceDelete"
        )
    }) {
        return Resolved::sync(Err(LighthouseError::directive(format!(
            "@{} on field `{}` requires the `database` feature on `lighthouse`",
            mut_dir.name, field.name
        ))));
    }
    #[cfg(feature = "database")]
    if let Some((rel_dir, rel_kind)) =
        super::batching::find_relation_directive(&field.definition.directives)
    {
        return Resolved::sync(
            super::batching::resolve_relation_directive(
                schema,
                parent_type.as_str(),
                field,
                rel_dir,
                rel_kind,
                parent,
                &argument_set,
                &args,
                batch_registry,
                Some(&query_auth),
            )
            .await,
        );
    }
    #[cfg(not(feature = "database"))]
    if let Some(rel_dir) = field.definition.directives.iter().find(|d| {
        matches!(
            d.name.as_str(),
            "belongsTo"
                | "hasOne"
                | "hasMany"
                | "belongsToMany"
                | "hasOneThrough"
                | "hasManyThrough"
                | "morphTo"
                | "morphOne"
                | "morphMany"
                | "morphToMany"
                | "morphedByMany"
        )
    }) {
        return Resolved::sync(Err(LighthouseError::directive(format!(
            "@{} on field `{}` requires the `database` feature on `lighthouse`",
            rel_dir.name, field.name
        ))));
    }

    // 5. Registered custom resolver by namespace, coordinate (`Type.field`), or field name
    if let Some(resolver) = resolve_namespaced_resolver(schema, parent_type.as_str(), field, field.name.as_str()) {
        let info = make_info(args);
        return Resolved::sync(resolver(parent.clone(), info).await);
    }

    // 5b. Fase 11 automatic resolvers: Federation `_service` / `_entities`, Relay `Query.node`, and standalone `@search`
    match super::phase11::try_resolve_federation_field(
        schema,
        parent_type.as_str(),
        field,
        &args,
        context,
    )
    .await
    {
        Ok(Some(val)) => return Resolved::sync(Ok(val)),
        Ok(None) => {}
        Err(err) => return Resolved::sync(Err(err)),
    }

    match super::phase11::try_resolve_node_field(
        schema,
        parent_type.as_str(),
        field,
        &args,
        context,
    )
    .await
    {
        Ok(Some(val)) => return Resolved::sync(Ok(val)),
        Ok(None) => {}
        Err(err) => return Resolved::sync(Err(err)),
    }

    #[cfg(feature = "search")]
    {
        let search_model = super::phase11::infer_search_model_name(schema, field);
        match super::phase11::try_resolve_search_list(
            schema,
            &search_model,
            field,
            &argument_set,
            context.as_ref(),
        )
        .await
        {
            Ok(Some(val)) => return Resolved::sync(Ok(val)),
            Ok(None) => {}
            Err(err) => return Resolved::sync(Err(err)),
        }
    }

    // 6. Default property resolution on parent with strict exact name matching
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

fn resolve_namespaced_resolver<'a>(
    schema: &'a ExecutableSchema,
    parent_type: &str,
    field: &Field,
    base_name: &str,
) -> Option<&'a FieldResolverFn> {
    let obj_directives = match schema.schema().types.get(parent_type) {
        Some(ExtendedType::Object(obj)) => Some(&obj.directives),
        _ => None,
    };

    // Field-level `@namespace` takes precedence over object-level `@namespace`.
    let ns_dir = field
        .definition
        .directives
        .get("namespace")
        .map(|d| NamespaceDirective::from_directive(d))
        .or_else(|| {
            obj_directives
                .and_then(|dirs| dirs.get("namespace"))
                .map(|d| NamespaceDirective::from_directive(&d.node))
        });

    if let Some(ns) = ns_dir {
        let qualified = ns.qualify_field_resolver(base_name);
        if let Some(found) = schema.find_resolver(parent_type, &qualified) {
            return Some(found);
        }
    }

    let is_namespaced = field.definition.directives.has("namespaced")
        || obj_directives.is_some_and(|dirs| dirs.has("namespaced"));

    if is_namespaced {
        let namespaces = schema.effective_namespaces();
        let candidates: &[String] = match parent_type {
            "Mutation" => &namespaces.mutations,
            _ => &namespaces.queries,
        };
        for prefix in candidates {
            let qualified = NamespacedDirective::qualify(prefix, base_name);
            if let Some(found) = schema.find_resolver(parent_type, &qualified) {
                return Some(found);
            }
        }
    }

    schema.find_resolver(parent_type, base_name)
}

async fn dispatch_field_events(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    resolved: &ResolvedValue,
    args: &ArgumentMap,
) -> Result<()> {
    for dir in field.definition.directives.get_all("event") {
        let Some(event_dir) = EventDirective::from_directive(dir) else {
            return Err(LighthouseError::directive(format!(
                "@event on `{}.{}` requires a `dispatch` argument",
                parent_type, field.name
            )));
        };

        let Some(dispatcher) = schema.event_dispatchers().get(&event_dir.dispatch) else {
            return Err(LighthouseError::directive(format!(
                "Event dispatcher `{}` referenced by @event on `{}.{}` is not registered",
                event_dir.dispatch, parent_type, field.name
            )));
        };

        let args_json = JsonValue::Object(args.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
        dispatcher(resolved.clone(), args_json).await?;
    }
    Ok(())
}

pub(super) async fn prepare_field_arguments(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    variables: &JsonMap<String, JsonValue>,
    context: &dyn GraphQLContext,
) -> Result<ArgumentSet> {
    let mut set = ArgumentSetFactory::from_field(schema.schema(), field, variables)?;

    let mut raw_map = JsonMap::new();
    for arg_def in &field.definition.arguments {
        let sdl_name = arg_def.name.as_str();
        let ast_val = field
            .specified_argument_by_name(sdl_name)
            .or(arg_def.default_value.as_ref());

        if field.specified_argument_by_name(sdl_name).is_some() {
            if !is_ast_element_visible(&arg_def.directives, schema.app_env()) {
                return Err(LighthouseError::Execution(format!(
                    "Argument `{sdl_name}` on `{parent_type}.{}` is hidden in environment `{}`",
                    field.name,
                    schema.app_env()
                )));
            }
            if let Some(dep_dir) = arg_def.directives.get("deprecated") {
                schema.deprecated_usage().record(DeprecatedUsage {
                    coordinate: format!("{parent_type}.{}({sdl_name}:)", field.name),
                    kind: DeprecatedKind::Argument,
                    reason: DeprecatedDirective::from_directive(dep_dir).reason,
                });
            }
        }

        let Some(ast_val) = ast_val else {
            continue;
        };
        let Some(raw_json) = ast_value_to_json(ast_val, variables) else {
            continue;
        };

        let coerced = coerce_input_value(
            schema,
            &arg_def.ty,
            raw_json,
            arg_def.directives.has("upload"),
            context,
        )?;
        raw_map.insert(sdl_name.to_owned(), coerced);
    }

    let mut pipeline_ctx =
        ArgPipelineContext::new(schema.schema(), context.uploads()).with_context(context);
    if let Some(local_root) = schema.upload_local_root() {
        pipeline_ctx = pipeline_ctx.with_upload_local_root(local_root);
    }

    let transformed_map = apply_arg_directives(
        raw_map,
        &field.definition.arguments,
        &field.definition.directives,
        &pipeline_ctx,
    )
    .await?;

    // Sync ArgumentSet with transformed_map while keeping directive/type metadata where keys align,
    // lifting child Argument metadata from `@spread` arguments so nested input directives survive.
    let mut prev_pool = flatten_spread_arguments(&mut set);
    let mut synced = ArgumentSet {
        arguments: BTreeMap::new(),
        directives: set.directives.clone(),
    };
    for (k, v) in transformed_map {
        if let Some(mut existing) = take_matching_argument(&mut prev_pool, &k) {
            sync_argument_value(&mut existing, v);
            synced.arguments.insert(k, existing);
        } else {
            synced.arguments.insert(
                k.clone(),
                Argument::simple(
                    k,
                    v,
                    ArgumentType::Named(super::arguments::NamedType {
                        name: "String".to_owned(),
                        non_null: false,
                    }),
                ),
            );
        }
    }

    super::phase11::decode_global_id_arguments(schema, field, &mut synced)?;
    Ok(synced)
}

fn flatten_spread_arguments(set: &mut ArgumentSet) -> BTreeMap<String, Argument> {
    let mut pool = BTreeMap::new();
    for (k, mut arg) in std::mem::take(&mut set.arguments) {
        if arg.directive("spread").is_some()
            && let Some(mut nested) = arg.nested.take()
        {
            for (nk, narg) in flatten_spread_arguments(&mut nested) {
                pool.insert(nk, narg);
            }
        } else {
            pool.insert(k, arg);
        }
    }
    pool
}

fn take_matching_argument(prev: &mut BTreeMap<String, Argument>, key: &str) -> Option<Argument> {
    if let Some(arg) = prev.remove(key) {
        return Some(arg);
    }
    let renamed_orig = prev
        .iter()
        .find(|(_, arg)| {
            arg.directive("rename")
                .and_then(|d| directive_string_arg(d, "attribute"))
                .is_some_and(|attr| attr == key)
        })
        .map(|(orig_k, _)| orig_k.clone());
    renamed_orig.and_then(|orig| {
        prev.remove(&orig).map(|mut arg| {
            arg.name = key.to_owned();
            arg
        })
    })
}

fn sync_argument_value(arg: &mut Argument, value: JsonValue) {
    arg.value = value;
    match &arg.value {
        JsonValue::Object(map) => {
            if let Some(nested) = arg.nested.as_deref_mut() {
                sync_argument_set_from_map(nested, map);
            }
        }
        JsonValue::Array(items) if !arg.nested_list.is_empty() => {
            for (idx, nested_set) in arg.nested_list.iter_mut().enumerate() {
                if let Some(JsonValue::Object(map)) = items.get(idx) {
                    sync_argument_set_from_map(nested_set, map);
                }
            }
        }
        _ => {}
    }
}

fn sync_argument_set_from_map(set: &mut ArgumentSet, map: &JsonMap<String, JsonValue>) {
    let mut prev = flatten_spread_arguments(set);
    for (k, v) in map {
        if let Some(mut existing) = take_matching_argument(&mut prev, k) {
            sync_argument_value(&mut existing, v.clone());
            set.arguments.insert(k.clone(), existing);
        } else {
            set.arguments.insert(
                k.clone(),
                Argument::simple(
                    k.clone(),
                    v.clone(),
                    ArgumentType::Named(super::arguments::NamedType {
                        name: "String".to_owned(),
                        non_null: false,
                    }),
                ),
            );
        }
    }
}

fn coerce_input_value(
    schema: &ExecutableSchema,
    ty: &AstType,
    value: JsonValue,
    has_upload_directive: bool,
    context: &dyn GraphQLContext,
) -> Result<JsonValue> {
    if value.is_null() {
        return Ok(JsonValue::Null);
    }

    match ty {
        AstType::List(inner) | AstType::NonNullList(inner) => match value {
            JsonValue::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(coerce_input_value(
                        schema,
                        inner,
                        item,
                        has_upload_directive,
                        context,
                    )?);
                }
                Ok(JsonValue::Array(out))
            }
            other => coerce_input_value(schema, inner, other, has_upload_directive, context),
        },
        AstType::Named(name) | AstType::NonNullNamed(name) => {
            let type_name = name.as_str();
            match schema.schema().types.get(type_name) {
                Some(ExtendedType::InputObject(input_obj)) => {
                    let JsonValue::Object(map) = value else {
                        return Ok(value);
                    };
                    let mut out = JsonMap::new();
                    for (k, v) in map {
                        if let Some(field_def) = input_obj.fields.get(k.as_str()) {
                            if !is_ast_element_visible(&field_def.directives, schema.app_env()) {
                                return Err(LighthouseError::Execution(format!(
                                    "Input field `{}.{k}` is hidden in environment `{}`",
                                    input_obj.name,
                                    schema.app_env()
                                )));
                            }
                            if let Some(dep_dir) = field_def.directives.get("deprecated") {
                                schema.deprecated_usage().record(DeprecatedUsage {
                                    coordinate: format!("{}.{k}", input_obj.name),
                                    kind: DeprecatedKind::InputField,
                                    reason: DeprecatedDirective::from_directive(dep_dir).reason,
                                });
                            }
                            let coerced = coerce_input_value(
                                schema,
                                &field_def.ty,
                                v,
                                field_def.directives.has("upload"),
                                context,
                            )?;
                            out.insert(k, coerced);
                        } else {
                            out.insert(k, v);
                        }
                    }
                    Ok(JsonValue::Object(out))
                }
                Some(ExtendedType::Enum(enum_def)) => {
                    if let JsonValue::String(member) = &value {
                        if let Some(enum_val_def) = enum_def.values.get(member.as_str())
                            && let Some(dep_dir) = enum_val_def.directives.get("deprecated")
                        {
                            schema.deprecated_usage().record(DeprecatedUsage {
                                coordinate: format!("{}.{member}", enum_def.name),
                                kind: DeprecatedKind::EnumValue,
                                reason: DeprecatedDirective::from_directive(dep_dir).reason,
                            });
                        }
                        if let Some(enum_impl) = schema.enums().get(enum_def.name.as_str())
                            && let Some(mapped) = enum_impl.resolve_graphql_name(member)
                        {
                            return Ok(mapped);
                        }
                    }
                    Ok(value)
                }
                Some(ExtendedType::Scalar(_)) => {
                    if type_name == "Upload" {
                        if has_upload_directive {
                            // Validate the upload descriptor exists while preserving `{ "__upload__": true, ... }`
                            // for `@upload` in `apply_arg_directives`.
                            let _ = UploadedFile::from_json_and_uploads(&value, context.uploads())?;
                            return Ok(value);
                        }
                        let hydrated = UploadedFile::from_json_and_uploads(&value, context.uploads())?;
                        return Ok(serde_json::to_value(hydrated)?);
                    }
                    if let Some(scalar_impl) = schema.scalar_for(type_name) {
                        return scalar_impl.parse_value(&value);
                    }
                    Ok(value)
                }
                _ => Ok(value),
            }
        }
    }
}

#[cfg(feature = "database")]
fn resolve_model_for_directive<'a>(
    schema: &'a ExecutableSchema,
    field: &Field,
    directive: &apollo_compiler::ast::Directive,
    allow_return_type_fallback: bool,
) -> Result<&'a Arc<dyn ErasedModel>> {
    let model_name = if let Some(explicit) = directive_string_arg(directive, "model") {
        explicit
    } else if allow_return_type_fallback {
        let return_ty = field.ty().inner_named_type().as_str();
        if let Some(ExtendedType::Object(obj)) = schema.schema().types.get(return_ty)
            && let Some(model_dir) = obj.directives.get("model")
            && let Some(class_name) = directive_string_arg(&model_dir.node, "class")
        {
            class_name
        } else {
            return_ty.to_owned()
        }
    } else {
        return Err(LighthouseError::definition(format!(
            "@{} on field `{}` requires a `model` argument",
            directive.name, field.name
        )));
    };

    schema.models().get(&model_name).ok_or_else(|| {
        LighthouseError::definition(format!(
            "Model `{model_name}` referenced by @{} on field `{}` is not registered",
            directive.name, field.name
        ))
    })
}

#[cfg(feature = "database")]
async fn resolve_all_directive(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    all_dir: &apollo_compiler::ast::Directive,
    argument_set: &ArgumentSet,
    query_auth: &QueryAuthContext,
    context: &dyn GraphQLContext,
) -> Result<ResolvedValue> {
    #[cfg(feature = "search")]
    {
        let search_model = directive_string_arg(all_dir, "model")
            .unwrap_or_else(|| super::phase11::infer_search_model_name(schema, field));
        if let Some(val) = super::phase11::try_resolve_search_list(
            schema,
            &search_model,
            field,
            argument_set,
            context,
        )
        .await?
        {
            return Ok(val);
        }
    }
    #[cfg(not(feature = "search"))]
    let _ = context;

    let model = resolve_model_for_directive(schema, field, all_dir, true)?;
    let spec = super::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    let rows = model.query_all_with_models(&spec, schema.models()).await?;
    Ok(ResolvedValue::List(
        rows.into_iter().map(ResolvedValue::Object).collect(),
    ))
}

#[cfg(feature = "database")]
async fn resolve_find_directive(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    find_dir: &apollo_compiler::ast::Directive,
    argument_set: &ArgumentSet,
    query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, find_dir, true)?;
    let fail = directive_bool_arg(find_dir, "fail").unwrap_or(false);
    let spec = super::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    let row = model.fetch_find(&spec, fail).await?;
    Ok(row.map_or(ResolvedValue::Null, ResolvedValue::Object))
}

#[cfg(feature = "database")]
async fn resolve_first_directive(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    first_dir: &apollo_compiler::ast::Directive,
    argument_set: &ArgumentSet,
    query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, first_dir, true)?;
    let spec = super::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    let row = model.fetch_first_with_models(&spec, schema.models()).await?;
    Ok(row.map_or(ResolvedValue::Null, ResolvedValue::Object))
}

#[cfg(feature = "database")]
#[allow(clippy::too_many_arguments)]
async fn resolve_count_directive(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    count_dir: &apollo_compiler::ast::Directive,
    parent: &ResolvedValue,
    argument_set: &ArgumentSet,
    args: &ArgumentMap,
    query_auth: &QueryAuthContext,
    batch_registry: Option<&BatchLoaderRegistry>,
) -> Result<ResolvedValue> {
    if let Some(relation_name) = directive_string_arg(count_dir, "relation")
        && directive_string_arg(count_dir, "model").is_none()
    {
        return super::batching::resolve_relation_count_directive(
            schema,
            parent_type,
            field,
            &relation_name,
            parent,
            argument_set,
            args,
            batch_registry,
            Some(query_auth),
        )
        .await;
    }
    let model = resolve_model_for_directive(schema, field, count_dir, false)?;
    let spec = super::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    let count = model.fetch_count(&spec).await?;
    Ok(ResolvedValue::from_json(JsonValue::from(count)))
}

#[cfg(feature = "database")]
#[allow(clippy::too_many_arguments)]
async fn resolve_aggregate_directive(
    schema: &ExecutableSchema,
    parent_type: &str,
    field: &Field,
    agg_dir: &apollo_compiler::ast::Directive,
    parent: &ResolvedValue,
    argument_set: &ArgumentSet,
    args: &ArgumentMap,
    query_auth: &QueryAuthContext,
    batch_registry: Option<&BatchLoaderRegistry>,
) -> Result<ResolvedValue> {
    let column = directive_string_arg(agg_dir, "column").ok_or_else(|| {
        LighthouseError::directive(format!(
            "@aggregate on field `{}` requires a `column` argument",
            field.name
        ))
    })?;
    let fn_raw = directive_enum_or_string_arg(agg_dir, "function").ok_or_else(|| {
        LighthouseError::directive(format!(
            "@aggregate on field `{}` requires a `function` argument",
            field.name
        ))
    })?;
    let function = AggregateFunction::from_graphql_name(&fn_raw)?;

    if let Some(relation_name) = directive_string_arg(agg_dir, "relation")
        && directive_string_arg(agg_dir, "model").is_none()
    {
        return super::batching::resolve_relation_aggregate_directive(
            schema,
            parent_type,
            field,
            &relation_name,
            function,
            &column,
            parent,
            argument_set,
            args,
            batch_registry,
            Some(query_auth),
        )
        .await;
    }
    let model = resolve_model_for_directive(schema, field, agg_dir, false)?;
    let spec = super::batching::build_query_spec_with_auth(
        schema,
        Some(parent_type),
        field,
        argument_set,
        Some(model),
        false,
        Some(query_auth),
    )?;
    let value = model.fetch_aggregate(function, &column, &spec).await?;
    Ok(ResolvedValue::from_json(value))
}

#[cfg(feature = "database")]
#[derive(Debug, Clone, Copy)]
enum SingleMutationKind {
    Create,
    Update,
    Upsert,
}

#[cfg(feature = "database")]
#[derive(Debug, Clone, Copy)]
enum ManyMutationOp {
    Create,
    Update,
    Upsert,
}

#[cfg(feature = "database")]
fn extract_single_mutation_payload(
    model: &dyn ErasedModel,
    argument_set: &ArgumentSet,
) -> JsonMap<String, JsonValue> {
    let normalized = ResolveNested::normalize_argument_set(argument_set);
    if normalized.len() == 1
        && let Some((key, JsonValue::Object(inner))) = normalized.iter().next()
        && !model.columns().iter().any(|c| c.name == *key)
        && model.relation_spec(key).is_none()
    {
        return inner.clone();
    }
    normalized
}

#[cfg(feature = "database")]
fn extract_many_mutation_payloads(
    directive_name: &str,
    field: &Field,
    argument_set: &ArgumentSet,
) -> Result<Vec<JsonMap<String, JsonValue>>> {
    let normalized = ResolveNested::normalize_argument_set(argument_set);
    let array = ["input", "inputs", "data"]
        .into_iter()
        .find_map(|key| normalized.get(key).and_then(JsonValue::as_array))
        .or_else(|| normalized.values().find_map(JsonValue::as_array))
        .ok_or_else(|| {
            LighthouseError::Execution(format!(
                "@{directive_name} on field `{}` requires a list of input objects",
                field.name
            ))
        })?;

    let mut payloads = Vec::with_capacity(array.len());
    for item in array {
        match item {
            JsonValue::Object(map) => payloads.push(map.clone()),
            other => {
                return Err(LighthouseError::Execution(format!(
                    "@{directive_name} on field `{}` expects an array of input objects, got {other}",
                    field.name
                )));
            }
        }
    }
    Ok(payloads)
}

#[cfg(feature = "database")]
async fn resolve_nested_single_mutation(
    schema: &ExecutableSchema,
    field: &Field,
    directive: &apollo_compiler::ast::Directive,
    argument_set: &ArgumentSet,
    kind: SingleMutationKind,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, directive, true)?;
    let payload = extract_single_mutation_payload(model.as_ref(), argument_set);
    let tx = TransactionalMutations::new(schema.effective_transactional_mutations());
    let obj = match kind {
        SingleMutationKind::Create => {
            ResolveNested::create(schema.models(), model.as_ref(), &payload, &tx).await?
        }
        SingleMutationKind::Update => {
            ResolveNested::update(schema.models(), model.as_ref(), &payload, &tx).await?
        }
        SingleMutationKind::Upsert => {
            ResolveNested::upsert(schema.models(), model.as_ref(), &payload, None, &tx).await?
        }
    };
    Ok(ResolvedValue::Object(obj))
}

#[cfg(feature = "database")]
async fn resolve_nested_many_mutation(
    schema: &ExecutableSchema,
    field: &Field,
    directive: &apollo_compiler::ast::Directive,
    argument_set: &ArgumentSet,
    op: ManyMutationOp,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, directive, true)?;
    let payloads = extract_many_mutation_payloads(directive.name.as_str(), field, argument_set)?;
    let tx = TransactionalMutations::new(schema.effective_transactional_mutations());
    let objs = match op {
        ManyMutationOp::Create => {
            ResolveNested::create_many(schema.models(), model.as_ref(), &payloads, &tx).await?
        }
        ManyMutationOp::Update => {
            ResolveNested::update_many(schema.models(), model.as_ref(), &payloads, &tx).await?
        }
        ManyMutationOp::Upsert => {
            ResolveNested::upsert_many(schema.models(), model.as_ref(), &payloads, None, &tx).await?
        }
    };
    Ok(ResolvedValue::List(
        objs.into_iter().map(ResolvedValue::Object).collect(),
    ))
}

#[cfg(feature = "database")]
async fn resolve_existence_directive(
    schema: &ExecutableSchema,
    field: &Field,
    directive: &apollo_compiler::ast::Directive,
    action: ExistenceAction,
    args: &ArgumentMap,
) -> Result<ResolvedValue> {
    let model = resolve_model_for_directive(schema, field, directive, true)?;
    let global_id = directive_bool_arg(directive, "globalId").unwrap_or(false);
    let returns_list = matches!(field.ty(), AstType::List(_) | AstType::NonNullList(_));
    let tx = TransactionalMutations::new(schema.effective_transactional_mutations());
    ModifyModelExistenceDirective::new(action, global_id)
        .execute_from_args(model.as_ref(), args, None, returns_list, &tx)
        .await
}

#[cfg(not(feature = "database"))]
async fn resolve_all_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _all_dir: &apollo_compiler::ast::Directive,
    _argument_set: &ArgumentSet,
    _query_auth: &QueryAuthContext,
    _context: &dyn GraphQLContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@all on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

#[cfg(not(feature = "database"))]
async fn resolve_find_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _find_dir: &apollo_compiler::ast::Directive,
    _argument_set: &ArgumentSet,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@find on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

#[cfg(not(feature = "database"))]
async fn resolve_first_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _first_dir: &apollo_compiler::ast::Directive,
    _argument_set: &ArgumentSet,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@first on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

#[cfg(not(feature = "database"))]
#[allow(clippy::too_many_arguments)]
async fn resolve_count_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _count_dir: &apollo_compiler::ast::Directive,
    _parent: &ResolvedValue,
    _argument_set: &ArgumentSet,
    _args: &ArgumentMap,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@count on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

#[cfg(not(feature = "database"))]
#[allow(clippy::too_many_arguments)]
async fn resolve_aggregate_directive(
    _schema: &ExecutableSchema,
    _parent_type: &str,
    field: &Field,
    _agg_dir: &apollo_compiler::ast::Directive,
    _parent: &ResolvedValue,
    _argument_set: &ArgumentSet,
    _args: &ArgumentMap,
    _query_auth: &QueryAuthContext,
) -> Result<ResolvedValue> {
    Err(LighthouseError::directive(format!(
        "@aggregate on field `{}` requires the `database` feature on `lighthouse`",
        field.name
    )))
}

pub(super) fn is_field_visible(schema: &ExecutableSchema, field: &Field) -> bool {
    let env = schema.app_env();
    if !is_ast_element_visible(&field.definition.directives, env) {
        return false;
    }
    let inner_ty = field.ty().inner_named_type().as_str();
    if let Some(ty) = schema.schema().types.get(inner_ty)
        && !is_schema_element_visible(ty.directives(), env)
    {
        return false;
    }
    true
}

fn record_field_deprecation(schema: &ExecutableSchema, parent_type: &str, field: &Field) {
    if let Some(dep_dir) = field.definition.directives.get("deprecated") {
        schema.deprecated_usage().record(DeprecatedUsage {
            coordinate: format!("{parent_type}.{}", field.name),
            kind: DeprecatedKind::Field,
            reason: DeprecatedDirective::from_directive(dep_dir).reason,
        });
    }
}

pub(super) async fn resolve_runtime_type(
    schema: &ExecutableSchema,
    selection_ty: &NamedType,
    parent: &ResolvedValue,
) -> Result<String> {
    let ty_name = selection_ty.as_str();
    match schema.schema().types.get(ty_name) {
        Some(ExtendedType::Object(_)) => return Ok(ty_name.to_owned()),
        Some(ExtendedType::Interface(iface)) => {
            let resolver_key = iface
                .directives
                .get("interface")
                .and_then(|dir| InterfaceDirective::from_directive(&dir.node))
                .map(|d| d.resolve_type);
            let resolver = resolver_key
                .as_deref()
                .and_then(|k| schema.type_resolvers().get(k))
                .or_else(|| schema.type_resolvers().get(ty_name));
            if let Some(tr) = resolver
                && let Some(resolved) = tr.resolve_type(parent, ty_name).await?
            {
                return Ok(resolved);
            }
            if let ResolvedValue::Object(obj) = parent
                && let Some(matched) = find_concrete_type_for_object(schema, obj.type_name(), Some(ty_name), None)
            {
                return Ok(matched);
            }
        }
        Some(ExtendedType::Union(union_ty)) => {
            let resolver_key = union_ty
                .directives
                .get("union")
                .and_then(|dir| UnionDirective::from_directive(&dir.node))
                .map(|d| d.resolve_type);
            let resolver = resolver_key
                .as_deref()
                .and_then(|k| schema.type_resolvers().get(k))
                .or_else(|| schema.type_resolvers().get(ty_name));
            if let Some(tr) = resolver
                && let Some(resolved) = tr.resolve_type(parent, ty_name).await?
            {
                return Ok(resolved);
            }
            if let ResolvedValue::Object(obj) = parent
                && let Some(matched) =
                    find_concrete_type_for_object(schema, obj.type_name(), None, Some(union_ty))
            {
                return Ok(matched);
            }
        }
        _ => {}
    }
    Ok(parent_type_name(parent, ty_name).to_owned())
}

fn find_concrete_type_for_object(
    schema: &ExecutableSchema,
    rust_type_name: &str,
    interface_name: Option<&str>,
    union_ty: Option<&apollo_compiler::schema::UnionType>,
) -> Option<String> {
    let matches_container = |obj: &apollo_compiler::schema::ObjectType| {
        if let Some(iface) = interface_name {
            return obj
                .implements_interfaces
                .iter()
                .any(|i| i.name.as_str() == iface);
        }
        if let Some(u) = union_ty {
            return u.members.iter().any(|m| m.name.as_str() == obj.name.as_str());
        }
        true
    };

    if let Some(ExtendedType::Object(obj)) = schema.schema().types.get(rust_type_name)
        && matches_container(obj)
    {
        return Some(rust_type_name.to_owned());
    }

    for (name, ty) in &schema.schema().types {
        if let ExtendedType::Object(obj) = ty
            && matches_container(obj)
            && obj
                .directives
                .get("model")
                .and_then(|d| directive_string_arg(&d.node, "class"))
                .is_some_and(|class| class == rust_type_name)
        {
            return Some(name.as_str().to_owned());
        }
    }
    None
}

#[cfg(feature = "subscriptions")]
pub(super) fn collect_fields_ignoring_defer<'doc>(
    schema: &Schema,
    doc: &'doc Valid<ExecutableDocument>,
    selection_set: &'doc SelectionSet,
    runtime_type: &str,
    variables: &JsonMap<String, JsonValue>,
    out: &mut Vec<&'doc apollo_compiler::Node<Field>>,
) {
    collect_fields(schema, doc, selection_set, runtime_type, variables, out);
}

pub(super) fn collect_fields<'doc>(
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

pub(super) fn should_include(directives: &DirectiveList, variables: &JsonMap<String, JsonValue>) -> bool {
    if let Some(skip) = directives.get("skip")
        && directive_bool_arg_with_vars(skip, "if", variables) == Some(true)
    {
        return false;
    }
    if let Some(include) = directives.get("include")
        && directive_bool_arg_with_vars(include, "if", variables) == Some(false)
    {
        return false;
    }
    true
}

pub(super) fn directive_bool_arg_with_vars(
    dir: &apollo_compiler::ast::Directive,
    arg_name: &str,
    variables: &JsonMap<String, JsonValue>,
) -> Option<bool> {
    let val = dir.specified_argument_by_name(arg_name)?;
    ast_value_to_json(val, variables)?.as_bool()
}

pub(super) fn type_matches_condition(schema: &Schema, runtime_type: &str, condition: &str) -> bool {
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

pub(super) fn field_location(doc: &ExecutableDocument, field: &Field) -> Vec<GraphQLLocation> {
    field
        .name
        .location()
        .and_then(|span| span.line_column(&doc.sources))
        .map(GraphQLLocation::from)
        .into_iter()
        .collect()
}

/// Ensures `Any` stays imported for trait-object contexts.
fn _type_check_any(_: &dyn Any) {}
