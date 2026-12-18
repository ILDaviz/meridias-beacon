//! GraphQL response payloads (`SingleResponse`, `ExtensionsResponse`, `CreatesResponse`,
//! and batched query responses).

use std::fmt;

use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::error_handler::GraphQLErrorItem;

/// Standard single-operation GraphQL execution response (`SingleResponse` / `GraphQLResponse`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphQLResponse {
    /// Execution result data (`None` omitted on request-level errors).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<JsonValue>,
    /// GraphQL errors raised during parsing, validation, or execution.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<GraphQLErrorItem>,
    /// Optional GraphQL response `extensions` map (e.g. tracing, cacheControl).
    #[serde(skip_serializing_if = "JsonMap::is_empty")]
    pub extensions: JsonMap<String, JsonValue>,
    /// Computed HTTP `Cache-Control` header value from `@cacheControl`, `@guard`, `@auth`, or `@cache`.
    #[serde(skip)]
    pub cache_control_header: Option<String>,
}

/// Alias matching Lighthouse's `SingleResponse` naming.
pub type SingleResponse = GraphQLResponse;

impl GraphQLResponse {
    /// Creates a successful [`GraphQLResponse`] containing `data`.
    #[must_use]
    pub fn with_data(data: JsonValue) -> Self {
        Self {
            data: Some(data),
            errors: Vec::new(),
            extensions: JsonMap::new(),
            cache_control_header: None,
        }
    }

    /// Creates a request-level error [`GraphQLResponse`] (no `data` key).
    #[must_use]
    pub fn from_errors(errors: Vec<GraphQLErrorItem>) -> Self {
        Self {
            data: None,
            errors,
            extensions: JsonMap::new(),
            cache_control_header: None,
        }
    }

    /// Attaches an HTTP `Cache-Control` header value to this response.
    #[must_use]
    pub fn with_cache_control(mut self, header: impl Into<String>) -> Self {
        self.cache_control_header = Some(header.into());
        self
    }

    /// Sets or clears the HTTP `Cache-Control` header value on this response.
    pub fn set_cache_control(&mut self, header: Option<String>) {
        self.cache_control_header = header;
    }

    /// Returns the computed HTTP `Cache-Control` header value, if any.
    #[must_use]
    pub fn cache_control_header(&self) -> Option<&str> {
        self.cache_control_header.as_deref()
    }

    /// Inserts an extension entry into `extensions`.
    pub fn insert_extension(&mut self, key: impl Into<String>, value: JsonValue) {
        self.extensions.insert(key.into(), value);
    }

    /// Converts the response into a `serde_json::Value`.
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        serde_json::to_value(self).unwrap_or(JsonValue::Null)
    }

    /// Consumes the response into a `serde_json::Value` without cloning `data` or `extensions`.
    #[must_use]
    pub fn into_json(self) -> JsonValue {
        let mut map = JsonMap::with_capacity(3);
        if let Some(data) = self.data {
            map.insert("data".to_owned(), data);
        }
        if !self.errors.is_empty()
            && let Ok(errs) = serde_json::to_value(self.errors)
        {
            map.insert("errors".to_owned(), errs);
        }
        if !self.extensions.is_empty() {
            map.insert("extensions".to_owned(), JsonValue::Object(self.extensions));
        }
        JsonValue::Object(map)
    }
}

/// Response wrapper carrying top-level GraphQL `extensions` produced by
/// `BuildExtensionsResponse` listeners before finalizing the HTTP JSON payload.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct ExtensionsResponse {
    /// Extension key-value entries (`tracing`, `cacheControl`, etc.).
    pub extensions: JsonMap<String, JsonValue>,
}

impl ExtensionsResponse {
    /// Creates an empty [`ExtensionsResponse`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts an extension key/value pair.
    pub fn insert(&mut self, key: impl Into<String>, value: JsonValue) {
        self.extensions.insert(key.into(), value);
    }

    /// Merges all entries from this [`ExtensionsResponse`] into `response`.
    pub fn apply_to(&self, response: &mut SingleResponse) {
        for (k, v) in &self.extensions {
            response.extensions.insert(k.clone(), v.clone());
        }
    }
}

/// Batched GraphQL response corresponding to a JSON array of operations.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct BatchResponse {
    /// Individual responses in matching request order.
    pub responses: Vec<SingleResponse>,
}

/// Alias matching `GraphQLBatchResponse` naming.
pub type GraphQLBatchResponse = BatchResponse;

impl BatchResponse {
    /// Wraps a list of [`SingleResponse`]s into a [`BatchResponse`].
    #[must_use]
    pub fn new(responses: Vec<SingleResponse>) -> Self {
        Self { responses }
    }

    /// Converts the batch response into a JSON array.
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        serde_json::to_value(self).unwrap_or(JsonValue::Null)
    }

    /// Consumes the batch response into a JSON array without cloning inner payloads.
    #[must_use]
    pub fn into_json(self) -> JsonValue {
        JsonValue::Array(
            self.responses
                .into_iter()
                .map(SingleResponse::into_json)
                .collect(),
        )
    }
}

/// Contract responsible for turning execution result payloads into final HTTP JSON bodies.
pub trait CreatesResponse: Send + Sync + fmt::Debug {
    /// Builds the serialized JSON response for a single GraphQL operation.
    fn create_response(&self, result: SingleResponse) -> JsonValue;

    /// Builds the serialized JSON array response for batched GraphQL operations.
    fn create_batch_response(&self, results: BatchResponse) -> JsonValue {
        results.into_json()
    }
}

/// Default [`CreatesResponse`] implementation serializing [`SingleResponse`] and [`BatchResponse`]
/// directly as standard GraphQL-over-HTTP JSON.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultResponseCreator;

impl CreatesResponse for DefaultResponseCreator {
    fn create_response(&self, result: SingleResponse) -> JsonValue {
        result.into_json()
    }
}

/// Result returned by streaming-capable GraphQL execution (`execute_query_stream_with_context`),
/// yielding either a single JSON [`SingleResponse`] or an initial payload plus deferred tasks.
#[derive(Debug)]
pub enum GraphQLExecutionResult {
    /// Standard single-operation JSON response.
    Single(SingleResponse),
    /// Incremental Delivery (`@defer`) response containing the initial payload and queued deferred tasks.
    #[cfg(feature = "defer")]
    Deferred {
        /// Initial GraphQL payload (`hasNext: true` when streamed).
        initial: SingleResponse,
        /// Coordinator holding all deferred tasks collected from the operation.
        defer: crate::defer::Defer,
    },
}

impl GraphQLExecutionResult {
    /// Consumes this result into its [`SingleResponse`] (collapsing any deferred wrapper to `initial`).
    #[must_use]
    pub fn into_single(self) -> SingleResponse {
        match self {
            Self::Single(resp) => resp,
            #[cfg(feature = "defer")]
            Self::Deferred { initial, .. } => initial,
        }
    }
}
