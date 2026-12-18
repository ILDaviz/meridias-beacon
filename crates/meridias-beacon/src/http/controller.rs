//! `GraphQLController`, `GraphQLService`, and GraphQL-over-HTTP / Multipart request handling.

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_compiler::ExecutableDocument;
use apollo_compiler::ast::OperationType;
use axum::body::Body;
use axum::extract::{FromRequest, Multipart, Request as AxumRequest};
use http::{HeaderMap, StatusCode, header};
use laravel::container::Inject;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::ast::ASTCache;
use crate::auth::{AuthenticationErrorHandler, AuthorizationErrorHandler};
use crate::config::{MeridiasBeaconConfig, SecurityConfig};
use crate::error::{ClientSafe, MeridiasBeaconError, Result};
use crate::events::{
    EndOperationOrOperations, EndRequest, LifecycleEventBus, StartOperationOrOperations,
    StartRequest, dispatch, with_event_bus,
};
use crate::execution::{
    AlwaysReportingErrorHandler, BatchResponse, ContextFactory, ContextRequest, CreatesContext,
    CreatesResponse, DefaultResponseCreator, ErrorHandler, ExecutableSchema, ExecutionRequest,
    GraphQLContext, GraphQLErrorItem, GraphQLExecutionResult, GraphQLResponse,
    ReportingErrorHandler, SingleResponse, UploadedPart, execute_batch,
    execute_query_stream_with_context, execute_query_with_context,
};
use crate::provider::MeridiasBeaconRegistry;
use crate::schema::{
    FileSchemaSourceProvider, InMemorySchemaSourceProvider, SchemaBuilder, SchemaSourceProvider,
};
use crate::testing::RethrowingErrorHandler;
use crate::validation::{
    CacheableValidationRulesProvider, ValidationErrorHandler, ValidationRulesProvider,
};

use super::middleware::AttemptedAuth;

const MAX_JSON_BODY_BYTES: usize = 16 * 1024 * 1024;

/// JSON body accepted by `POST /graphql` according to the GraphQL-over-HTTP spec.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GraphQLRequest {
    /// Executable GraphQL query or mutation document string.
    pub query: String,
    /// Optional operation name when the document contains multiple operations.
    #[serde(rename = "operationName", default)]
    pub operation_name: Option<String>,
    /// Optional variable values map.
    #[serde(default)]
    pub variables: Option<JsonMap<String, JsonValue>>,
}

impl From<GraphQLRequest> for ExecutionRequest {
    fn from(req: GraphQLRequest) -> Self {
        Self {
            query: req.query,
            operation_name: req.operation_name,
            variables: req.variables,
        }
    }
}

impl From<&GraphQLRequest> for ExecutionRequest {
    fn from(req: &GraphQLRequest) -> Self {
        Self {
            query: req.query.clone(),
            operation_name: req.operation_name.clone(),
            variables: req.variables.clone(),
        }
    }
}

/// Incoming JSON payload for `POST /graphql`: either a single operation or a batch array.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum GraphQLRequestPayload {
    /// Single GraphQL operation object `{ query, operationName, variables }`.
    Single(GraphQLRequest),
    /// Batched array of GraphQL operations `[{ query, ... }, ...]`.
    Batch(Vec<GraphQLRequest>),
}

/// URL query parameters accepted by `GET /graphql`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct GraphQLGetQuery {
    /// Executable GraphQL query string.
    pub query: Option<String>,
    /// Optional operation name.
    #[serde(rename = "operationName", default)]
    pub operation_name: Option<String>,
    /// Optional JSON-encoded variable map.
    #[serde(default)]
    pub variables: Option<String>,
}

/// Shared GraphQL execution service registered in Laravel's service container.
#[derive(Clone)]
pub struct GraphQLService {
    schema: std::result::Result<Option<Arc<ExecutableSchema>>, String>,
    debug: bool,
    events: LifecycleEventBus,
    context_factory: Arc<dyn CreatesContext>,
    response_creator: Arc<dyn CreatesResponse>,
    #[cfg(feature = "subscriptions")]
    subscription_service: crate::subscriptions::SubscriptionService,
}

impl std::fmt::Debug for GraphQLService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphQLService")
            .field("has_schema", &self.schema.as_ref().is_ok_and(Option::is_some))
            .field("debug", &self.debug)
            .field("events", &self.events)
            .field("context_factory", &self.context_factory)
            .field("response_creator", &self.response_creator)
            .finish()
    }
}

