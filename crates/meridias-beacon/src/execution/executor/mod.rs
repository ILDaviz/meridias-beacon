//! Spec-compliant async GraphQL query & mutation executor supporting variables,
//! fragments, `@include`/`@skip`, introspection, middleware chains, `@mock`, batched queries,
//! custom scalars, enums, argument directives, `@method`, `@event`, `@interface`/`@union`,
//! `@namespace`/`@namespaced`, `@hide`/`@show`, `@deprecated` tracking, and `ClientDirective`.

mod inputs;
mod middleware;
#[cfg_attr(feature = "database", path = "orm_db.rs")]
#[cfg_attr(not(feature = "database"), path = "orm_stub.rs")]
mod orm_resolvers;
mod selection;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use apollo_compiler::ast::OperationType;
use apollo_compiler::request::coerce_variable_values;
use apollo_compiler::response::JsonMap as ApolloJsonMap;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::auth::RequestAuthCache;
use crate::cache_control::CacheControl;
use crate::error::MeridiasBeaconError;
use crate::events::{
    BuildExtensionsResponse, EndExecution, ManipulateResult, StartExecution, dispatch,
    with_event_bus,
};
#[cfg(feature = "database")]
use crate::orm::BatchLoaderRegistry;
use crate::validation::{
    DisableIntrospectionRule, MaxQueryComplexityRule, MaxQueryDepthRule, QueryValidationContext,
    QueryValidationRule,
};

use super::context::{GraphQLContext, UserGraphQLContext};
use super::error_handler::{ErrorPool, GraphQLErrorItem};
use super::introspection::execute_introspection;
use super::response::{
    BatchResponse, ExtensionsResponse, GraphQLExecutionResult, GraphQLResponse, SingleResponse,
};
use super::schema::ExecutableSchema;
use super::value::ResolvedValue;

#[cfg(any(feature = "database", feature = "subscriptions"))]
pub(super) use inputs::prepare_field_arguments;
#[cfg(feature = "async-mutations")]
pub(super) use middleware::{FieldPipelineParams, execute_resolved_field_pipeline};
#[cfg(feature = "subscriptions")]
pub(super) use selection::collect_fields_ignoring_defer;
#[cfg(not(feature = "defer"))]
pub(super) use selection::directive_bool_arg_with_vars;
#[cfg(feature = "subscriptions")]
pub(super) use selection::field_location;
#[cfg(feature = "database")]
pub(super) use selection::{is_field_visible, resolve_runtime_type};
#[cfg(feature = "defer")]
pub(super) use selection::{SingleFieldExecParams, execute_single_field_into_map};
pub(crate) use selection::{should_include, type_matches_condition};
pub(super) use selection::collect_fields;

/// Boxed future used for recursive selection-set execution and middleware chains.
type BoxExecFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Shared parameters passed to ORM directive resolvers (`@count`, `@aggregate`, relations).
pub(super) struct OrmResolveParams<'a> {
    pub(super) schema: &'a ExecutableSchema,
    pub(super) doc: Option<&'a apollo_compiler::validation::Valid<apollo_compiler::ExecutableDocument>>,
    pub(super) parent_type: &'a str,
    pub(super) field: &'a apollo_compiler::executable::Field,
    pub(super) parent: &'a ResolvedValue,
    pub(super) argument_set: &'a super::arguments::ArgumentSet,
    pub(super) args: &'a super::schema::ArgumentMap,
    pub(super) variables: &'a JsonMap<String, JsonValue>,
    pub(super) query_auth: &'a super::schema::QueryAuthContext,
    #[cfg(feature = "database")]
    pub(super) batch_registry: Option<&'a BatchLoaderRegistry>,
}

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

