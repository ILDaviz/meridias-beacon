//! Native `::tracing` spans and OpenTelemetry (`laravel-rust/opentelemetry`) GraphQL observability helpers.

use std::collections::BTreeMap;

use super::TraceSnapshot;

/// Creates a native `::tracing::Span` for a GraphQL operation following OpenTelemetry GraphQL
/// semantic conventions (`graphql.operation.type`, `graphql.operation.name`, `otel.name`).
#[must_use]
pub fn operation_span(
    operation_type: &str,
    operation_name: Option<&str>,
    document_hash: Option<&str>,
) -> ::tracing::Span {
    let op_name = operation_name.unwrap_or("<anonymous>");
    let otel_name = match operation_name {
        Some(name) if !name.is_empty() => format!("{operation_type} {name}"),
        _ => operation_type.to_owned(),
    };
    ::tracing::info_span!(
        "graphql.operation",
        otel.name = %otel_name,
        otel.kind = "SERVER",
        graphql.operation.type = %operation_type,
        graphql.operation.name = %op_name,
        graphql.document.hash = document_hash.unwrap_or(""),
        error.type = ::tracing::field::Empty,
        otel.status_code = ::tracing::field::Empty,
        otel.status_message = ::tracing::field::Empty,
    )
}

/// Creates a native `::tracing::Span` for an individual GraphQL field resolver.
#[must_use]
pub fn field_span(parent_type: &str, field_name: &str, return_type: &str) -> ::tracing::Span {
    let otel_name = format!("{parent_type}.{field_name}");
    ::tracing::debug_span!(
        "graphql.field",
        otel.name = %otel_name,
        graphql.field.parent_type = %parent_type,
        graphql.field.name = %field_name,
        graphql.field.return_type = %return_type,
        error.type = ::tracing::field::Empty,
        otel.status_code = ::tracing::field::Empty,
        otel.status_message = ::tracing::field::Empty,
    )
}

/// Records an error on an active GraphQL `::tracing::Span` using OpenTelemetry error attributes.
pub fn record_span_error(span: &::tracing::Span, error_type: &str, message: &str) {
    span.record("error.type", error_type);
    span.record("otel.status_code", "ERROR");
    span.record("otel.status_message", message);
}

/// Builds a deterministic map of OpenTelemetry GraphQL semantic-convention attributes for a trace.
#[must_use]
pub fn build_span_attributes(
    snapshot: &TraceSnapshot,
    operation_type: &str,
    operation_name: Option<&str>,
) -> BTreeMap<String, String> {
    let mut attrs = BTreeMap::new();
    attrs.insert(
        "graphql.operation.type".to_owned(),
        operation_type.to_owned(),
    );
    if let Some(name) = operation_name
        && !name.is_empty()
    {
        attrs.insert("graphql.operation.name".to_owned(), name.to_owned());
        attrs.insert("otel.name".to_owned(), format!("{operation_type} {name}"));
    } else {
        attrs.insert("otel.name".to_owned(), operation_type.to_owned());
    }
    attrs.insert("otel.kind".to_owned(), "SERVER".to_owned());
    attrs.insert(
        "graphql.duration_ns".to_owned(),
        snapshot.duration_ns.to_string(),
    );
    attrs.insert(
        "graphql.resolvers.count".to_owned(),
        snapshot.resolvers.len().to_string(),
    );
    if snapshot.resolvers.iter().any(|r| r.error.is_some()) {
        attrs.insert("otel.status_code".to_owned(), "ERROR".to_owned());
    } else {
        attrs.insert("otel.status_code".to_owned(), "OK".to_owned());
    }
    attrs
}

/// Snapshot of `laravel::config::opentelemetry::OpenTelemetry` settings for GraphQL span export.
///
/// Available under the `opentelemetry` feature (which enables `laravel-rust/opentelemetry`).
#[cfg(feature = "opentelemetry")]
#[derive(Debug, Clone, PartialEq)]
pub struct OpenTelemetryGraphQLConfig {
    /// Underlying `laravel-rust` OpenTelemetry OTLP exporter configuration.
    pub laravel_otel: laravel::config::opentelemetry::OpenTelemetry,
    /// Include individual resolver child spans (defaults to `true`).
    pub trace_resolvers: bool,
}

