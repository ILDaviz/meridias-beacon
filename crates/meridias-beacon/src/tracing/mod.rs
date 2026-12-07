//! GraphQL execution tracing (`TracingDriver`, `ApolloTracing`, `FederatedTracing`, `TracingUtilities`, and `::tracing` / OpenTelemetry helpers).

pub mod apollo;
pub mod directives;
pub mod federated;
pub mod otel;

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use http::HeaderMap;
use serde_json::Value as JsonValue;

use crate::config::TracingConfig;
use crate::error::{MeridiasBeaconError, Result};

pub use apollo::ApolloTracing;
pub use directives::{TRACING_DIRECTIVE_SDL, TracingDirective};
pub use federated::{
    DecodedFtv1Node, DecodedFtv1Trace, FEDERATED_TRACING_HEADER, FEDERATED_TRACING_HEADER_VALUE,
    FederatedTracing, decode_ftv1_trace,
};
#[cfg(feature = "opentelemetry")]
pub use otel::{OpenTelemetryBridge, OpenTelemetryGraphQLConfig};
pub use otel::{build_span_attributes, field_span, operation_span, record_span_error};

/// Timing record for a single GraphQL execution phase (`parsing` or `validation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhaseSpanRecord {
    /// Nanoseconds elapsed since operation start when this phase began.
    pub start_offset_ns: u64,
    /// Duration of this phase in nanoseconds.
    pub duration_ns: u64,
}

/// Timing record for a single GraphQL field resolver execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolverSpanRecord {
    /// GraphQL response path (strings for field response names, integers for list indices).
    pub path: Vec<JsonValue>,
    /// Parent GraphQL object type name (e.g. `"Query"`, `"User"`).
    pub parent_type: String,
    /// Original schema field name (before any alias).
    pub field_name: String,
    /// GraphQL return type signature (e.g. `"String!"`, `"[Post!]!"`).
    pub return_type: String,
    /// Nanoseconds elapsed since operation start when this resolver began.
    pub start_offset_ns: u64,
    /// Duration of this resolver execution in nanoseconds.
    pub duration_ns: u64,
    /// Optional error message if the resolver failed.
    pub error: Option<String>,
}

/// Immutable snapshot of a completed (or in-progress) GraphQL execution trace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceSnapshot {
    /// Wall-clock UTC timestamp when execution started.
    pub start_time: SystemTime,
    /// Wall-clock UTC timestamp when execution finished.
    pub end_time: SystemTime,
    /// Total execution duration in nanoseconds.
    pub duration_ns: u64,
    /// Optional query parsing timing.
    pub parsing: Option<PhaseSpanRecord>,
    /// Optional query validation timing.
    pub validation: Option<PhaseSpanRecord>,
    /// Recorded resolver execution spans.
    pub resolvers: Vec<ResolverSpanRecord>,
}

#[derive(Debug)]
struct TraceCollectorState {
    start_time: SystemTime,
    start_instant: Instant,
    end_time: Option<SystemTime>,
    duration_ns: Option<u64>,
    parsing: Option<PhaseSpanRecord>,
    validation: Option<PhaseSpanRecord>,
    resolvers: Vec<ResolverSpanRecord>,
}

/// Thread-safe execution trace collector shared across parsing, validation, and field resolvers.
#[derive(Debug, Clone)]
pub struct TraceCollector {
    state: Arc<Mutex<TraceCollectorState>>,
}

impl Default for TraceCollector {
    fn default() -> Self {
        Self::start()
    }
}

impl TraceCollector {
    /// Starts a new [`TraceCollector`] at the current monotonic and wall-clock instant.
    #[must_use]
    pub fn start() -> Self {
        Self {
            state: Arc::new(Mutex::new(TraceCollectorState {
                start_time: SystemTime::now(),
                start_instant: Instant::now(),
                end_time: None,
                duration_ns: None,
                parsing: None,
                validation: None,
                resolvers: Vec::new(),
            })),
        }
    }