impl GraphQLService {
    /// Builds a [`GraphQLService`] from [`MeridiasBeaconConfig`] and [`MeridiasBeaconRegistry`].
    ///
    /// If an inline schema is set on `registry`, it is compiled immediately.
    /// Otherwise, if `config.schema_path` exists on disk, it is read and compiled.
    /// When neither exists (e.g. an empty Fase 0 provider smoke test), the service
    /// boots cleanly and reports a descriptive GraphQL error if `/graphql` is called.
    #[must_use]
    pub fn from_config_and_registry(
        config: &MeridiasBeaconConfig,
        registry: &MeridiasBeaconRegistry,
    ) -> Self {
        let debug = config.debug > 0;
        let source: Option<Arc<dyn SchemaSourceProvider>> =
            if let Some(inline) = &registry.inline_schema {
                Some(Arc::new(InMemorySchemaSourceProvider::new(
                    "schema.graphql",
                    inline.clone(),
                )))
            } else if config.schema_path.exists() {
                Some(Arc::new(FileSchemaSourceProvider::new(&config.schema_path)))
            } else {
                None
            };

        let explicit_handlers = &registry.error_handlers;
        let configured_handlers = if explicit_handlers.is_empty() {
            resolve_configured_error_handlers(&config.error_handlers, &config.guards)
        } else {
            explicit_handlers.clone()
        };

        let schema = match source {
            Some(provider) => {
                let mut builder = SchemaBuilder::new(provider).with_registry(registry.clone());
                if config.schema_cache.enable {
                    builder = builder.with_cache(ASTCache::from_config(config));
                }
                builder
                    .build_sync()
                    .map(|mut compiled| {
                        let default_sec = SecurityConfig::default();
                        let effective_security = SecurityConfig {
                            max_query_complexity: if registry.security.max_query_complexity
                                != default_sec.max_query_complexity
                            {
                                registry.security.max_query_complexity
                            } else {
                                config.security.max_query_complexity
                            },
                            max_query_depth: if registry.security.max_query_depth
                                != default_sec.max_query_depth
                            {
                                registry.security.max_query_depth
                            } else {
                                config.security.max_query_depth
                            },
                            disable_introspection: registry.security.disable_introspection
                                || config.security.disable_introspection,
                            max_batch_size: if registry.security.max_batch_size
                                != default_sec.max_batch_size
                            {
                                registry.security.max_batch_size
                            } else {
                                config.security.max_batch_size
                            },
                            max_batch_complexity: if registry.security.max_batch_complexity
                                != default_sec.max_batch_complexity
                            {
                                registry.security.max_batch_complexity
                            } else {
                                config.security.max_batch_complexity
                            },
                            max_body_bytes: if registry.security.max_body_bytes
                                != default_sec.max_body_bytes
                            {
                                registry.security.max_body_bytes
                            } else {
                                config.security.max_body_bytes
                            },
                            max_upload_file_bytes: if registry.security.max_upload_file_bytes
                                != default_sec.max_upload_file_bytes
                            {
                                registry.security.max_upload_file_bytes
                            } else {
                                config.security.max_upload_file_bytes
                            },
                            max_upload_files: if registry.security.max_upload_files
                                != default_sec.max_upload_files
                            {
                                registry.security.max_upload_files
                            } else {
                                config.security.max_upload_files
                            },
                            max_upload_total_bytes: if registry.security.max_upload_total_bytes
                                != default_sec.max_upload_total_bytes
                            {
                                registry.security.max_upload_total_bytes
                            } else {
                                config.security.max_upload_total_bytes
                            },
                        };
                        compiled.set_security(effective_security);
                        if !config.transactional_mutations && registry.transactional_mutations {
                            compiled.set_transactional_mutations(false);
                        }
                        if !configured_handlers.is_empty() {
                            compiled.set_error_handlers(configured_handlers);
                        }
                        if config.federation != crate::config::FederationConfig::default()
                            && registry.federation_config
                                == crate::config::FederationConfig::default()
                        {
                            compiled.set_federation_config(config.federation.clone());
                        }
                        if config.tracing != crate::config::TracingConfig::default()
                            && registry.tracing_config == crate::config::TracingConfig::default()
                        {
                            compiled.set_tracing_config(config.tracing.clone());
                        }
                        #[cfg(feature = "subscriptions")]
                        if config.subscriptions != crate::config::SubscriptionsConfig::default()
                            && registry.subscriptions_config
                                == crate::config::SubscriptionsConfig::default()
                        {
                            compiled.set_subscription_service(
                                crate::subscriptions::SubscriptionService::from_config_and_registry(
                                    &config.subscriptions,
                                    registry,
                                ),
                            );
                        }
                        let compiled = Arc::new(compiled);
                        wire_phase10_executors(&compiled);
                        compiled
                    })
                    .map(Some)
                    .map_err(|err| err.to_string())
            }
            None => Ok(None),
        };

        #[cfg(feature = "subscriptions")]
        let subscription_service = match &schema {
            Ok(Some(compiled)) => compiled.subscription_service().clone(),
            _ => crate::subscriptions::SubscriptionService::from_config_and_registry(
                &config.subscriptions,
                registry,
            ),
        };

        Self {
            schema,
            debug,
            events: registry.events.clone(),
            context_factory: Arc::new(ContextFactory),
            response_creator: Arc::new(DefaultResponseCreator),
            #[cfg(feature = "subscriptions")]
            subscription_service,
        }
    }

    /// Creates a [`GraphQLService`] directly from a pre-compiled [`ExecutableSchema`].
    #[must_use]
    pub fn with_schema(schema: ExecutableSchema, debug: bool) -> Self {
        let events = schema.events().clone();
        #[cfg(feature = "subscriptions")]
        let subscription_service = schema.subscription_service().clone();
        let compiled = Arc::new(schema);
        wire_phase10_executors(&compiled);
        Self {
            schema: Ok(Some(compiled)),
            debug,
            events,
            context_factory: Arc::new(ContextFactory),
            response_creator: Arc::new(DefaultResponseCreator),
            #[cfg(feature = "subscriptions")]
            subscription_service,
        }
    }

