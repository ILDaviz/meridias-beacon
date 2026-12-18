//! All 12 Lighthouse GraphQL lifecycle events integrated with `laravel::event`.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::error::{MeridiasBeaconError, Result};

tokio::task_local! {
    static CURRENT_EVENT_BUS: LifecycleEventBus;
}

/// Dispatched when an incoming GraphQL HTTP request begins.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StartRequest {
    /// HTTP method (e.g. `"POST"`, `"GET"`).
    pub method: String,
    /// Request URI path (e.g. `"/graphql"`).
    pub uri: String,
}

/// Dispatched before executing a single GraphQL operation or a batch of operations.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StartOperationOrOperations {
    /// Whether the payload is a batched array of operations.
    pub is_batch: bool,
    /// Number of operations in this request.
    pub operation_count: usize,
}

/// Dispatched right before executing an individual GraphQL operation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StartExecution {
    /// Optional operation name selected by the client.
    pub operation_name: Option<String>,
    /// Operation type (`"query"`, `"mutation"`, `"subscription"`).
    pub operation_type: String,
    /// Raw GraphQL query string.
    pub query: String,
}

/// Dispatched when assembling/stitching the schema SDL string.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BuildSchemaString {
    /// Number of schema source units stitched.
    pub source_count: usize,
}

/// Dispatched right before/during AST manipulation (`ManipulateAST` phase).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManipulateAST {
    /// Number of named types in the schema AST.
    pub type_count: usize,
}

/// Dispatched when collecting directive namespaces and auto-discovered directives.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RegisterDirectiveNamespaces {
    /// Configured directive namespaces.
    pub namespaces: Vec<String>,
}

/// Dispatched when validating the compiled GraphQL schema.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ValidateSchema {
    /// Number of named types validated.
    pub type_count: usize,
}

/// Dispatched when building GraphQL response `extensions`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BuildExtensionsResponse {
    /// Keys included in the response `extensions` object.
    pub extension_keys: Vec<String>,
}

/// Dispatched after execution so listeners/plugins can inspect or adjust the result.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ManipulateResult {
    /// Whether the GraphQL execution produced any errors.
    pub has_errors: bool,
}

/// Dispatched after executing an individual GraphQL operation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EndExecution {
    /// Whether the GraphQL execution produced any errors.
    pub has_errors: bool,
}

/// Dispatched after all operations in the request (single or batch) finish.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EndOperationOrOperations {
    /// Number of operation results produced.
    pub result_count: usize,
}

/// Dispatched when the GraphQL HTTP request completes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EndRequest {
    /// HTTP status code returned to the client.
    pub status_code: u16,
}

/// Tagged union of all 12 Lighthouse GraphQL lifecycle events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LifecycleEvent {
    /// [`StartRequest`]
    StartRequest(StartRequest),
    /// [`StartOperationOrOperations`]
    StartOperationOrOperations(StartOperationOrOperations),
    /// [`StartExecution`]
    StartExecution(StartExecution),
    /// [`BuildSchemaString`]
    BuildSchemaString(BuildSchemaString),
    /// [`ManipulateAST`]
    ManipulateAST(ManipulateAST),
    /// [`RegisterDirectiveNamespaces`]
    RegisterDirectiveNamespaces(RegisterDirectiveNamespaces),
    /// [`ValidateSchema`]
    ValidateSchema(ValidateSchema),
    /// [`BuildExtensionsResponse`]
    BuildExtensionsResponse(BuildExtensionsResponse),
    /// [`ManipulateResult`]
    ManipulateResult(ManipulateResult),
    /// [`EndExecution`]
    EndExecution(EndExecution),
    /// [`EndOperationOrOperations`]
    EndOperationOrOperations(EndOperationOrOperations),
    /// [`EndRequest`]
    EndRequest(EndRequest),
}