    /// Returns elapsed nanoseconds since this trace started.
    #[must_use]
    pub fn elapsed_ns(&self) -> u64 {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        duration_to_u64_ns(guard.start_instant.elapsed())
    }

    /// Records the parsing phase timing.
    pub fn record_parsing(&self, start_offset_ns: u64, duration_ns: u64) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.parsing = Some(PhaseSpanRecord {
            start_offset_ns,
            duration_ns,
        });
    }

    /// Records the validation phase timing.
    pub fn record_validation(&self, start_offset_ns: u64, duration_ns: u64) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.validation = Some(PhaseSpanRecord {
            start_offset_ns,
            duration_ns,
        });
    }

    /// Starts a scoped guard that records a resolver execution span upon completion or drop.
    #[must_use]
    pub fn start_resolver(
        &self,
        path: Vec<JsonValue>,
        parent_type: impl Into<String>,
        field_name: impl Into<String>,
        return_type: impl Into<String>,
    ) -> ResolverSpanGuard {
        ResolverSpanGuard {
            collector: self.clone(),
            path,
            parent_type: parent_type.into(),
            field_name: field_name.into(),
            return_type: return_type.into(),
            start_offset_ns: self.elapsed_ns(),
            started_at: Instant::now(),
            finished: false,
        }
    }

    /// Directly appends a [`ResolverSpanRecord`] to this trace.
    pub fn record_resolver(&self, record: ResolverSpanRecord) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.resolvers.push(record);
    }

    /// Marks the trace as finished (recording `end_time` and `duration_ns`) and returns a [`TraceSnapshot`].
    #[must_use]
    pub fn finish(&self) -> TraceSnapshot {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let elapsed = duration_to_u64_ns(guard.start_instant.elapsed());
        let duration_ns = *guard.duration_ns.get_or_insert(elapsed);
        let end_time = *guard.end_time.get_or_insert_with(SystemTime::now);
        TraceSnapshot {
            start_time: guard.start_time,
            end_time,
            duration_ns,
            parsing: guard.parsing,
            validation: guard.validation,
            resolvers: guard.resolvers.clone(),
        }
    }

    /// Returns a snapshot of the trace without permanently freezing `end_time`.
    #[must_use]
    pub fn snapshot(&self) -> TraceSnapshot {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        TraceSnapshot {
            start_time: guard.start_time,
            end_time: guard.end_time.unwrap_or_else(SystemTime::now),
            duration_ns: guard
                .duration_ns
                .unwrap_or_else(|| duration_to_u64_ns(guard.start_instant.elapsed())),
            parsing: guard.parsing,
            validation: guard.validation,
            resolvers: guard.resolvers.clone(),
        }
    }
}

/// RAII span guard created by [`TraceCollector::start_resolver`].
#[derive(Debug)]
pub struct ResolverSpanGuard {
    collector: TraceCollector,
    path: Vec<JsonValue>,
    parent_type: String,
    field_name: String,
    return_type: String,
    start_offset_ns: u64,
    started_at: Instant,
    finished: bool,
}

impl ResolverSpanGuard {
    /// Finishes the span successfully and records it in the parent [`TraceCollector`].
    pub fn finish(mut self) {
        self.record(None);
    }

    /// Finishes the span with an error message and records it in the parent [`TraceCollector`].
    pub fn finish_with_error(mut self, error: impl Into<String>) {
        self.record(Some(error.into()));
    }

    fn record(&mut self, error: Option<String>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let duration_ns = duration_to_u64_ns(self.started_at.elapsed());
        self.collector.record_resolver(ResolverSpanRecord {
            path: std::mem::take(&mut self.path),
            parent_type: std::mem::take(&mut self.parent_type),
            field_name: std::mem::take(&mut self.field_name),
            return_type: std::mem::take(&mut self.return_type),
            start_offset_ns: self.start_offset_ns,
            duration_ns,
            error,
        });
    }
}