    /// Replaces the [`CreatesContext`] factory used for incoming HTTP requests.
    #[must_use]
    pub fn with_context_factory(mut self, factory: Arc<dyn CreatesContext>) -> Self {
        self.context_factory = factory;
        self
    }

    /// Replaces the [`CreatesResponse`] serializer used for HTTP responses.
    #[must_use]
    pub fn with_response_creator(mut self, creator: Arc<dyn CreatesResponse>) -> Self {
        self.response_creator = creator;
        self
    }

    /// Returns the active [`SecurityConfig`] for this service.
    #[must_use]
    pub fn security(&self) -> SecurityConfig {
        self.schema()
            .map(|s| s.security().clone())
            .unwrap_or_default()
    }

    /// Returns a reference to the compiled schema when available.
    #[must_use]
    pub fn schema(&self) -> Option<&ExecutableSchema> {
        self.schema.as_ref().ok().and_then(|opt| opt.as_deref())
    }

    /// Returns the active [`ValidationRulesProvider`] when a schema is loaded.
    #[must_use]
    pub fn validation_rules_provider(&self) -> Option<ValidationRulesProvider> {
        self.schema()
            .map(ExecutableSchema::validation_rules_provider)
    }

    /// Returns the active [`CacheableValidationRulesProvider`] when a schema is loaded.
    #[must_use]
    pub fn cacheable_validation_rules_provider(&self) -> Option<CacheableValidationRulesProvider> {
        self.schema()
            .map(ExecutableSchema::cacheable_validation_rules_provider)
    }

    /// Returns the shared [`LifecycleEventBus`].
    #[must_use]
    pub fn events(&self) -> &LifecycleEventBus {
        &self.events
    }

    /// Returns whether debug error reporting is enabled.
    #[must_use]
    pub const fn debug(&self) -> bool {
        self.debug
    }

    /// Returns the shared [`crate::subscriptions::SubscriptionService`].
    #[cfg(feature = "subscriptions")]
    #[must_use]
    pub const fn subscription_service(&self) -> &crate::subscriptions::SubscriptionService {
        &self.subscription_service
    }

    /// Builds a [`GraphQLContext`] for an incoming [`ContextRequest`].
    pub async fn build_context(
        &self,
        request: Option<&ContextRequest>,
    ) -> Result<Arc<dyn GraphQLContext>> {
        self.context_factory.generate(request).await
    }

    /// Executes an incoming [`GraphQLRequest`] with a default HTTP/user context.
    pub async fn execute(&self, request: GraphQLRequest) -> GraphQLResponse {
        match self.build_context(None).await {
            Ok(ctx) => self.execute_with_context(request, ctx).await,
            Err(err) => self.error_response(&err),
        }
    }

    /// Executes an incoming [`GraphQLRequest`] with an explicit [`GraphQLContext`].
    pub async fn execute_with_context(
        &self,
        request: GraphQLRequest,
        context: Arc<dyn GraphQLContext>,
    ) -> SingleResponse {
        match &self.schema {
            Ok(Some(schema)) => {
                let exec_req = ExecutionRequest::from(request);
                execute_query_with_context(schema, &exec_req, context, self.debug).await
            }
            Ok(None) => self.missing_schema_response(),
            Err(msg) => self.schema_error_response(msg),
        }
    }

    /// Executes an incoming [`GraphQLRequest`] with an explicit [`GraphQLContext`], preserving
    /// Incremental Delivery (`@defer`) streams when active.
    pub async fn execute_stream_with_context(
        &self,
        request: GraphQLRequest,
        context: Arc<dyn GraphQLContext>,
    ) -> GraphQLExecutionResult {
        match &self.schema {
            Ok(Some(schema)) => {
                let exec_req = ExecutionRequest::from(request);
                execute_query_stream_with_context(schema, &exec_req, context, self.debug).await
            }
            Ok(None) => GraphQLExecutionResult::Single(self.missing_schema_response()),
            Err(msg) => GraphQLExecutionResult::Single(self.schema_error_response(msg)),
        }
    }

    /// Executes a batch of [`GraphQLRequest`]s with a shared [`GraphQLContext`].
    pub async fn execute_batch_with_context(
        &self,
        requests: &[GraphQLRequest],
        context: Arc<dyn GraphQLContext>,
    ) -> BatchResponse {
        match &self.schema {
            Ok(Some(schema)) => {
                let exec_reqs: Vec<ExecutionRequest> =
                    requests.iter().map(ExecutionRequest::from).collect();
                execute_batch(schema, &exec_reqs, context, self.debug).await
            }
            Ok(None) => {
                let err_resp = self.missing_schema_response();
                BatchResponse::new(vec![err_resp; requests.len()])
            }
            Err(msg) => {
                let err_resp = self.schema_error_response(msg);
                BatchResponse::new(vec![err_resp; requests.len()])
            }
        }
    }

    /// Serializes a [`SingleResponse`] via the configured [`CreatesResponse`].
    #[must_use]
    pub fn create_response(&self, result: SingleResponse) -> JsonValue {
        self.response_creator.create_response(result)
    }

