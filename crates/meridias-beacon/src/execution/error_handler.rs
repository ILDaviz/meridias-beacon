//! GraphQL error formatting pipeline (`ErrorHandler`, `ReportingErrorHandler`,
//! `AlwaysReportingErrorHandler`, `ErrorPool`).

use std::fmt;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{ClientSafe, MeridiasBeaconError};

/// 1-based source coordinate in a GraphQL query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphQLLocation {
    /// 1-based line number.
    pub line: usize,
    /// 1-based column number.
    pub column: usize,
}

impl From<apollo_compiler::parser::LineColumn> for GraphQLLocation {
    fn from(loc: apollo_compiler::parser::LineColumn) -> Self {
        Self {
            line: loc.line,
            column: loc.column,
        }
    }
}

/// GraphQL execution error formatted for HTTP/JSON responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphQLErrorItem {
    /// Human-readable error message (redacted when `!is_client_safe` and debug is off).
    pub message: String,
    /// Optional 1-based source locations in the executable query document.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<GraphQLLocation>,
    /// Optional response path segments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<JsonValue>,
    /// Structured error metadata (`category`, `validation`, etc.).
    #[serde(default, skip_serializing_if = "JsonMap::is_empty")]
    pub extensions: JsonMap<String, JsonValue>,
}

/// Formats a [`MeridiasBeaconError`] into a [`GraphQLErrorItem`] according to `ClientSafe` and `debug`.
#[must_use]
pub fn format_lighthouse_error(
    err: &MeridiasBeaconError,
    path: Vec<JsonValue>,
    locations: Vec<GraphQLLocation>,
    debug: bool,
) -> GraphQLErrorItem {
    let message = if err.is_client_safe() || debug {
        err.to_string()
    } else {
        "Internal server error".to_owned()
    };

    let mut extensions = err.extensions().unwrap_or_default();
    extensions.insert(
        "category".to_owned(),
        JsonValue::String(err.get_category().to_owned()),
    );

    GraphQLErrorItem {
        message,
        locations,
        path,
        extensions,
    }
}

/// Pipeline handler transforming/reporting a [`MeridiasBeaconError`] before serialization.
pub trait ErrorHandler: Send + Sync + fmt::Debug {
    /// Processes `error` occurring at `path`/`locations`.
    ///
    /// Returning `Some(item)` emits the formatted error in the GraphQL response;
    /// returning `None` suppresses it.
    fn handle(
        &self,
        error: &MeridiasBeaconError,
        path: Vec<JsonValue>,
        locations: Vec<GraphQLLocation>,
        debug: bool,
    ) -> Option<GraphQLErrorItem>;
}

/// Reporter callback invoked by [`ReportingErrorHandler`] and [`AlwaysReportingErrorHandler`].
pub type ErrorReporterFn = Arc<dyn Fn(&MeridiasBeaconError) + Send + Sync + 'static>;

/// Standard Lighthouse error handler that reports non-client-safe errors (and formats
/// `ClientSafe` metadata while redacting internal messages when `debug == false`).
#[derive(Clone, Default)]
pub struct ReportingErrorHandler {
    reporter: Option<ErrorReporterFn>,
}

impl fmt::Debug for ReportingErrorHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReportingErrorHandler")
            .field("has_reporter", &self.reporter.is_some())
            .finish()
    }
}

impl ReportingErrorHandler {
    /// Creates a [`ReportingErrorHandler`] using `tracing::error!` as its default sink.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a custom error-reporting callback (useful for logging sinks or tests).
    #[must_use]
    pub fn with_reporter<F>(reporter: F) -> Self
    where
        F: Fn(&MeridiasBeaconError) + Send + Sync + 'static,
    {
        Self {
            reporter: Some(Arc::new(reporter)),
        }
    }
}

