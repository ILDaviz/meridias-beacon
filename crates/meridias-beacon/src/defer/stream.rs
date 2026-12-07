//! Incremental Delivery streaming contracts, `multipart/mixed` formatting,
//! `ResponseStream`, and `MemoryStream`.

use std::fmt;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};
use tokio::sync::mpsc;

use crate::error::Result;
use crate::execution::GraphQLErrorItem;

/// Boundary delimiter used in GraphQL Incremental Delivery `multipart/mixed` responses.
pub const MULTIPART_BOUNDARY: &str = "-";

/// HTTP `Content-Type` header value for GraphQL Incremental Delivery `multipart/mixed` responses.
pub const MULTIPART_CONTENT_TYPE: &str = "multipart/mixed; boundary=\"-\"";

/// Single incremental result chunk emitted for a deferred selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncrementalChunk {
    /// Resolved partial data value for this deferred path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<JsonValue>,
    /// Execution path from the operation root to the deferred selection.
    pub path: Vec<JsonValue>,
    /// Optional client-supplied `@defer(label: "...")` identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Errors encountered while resolving this deferred chunk.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<GraphQLErrorItem>,
}

impl IncrementalChunk {
    /// Creates a new [`IncrementalChunk`] for `path` with optional `data` and `label`.
    #[must_use]
    pub fn new(
        data: Option<JsonValue>,
        path: Vec<JsonValue>,
        label: Option<String>,
    ) -> Self {
        Self {
            data,
            path,
            label,
            errors: Vec::new(),
        }
    }

    /// Attaches GraphQL errors encountered while resolving this chunk.
    #[must_use]
    pub fn with_errors(mut self, errors: Vec<GraphQLErrorItem>) -> Self {
        self.errors = errors;
        self
    }

    /// Appends a single [`GraphQLErrorItem`] to this chunk.
    #[must_use]
    pub fn with_error(mut self, error: GraphQLErrorItem) -> Self {
        self.errors.push(error);
        self
    }
}

/// Top-level JSON payload streamed over GraphQL Incremental Delivery (`multipart/mixed`).
///
/// Represents either:
/// - The initial payload (`data`, optional `errors`/`extensions`, `"hasNext": true | false`)
/// - A subsequent incremental payload (`incremental`, `"hasNext": true | false`)
/// - A final terminating payload (`"hasNext": false`)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncrementalPayload {
    /// Root `data` present on the initial GraphQL payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<JsonValue>,
    /// Root-level GraphQL errors on the initial payload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<GraphQLErrorItem>,
    /// Optional GraphQL response extensions.
    #[serde(default, skip_serializing_if = "JsonMap::is_empty")]
    pub extensions: JsonMap<String, JsonValue>,
    /// Deferred chunks delivered in this incremental payload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incremental: Vec<IncrementalChunk>,
    /// Whether additional payloads will be streamed after this one (`"hasNext"` in JSON).
    #[serde(rename = "hasNext")]
    pub has_next: bool,
}

impl IncrementalPayload {
    /// Builds the initial response payload with `has_next` indicating whether deferred
    /// chunks will follow.
    #[must_use]
    pub fn initial(
        data: Option<JsonValue>,
        errors: Vec<GraphQLErrorItem>,
        extensions: JsonMap<String, JsonValue>,
        has_next: bool,
    ) -> Self {
        Self {
            data,
            errors,
            extensions,
            incremental: Vec::new(),
            has_next,
        }
    }

    /// Builds a subsequent incremental payload carrying deferred chunks.
    #[must_use]
    pub fn incremental(incremental: Vec<IncrementalChunk>, has_next: bool) -> Self {
        Self {
            data: None,
            errors: Vec::new(),
            extensions: JsonMap::new(),
            incremental,
            has_next,
        }
    }

    /// Builds a minimal terminating payload with `"hasNext": false`.
    #[must_use]
    pub fn terminator() -> Self {
        Self {
            data: None,
            errors: Vec::new(),
            extensions: JsonMap::new(),
            incremental: Vec::new(),
            has_next: false,
        }
    }