    /// Serializes a [`BatchResponse`] via the configured [`CreatesResponse`].
    #[must_use]
    pub fn create_batch_response(&self, results: BatchResponse) -> JsonValue {
        self.response_creator.create_batch_response(results)
    }

    fn missing_schema_response(&self) -> SingleResponse {
        let err =
            MeridiasBeaconError::definition("No GraphQL schema configured on MeridiasBeaconServiceProvider");
        self.error_response(&err)
    }

    fn schema_error_response(&self, msg: &str) -> SingleResponse {
        let mut extensions = JsonMap::new();
        extensions.insert("category".to_owned(), JsonValue::String("schema".to_owned()));
        GraphQLResponse::from_errors(vec![GraphQLErrorItem {
            message: if self.debug {
                msg.to_owned()
            } else {
                "Internal server error".to_owned()
            },
            locations: Vec::new(),
            path: Vec::new(),
            extensions,
        }])
    }

    fn error_response(&self, err: &MeridiasBeaconError) -> SingleResponse {
        let mut extensions = err.extensions().unwrap_or_default();
        extensions.insert(
            "category".to_owned(),
            JsonValue::String(err.get_category().to_owned()),
        );
        GraphQLResponse::from_errors(vec![GraphQLErrorItem {
            message: if err.is_client_safe() || self.debug {
                err.to_string()
            } else {
                "Internal server error".to_owned()
            },
            locations: Vec::new(),
            path: Vec::new(),
            extensions,
        }])
    }
}

fn resolve_configured_error_handlers(
    names: &[String],
    guards: &[String],
) -> Vec<Arc<dyn ErrorHandler>> {
    let mut handlers: Vec<Arc<dyn ErrorHandler>> = Vec::new();
    for name in names {
        match name.trim() {
            "RethrowingErrorHandler" => handlers.push(Arc::new(RethrowingErrorHandler::new())),
            "AuthenticationErrorHandler" => {
                handlers.push(Arc::new(AuthenticationErrorHandler::with_guards(
                    guards.to_vec(),
                )));
            }
            "AuthorizationErrorHandler" => {
                handlers.push(Arc::new(AuthorizationErrorHandler::new()));
            }
            "ValidationErrorHandler" => {
                handlers.push(Arc::new(ValidationErrorHandler::new()));
            }
            "AlwaysReportingErrorHandler" => {
                handlers.push(Arc::new(AlwaysReportingErrorHandler::new()));
            }
            "ReportingErrorHandler" => handlers.push(Arc::new(ReportingErrorHandler::new())),
            _ => {}
        }
    }
    handlers
}

/// HTTP controller handling `POST` (JSON single, JSON batch, and `multipart/form-data`)
/// and `GET` GraphQL requests.
///
/// Mirrors `Nuwave\Lighthouse\Http\GraphQLController`.
#[derive(Debug, Clone, Copy, Default)]
pub struct GraphQLController;

impl GraphQLController {
    /// Handles `POST` GraphQL requests (single JSON, batched JSON, multipart uploads, and `@defer` streams).
    pub async fn post(
        service: Inject<GraphQLService>,
        request: AxumRequest,
    ) -> axum::response::Response {
        let bus = service.events().clone();
        with_event_bus(bus, async move { Self::handle_post_inner(&service, request).await }).await
    }

    /// Handles `GET` GraphQL requests (`?query=...&operationName=...&variables=...`).
    ///
    /// Rejects `mutation` operations with HTTP `405 Method Not Allowed` per the
    /// GraphQL-over-HTTP specification.
    pub async fn get(
        service: Inject<GraphQLService>,
        request: AxumRequest,
    ) -> axum::response::Response {
        let bus = service.events().clone();
        with_event_bus(bus, async move { Self::handle_get_inner(&service, request).await }).await
    }

    async fn handle_post_inner(
        service: &GraphQLService,
        request: AxumRequest,
    ) -> axum::response::Response {
        let (parts, body) = request.into_parts();
        let method = parts.method.to_string();
        let uri = parts
            .uri
            .path_and_query()
            .map_or_else(|| parts.uri.path().to_owned(), |pq| pq.as_str().to_owned());

        let should_dispatch =
            service.events().is_active() || laravel::context::Context::current().is_some();
        if should_dispatch {
            let _ = dispatch(StartRequest {
                method: method.clone(),
                uri: uri.clone(),
            })
            .await;
        }

        let mut ctx_req = build_context_request(&parts, method, uri).await;

        let result = if is_multipart(&parts.headers) {
            let axum_req = AxumRequest::from_parts(parts, body);
            Self::execute_multipart_post(service, axum_req, &mut ctx_req).await
        } else if !is_supported_json_content_type(&parts.headers) {
            json_axum_response(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                HeaderMap::new(),
                &request_error_json(
                    "Unsupported Content-Type. Expected `application/json`, `application/graphql+json`, or `multipart/form-data`.",
                ),
            )
        } else {
            Self::execute_json_post(service, body, ctx_req).await
        };

        if should_dispatch {
            let _ = dispatch(EndRequest {
                status_code: result.status().as_u16(),
            })
            .await;
        }

        result
    }