impl Drop for ResolverSpanGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.record(None);
        }
    }
}

/// Contract implemented by GraphQL tracing drivers (`ApolloTracing`, `FederatedTracing`, custom drivers).
///
/// Mirrors `Nuwave\Lighthouse\Tracing\Tracing`.
pub trait TracingDriver: Send + Sync + fmt::Debug {
    /// Short driver identifier (e.g. `"apollo"`, `"federated"`).
    fn name(&self) -> &'static str;

    /// Top-level GraphQL `extensions` key (e.g. `"tracing"` or `"ftv1"`).
    fn extension_key(&self) -> &'static str;

    /// Returns `true` when tracing output should be attached to the GraphQL response for the
    /// given optional HTTP request headers.
    fn should_attach(&self, _headers: Option<&HeaderMap>) -> bool {
        true
    }

    /// Serializes `trace` into the JSON value stored under `extensions.<extension_key>()`.
    fn format_extension(&self, trace: &TraceSnapshot) -> Result<JsonValue>;
}

/// Instantiates a built-in [`TracingDriver`] matching [`TracingConfig::driver`].
pub fn tracing_driver_from_config(config: &TracingConfig) -> Result<Arc<dyn TracingDriver>> {
    match config.driver.trim().to_ascii_lowercase().as_str() {
        "apollo" | "apollo_tracing" => Ok(Arc::new(ApolloTracing::new())),
        "federated" | "federated_tracing" | "ftv1" => Ok(Arc::new(FederatedTracing::new())),
        other => Err(MeridiasBeaconError::invalid_driver(format!(
            "Unsupported tracing driver `{other}` (expected `\"apollo\"` or `\"federated\"`)."
        ))),
    }
}

/// Stateless timestamp and duration utilities for GraphQL tracing drivers.
///
/// Mirrors `Nuwave\Lighthouse\Tracing\TracingUtilities`.
#[derive(Debug, Default, Clone, Copy)]
pub struct TracingUtilities;

impl TracingUtilities {
    /// Splits a [`SystemTime`] into `(unix_seconds, subsec_nanos)` suitable for RFC 3339 or
    /// `google.protobuf.Timestamp`.
    #[must_use]
    pub fn system_time_to_unix_parts(time: SystemTime) -> (i64, i32) {
        match time.duration_since(UNIX_EPOCH) {
            Ok(dur) => {
                let secs = i64::try_from(dur.as_secs()).unwrap_or(i64::MAX);
                let nanos = i32::try_from(dur.subsec_nanos()).unwrap_or(0);
                (secs, nanos)
            }
            Err(err) => {
                let dur = err.duration();
                let secs = i64::try_from(dur.as_secs()).unwrap_or(i64::MAX);
                let nanos = i32::try_from(dur.subsec_nanos()).unwrap_or(0);
                if nanos == 0 {
                    (-secs, 0)
                } else {
                    (-secs - 1, 1_000_000_000 - nanos)
                }
            }
        }
    }

    /// Formats a [`SystemTime`] as an RFC 3339 UTC timestamp with nanosecond precision
    /// (`YYYY-MM-DDTHH:MM:SS.nnnnnnnnnZ`).
    #[must_use]
    pub fn format_rfc3339_utc(time: SystemTime) -> String {
        let (secs, nanos) = Self::system_time_to_unix_parts(time);
        let days = secs.div_euclid(86_400);
        let secs_of_day = secs.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        let hour = secs_of_day / 3_600;
        let minute = (secs_of_day % 3_600) / 60;
        let second = secs_of_day % 60;
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{nanos:09}Z")
    }
}

fn duration_to_u64_ns(dur: std::time::Duration) -> u64 {
    u64::try_from(dur.as_nanos()).unwrap_or(u64::MAX)
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01 -> UTC `(year, month, day)`).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}