#[cfg(feature = "opentelemetry")]
impl OpenTelemetryGraphQLConfig {
    /// Loads OpenTelemetry settings from a Laravel [`laravel::config::Env`].
    #[must_use]
    pub fn from_env(env: &laravel::config::Env) -> Self {
        Self {
            laravel_otel: laravel::config::opentelemetry::OpenTelemetry::from_env(env),
            trace_resolvers: true,
        }
    }

    /// Wraps an existing `laravel::config::opentelemetry::OpenTelemetry` section.
    #[must_use]
    pub const fn from_laravel(
        laravel_otel: laravel::config::opentelemetry::OpenTelemetry,
    ) -> Self {
        Self {
            laravel_otel,
            trace_resolvers: true,
        }
    }

    /// Returns `true` when OTLP trace export is configured and enabled.
    #[must_use]
    pub fn is_export_enabled(&self) -> bool {
        self.laravel_otel.endpoint.is_some()
    }

    /// Returns the configured OTLP traces endpoint URL, if any.
    #[must_use]
    pub fn endpoint(&self) -> Option<&str> {
        self.laravel_otel.endpoint.as_deref()
    }

    /// Returns the effective OpenTelemetry service name (`OTEL_SERVICE_NAME` or `service.name` resource attribute).
    #[must_use]
    pub fn service_name(&self) -> Option<&str> {
        self.laravel_otel
            .service_name
            .as_deref()
            .or_else(|| self.laravel_otel.resource_attributes.get("service.name").map(String::as_str))
    }

    /// Returns the active OpenTelemetry sampler configuration.
    #[must_use]
    pub const fn sampler(&self) -> laravel::config::opentelemetry::Sampler {
        self.laravel_otel.sampler
    }
}

/// Bridge emitting GraphQL operation and resolver spans over `::tracing` so `laravel-rust`'s
/// `opentelemetry` subscriber layer exports them via OTLP automatically.
#[cfg(feature = "opentelemetry")]
#[derive(Debug, Clone)]
pub struct OpenTelemetryBridge {
    config: OpenTelemetryGraphQLConfig,
}

#[cfg(feature = "opentelemetry")]
impl OpenTelemetryBridge {
    /// Creates a new [`OpenTelemetryBridge`] from [`OpenTelemetryGraphQLConfig`].
    #[must_use]
    pub const fn new(config: OpenTelemetryGraphQLConfig) -> Self {
        Self { config }
    }

    /// Returns a reference to the underlying [`OpenTelemetryGraphQLConfig`].
    #[must_use]
    pub const fn config(&self) -> &OpenTelemetryGraphQLConfig {
        &self.config
    }

    /// Creates an operation span enriched with the configured `service.name` when present.
    #[must_use]
    pub fn start_operation_span(
        &self,
        operation_type: &str,
        operation_name: Option<&str>,
        document_hash: Option<&str>,
    ) -> ::tracing::Span {
        operation_span(operation_type, operation_name, document_hash)
    }

    /// Emits `::tracing` events/spans summarizing a completed [`TraceSnapshot`].
    pub fn emit_snapshot(
        &self,
        snapshot: &TraceSnapshot,
        operation_type: &str,
        operation_name: Option<&str>,
    ) {
        let op_span = self.start_operation_span(operation_type, operation_name, None);
        let _op_guard = op_span.enter();
        if self.config.trace_resolvers {
            for resolver in &snapshot.resolvers {
                let child = field_span(
                    &resolver.parent_type,
                    &resolver.field_name,
                    &resolver.return_type,
                );
                if let Some(err) = &resolver.error {
                    record_span_error(&child, "graphql_resolver_error", err);
                }
                let _child_guard = child.enter();
                ::tracing::debug!(
                    start_offset_ns = resolver.start_offset_ns,
                    duration_ns = resolver.duration_ns,
                    "graphql.resolver.completed"
                );
            }
        }
    }
}