    async fn execute_json_post(
        service: &GraphQLService,
        body: Body,
        ctx_req: ContextRequest,
    ) -> axum::response::Response {
        let sec = service.security();
        let max_body = if sec.max_body_bytes > 0 {
            sec.max_body_bytes
        } else {
            MAX_JSON_BODY_BYTES
        };

        let bytes = match axum::body::to_bytes(body, max_body).await {
            Ok(b) => b,
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("length limit exceeded") {
                    return json_axum_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        HeaderMap::new(),
                        &request_error_json(format!(
                            "GraphQL request body exceeds maximum allowed size of {max_body} bytes."
                        )),
                    );
                }
                return bad_request_json(format!("Failed to read GraphQL request body: {err}"));
            }
        };

        let payload: GraphQLRequestPayload = match serde_json::from_slice(&bytes) {
            Ok(p) => p,
            Err(err) => {
                return bad_request_json(format!("Invalid GraphQL JSON payload: {err}"));
            }
        };

        execute_payload(service, payload, ctx_req).await
    }

    async fn execute_multipart_post(
        service: &GraphQLService,
        request: AxumRequest,
        ctx_req: &mut ContextRequest,
    ) -> axum::response::Response {
        let sec = service.security();
        let max_body = if sec.max_body_bytes > 0 {
            sec.max_body_bytes
        } else {
            MAX_JSON_BODY_BYTES
        };

        let mut multipart = match Multipart::from_request(request, &()).await {
            Ok(mp) => mp,
            Err(err) => {
                return bad_request_json(format!("Invalid multipart/form-data request: {err}"));
            }
        };

        let mut operations_raw: Option<String> = None;
        let mut map_raw: Option<String> = None;
        let mut files: BTreeMap<String, UploadedPart> = BTreeMap::new();
        let mut total_upload_bytes: usize = 0;

        loop {
            let mut field = match multipart.next_field().await {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(err) => {
                    return bad_request_json(format!("Failed to parse multipart field: {err}"));
                }
            };

            let Some(name) = field.name().map(str::to_owned) else {
                continue;
            };
            let filename = field.file_name().map(str::to_owned);
            let content_type = field.content_type().map(str::to_owned);

            let is_meta_field = filename.is_none() && (name == "operations" || name == "map");
            if !is_meta_field {
                if files.contains_key(&name) {
                    return bad_request_json(format!(
                        "Duplicate multipart file part `{name}`."
                    ));
                }
                if sec.max_upload_files > 0 && files.len() >= sec.max_upload_files {
                    return json_axum_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        HeaderMap::new(),
                        &request_error_json(format!(
                            "Multipart upload file count exceeds maximum of {} files.",
                            sec.max_upload_files
                        )),
                    );
                }
            }

            let field_cap = if is_meta_field {
                max_body
            } else if sec.max_upload_file_bytes > 0 {
                sec.max_upload_file_bytes
            } else {
                usize::MAX
            };

            let mut bytes = Vec::new();
            loop {
                match field.chunk().await {
                    Ok(Some(chunk)) => {
                        let next_len = bytes.len().saturating_add(chunk.len());
                        if next_len > field_cap {
                            return json_axum_response(
                                StatusCode::PAYLOAD_TOO_LARGE,
                                HeaderMap::new(),
                                &request_error_json(format!(
                                    "Multipart field `{name}` exceeds maximum allowed size of {field_cap} bytes."
                                )),
                            );
                        }
                        if !is_meta_field && sec.max_upload_total_bytes > 0 {
                            let next_total = total_upload_bytes.saturating_add(chunk.len());
                            if next_total > sec.max_upload_total_bytes {
                                return json_axum_response(
                                    StatusCode::PAYLOAD_TOO_LARGE,
                                    HeaderMap::new(),
                                    &request_error_json(format!(
                                        "Combined multipart upload size exceeds maximum of {} bytes.",
                                        sec.max_upload_total_bytes
                                    )),
                                );
                            }
                            total_upload_bytes = next_total;
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    Ok(None) => break,
                    Err(err) => {
                        return bad_request_json(format!(
                            "Failed to read multipart field `{name}`: {err}"
                        ));
                    }
                }
            }

            if name == "operations" && filename.is_none() {
                if operations_raw.is_some() {
                    return bad_request_json("Duplicate multipart `operations` field.");
                }
                let text = match String::from_utf8(bytes) {
                    Ok(s) => s,
                    Err(err) => {
                        return bad_request_json(format!(
                            "Multipart `operations` field is not valid UTF-8: {err}"
                        ));
                    }
                };
                operations_raw = Some(text);
            } else if name == "map" && filename.is_none() {
                if map_raw.is_some() {
                    return bad_request_json("Duplicate multipart `map` field.");
                }
                let text = match String::from_utf8(bytes) {
                    Ok(s) => s,
                    Err(err) => {
                        return bad_request_json(format!(
                            "Multipart `map` field is not valid UTF-8: {err}"
                        ));
                    }
                };
                map_raw = Some(text);
            } else {
                files.insert(
                    name,
                    UploadedPart {
                        filename,
                        content_type,
                        bytes,
                    },
                );
            }
        }

        let Some(ops_str) = operations_raw else {
            return bad_request_json("Multipart request is missing required `operations` field.");
        };

        let mut operations_json: JsonValue = match serde_json::from_str(&ops_str) {
            Ok(v) => v,
            Err(err) => {
                return bad_request_json(format!("Invalid multipart `operations` JSON: {err}"));
            }
        };
        let is_batch_ops = operations_json.is_array();

        if let Some(map_str) = map_raw {
            let map_val: JsonValue = match serde_json::from_str(&map_str) {
                Ok(v) => v,
                Err(err) => {
                    return bad_request_json(format!("Invalid multipart `map` JSON: {err}"));
                }
            };
            let Some(map_obj) = map_val.as_object() else {
                return bad_request_json("Multipart `map` field must be a JSON object.");
            };

            for (part_key, paths_val) in map_obj {
                let Some(paths) = paths_val.as_array() else {
                    return bad_request_json(format!(
                        "Multipart `map` entry `{part_key}` must be an array of paths."
                    ));
                };
                let Some(uploaded) = files.get(part_key).cloned() else {
                    return bad_request_json(format!(
                        "Multipart `map` references missing file part `{part_key}`."
                    ));
                };

                for path_val in paths {
                    let Some(path_str) = path_val.as_str() else {
                        return bad_request_json(format!(
                            "Multipart `map` path under `{part_key}` must be a string."
                        ));
                    };

                    if !is_valid_upload_map_path(path_str, is_batch_ops) {
                        return bad_request_json(format!(
                            "Invalid multipart `map` path `{path_str}`: must target `variables.*`."
                        ));
                    }

                    let descriptor = json!({
                        "__upload__": true,
                        "path": path_str,
                        "filename": uploaded.filename,
                        "content_type": uploaded.content_type,
                        "size": uploaded.bytes.len(),
                    });

                    let segments: Vec<&str> = path_str.split('.').collect();
                    if !set_json_path(&mut operations_json, &segments, descriptor) {
                        return bad_request_json(format!(
                            "Multipart `map` path `{path_str}` does not exist in `operations`."
                        ));
                    }

                    ctx_req
                        .uploads
                        .insert(path_str.to_owned(), uploaded.clone());
                }
            }
        }

        let payload: GraphQLRequestPayload = match serde_json::from_value(operations_json) {
            Ok(p) => p,
            Err(err) => {
                return bad_request_json(format!(
                    "Invalid GraphQL `operations` payload after applying `map`: {err}"
                ));
            }
        };

        execute_payload(service, payload, ctx_req.clone()).await
    }

    async fn handle_get_inner(
        service: &GraphQLService,
        request: AxumRequest,
    ) -> axum::response::Response {
        let (parts, _body) = request.into_parts();
        let method = parts.method.to_string();
        let uri = parts
            .uri
            .path_and_query()
            .map_or_else(|| parts.uri.path().to_owned(), |pq| pq.as_str().to_owned());

        let _ = dispatch(StartRequest {
            method: method.clone(),
            uri: uri.clone(),
        })
        .await;

        let result = Self::execute_get(service, &parts, method, uri).await;

        let _ = dispatch(EndRequest {
            status_code: result.status().as_u16(),
        })
        .await;

        result
    }

    async fn execute_get(
        service: &GraphQLService,
        parts: &http::request::Parts,
        method: String,
        uri: String,
    ) -> axum::response::Response {
        let query_params: GraphQLGetQuery =
            match axum::extract::Query::<GraphQLGetQuery>::try_from_uri(&parts.uri) {
                Ok(axum::extract::Query(params)) => params,
                Err(err) => {
                    return bad_request_json(format!("Invalid GET query string: {err}"));
                }
            };

        let Some(query) = query_params
            .query
            .map(|q| q.trim().to_owned())
            .filter(|q| !q.is_empty())
        else {
            return bad_request_json("GraphQL query parameter `query` is required.");
        };

        let variables: Option<JsonMap<String, JsonValue>> = match query_params.variables {
            Some(vars_str) if !vars_str.trim().is_empty() => {
                match serde_json::from_str::<JsonValue>(&vars_str) {
                    Ok(JsonValue::Object(map)) => Some(map),
                    Ok(_) => {
                        return bad_request_json(
                            "GraphQL GET `variables` parameter must be a JSON object.",
                        );
                    }
                    Err(err) => {
                        return bad_request_json(format!(
                            "Invalid JSON in GraphQL GET `variables` parameter: {err}"
                        ));
                    }
                }
            }
            _ => None,
        };

        // Per GraphQL-over-HTTP spec, mutations cannot be executed over HTTP GET.
        if is_mutation_operation(service, &query, query_params.operation_name.as_deref()) {
            return json_axum_response(
                StatusCode::METHOD_NOT_ALLOWED,
                HeaderMap::new(),
                &request_error_json("GET requests cannot execute mutations."),
            );
        }

        let ctx_req = build_context_request(parts, method, uri).await;
        let payload = GraphQLRequestPayload::Single(GraphQLRequest {
            query,
            operation_name: query_params.operation_name,
            variables,
        });

        execute_payload(service, payload, ctx_req).await
    }
}

