//! `AsyncRoot`, `AsyncMutation` (`laravel::queue::Job`), and in-memory `AsyncMutationQueue`.

use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{
    ContextSerializer, GraphQLContext, GraphQLObject, ResolvedValue, SerializesContext,
};

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_QUEUE_ID: AtomicU64 = AtomicU64::new(1);

/// Process-local registry allowing [`AsyncMutation::handle`] executed by `laravel::queue`
/// workers (or `sync` dispatch) to look up the originating [`AsyncMutationQueue`]'s executor.
static QUEUE_EXECUTOR_REGISTRY: RwLock<BTreeMap<u64, Weak<AsyncQueueState>>> =
    RwLock::new(BTreeMap::new());

/// Boxed future returned by an async mutation execution callback.
pub type BoxAsyncMutationFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ResolvedValue>> + Send + 'a>>;

/// Execution callback invoked when running a queued [`AsyncMutation`].
///
/// Receives the queued [`AsyncMutation`], its reconstructed [`AsyncRoot`], and the
/// unserialized [`GraphQLContext`].
pub type AsyncMutationExecutorFn = Arc<
    dyn Fn(AsyncMutation, AsyncRoot, Arc<dyn GraphQLContext>) -> BoxAsyncMutationFuture<'static>
        + Send
        + Sync
        + 'static,
>;

/// Marker and payload root object passed as `$root` when a queued `@async` mutation runs.
///
/// Mirrors `Nuwave\Lighthouse\Async\AsyncRoot`: mutation resolvers and directives can
/// inspect `AsyncRoot::is_async_root(&root)` or `AsyncRoot::from_resolved(&root)` to tell
/// whether the field is running inside a queued worker rather than the initial HTTP request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncRoot {
    /// Queued mutation field name (e.g. `"sendReport"`).
    pub field_name: String,
    /// Optional target queue name from `@async(queue: "...")`.
    pub queue: Option<String>,
    /// Unique identifier assigned when the mutation was enqueued.
    pub job_id: String,
    /// Optional arbitrary metadata/payload attached to the queued root.
    pub payload: Option<JsonValue>,
}

impl AsyncRoot {
    /// Creates a new [`AsyncRoot`] for a queued mutation field.
    #[must_use]
    pub fn new(
        field_name: impl Into<String>,
        queue: Option<String>,
        job_id: impl Into<String>,
    ) -> Self {
        Self {
            field_name: field_name.into(),
            queue,
            job_id: job_id.into(),
            payload: None,
        }
    }

    /// Attaches an optional JSON payload to this [`AsyncRoot`].
    #[must_use]
    pub fn with_payload(mut self, payload: JsonValue) -> Self {
        self.payload = Some(payload);
        self
    }

    /// Converts this [`AsyncRoot`] into a [`ResolvedValue::Object`].
    #[must_use]
    pub fn into_resolved(self) -> ResolvedValue {
        ResolvedValue::Object(Arc::new(self))
    }

    /// Returns `true` when `value` wraps an [`AsyncRoot`] instance.
    #[must_use]
    pub fn is_async_root(value: &ResolvedValue) -> bool {
        Self::from_resolved(value).is_some()
    }

    /// Downcasts `value` to `&AsyncRoot` when `value` is a [`ResolvedValue::Object`]
    /// holding an [`AsyncRoot`].
    #[must_use]
    pub fn from_resolved(value: &ResolvedValue) -> Option<&Self> {
        match value {
            ResolvedValue::Object(obj) => obj.as_any().downcast_ref::<Self>(),
            _ => None,
        }
    }
}

impl GraphQLObject for AsyncRoot {
    fn type_name(&self) -> &str {
        "AsyncRoot"
    }