    /// Converts this payload into a [`JsonValue`].
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        serde_json::to_value(self).unwrap_or(JsonValue::Null)
    }

    /// Serializes this payload into a compact JSON string.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::MeridiasBeaconError::Json`] if serialization fails.
    pub fn to_json_string(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }
}

/// Sink contract for streaming GraphQL Incremental Delivery payloads.
///
/// Mirrors `Nuwave\Lighthouse\Support\Contracts\CanStreamResponse`.
#[async_trait]
pub trait CanStreamResponse: Send + Sync + fmt::Debug {
    /// Emits a single [`IncrementalPayload`] chunk (initial or deferred).
    ///
    /// # Errors
    ///
    /// Returns an error if writing or sending the chunk fails.
    async fn stream_chunk(&self, payload: IncrementalPayload) -> Result<()>;

    /// Finalizes the incremental response stream (emitting the closing boundary).
    ///
    /// # Errors
    ///
    /// Returns an error if closing the stream fails.
    async fn finish(&self) -> Result<()>;
}

/// Formats and streams GraphQL Incremental Delivery `multipart/mixed; boundary="-"` chunks.
///
/// Each chunk is formatted as:
/// ```text
/// \r\n---\r\nContent-Type: application/json; charset=utf-8\r\n\r\n<json>\r\n
/// ```
/// and finalized on [`CanStreamResponse::finish`] with `\r\n-----\r\n`.
#[derive(Clone)]
pub struct ResponseStream {
    sender: Arc<Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>>,
}

impl fmt::Debug for ResponseStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let finished = self
            .sender
            .lock()
            .map(|g| g.is_none())
            .unwrap_or(true);
        f.debug_struct("ResponseStream")
            .field("boundary", &MULTIPART_BOUNDARY)
            .field("finished", &finished)
            .finish()
    }
}

/// Receiving end paired with [`ResponseStream::channel`] for reading formatted
/// `multipart/mixed` byte frames.
pub struct ResponseStreamReceiver {
    receiver: mpsc::UnboundedReceiver<Vec<u8>>,
}

impl fmt::Debug for ResponseStreamReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResponseStreamReceiver")
            .finish_non_exhaustive()
    }
}

impl ResponseStreamReceiver {
    /// Receives the next formatted `multipart/mixed` byte frame, or `None` once closed.
    pub async fn next_chunk(&mut self) -> Option<Vec<u8>> {
        self.receiver.recv().await
    }

    /// Drains all remaining byte frames into a single contiguous `multipart/mixed` buffer.
    pub async fn collect_all(mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(chunk) = self.receiver.recv().await {
            out.extend_from_slice(&chunk);
        }
        out
    }

    /// Drains all currently buffered frames without awaiting new ones.
    pub fn try_collect_available(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        while let Ok(chunk) = self.receiver.try_recv() {
            out.extend_from_slice(&chunk);
        }
        out
    }
}

impl ResponseStream {
    /// Creates a paired streaming [`ResponseStream`] writer and [`ResponseStreamReceiver`] reader.
    #[must_use]
    pub fn channel() -> (Self, ResponseStreamReceiver) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (
            Self {
                sender: Arc::new(Mutex::new(Some(sender))),
            },
            ResponseStreamReceiver { receiver },
        )
    }

    /// Returns the HTTP `Content-Type` header value (`multipart/mixed; boundary="-"`).
    #[must_use]
    pub const fn content_type() -> &'static str {
        MULTIPART_CONTENT_TYPE
    }

    /// Returns the closing `multipart/mixed` boundary terminator (`\r\n-----\r\n`).
    #[must_use]
    pub const fn terminator() -> &'static [u8] {
        b"\r\n-----\r\n"
    }

    /// Formats a single [`IncrementalPayload`] into a `multipart/mixed` part frame.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::MeridiasBeaconError::Json`] if serializing `payload` fails.
    pub fn format_chunk_payload(payload: &IncrementalPayload) -> Result<Vec<u8>> {
        let json = serde_json::to_string(payload)?;
        Ok(format_raw_part(&json))
    }

    /// Formats an arbitrary JSON value into a `multipart/mixed` part frame.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::MeridiasBeaconError::Json`] if serializing `json` fails.
    pub fn format_chunk_json(json: &JsonValue) -> Result<Vec<u8>> {
        let serialized = serde_json::to_string(json)?;
        Ok(format_raw_part(&serialized))
    }

    /// Formats a slice of [`IncrementalPayload`]s into a complete `multipart/mixed` body,
    /// terminated by `\r\n-----\r\n`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::MeridiasBeaconError::Json`] if serializing any payload fails.
    pub fn format_all(payloads: &[IncrementalPayload]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for payload in payloads {
            out.extend_from_slice(&Self::format_chunk_payload(payload)?);
        }
        out.extend_from_slice(Self::terminator());
        Ok(out)
    }
}