/// Backwards-compatible handler function alias delegating to [`GraphQLController::post`].
pub async fn graphql_handler(
    service: Inject<GraphQLService>,
    request: AxumRequest,
) -> axum::response::Response {
    GraphQLController::post(service, request).await
}

async fn execute_payload(
    service: &GraphQLService,
    payload: GraphQLRequestPayload,
    ctx_req: ContextRequest,
) -> axum::response::Response {
    let context = match service.build_context(Some(&ctx_req)).await {
        Ok(ctx) => ctx,
        Err(err) => {
            let resp = service.error_response(&err);
            return json_axum_response(
                StatusCode::OK,
                HeaderMap::new(),
                &service.create_response(resp),
            );
        }
    };

    match payload {
        GraphQLRequestPayload::Single(single) => {
            let _ = dispatch(StartOperationOrOperations {
                is_batch: false,
                operation_count: 1,
            })
            .await;

            match service.execute_stream_with_context(single, context).await {
                GraphQLExecutionResult::Single(response) => {
                    let mut headers = HeaderMap::new();
                    if let Some(cc_header) = response.cache_control_header()
                        && let Ok(val) = header::HeaderValue::from_str(cc_header)
                    {
                        headers.insert(header::CACHE_CONTROL, val);
                    }

                    let _ = dispatch(EndOperationOrOperations { result_count: 1 }).await;

                    json_axum_response(StatusCode::OK, headers, &service.create_response(response))
                }
                #[cfg(feature = "defer")]
                GraphQLExecutionResult::Deferred { initial, defer } => {
                    let stream_res = defer
                        .execute_to_response_stream(
                            initial.data,
                            initial.errors,
                            initial.extensions,
                        )
                        .await;

                    let _ = dispatch(EndOperationOrOperations { result_count: 1 }).await;

                    match stream_res {
                        Ok(receiver) => {
                            let bytes = receiver.collect_all().await;
                            axum::response::Response::builder()
                                .status(StatusCode::OK)
                                .header(
                                    header::CONTENT_TYPE,
                                    crate::defer::MULTIPART_CONTENT_TYPE,
                                )
                                .body(Body::from(bytes))
                                .expect("valid multipart/mixed response")
                        }
                        Err(err) => {
                            let err_resp = service.error_response(&err);
                            json_axum_response(
                                StatusCode::OK,
                                HeaderMap::new(),
                                &service.create_response(err_resp),
                            )
                        }
                    }
                }
            }
        }
        GraphQLRequestPayload::Batch(batch_reqs) => {
            if batch_reqs.is_empty() {
                return bad_request_json(
                    "Batched GraphQL request must contain at least one operation.",
                );
            }
            let count = batch_reqs.len();
            let _ = dispatch(StartOperationOrOperations {
                is_batch: true,
                operation_count: count,
            })
            .await;

            let batch_res = service
                .execute_batch_with_context(&batch_reqs, context)
                .await;
            let result_count = batch_res.responses.len();
            let headers = batch_cache_control_headers(&batch_res);

            let _ = dispatch(EndOperationOrOperations { result_count }).await;

            json_axum_response(
                StatusCode::OK,
                headers,
                &service.create_batch_response(batch_res),
            )
        }
    }
}