    fn resolve_field(&self, field_name: &str) -> Result<Option<ResolvedValue>> {
        match field_name {
            "field_name" => Ok(Some(ResolvedValue::from(self.field_name.clone()))),
            "queue" => Ok(Some(match &self.queue {
                Some(q) => ResolvedValue::from(q.clone()),
                None => ResolvedValue::Null,
            })),
            "job_id" => Ok(Some(ResolvedValue::from(self.job_id.clone()))),
            "payload" => Ok(Some(match &self.payload {
                Some(p) => ResolvedValue::from_json(p.clone()),
                None => ResolvedValue::Null,
            })),
            "is_async" => Ok(Some(ResolvedValue::from(true))),
            _ => Ok(None),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Serializable queued mutation job dispatched by `@async` onto `laravel::queue` or
/// [`AsyncMutationQueue`].
///
/// Mirrors `Nuwave\Lighthouse\Async\AsyncMutation`: stores the mutation field coordinate,
/// coerced arguments, target queue name, [`AsyncRoot`] marker, and a serialized
/// [`GraphQLContext`] produced by [`ContextSerializer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, laravel::queue::Queueable)]
pub struct AsyncMutation {
    /// Unique job identifier generated when the mutation is created.
    pub id: String,
    /// GraphQL parent type name (typically `"Mutation"`).
    pub parent_type: String,
    /// GraphQL mutation field name.
    pub field_name: String,
    /// Target queue name from `@async(queue: "...")`, if any.
    pub queue: Option<String>,
    /// Coerced mutation field arguments.
    pub args: BTreeMap<String, JsonValue>,
    /// Serialized [`GraphQLContext`] payload created via [`ContextSerializer`].
    pub serialized_context: String,
    /// [`AsyncRoot`] marker passed to the mutation resolver upon execution.
    pub root: AsyncRoot,
    /// Internal handle linking back to the originating [`AsyncMutationQueue`] executor, if any.
    #[serde(default)]
    pub queue_handle_id: Option<u64>,
}

#[laravel::queue::job(name = "lighthouse.async_mutation")]
impl AsyncMutation {
    /// Handles execution when dispatched through `laravel::queue` (including `sync` workers
    /// and persistent queue drivers).
    async fn handle(self) -> laravel::Result<()> {
        let (executor, strict_production) = self
            .queue_handle_id
            .and_then(|handle_id| {
                let guard = QUEUE_EXECUTOR_REGISTRY
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let weak = guard.get(&handle_id)?.clone();
                drop(guard);
                let state = weak.upgrade()?;
                let strict = *state
                    .strict_production
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let inner = state
                    .executor
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Some((inner.clone(), strict))
            })
            .unwrap_or((None, false));

        let Some(executor) = executor else {
            if strict_production {
                return Err(laravel::Error::msg(format!(
                    "AsyncMutation `{}` (`{}.{}`) handled in strict production mode without an attached executor",
                    self.id, self.parent_type, self.field_name
                )));
            }
            tracing::warn!(
                target: "meridias_beacon::async_mutations",
                job_id = %self.id,
                parent_type = %self.parent_type,
                field_name = %self.field_name,
                queue = ?self.queue,
                "AsyncMutation handled without an attached executor"
            );
            return Ok(());
        };

        let ctx = self
            .restore_context()
            .map_err(|err| laravel::Error::msg(err.to_string()))?;
        let root = self.async_root();
        let outcome = executor(self.clone(), root, ctx).await;

        if let Some(handle_id) = self.queue_handle_id {
            let state = {
                let guard = QUEUE_EXECUTOR_REGISTRY
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.get(&handle_id).and_then(Weak::upgrade)
            };
            if let Some(state) = state {
                let record = AsyncMutationRecord {
                    job: self,
                    result: outcome.as_ref().map(Clone::clone).map_err(ToString::to_string),
                };
                state
                    .processed
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(record);
            }
        }

        outcome.map(|_| ()).map_err(|err| laravel::Error::msg(err.to_string()))
    }
}

impl AsyncMutation {
    /// Creates a new [`AsyncMutation`] from an active [`GraphQLContext`] using
    /// [`ContextSerializer`].
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Json`] if serializing `context` fails.
    pub fn from_context(
        parent_type: impl Into<String>,
        field_name: impl Into<String>,
        args: BTreeMap<String, JsonValue>,
        queue: Option<String>,
        context: &dyn GraphQLContext,
    ) -> Result<Self> {
        Self::from_context_with_serializer(
            parent_type,
            field_name,
            args,
            queue,
            context,
            &ContextSerializer,
        )
    }

    /// Creates a new [`AsyncMutation`] using a custom [`SerializesContext`] implementation.
    ///
    /// # Errors
    ///
    /// Returns an error if `serializer.serialize(context)` fails.
    pub fn from_context_with_serializer(
        parent_type: impl Into<String>,
        field_name: impl Into<String>,
        args: BTreeMap<String, JsonValue>,
        queue: Option<String>,
        context: &dyn GraphQLContext,
        serializer: &dyn SerializesContext,
    ) -> Result<Self> {
        let serialized_context = serializer.serialize(context)?;
        Ok(Self::from_serialized(
            parent_type,
            field_name,
            args,
            queue,
            serialized_context,
        ))
    }

    /// Creates a new [`AsyncMutation`] directly from a pre-serialized context JSON string.
    #[must_use]
    pub fn from_serialized(
        parent_type: impl Into<String>,
        field_name: impl Into<String>,
        args: BTreeMap<String, JsonValue>,
        queue: Option<String>,
        serialized_context: impl Into<String>,
    ) -> Self {
        let seq = NEXT_JOB_ID.fetch_add(1, Ordering::Relaxed);
        let id = format!("async-mut-{seq}");
        let field_name = field_name.into();
        let root = AsyncRoot::new(field_name.clone(), queue.clone(), id.clone());
        Self {
            id,
            parent_type: parent_type.into(),
            field_name,
            queue,
            args,
            serialized_context: serialized_context.into(),
            root,
            queue_handle_id: None,
        }
    }

    /// Attaches a JSON payload to the underlying [`AsyncRoot`].
    #[must_use]
    pub fn with_root_payload(mut self, payload: JsonValue) -> Self {
        self.root = self.root.with_payload(payload);
        self
    }

    /// Returns a clone of this job's [`AsyncRoot`] marker.
    #[must_use]
    pub fn async_root(&self) -> AsyncRoot {
        self.root.clone()
    }

    /// Restores the [`GraphQLContext`] carried by this job via [`ContextSerializer`].
    ///
    /// # Errors
    ///
    /// Returns an error if the stored `serialized_context` payload cannot be decoded.
    pub fn restore_context(&self) -> Result<Arc<dyn GraphQLContext>> {
        self.restore_context_with(&ContextSerializer)
    }

    /// Restores the [`GraphQLContext`] carried by this job using a custom [`SerializesContext`].
    ///
    /// # Errors
    ///
    /// Returns an error if `serializer.unserialize(...)` fails.
    pub fn restore_context_with(
        &self,
        serializer: &dyn SerializesContext,
    ) -> Result<Arc<dyn GraphQLContext>> {
        serializer.unserialize(&self.serialized_context)
    }

    /// Executes this queued mutation against `executor`, restoring the serialized
    /// [`GraphQLContext`] and supplying `AsyncRoot`.
    ///
    /// # Errors
    ///
    /// Returns an error if restoring the context fails or if `executor` returns an error.
    pub async fn execute_with<F, Fut>(self, executor: F) -> Result<ResolvedValue>
    where
        F: FnOnce(Self, AsyncRoot, Arc<dyn GraphQLContext>) -> Fut,
        Fut: Future<Output = Result<ResolvedValue>>,
    {
        let ctx = self.restore_context()?;
        let root = self.async_root();
        executor(self, root, ctx).await
    }

    /// Dispatches this job onto `laravel::queue` (using `.on_queue(...)` when `self.queue` is set).
    ///
    /// Must be called inside an active `laravel::context::Context` (such as an HTTP request or
    /// `Application::scope`).
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Execution`] if no Laravel application context is active or if
    /// `laravel::queue` rejects the dispatch.
    pub async fn dispatch_to_laravel(&self) -> Result<laravel::queue::JobId> {
        if laravel::context::Context::current().is_none() {
            return Err(MeridiasBeaconError::Execution(
                "AsyncMutation::dispatch_to_laravel requires an active Laravel application context"
                    .to_owned(),
            ));
        }

        let mut pending = self.clone().dispatch();
        if let Some(queue) = &self.queue {
            pending = pending.on_queue(queue);
        }

        pending
            .await
            .map_err(|err| MeridiasBeaconError::Execution(format!("failed to dispatch @async job: {err}")))
    }
}

/// Controls how [`AsyncMutationQueue`] dispatches newly queued `@async` mutations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AsyncDispatchMode {
    /// Store jobs in the in-memory pending queue so callers/tests can inspect and drain them.
    #[default]
    InMemory,
    /// Push jobs directly onto `laravel::queue`.
    LaravelQueue,
    /// Record jobs in the in-memory queue and also push them onto `laravel::queue` when an
    /// active Laravel application context is present.
    Both,
}

/// Outcome record produced when an [`AsyncMutation`] is executed by [`AsyncMutationQueue`].
#[derive(Debug, Clone)]
pub struct AsyncMutationRecord {
    /// The executed [`AsyncMutation`] job.
    pub job: AsyncMutation,
    /// Execution result (`Ok(ResolvedValue)` on success, or `Err(message)` on failure).
    pub result: std::result::Result<ResolvedValue, String>,
}

struct AsyncQueueState {
    id: u64,
    mode: RwLock<AsyncDispatchMode>,
    strict_production: RwLock<bool>,
    allow_in_memory_fallback: RwLock<bool>,
    pending: Mutex<VecDeque<AsyncMutation>>,
    processed: Mutex<Vec<AsyncMutationRecord>>,
    executor: RwLock<Option<AsyncMutationExecutorFn>>,
}

impl Drop for AsyncQueueState {
    fn drop(&mut self) {
        if let Ok(mut guard) = QUEUE_EXECUTOR_REGISTRY.write() {
            guard.remove(&self.id);
        }
    }
}

/// Thread-safe queue and runner for `@async` GraphQL mutations.
///
/// Supports immediate in-memory enqueueing (for inspecting pending jobs and manually
/// draining/executing them in tests) as well as dispatching onto `laravel::queue`.
#[derive(Clone)]
pub struct AsyncMutationQueue {
    state: Arc<AsyncQueueState>,
}

impl Default for AsyncMutationQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for AsyncMutationQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pending_count = self
            .state
            .pending
            .lock()
            .map(|g| g.len())
            .unwrap_or_default();
        let processed_count = self
            .state
            .processed
            .lock()
            .map(|g| g.len())
            .unwrap_or_default();
        let mode = *self
            .state
            .mode
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("AsyncMutationQueue")
            .field("id", &self.state.id)
            .field("mode", &mode)
            .field("pending_count", &pending_count)
            .field("processed_count", &processed_count)
            .finish()
    }
}