impl LifecycleEvent {
    /// Returns the exact PHP Lighthouse lifecycle event name.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::StartRequest(_) => "StartRequest",
            Self::StartOperationOrOperations(_) => "StartOperationOrOperations",
            Self::StartExecution(_) => "StartExecution",
            Self::BuildSchemaString(_) => "BuildSchemaString",
            Self::ManipulateAST(_) => "ManipulateAST",
            Self::RegisterDirectiveNamespaces(_) => "RegisterDirectiveNamespaces",
            Self::ValidateSchema(_) => "ValidateSchema",
            Self::BuildExtensionsResponse(_) => "BuildExtensionsResponse",
            Self::ManipulateResult(_) => "ManipulateResult",
            Self::EndExecution(_) => "EndExecution",
            Self::EndOperationOrOperations(_) => "EndOperationOrOperations",
            Self::EndRequest(_) => "EndRequest",
        }
    }
}

/// Trait implemented by all 12 Lighthouse lifecycle event structs.
pub trait GraphQLEvent: Send + Sync + Clone + fmt::Debug + 'static {
    /// Exact event name (e.g. `"StartRequest"`).
    fn event_name(&self) -> &'static str;

    /// Converts this typed event into [`LifecycleEvent`].
    fn into_lifecycle_event(self) -> LifecycleEvent;
}

macro_rules! impl_graphql_event {
    ($($ty:ident),* $(,)?) => {
        $(
            impl GraphQLEvent for $ty {
                fn event_name(&self) -> &'static str {
                    stringify!($ty)
                }

                fn into_lifecycle_event(self) -> LifecycleEvent {
                    LifecycleEvent::$ty(self)
                }
            }

            impl From<$ty> for LifecycleEvent {
                fn from(event: $ty) -> Self {
                    Self::$ty(event)
                }
            }
        )*
    };
}

impl_graphql_event!(
    StartRequest,
    StartOperationOrOperations,
    StartExecution,
    BuildSchemaString,
    ManipulateAST,
    RegisterDirectiveNamespaces,
    ValidateSchema,
    BuildExtensionsResponse,
    ManipulateResult,
    EndExecution,
    EndOperationOrOperations,
    EndRequest,
);

/// Synchronous event listener callback attached to [`LifecycleEventBus`].
pub type LifecycleListener = Arc<dyn Fn(&LifecycleEvent) + Send + Sync + 'static>;

/// Default ring-buffer capacity for recorded lifecycle events on [`LifecycleEventBus`].
///
/// Prevents unbounded memory growth under sustained production traffic while keeping
/// full history available for tests and diagnostics.
pub const DEFAULT_MAX_RECORDED_EVENTS: usize = 1024;

struct BusState {
    recorded: VecDeque<LifecycleEvent>,
    listeners: Vec<LifecycleListener>,
    max_recorded: usize,
}

impl Default for BusState {
    fn default() -> Self {
        Self {
            recorded: VecDeque::new(),
            listeners: Vec::new(),
            max_recorded: DEFAULT_MAX_RECORDED_EVENTS,
        }
    }
}

/// Thread-safe event bus/recorder for Lighthouse lifecycle events.
///
/// Works seamlessly both inside a running `laravel::Application` (bridging to
/// `laravel::event::dispatch`) and in standalone unit tests without an application.
#[derive(Clone)]
pub struct LifecycleEventBus {
    state: Arc<Mutex<BusState>>,
    active: Arc<AtomicBool>,
}

impl Default for LifecycleEventBus {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(BusState::default())),
            active: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl fmt::Debug for LifecycleEventBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("LifecycleEventBus")
            .field("recorded_count", &guard.recorded.len())
            .field("max_recorded", &guard.max_recorded)
            .field("listeners_count", &guard.listeners.len())
            .finish()
    }
}

impl LifecycleEventBus {
    /// Creates an empty [`LifecycleEventBus`] with [`DEFAULT_MAX_RECORDED_EVENTS`] retention.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures the maximum number of events retained in memory (`0` disables in-memory
    /// recording completely for zero-overhead production throughput).
    #[must_use]
    pub fn with_max_recorded(self, max_recorded: usize) -> Self {
        self.set_max_recorded(max_recorded);
        self
    }