fn wire_phase10_executors(compiled: &Arc<ExecutableSchema>) {
    #[cfg(not(any(feature = "subscriptions", feature = "async-mutations")))]
    let _ = compiled;

    #[cfg(feature = "subscriptions")]
    compiled.subscription_service().set_executor({
        let schema_for_sub = Arc::clone(compiled);
        Arc::new(move |subscriber, root_json| {
            let schema_owned = Arc::clone(&schema_for_sub);
            Box::pin(async move {
                crate::execution::execute_subscription_broadcast(
                    &schema_owned,
                    subscriber,
                    root_json,
                )
                .await
            })
        })
    });

    #[cfg(feature = "async-mutations")]
    compiled.async_mutation_queue().set_executor({
        let schema_for_async = Arc::clone(compiled);
        move |job, root, ctx| {
            let schema_owned = Arc::clone(&schema_for_async);
            async move {
                crate::execution::execute_queued_async_mutation(&schema_owned, job, root, ctx).await
            }
        }
    });
}

fn batch_cache_control_headers(batch: &BatchResponse) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let collector = crate::cache_control::CacheControl::new();
    let mut saw_any = false;
    for resp in &batch.responses {
        let Some(raw) = resp.cache_control_header() else {
            continue;
        };
        saw_any = true;
        for part in raw.split(',').map(str::trim) {
            if part.eq_ignore_ascii_case("private") {
                collector.set_private();
            } else if part.eq_ignore_ascii_case("public") {
                collector.set_public();
            } else if part.eq_ignore_ascii_case("no-cache") {
                collector.add_max_age(0);
            } else if let Some(secs) = part.strip_prefix("max-age=").and_then(|s| s.parse::<u64>().ok()) {
                collector.add_max_age(secs);
            }
        }
    }
    if saw_any
        && let Some(cc_header) = collector.to_header_value()
        && let Ok(val) = header::HeaderValue::from_str(&cc_header)
    {
        headers.insert(header::CACHE_CONTROL, val);
    }
    headers
}