fn format_raw_part(json: &str) -> Vec<u8> {
    let header = b"\r\n---\r\nContent-Type: application/json; charset=utf-8\r\n\r\n";
    let mut buf = Vec::with_capacity(header.len() + json.len() + 2);
    buf.extend_from_slice(header);
    buf.extend_from_slice(json.as_bytes());
    buf.extend_from_slice(b"\r\n");
    buf
}

#[async_trait]
impl CanStreamResponse for ResponseStream {
    async fn stream_chunk(&self, payload: IncrementalPayload) -> Result<()> {
        let frame = Self::format_chunk_payload(&payload)?;
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| {
                crate::error::MeridiasBeaconError::Execution(
                    "ResponseStream has already finished".to_owned(),
                )
            })?;
        sender.send(frame).map_err(|err| {
            crate::error::MeridiasBeaconError::Execution(format!(
                "ResponseStream receiver dropped before chunk could be sent: {err}"
            ))
        })
    }

    async fn finish(&self) -> Result<()> {
        let sender = self
            .sender
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(sender) = sender {
            let _ = sender.send(Self::terminator().to_vec());
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct MemoryStreamState {
    payloads: Vec<IncrementalPayload>,
    finished: bool,
}

/// In-memory [`CanStreamResponse`] implementation collecting emitted [`IncrementalPayload`]s
/// for inspection, JSON list export, or `multipart/mixed` rendering.
#[derive(Clone, Default)]
pub struct MemoryStream {
    state: Arc<Mutex<MemoryStreamState>>,
}

impl fmt::Debug for MemoryStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("MemoryStream")
            .field("chunks_count", &guard.payloads.len())
            .field("finished", &guard.finished)
            .finish()
    }
}

impl MemoryStream {
    /// Creates an empty [`MemoryStream`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a snapshot of all streamed [`IncrementalPayload`]s in emission order.
    #[must_use]
    pub fn payloads(&self) -> Vec<IncrementalPayload> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .payloads
            .clone()
    }

    /// Returns `true` after [`CanStreamResponse::finish`] has been called.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finished
    }

    /// Returns the number of streamed payloads collected so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .payloads
            .len()
    }

    /// Returns `true` when no payloads have been streamed yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Converts all collected payloads into a list of [`JsonValue`] objects.
    #[must_use]
    pub fn to_json_list(&self) -> Vec<JsonValue> {
        self.payloads()
            .iter()
            .map(IncrementalPayload::to_json)
            .collect()
    }

    /// Renders all collected payloads as a complete `multipart/mixed; boundary="-"` byte stream.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::MeridiasBeaconError::Json`] if serializing any payload fails.
    pub fn to_multipart_bytes(&self) -> Result<Vec<u8>> {
        let payloads = self.payloads();
        ResponseStream::format_all(&payloads)
    }

    /// Renders all collected payloads as a UTF-8 `multipart/mixed; boundary="-"` string.
    ///
    /// # Errors
    ///
    /// Returns an error if serialization fails or produces invalid UTF-8.
    pub fn to_multipart_string(&self) -> Result<String> {
        let bytes = self.to_multipart_bytes()?;
        String::from_utf8(bytes).map_err(|err| {
            crate::error::MeridiasBeaconError::Execution(format!(
                "invalid UTF-8 in multipart response stream: {err}"
            ))
        })
    }
}

#[async_trait]
impl CanStreamResponse for MemoryStream {
    async fn stream_chunk(&self, payload: IncrementalPayload) -> Result<()> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .payloads
            .push(payload);
        Ok(())
    }

    async fn finish(&self) -> Result<()> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finished = true;
        Ok(())
    }
}
