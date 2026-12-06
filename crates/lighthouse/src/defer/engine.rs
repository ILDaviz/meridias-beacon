//! `Defer` coordinator scheduling deferred GraphQL selections and streaming incremental chunks.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::Result;
use crate::execution::GraphQLErrorItem;

use super::stream::{
    CanStreamResponse, IncrementalChunk, IncrementalPayload, MemoryStream, ResponseStream,
    ResponseStreamReceiver,
};

/// Boxed future executed by [`Defer`] to resolve a single deferred selection.
pub type BoxDeferredFuture =
    Pin<Box<dyn Future<Output = DeferredResolution> + Send + 'static>>;

/// Result produced by resolving a [`DeferredTask`].
#[derive(Debug, Default)]
pub struct DeferredResolution {
    /// Partial data resolved for the deferred selection.
    pub data: Option<JsonValue>,
    /// Errors raised while resolving the deferred selection.
    pub errors: Vec<GraphQLErrorItem>,
    /// Any nested `@defer` tasks discovered inside this deferred selection.
    pub nested: Vec<DeferredTask>,
}

impl DeferredResolution {
    /// Creates a [`DeferredResolution`] carrying resolved `data` with no errors or nested tasks.
    #[must_use]
    pub fn with_data(data: JsonValue) -> Self {
        Self {
            data: Some(data),
            errors: Vec::new(),
            nested: Vec::new(),
        }
    }

    /// Creates a [`DeferredResolution`] carrying `data` and `errors`.
    #[must_use]
    pub fn with_data_and_errors(data: Option<JsonValue>, errors: Vec<GraphQLErrorItem>) -> Self {
        Self {
            data,
            errors,
            nested: Vec::new(),
        }
    }

    /// Appends nested [`DeferredTask`]s discovered while resolving this selection.
    #[must_use]
    pub fn with_nested(mut self, nested: Vec<DeferredTask>) -> Self {
        self.nested = nested;
        self
    }
}

/// Scheduled deferred selection tracked by [`Defer`].
pub struct DeferredTask {
    /// Path from the operation root to the deferred selection.
    pub path: Vec<JsonValue>,
    /// Optional `@defer(label: "...")` identifier.
    pub label: Option<String>,
    /// Async work resolving this deferred selection.
    pub future: BoxDeferredFuture,
}

impl fmt::Debug for DeferredTask {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeferredTask")
            .field("path", &self.path)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl DeferredTask {
    /// Creates a new [`DeferredTask`] for `path` and optional `label`.
    #[must_use]
    pub fn new<F>(path: Vec<JsonValue>, label: Option<String>, future: F) -> Self
    where
        F: Future<Output = DeferredResolution> + Send + 'static,
    {
        Self {
            path,
            label,
            future: Box::pin(future),
        }
    }
}

/// Coordinates GraphQL `@defer` Incremental Delivery execution.
///
/// Collects deferred selection tasks during initial query execution, emits the initial
/// response payload (`"hasNext": true` when deferred work is queued), and then executes
/// all deferred tasks (including nested `@defer`s), streaming [`IncrementalChunk`]s until
/// the final chunk emits `"hasNext": false`.
#[derive(Debug, Default)]
pub struct Defer {
    tasks: VecDeque<DeferredTask>,
}

impl Defer {
    /// Creates an empty [`Defer`] coordinator.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when no deferred tasks are scheduled.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Returns the number of currently scheduled deferred tasks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    /// Schedules an async deferred task at `path` with optional `label`.
    pub fn schedule<F>(&mut self, path: Vec<JsonValue>, label: Option<String>, future: F)
    where
        F: Future<Output = DeferredResolution> + Send + 'static,
    {
        self.tasks.push_back(DeferredTask::new(path, label, future));
    }

    /// Schedules a pre-constructed [`DeferredTask`].
    pub fn schedule_task(&mut self, task: DeferredTask) {
        self.tasks.push_back(task);
    }

    /// Schedules a pre-resolved JSON value as a deferred chunk (useful in tests or
    /// eager-to-deferred adapters).
    pub fn schedule_value(
        &mut self,
        path: Vec<JsonValue>,
        label: Option<String>,
        data: JsonValue,
    ) {
        self.schedule(path, label, async move { DeferredResolution::with_data(data) });
    }

    /// Executes the initial payload and all scheduled deferred tasks, streaming every
    /// [`IncrementalPayload`] into `stream` and calling [`CanStreamResponse::finish`].
    ///
    /// # Errors
    ///
    /// Returns an error if streaming any payload or finishing `stream` fails.
    pub async fn execute_into(
        self,
        initial_data: Option<JsonValue>,
        initial_errors: Vec<GraphQLErrorItem>,
        initial_extensions: JsonMap<String, JsonValue>,
        stream: &dyn CanStreamResponse,
    ) -> Result<()> {
        let mut queue = self.tasks;
        let has_deferred = !queue.is_empty();

        stream
            .stream_chunk(IncrementalPayload::initial(
                initial_data,
                initial_errors,
                initial_extensions,
                has_deferred,
            ))
            .await?;

        while let Some(task) = queue.pop_front() {
            let resolution = task.future.await;
            for nested in resolution.nested {
                queue.push_back(nested);
            }
            let has_next = !queue.is_empty();
            let chunk = IncrementalChunk::new(resolution.data, task.path, task.label)
                .with_errors(resolution.errors);
            stream
                .stream_chunk(IncrementalPayload::incremental(vec![chunk], has_next))
                .await?;
        }

        stream.finish().await
    }

    /// Executes the initial payload and all deferred tasks into an in-memory [`MemoryStream`].
    ///
    /// # Errors
    ///
    /// Returns an error if streaming fails.
    pub async fn execute_to_memory(
        self,
        initial_data: Option<JsonValue>,
        initial_errors: Vec<GraphQLErrorItem>,
        initial_extensions: JsonMap<String, JsonValue>,
    ) -> Result<MemoryStream> {
        let stream = MemoryStream::new();
        self.execute_into(initial_data, initial_errors, initial_extensions, &stream)
            .await?;
        Ok(stream)
    }

    /// Executes the initial payload and all deferred tasks into a [`ResponseStream`],
    /// returning the paired [`ResponseStreamReceiver`] holding formatted `multipart/mixed` frames.
    ///
    /// # Errors
    ///
    /// Returns an error if serializing or streaming any payload fails.
    pub async fn execute_to_response_stream(
        self,
        initial_data: Option<JsonValue>,
        initial_errors: Vec<GraphQLErrorItem>,
        initial_extensions: JsonMap<String, JsonValue>,
    ) -> Result<ResponseStreamReceiver> {
        let (stream, receiver) = ResponseStream::channel();
        self.execute_into(initial_data, initial_errors, initial_extensions, &stream)
            .await?;
        Ok(receiver)
    }
}