/// Executes a batch of GraphQL operations sequentially with a shared [`GraphQLContext`],
/// enforcing [`crate::config::SecurityConfig::max_batch_size`] and
/// [`crate::config::SecurityConfig::effective_max_batch_complexity`]
/// before any operation executes.
pub async fn execute_batch(
    schema: &ExecutableSchema,
    requests: &[ExecutionRequest],
    context: Arc<dyn GraphQLContext>,
    debug: bool,
) -> BatchResponse {
    let sec = schema.security();
    if sec.max_batch_size > 0 && requests.len() > sec.max_batch_size {
        let pool = ErrorPool::new();
        let err = MeridiasBeaconError::Execution(format!(
            "Batch size {} exceeds maximum allowed batch size of {}.",
            requests.len(),
            sec.max_batch_size
        ));
        pool.record(&err, Vec::new(), Vec::new(), schema.error_handlers(), debug);
        return BatchResponse::new(vec![GraphQLResponse::from_errors(pool.take_all())]);
    }

    if let Some(max_batch_complexity) = sec.effective_max_batch_complexity() {
        let mut total_complexity = 0usize;
        let complexity_rule = MaxQueryComplexityRule::new(max_batch_complexity);

        for req in requests {
            let doc = if let Some(cached) = schema
                .query_cache()
                .get_document_arc(schema.schema_fingerprint(), &req.query)
            {
                cached
            } else if let Ok(parsed) =
                crate::cache::QueryCache::parse_document_uncached(schema.schema(), &req.query)
            {
                Arc::new(parsed)
            } else {
                continue;
            };

            let Ok(op) = doc.operations.get(req.operation_name.as_deref()) else {
                continue;
            };
            let coerced_vars_json: JsonMap<String, JsonValue> = if op.variables.is_empty()
                && req.variables.as_ref().is_none_or(JsonMap::is_empty)
            {
                JsonMap::new()
            } else {
                let raw_vars_json = JsonValue::Object(req.variables.clone().unwrap_or_default());
                serde_json::from_value::<ApolloJsonMap>(raw_vars_json)
                    .ok()
                    .and_then(|v| coerce_variable_values(schema.schema(), op, &v).ok())
                    .and_then(|cv| serde_json::to_value(cv.as_ref()).ok())
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default()
            };

            let qctx = QueryValidationContext::new(schema.schema(), &doc)
                .with_operation_name(req.operation_name.as_deref())
                .with_variables(&coerced_vars_json)
                .with_complexity_resolvers(schema.complexity_resolvers());

            let op_complexity = match complexity_rule.calculate(&qctx) {
                Ok(score) => score,
                Err(err) => {
                    let pool = ErrorPool::new();
                    pool.record(&err, Vec::new(), Vec::new(), schema.error_handlers(), debug);
                    return BatchResponse::new(vec![GraphQLResponse::from_errors(pool.take_all())]);
                }
            };
            total_complexity = total_complexity.saturating_add(op_complexity);
            if total_complexity > max_batch_complexity {
                let pool = ErrorPool::new();
                let err = MeridiasBeaconError::Execution(format!(
                    "Max batch query complexity should be {max_batch_complexity} but got {total_complexity}."
                ));
                pool.record(&err, Vec::new(), Vec::new(), schema.error_handlers(), debug);
                return BatchResponse::new(vec![GraphQLResponse::from_errors(pool.take_all())]);
            }
        }
    }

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
    let trace = super::ecosystem::OperationTraceHandle::start(schema, context.as_ref());

    let parse_start = trace.elapsed_ns();
    let (doc, was_cached) = if let Some(cached) = schema
        .query_cache()
        .get_document_arc(schema.schema_fingerprint(), &request.query)
    {
        (cached, true)
    } else {
        match crate::cache::QueryCache::parse_document_uncached(schema.schema(), &request.query) {
            Ok(valid) => (Arc::new(valid), false),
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
            &MeridiasBeaconError::directive(
                "GraphQL subscriptions require the `subscriptions` feature on `meridias-beacon`",
            ),
            Vec::new(),
            Vec::new(),
            schema.error_handlers(),
            debug,
        );
        return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(pool.take_all()));
    }

    let (coerced_vars, coerced_vars_json): (
        apollo_compiler::validation::Valid<ApolloJsonMap>,
        JsonMap<String, JsonValue>,
    ) = if operation.variables.is_empty()
        && request.variables.as_ref().is_none_or(JsonMap::is_empty)
    {
        (
            apollo_compiler::validation::Valid::assume_valid(ApolloJsonMap::new()),
            JsonMap::new(),
        )
    } else {
        let raw_vars_json = JsonValue::Object(request.variables.clone().unwrap_or_default());
        let apollo_vars_in: ApolloJsonMap = match serde_json::from_value(raw_vars_json) {
            Ok(v) => v,
            Err(err) => {
                let pool = ErrorPool::new();
                pool.record(
                    &MeridiasBeaconError::Json(err),
                    Vec::new(),
                    Vec::new(),
                    schema.error_handlers(),
                    debug,
                );
                return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(
                    pool.take_all(),
                ));
            }
        };

        let coerced_vars = match coerce_variable_values(schema.schema(), operation, &apollo_vars_in)
        {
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

        let coerced_vars_json = serde_json::to_value(coerced_vars.as_ref())
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        (coerced_vars, coerced_vars_json)
    };

    let op_type_str = match operation.operation_type {
        OperationType::Query => "query",
        OperationType::Mutation => "mutation",
        OperationType::Subscription => "subscription",
    };

    let should_dispatch_events =
        schema.events().is_active() || laravel::context::Context::current().is_some();

    if should_dispatch_events {
        let _ = dispatch(StartExecution {
            operation_name: operation.name.as_ref().map(|n| n.as_str().to_owned()),
            operation_type: op_type_str.to_owned(),
            query: request.query.clone(),
        })
        .await;
    }

    let val_start = trace.elapsed_ns();
    let is_single_op_doc =
        doc.operations.named.len() + usize::from(doc.operations.anonymous.is_some()) <= 1;
    let skip_cacheable_rules = was_cached && is_single_op_doc;
    let sec = schema.security();
    let need_introspection_rule = sec.disable_introspection && !skip_cacheable_rules;
    let need_depth_rule = sec.max_query_depth > 0 && !skip_cacheable_rules;
    let need_complexity_rule = sec.max_query_complexity > 0
        && (!skip_cacheable_rules || schema.fast_flags().has_complexity_directives);
    let custom_rules = schema.custom_validation_rules();
    let need_custom_rules = !custom_rules.is_empty()
        && (!skip_cacheable_rules || custom_rules.iter().any(|r| !r.is_cacheable()));

    if need_introspection_rule || need_depth_rule || need_complexity_rule || need_custom_rules {
        let query_ctx = QueryValidationContext::new(schema.schema(), &doc)
            .with_operation_name(request.operation_name.as_deref())
            .with_variables(&coerced_vars_json)
            .with_complexity_resolvers(schema.complexity_resolvers());

        let mut val_err = None;
        if need_introspection_rule
            && let Err(err) = DisableIntrospectionRule::new(true).validate(&query_ctx)
        {
            val_err = Some(err);
        }
        if val_err.is_none()
            && need_depth_rule
            && let Err(err) = MaxQueryDepthRule::new(sec.max_query_depth).validate(&query_ctx)
        {
            val_err = Some(err);
        }
        if val_err.is_none()
            && need_complexity_rule
            && let Err(err) =
                MaxQueryComplexityRule::new(sec.max_query_complexity).validate(&query_ctx)
        {
            val_err = Some(err);
        }
        if val_err.is_none() && need_custom_rules {
            for rule in custom_rules {
                if skip_cacheable_rules && rule.is_cacheable() {
                    continue;
                }
                if let Err(err) = rule.validate(&query_ctx) {
                    val_err = Some(err);
                    break;
                }
            }
        }

        if let Some(err) = val_err {
            trace.record_validation(val_start, trace.elapsed_ns().saturating_sub(val_start));
            let pool = ErrorPool::new();
            pool.record(&err, Vec::new(), Vec::new(), schema.error_handlers(), debug);
            if should_dispatch_events {
                let _ = dispatch(EndExecution { has_errors: true }).await;
            }
            return GraphQLExecutionResult::Single(GraphQLResponse::from_errors(pool.take_all()));
        }
    }
    if !was_cached {
        schema.query_cache().put_document_arc(
            schema.schema_fingerprint(),
            &request.query,
            Arc::clone(&doc),
        );
    }
    trace.record_validation(val_start, trace.elapsed_ns().saturating_sub(val_start));

    #[cfg(feature = "subscriptions")]
    if matches!(operation.operation_type, OperationType::Subscription) && broadcast_root.is_none() {
        let response = super::async_subscriptions::execute_subscription_handshake(
            super::async_subscriptions::SubscriptionHandshakeParams {
                schema,
                doc: &doc,
                operation,
                query: &request.query,
                operation_name: request.operation_name.as_deref(),
                variables: &coerced_vars_json,
                context: &context,
                debug,
            },
        )
        .await;
        let has_errors = !response.errors.is_empty();
        let _ = dispatch(ManipulateResult { has_errors }).await;
        let _ = dispatch(EndExecution { has_errors }).await;
        return GraphQLExecutionResult::Single(response);
    }

    #[cfg(feature = "feature-flags")]
    let intro_filter_storage = match super::ecosystem::effective_introspection_filter(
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
    let intro_filter = intro_filter_storage.as_ref();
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

    let auth_cache = RequestAuthCache::new();

    let exec_fut = selection::execute_selection_set(selection::SelectionExecutionParams {
        schema,
        doc: &doc,
        selection_set: &operation.selection_set,
        parent: &root_value,
        variables: &coerced_vars_json,
        introspection_root_fields: &intro.fields,
        context: &context,
        auth_cache: Some(&auth_cache),
        path: Vec::new(),
        error_pool: &error_pool,
        cache_control: active_cache_control,
        parent_max_age: None,
        #[cfg(feature = "database")]
        batch_registry: batch_registry.as_ref(),
        #[cfg(feature = "defer")]
        deferred_tasks: Some(&mut deferred_tasks),
        broadcast_root,
        trace: Some(&trace),
        debug,
    });

    #[cfg(feature = "tracing")]
    let data = {
        let op_span = crate::tracing::operation_span(
            op_type_str,
            operation.name.as_ref().map(|n| n.as_str()),
            Some(schema.schema_fingerprint()),
        );
        ::tracing::Instrument::instrument(exec_fut, op_span).await
    }
    .unwrap_or(JsonValue::Null);
    #[cfg(not(feature = "tracing"))]
    let data = exec_fut.await.unwrap_or(JsonValue::Null);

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