async fn build_context_request(
    parts: &http::request::Parts,
    method: String,
    uri: String,
) -> ContextRequest {
    let mut attributes = BTreeMap::new();
    let mut user_id: Option<String> = None;

    if let Some(auth) = parts.extensions.get::<AttemptedAuth>() {
        attributes.insert(
            "auth.authenticated".to_owned(),
            JsonValue::Bool(auth.authenticated),
        );
        if auth.authenticated {
            user_id = Some("authenticated".to_owned());
        }
        attributes.insert(
            "auth.guards".to_owned(),
            JsonValue::Array(
                auth.guards
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        );
        if let Some(token) = &auth.bearer_token {
            attributes.insert(
                "auth.bearer_token".to_owned(),
                JsonValue::String(token.clone()),
            );
        }
    } else {
        // Check authentication state via Laravel's public Request::authenticated().
        let probe_req = laravel::http::Request::from_http(http::Request::from_parts(
            parts.clone(),
            Body::empty(),
        ));
        if probe_req.authenticated().await.unwrap_or(false) {
            attributes
                .entry("auth.authenticated".to_owned())
                .or_insert(JsonValue::Bool(true));
            if user_id.is_none() {
                user_id = Some("authenticated".to_owned());
            }
        }
        if let Some(tok) = probe_req.bearer_token() {
            attributes
                .entry("auth.bearer_token".to_owned())
                .or_insert_with(|| JsonValue::String(tok.to_owned()));
        }
    }

    ContextRequest {
        headers: parts.headers.clone(),
        method,
        uri,
        user_id,
        user: None,
        uploads: BTreeMap::new(),
        attributes,
    }
}

fn is_multipart(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("multipart/form-data"))
}

fn is_supported_json_content_type(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(header::CONTENT_TYPE) else {
        return true;
    };
    let Ok(ct) = raw.to_str() else {
        return false;
    };
    let media = ct.split(';').next().unwrap_or("").trim();
    media.is_empty()
        || media.eq_ignore_ascii_case("application/json")
        || media.eq_ignore_ascii_case("application/graphql+json")
        || media.eq_ignore_ascii_case("application/graphql-response+json")
}

fn is_valid_upload_map_path(path: &str, is_batch: bool) -> bool {
    if path.is_empty() {
        return false;
    }
    let segments: Vec<&str> = path.split('.').collect();
    if segments.iter().any(|s| s.is_empty() || *s == ".." || *s == ".") {
        return false;
    }
    if is_batch {
        segments.len() >= 3
            && segments[0].parse::<usize>().is_ok()
            && segments[1] == "variables"
    } else {
        segments.len() >= 2 && segments[0] == "variables"
    }
}

fn is_mutation_operation(
    service: &GraphQLService,
    query: &str,
    operation_name: Option<&str>,
) -> bool {
    if let Some(schema) = service.schema()
        && let Ok(doc) = ExecutableDocument::parse(schema.schema(), query, "query.graphql")
    {
        return doc
            .operations
            .get(operation_name)
            .is_ok_and(|op| op.operation_type == OperationType::Mutation);
    }

    let Ok(ast_doc) = apollo_compiler::ast::Document::parse(query, "query.graphql") else {
        return false;
    };
    let ops: Vec<_> = ast_doc
        .definitions
        .iter()
        .filter_map(|def| match def {
            apollo_compiler::ast::Definition::OperationDefinition(op) => Some(op),
            _ => None,
        })
        .collect();
    if let Some(target) = operation_name {
        ops.iter()
            .find(|op| op.name.as_ref().is_some_and(|n| n.as_str() == target))
            .is_some_and(|op| op.operation_type == OperationType::Mutation)
    } else if ops.len() == 1 {
        ops[0].operation_type == OperationType::Mutation
    } else {
        false
    }
}

fn set_json_path(root: &mut JsonValue, segments: &[&str], value: JsonValue) -> bool {
    let Some((head, tail)) = segments.split_first() else {
        *root = value;
        return true;
    };

    match root {
        JsonValue::Object(map) => {
            if tail.is_empty() {
                if !map.contains_key(*head) {
                    return false;
                }
                map.insert((*head).to_owned(), value);
                return true;
            }
            if let Some(child) = map.get_mut(*head) {
                set_json_path(child, tail, value)
            } else {
                false
            }
        }
        JsonValue::Array(items) => {
            let Ok(idx) = head.parse::<usize>() else {
                return false;
            };
            let Some(child) = items.get_mut(idx) else {
                return false;
            };
            if tail.is_empty() {
                *child = value;
                true
            } else {
                set_json_path(child, tail, value)
            }
        }
        _ => false,
    }
}

fn bad_request_json(message: impl Into<String>) -> axum::response::Response {
    json_axum_response(
        StatusCode::BAD_REQUEST,
        HeaderMap::new(),
        &request_error_json(message),
    )
}

fn json_axum_response(
    status: StatusCode,
    mut headers: HeaderMap,
    value: &JsonValue,
) -> axum::response::Response {
    let body_bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    let mut response = axum::response::Response::new(Body::from(body_bytes));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

fn request_error_json(message: impl Into<String>) -> JsonValue {
    json!({
        "errors": [{
            "message": message.into(),
            "extensions": {
                "category": "request"
            }
        }]
    })
}
