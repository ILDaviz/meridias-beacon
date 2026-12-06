//! Apollo Tracing v1 (`extensions.tracing`) driver.

use serde_json::{Value as JsonValue, json};

use crate::error::Result;

use super::{TraceSnapshot, TracingDriver, TracingUtilities};

/// Standard Apollo Tracing v1 driver producing `extensions.tracing`.
///
/// Mirrors `Nuwave\Lighthouse\Tracing\ApolloTracing\ApolloTracing`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ApolloTracing;

impl ApolloTracing {
    /// Creates a new [`ApolloTracing`] driver.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl TracingDriver for ApolloTracing {
    fn name(&self) -> &'static str {
        "apollo"
    }

    fn extension_key(&self) -> &'static str {
        "tracing"
    }

    fn format_extension(&self, trace: &TraceSnapshot) -> Result<JsonValue> {
        let resolvers: Vec<JsonValue> = trace
            .resolvers
            .iter()
            .map(|r| {
                json!({
                    "path": r.path,
                    "parentType": r.parent_type,
                    "fieldName": r.field_name,
                    "returnType": r.return_type,
                    "startOffset": r.start_offset_ns,
                    "duration": r.duration_ns,
                })
            })
            .collect();

        let parsing = trace.parsing.map_or_else(
            || json!({ "startOffset": 0, "duration": 0 }),
            |p| json!({ "startOffset": p.start_offset_ns, "duration": p.duration_ns }),
        );
        let validation = trace.validation.map_or_else(
            || json!({ "startOffset": 0, "duration": 0 }),
            |v| json!({ "startOffset": v.start_offset_ns, "duration": v.duration_ns }),
        );

        Ok(json!({
            "version": 1,
            "startTime": TracingUtilities::format_rfc3339_utc(trace.start_time),
            "endTime": TracingUtilities::format_rfc3339_utc(trace.end_time),
            "duration": trace.duration_ns,
            "parsing": parsing,
            "validation": validation,
            "execution": {
                "resolvers": resolvers,
            },
        }))
    }
}