    /// Updates the maximum number of events retained in memory (`0` disables recording).
    pub fn set_max_recorded(&self, max_recorded: usize) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.max_recorded = max_recorded;
        while guard.recorded.len() > max_recorded {
            guard.recorded.pop_front();
        }
        self.active.store(
            guard.max_recorded > 0 || !guard.listeners.is_empty(),
            Ordering::Release,
        );
    }

    /// Registers a listener callback invoked synchronously whenever an event is recorded.
    pub fn listen(&self, listener: LifecycleListener) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.listeners.push(listener);
        self.active.store(true, Ordering::Release);
    }

    /// Returns `true` when in-memory recording or local listeners are active.
    #[must_use]
    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Records `event` and notifies local listeners.
    pub fn record(&self, event: LifecycleEvent) {
        if !self.active.load(Ordering::Acquire) {
            return;
        }
        let listeners = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.max_recorded > 0 {
                if guard.recorded.len() >= guard.max_recorded {
                    guard.recorded.pop_front();
                }
                if guard.listeners.is_empty() {
                    guard.recorded.push_back(event);
                    return;
                }
                guard.recorded.push_back(event.clone());
            } else if guard.listeners.is_empty() {
                return;
            }
            guard.listeners.clone()
        };
        for listener in listeners {
            listener(&event);
        }
    }

    /// Returns a snapshot of all recorded [`LifecycleEvent`]s in dispatch order.
    #[must_use]
    pub fn events(&self) -> Vec<LifecycleEvent> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recorded
            .iter()
            .cloned()
            .collect()
    }

    /// Returns the ordered list of recorded event names (e.g. `["StartRequest", ...]`).
    #[must_use]
    pub fn event_names(&self) -> Vec<&'static str> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recorded
            .iter()
            .map(LifecycleEvent::name)
            .collect()
    }

    /// Clears all recorded events (preserving registered listeners).
    pub fn clear(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recorded
            .clear();
    }

    /// Records `event` on this bus and also dispatches it through `laravel::event::dispatch`
    /// when inside an active Laravel application context.
    pub async fn dispatch<E: GraphQLEvent>(&self, event: E) -> Result<()> {
        self.record(event.clone().into_lifecycle_event());
        dispatch_to_laravel(event).await
    }
}

/// Runs `fut` with `bus` bound as the task-local [`LifecycleEventBus`] for [`dispatch`].
pub async fn with_event_bus<F, T>(bus: LifecycleEventBus, fut: F) -> T
where
    F: Future<Output = T>,
{
    CURRENT_EVENT_BUS.scope(bus, fut).await
}

/// Dispatches a GraphQL lifecycle event safely in any context:
///
/// 1. Records into the task-local [`LifecycleEventBus`] if [`with_event_bus`] is active.
/// 2. Otherwise, if inside a `laravel::Application` context, resolves the app's
///    [`LifecycleEventBus`] (if registered) and records into it.
/// 3. Dispatches the concrete event type `E` via `laravel::event::dispatch(event)` when inside
///    a `laravel::Application` context (making `laravel::event::fake()` and `#[listener]` work).
pub async fn dispatch<E: GraphQLEvent>(event: E) -> Result<()> {
    let lifecycle_event = event.clone().into_lifecycle_event();
    let recorded_in_local = CURRENT_EVENT_BUS
        .try_with(|bus| {
            bus.record(lifecycle_event.clone());
        })
        .is_ok();

    if laravel::context::Context::current().is_some() {
        if !recorded_in_local
            && let Ok(bus) = laravel::resolve::<LifecycleEventBus>().await
        {
            bus.record(lifecycle_event);
        }
        dispatch_to_laravel(event).await?;
    }

    Ok(())
}

async fn dispatch_to_laravel<E: GraphQLEvent>(event: E) -> Result<()> {
    if laravel::context::Context::current().is_some() {
        laravel::event::dispatch(event)
            .await
            .map_err(|err| MeridiasBeaconError::Execution(err.to_string()))?;
    }
    Ok(())
}