impl ErrorHandler for ReportingErrorHandler {
    fn handle(
        &self,
        error: &MeridiasBeaconError,
        path: Vec<JsonValue>,
        locations: Vec<GraphQLLocation>,
        debug: bool,
    ) -> Option<GraphQLErrorItem> {
        if !error.is_client_safe() {
            if let Some(reporter) = &self.reporter {
                reporter(error);
            } else {
                tracing::error!(category = error.get_category(), error = %error, "GraphQL internal error");
            }
        }
        Some(format_lighthouse_error(error, path, locations, debug))
    }
}

/// Error handler that reports **all** errors (including `ClientSafe` ones) before formatting.
#[derive(Clone, Default)]
pub struct AlwaysReportingErrorHandler {
    reporter: Option<ErrorReporterFn>,
}

impl fmt::Debug for AlwaysReportingErrorHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlwaysReportingErrorHandler")
            .field("has_reporter", &self.reporter.is_some())
            .finish()
    }
}

impl AlwaysReportingErrorHandler {
    /// Creates an [`AlwaysReportingErrorHandler`] logging via `tracing::warn!`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a custom reporting callback invoked for every GraphQL error.
    #[must_use]
    pub fn with_reporter<F>(reporter: F) -> Self
    where
        F: Fn(&MeridiasBeaconError) + Send + Sync + 'static,
    {
        Self {
            reporter: Some(Arc::new(reporter)),
        }
    }
}

impl ErrorHandler for AlwaysReportingErrorHandler {
    fn handle(
        &self,
        error: &MeridiasBeaconError,
        path: Vec<JsonValue>,
        locations: Vec<GraphQLLocation>,
        debug: bool,
    ) -> Option<GraphQLErrorItem> {
        if let Some(reporter) = &self.reporter {
            reporter(error);
        } else {
            tracing::warn!(category = error.get_category(), error = %error, "GraphQL error");
        }
        Some(format_lighthouse_error(error, path, locations, debug))
    }
}

/// Per-execution thread-safe error pool collecting formatted errors from field resolvers.
#[derive(Debug, Default)]
pub struct ErrorPool {
    errors: Mutex<Vec<GraphQLErrorItem>>,
}

impl ErrorPool {
    /// Creates an empty [`ErrorPool`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a [`GraphQLErrorItem`] directly.
    pub fn push_raw(&self, item: GraphQLErrorItem) {
        if let Ok(mut guard) = self.errors.lock() {
            guard.push(item);
        }
    }

    /// Passes a [`MeridiasBeaconError`] through `handlers` (or [`ReportingErrorHandler`] if empty)
    /// and stores any resulting [`GraphQLErrorItem`]s.
    pub fn record(
        &self,
        error: &MeridiasBeaconError,
        path: Vec<JsonValue>,
        locations: Vec<GraphQLLocation>,
        handlers: &[Arc<dyn ErrorHandler>],
        debug: bool,
    ) {
        if handlers.is_empty() {
            let default_handler = ReportingErrorHandler::new();
            if let Some(item) = default_handler.handle(error, path, locations, debug) {
                self.push_raw(item);
            }
            return;
        }

        let mut handled = false;
        for handler in handlers {
            if let Some(item) = handler.handle(error, path.clone(), locations.clone(), debug) {
                self.push_raw(item);
                handled = true;
                break;
            }
        }
        if !handled {
            let default_handler = ReportingErrorHandler::new();
            if let Some(item) = default_handler.handle(error, path, locations, debug) {
                self.push_raw(item);
            }
        }
    }

    /// Returns a snapshot of collected errors without draining the pool.
    #[must_use]
    pub fn snapshot(&self) -> Vec<GraphQLErrorItem> {
        self.errors
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Drains and returns all collected errors.
    #[must_use]
    pub fn take_all(&self) -> Vec<GraphQLErrorItem> {
        self.errors
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }

    /// Returns `true` if no errors have been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.errors
            .lock()
            .map(|guard| guard.is_empty())
            .unwrap_or(true)
    }

    /// Returns the number of errors currently stored in the pool.
    #[must_use]
    pub fn len(&self) -> usize {
        self.errors.lock().map_or(0, |guard| guard.len())
    }
}