impl AsyncMutationQueue {
    /// Creates a new in-memory [`AsyncMutationQueue`] (`AsyncDispatchMode::InMemory`)
    /// for local execution and tests.
    #[must_use]
    pub fn new() -> Self {
        Self::with_mode(AsyncDispatchMode::InMemory)
    }

    /// Explicitly creates an in-memory test [`AsyncMutationQueue`] (`AsyncDispatchMode::InMemory`).
    #[must_use]
    pub fn in_memory() -> Self {
        Self::with_mode(AsyncDispatchMode::InMemory)
    }

    /// Creates a strict production [`AsyncMutationQueue`] configured with
    /// [`AsyncDispatchMode::LaravelQueue`] and no silent in-memory fallback.
    #[must_use]
    pub fn production() -> Self {
        Self::with_mode(AsyncDispatchMode::LaravelQueue).strict_production()
    }

    /// Creates a new [`AsyncMutationQueue`] configured with `mode`.
    #[must_use]
    pub fn with_mode(mode: AsyncDispatchMode) -> Self {
        let id = NEXT_QUEUE_ID.fetch_add(1, Ordering::Relaxed);
        let state = Arc::new(AsyncQueueState {
            id,
            mode: RwLock::new(mode),
            strict_production: RwLock::new(false),
            allow_in_memory_fallback: RwLock::new(true),
            pending: Mutex::new(VecDeque::new()),
            processed: Mutex::new(Vec::new()),
            executor: RwLock::new(None),
        });
        QUEUE_EXECUTOR_REGISTRY
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, Arc::downgrade(&state));
        Self { state }
    }

    /// Enables strict production guardrails on this queue:
    /// - Rejects [`AsyncDispatchMode::InMemory`] unless [`Self::allow_in_memory_fallback`] is explicitly enabled.
    /// - Requires an active `laravel::context::Context` under [`AsyncDispatchMode::Both`] instead of silently
    ///   skipping `laravel::queue` dispatch.
    /// - Errors in `AsyncMutation::handle` when no executor is attached.
    #[must_use]
    pub fn strict_production(self) -> Self {
        self.set_strict_production(true);
        self.set_allow_in_memory_fallback(false);
        self
    }

    /// Toggles strict production guardrails at runtime.
    pub fn set_strict_production(&self, strict: bool) {
        *self
            .state
            .strict_production
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = strict;
    }

    /// Explicitly opts in or out of allowing in-memory fallback when strict production mode is active.
    #[must_use]
    pub fn allow_in_memory_fallback(self, allow: bool) -> Self {
        self.set_allow_in_memory_fallback(allow);
        self
    }

    /// Sets whether falling back to the in-memory queue is permitted under strict production mode.
    pub fn set_allow_in_memory_fallback(&self, allow: bool) {
        *self
            .state
            .allow_in_memory_fallback
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = allow;
    }

    /// Returns `true` when strict production guardrails are active.
    #[must_use]
    pub fn is_strict_production(&self) -> bool {
        *self
            .state
            .strict_production
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns `true` when in-memory fallback is permitted.
    #[must_use]
    pub fn allows_in_memory_fallback(&self) -> bool {
        *self
            .state
            .allow_in_memory_fallback
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns the active [`AsyncDispatchMode`].
    #[must_use]
    pub fn mode(&self) -> AsyncDispatchMode {
        *self
            .state
            .mode
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Updates the [`AsyncDispatchMode`] for subsequent [`Self::dispatch`] calls.
    pub fn set_mode(&self, mode: AsyncDispatchMode) {
        *self
            .state
            .mode
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
    }

    /// Registers a default async execution callback used by [`Self::drain`],
    /// [`Self::run_next`], and `laravel::queue` worker runs.
    pub fn set_executor<F, Fut>(&self, executor: F)
    where
        F: Fn(AsyncMutation, AsyncRoot, Arc<dyn GraphQLContext>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        self.set_executor_fn(Arc::new(move |job, root, ctx| Box::pin(executor(job, root, ctx))));
    }

    /// Registers a pre-boxed [`AsyncMutationExecutorFn`] as the default executor.
    pub fn set_executor_fn(&self, executor: AsyncMutationExecutorFn) {
        *self
            .state
            .executor
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(executor);
    }

    /// Enqueues `job` onto the in-memory pending queue immediately, returning the stored job.
    pub fn enqueue(&self, mut job: AsyncMutation) -> AsyncMutation {
        if job.queue_handle_id.is_none() {
            job.queue_handle_id = Some(self.state.id);
        }
        self.state
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(job.clone());
        job
    }

    /// Dispatches `job` according to [`Self::mode`].
    ///
    /// # Errors
    ///
    /// Returns an error if `laravel::queue` dispatch fails under [`AsyncDispatchMode::LaravelQueue`]
    /// or [`AsyncDispatchMode::Both`], or if strict production mode forbids falling back to
    /// in-memory queueing without an explicit [`Self::allow_in_memory_fallback`] opt-in.
    pub async fn dispatch(&self, mut job: AsyncMutation) -> Result<AsyncMutation> {
        if job.queue_handle_id.is_none() {
            job.queue_handle_id = Some(self.state.id);
        }

        let strict = self.is_strict_production();
        let allow_mem = self.allows_in_memory_fallback();

        match self.mode() {
            AsyncDispatchMode::InMemory => {
                if strict && !allow_mem {
                    return Err(MeridiasBeaconError::Execution(
                        "AsyncMutationQueue is configured for strict production mode and cannot fall back to `AsyncDispatchMode::InMemory` without `allow_in_memory_fallback(true)`"
                            .to_owned(),
                    ));
                }
                Ok(self.enqueue(job))
            }
            AsyncDispatchMode::LaravelQueue => {
                job.dispatch_to_laravel().await?;
                Ok(job)
            }
            AsyncDispatchMode::Both => {
                if laravel::context::Context::current().is_some() {
                    let recorded = self.enqueue(job.clone());
                    recorded.dispatch_to_laravel().await?;
                    Ok(recorded)
                } else if strict && !allow_mem {
                    Err(MeridiasBeaconError::Execution(
                        "AsyncMutationQueue::dispatch under `AsyncDispatchMode::Both` in strict production mode requires an active Laravel application context (or explicit `allow_in_memory_fallback(true)`)"
                            .to_owned(),
                    ))
                } else {
                    tracing::debug!(
                        target: "meridias_beacon::async_mutations",
                        job_id = %job.id,
                        field_name = %job.field_name,
                        "No active Laravel context; recording @async job in in-memory fallback queue only"
                    );
                    Ok(self.enqueue(job))
                }
            }
        }
    }

    /// Returns the number of pending jobs waiting in the in-memory queue.
    #[must_use]
    pub fn len(&self) -> usize {
        self.state
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns `true` when no pending jobs are waiting in the in-memory queue.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns a snapshot of all pending [`AsyncMutation`] jobs in FIFO order.
    #[must_use]
    pub fn pending(&self) -> Vec<AsyncMutation> {
        self.state
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    /// Returns all pending jobs targeting a specific queue name (`@async(queue: "...")`).
    #[must_use]
    pub fn pending_for_queue(&self, queue: &str) -> Vec<AsyncMutation> {
        self.state
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|job| job.queue.as_deref() == Some(queue))
            .cloned()
            .collect()
    }

    /// Removes and returns the next pending [`AsyncMutation`] without executing it.
    #[must_use]
    pub fn pop_next(&self) -> Option<AsyncMutation> {
        self.state
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
    }

    /// Returns all completed/failed [`AsyncMutationRecord`]s executed so far.
    #[must_use]
    pub fn processed(&self) -> Vec<AsyncMutationRecord> {
        self.state
            .processed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Clears all pending and processed jobs from the in-memory queue.
    pub fn clear(&self) {
        self.state
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.state
            .processed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Pops and executes the next pending job using the registered default executor.
    ///
    /// # Errors
    ///
    /// Returns [`MeridiasBeaconError::Execution`] if no default executor is registered or if
    /// restoring context fails. Individual resolver errors are recorded in
    /// [`AsyncMutationRecord::result`] and also returned if execution fails.
    pub async fn run_next(&self) -> Result<Option<AsyncMutationRecord>> {
        let executor = self
            .state
            .executor
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| {
                MeridiasBeaconError::Execution(
                    "AsyncMutationQueue has no default executor configured".to_owned(),
                )
            })?;
        self.run_next_with(executor.as_ref()).await
    }

    /// Pops and executes the next pending job using `executor`.
    ///
    /// # Errors
    ///
    /// Returns an error if restoring the job's [`GraphQLContext`] fails or if `executor` fails.
    pub async fn run_next_with<F, Fut>(&self, executor: F) -> Result<Option<AsyncMutationRecord>>
    where
        F: FnOnce(AsyncMutation, AsyncRoot, Arc<dyn GraphQLContext>) -> Fut,
        Fut: Future<Output = Result<ResolvedValue>>,
    {
        let Some(job) = self.pop_next() else {
            return Ok(None);
        };

        let ctx = job.restore_context()?;
        let root = job.async_root();
        let outcome = executor(job.clone(), root, ctx).await;
        let record = AsyncMutationRecord {
            job,
            result: outcome.as_ref().map(Clone::clone).map_err(ToString::to_string),
        };
        self.state
            .processed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(record.clone());

        outcome?;
        Ok(Some(record))
    }

    /// Drains and executes all currently pending jobs in FIFO order using the registered
    /// default executor.
    ///
    /// # Errors
    ///
    /// Returns an error if no default executor is registered or if any job fails.
    pub async fn drain(&self) -> Result<Vec<AsyncMutationRecord>> {
        let executor = self
            .state
            .executor
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| {
                MeridiasBeaconError::Execution(
                    "AsyncMutationQueue has no default executor configured".to_owned(),
                )
            })?;
        self.drain_with(executor.as_ref()).await
    }

    /// Drains and executes all currently pending jobs in FIFO order using `executor`.
    ///
    /// # Errors
    ///
    /// Returns an error if restoring a job's context fails or if `executor` returns an error.
    pub async fn drain_with<F, Fut>(&self, mut executor: F) -> Result<Vec<AsyncMutationRecord>>
    where
        F: FnMut(AsyncMutation, AsyncRoot, Arc<dyn GraphQLContext>) -> Fut,
        Fut: Future<Output = Result<ResolvedValue>>,
    {
        let mut records = Vec::new();
        while let Some(record) = self.run_next_with(&mut executor).await? {
            records.push(record);
        }
        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn strict_production_guards_against_silent_in_memory_fallback() {
        let job = AsyncMutation::from_serialized(
            "Mutation",
            "sendReport",
            BTreeMap::new(),
            Some("reports".to_owned()),
            "{}",
        );

        let strict_mem = AsyncMutationQueue::in_memory().strict_production();
        assert!(strict_mem.is_strict_production());
        assert!(!strict_mem.allows_in_memory_fallback());
        let err = strict_mem.dispatch(job.clone()).await.unwrap_err();
        assert!(err.to_string().contains("strict production"));

        let strict_both = AsyncMutationQueue::with_mode(AsyncDispatchMode::Both).strict_production();
        let err_both = strict_both.dispatch(job.clone()).await.unwrap_err();
        assert!(err_both.to_string().contains("strict production"));

        let opted_in = AsyncMutationQueue::with_mode(AsyncDispatchMode::Both)
            .strict_production()
            .allow_in_memory_fallback(true);
        assert!(opted_in.allows_in_memory_fallback());
        opted_in.dispatch(job).await.unwrap();
        assert_eq!(opted_in.len(), 1);
    }
}
