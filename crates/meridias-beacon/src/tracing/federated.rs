//! Apollo Federated Tracing v1 (`extensions.ftv1`) driver with `prost` protobuf encoding.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use http::HeaderMap;
use prost::Message as _;
use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};

use super::{ResolverSpanRecord, TraceSnapshot, TracingDriver, TracingUtilities};

/// HTTP request header requesting Apollo Federated Tracing (`ftv1`).
pub const FEDERATED_TRACING_HEADER: &str = "apollo-federation-include-trace";

/// Expected value of [`FEDERATED_TRACING_HEADER`] to include `extensions.ftv1`.
pub const FEDERATED_TRACING_HEADER_VALUE: &str = "ftv1";

/// Apollo Federated Tracing v1 driver producing base64-encoded `apollo.reporting.Trace` protobuf bytes
/// under `extensions.ftv1`.
///
/// Mirrors `Nuwave\Lighthouse\Tracing\FederatedTracing\FederatedTracing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FederatedTracing {
    /// When `true` (default), attaches `extensions.ftv1` only when the request carries
    /// `apollo-federation-include-trace: ftv1`.
    pub require_header: bool,
}

impl Default for FederatedTracing {
    fn default() -> Self {
        Self::new()
    }
}

impl FederatedTracing {
    /// Creates a [`FederatedTracing`] driver requiring the `apollo-federation-include-trace: ftv1` header.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            require_header: true,
        }
    }

    /// Creates a [`FederatedTracing`] driver that always emits `extensions.ftv1` regardless of headers.
    #[must_use]
    pub const fn always() -> Self {
        Self {
            require_header: false,
        }
    }

    /// Encodes `trace` directly into raw `apollo.reporting.Trace` protobuf wire bytes.
    #[must_use]
    pub fn encode_protobuf(trace: &TraceSnapshot) -> Vec<u8> {
        let (end_secs, end_nanos) = TracingUtilities::system_time_to_unix_parts(trace.end_time);
        let (start_secs, start_nanos) =
            TracingUtilities::system_time_to_unix_parts(trace.start_time);

        let proto = ProtoTrace {
            end_time: Some(ProtoTimestamp {
                seconds: end_secs,
                nanos: end_nanos,
            }),
            start_time: Some(ProtoTimestamp {
                seconds: start_secs,
                nanos: start_nanos,
            }),
            duration_ns: trace.duration_ns,
            root: Some(build_node_tree(&trace.resolvers)),
        };

        proto.encode_to_vec()
    }
}

impl TracingDriver for FederatedTracing {
    fn name(&self) -> &'static str {
        "federated"
    }

    fn extension_key(&self) -> &'static str {
        "ftv1"
    }

    fn should_attach(&self, headers: Option<&HeaderMap>) -> bool {
        if !self.require_header {
            return true;
        }
        headers
            .and_then(|map| map.get(FEDERATED_TRACING_HEADER))
            .and_then(|val| val.to_str().ok())
            .is_some_and(|val| val.trim().eq_ignore_ascii_case(FEDERATED_TRACING_HEADER_VALUE))
    }

    fn format_extension(&self, trace: &TraceSnapshot) -> Result<JsonValue> {
        let proto = Self::encode_protobuf(trace);
        Ok(JsonValue::String(STANDARD.encode(&proto)))
    }
}

#[derive(Clone, PartialEq, Eq, ::prost::Message)]
struct ProtoTimestamp {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

#[derive(Clone, PartialEq, Eq, ::prost::Message)]
struct ProtoTraceError {
    #[prost(string, tag = "1")]
    message: String,
}

#[derive(Clone, PartialEq, Eq, ::prost::Oneof)]
enum ProtoNodeId {
    #[prost(string, tag = "1")]
    ResponseName(String),
    #[prost(uint32, tag = "2")]
    Index(u32),
}

#[derive(Clone, PartialEq, Eq, ::prost::Message)]
struct ProtoTraceNode {
    #[prost(oneof = "ProtoNodeId", tags = "1, 2")]
    id: Option<ProtoNodeId>,
    #[prost(string, optional, tag = "3")]
    field_type: Option<String>,
    #[prost(uint64, tag = "8")]
    start_time: u64,
    #[prost(uint64, tag = "9")]
    end_time: u64,
    #[prost(message, repeated, tag = "11")]
    error: Vec<ProtoTraceError>,
    #[prost(message, repeated, tag = "12")]
    child: Vec<ProtoTraceNode>,
    #[prost(string, optional, tag = "13")]
    parent_type: Option<String>,
    #[prost(string, optional, tag = "14")]
    original_field_name: Option<String>,
}

#[derive(Clone, PartialEq, Eq, ::prost::Message)]
struct ProtoTrace {
    #[prost(message, optional, tag = "3")]
    end_time: Option<ProtoTimestamp>,
    #[prost(message, optional, tag = "4")]
    start_time: Option<ProtoTimestamp>,
    #[prost(uint64, tag = "11")]
    duration_ns: u64,
    #[prost(message, optional, tag = "14")]
    root: Option<ProtoTraceNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PathSegment {
    Field(String),
    Index(u32),
}

fn build_node_tree(resolvers: &[ResolverSpanRecord]) -> ProtoTraceNode {
    let mut root = ProtoTraceNode::default();
    for resolver in resolvers {
        insert_resolver(&mut root, resolver);
    }
    root
}

fn insert_resolver(root: &mut ProtoTraceNode, resolver: &ResolverSpanRecord) {
    let segments: Vec<PathSegment> = resolver
        .path
        .iter()
        .filter_map(|seg| match seg {
            JsonValue::String(s) => Some(PathSegment::Field(s.clone())),
            JsonValue::Number(n) => n
                .as_u64()
                .and_then(|u| u32::try_from(u).ok())
                .map(PathSegment::Index),
            _ => None,
        })
        .collect();

    let mut current = root;
    for (idx, segment) in segments.iter().enumerate() {
        let is_leaf = idx + 1 == segments.len();
        let child_pos = current.child.iter().position(|child| match (&child.id, segment) {
            (Some(ProtoNodeId::ResponseName(existing)), PathSegment::Field(name)) => {
                existing == name
            }
            (Some(ProtoNodeId::Index(existing)), PathSegment::Index(i)) => existing == i,
            _ => false,
        });

        let pos = match child_pos {
            Some(existing) => existing,
            None => {
                let id = match segment {
                    PathSegment::Field(name) => Some(ProtoNodeId::ResponseName(name.clone())),
                    PathSegment::Index(i) => Some(ProtoNodeId::Index(*i)),
                };
                current.child.push(ProtoTraceNode {
                    id,
                    ..ProtoTraceNode::default()
                });
                current.child.len() - 1
            }
        };

        current = &mut current.child[pos];
        if is_leaf {
            if let PathSegment::Field(resp_name) = segment
                && resp_name != &resolver.field_name
            {
                current.original_field_name = Some(resolver.field_name.clone());
            }
            current.field_type = Some(resolver.return_type.clone());
            current.parent_type = Some(resolver.parent_type.clone());
            current.start_time = resolver.start_offset_ns;
            current.end_time = resolver.start_offset_ns.saturating_add(resolver.duration_ns);
            if let Some(err) = &resolver.error {
                current.error.push(ProtoTraceError {
                    message: err.clone(),
                });
            }
        }
    }
}

/// Decoded `apollo.reporting.Trace.Node` returned by [`decode_ftv1_trace`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DecodedFtv1Node {
    /// Field response name (if this node is a field).
    pub response_name: Option<String>,
    /// List index (if this node is a list element).
    pub index: Option<u32>,
    /// Original field name when aliased.
    pub original_field_name: Option<String>,
    /// GraphQL return type signature.
    pub field_type: Option<String>,
    /// Parent GraphQL type name.
    pub parent_type: Option<String>,
    /// Resolver start offset in nanoseconds.
    pub start_time: u64,
    /// Resolver end offset in nanoseconds.
    pub end_time: u64,
    /// Error messages attached to this node.
    pub errors: Vec<String>,
    /// Child trace nodes.
    pub children: Vec<DecodedFtv1Node>,
}

/// Decoded `apollo.reporting.Trace` (`extensions.ftv1`) payload for verification and inspection.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DecodedFtv1Trace {
    /// Start wall-clock timestamp `(unix_seconds, nanos)`.
    pub start_time: (i64, i32),
    /// End wall-clock timestamp `(unix_seconds, nanos)`.
    pub end_time: (i64, i32),
    /// Total trace duration in nanoseconds.
    pub duration_ns: u64,
    /// Root execution node tree.
    pub root: DecodedFtv1Node,
    /// Unrecognized protobuf fields preserved as raw counts for diagnostics.
    pub extra_fields: BTreeMap<u32, usize>,
}

/// Decodes a base64-encoded `extensions.ftv1` protobuf payload into [`DecodedFtv1Trace`].
pub fn decode_ftv1_trace(encoded: &str) -> Result<DecodedFtv1Trace> {
    let bytes = decode_base64_payload(encoded).ok_or_else(|| {
        MeridiasBeaconError::Execution("Invalid base64 payload in `extensions.ftv1`.".to_owned())
    })?;
    let proto = ProtoTrace::decode(bytes.as_slice()).map_err(|err| {
        MeridiasBeaconError::Execution(format!("Malformed `ftv1` protobuf payload: {err}"))
    })?;

    Ok(DecodedFtv1Trace {
        start_time: proto
            .start_time
            .map_or((0, 0), |ts| (ts.seconds, ts.nanos)),
        end_time: proto.end_time.map_or((0, 0), |ts| (ts.seconds, ts.nanos)),
        duration_ns: proto.duration_ns,
        root: proto
            .root
            .map(proto_node_to_decoded)
            .unwrap_or_default(),
        extra_fields: BTreeMap::new(),
    })
}

fn proto_node_to_decoded(node: ProtoTraceNode) -> DecodedFtv1Node {
    let (response_name, index) = match node.id {
        Some(ProtoNodeId::ResponseName(name)) => (Some(name), None),
        Some(ProtoNodeId::Index(idx)) => (None, Some(idx)),
        None => (None, None),
    };
    DecodedFtv1Node {
        response_name,
        index,
        original_field_name: node.original_field_name,
        field_type: node.field_type,
        parent_type: node.parent_type,
        start_time: node.start_time,
        end_time: node.end_time,
        errors: node.error.into_iter().map(|e| e.message).collect(),
        children: node.child.into_iter().map(proto_node_to_decoded).collect(),
    }
}

fn decode_base64_payload(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Some(Vec::new());
    }
    STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        .or_else(|_| URL_SAFE.decode(trimmed))
        .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed))
        .ok()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;

    #[test]
    fn ftv1_prost_wire_bytes_match_apollo_spec() {
        let trace = TraceSnapshot {
            start_time: UNIX_EPOCH + Duration::new(1_700_000_000, 1_000),
            end_time: UNIX_EPOCH + Duration::new(1_700_000_001, 4_500),
            duration_ns: 1_000_003_500,
            parsing: None,
            validation: None,
            resolvers: vec![ResolverSpanRecord {
                path: vec![JsonValue::String("alias".to_owned())],
                parent_type: "Query".to_owned(),
                field_name: "ping".to_owned(),
                return_type: "String!".to_owned(),
                start_offset_ns: 10,
                duration_ns: 20,
                error: Some("boom".to_owned()),
            }],
        };

        let bytes = FederatedTracing::encode_protobuf(&trace);
        // Field 3 (end_time) length-delimited wire tag: (3 << 3) | 2 = 0x1a
        assert_eq!(bytes.first().copied(), Some(0x1a));
        let decoded = decode_ftv1_trace(&STANDARD.encode(&bytes)).expect("decode");
        assert_eq!(decoded.start_time, (1_700_000_000, 1_000));
        assert_eq!(decoded.end_time, (1_700_000_001, 4_500));
        assert_eq!(decoded.duration_ns, 1_000_003_500);
        let child = &decoded.root.children[0];
        assert_eq!(child.response_name.as_deref(), Some("alias"));
        assert_eq!(child.original_field_name.as_deref(), Some("ping"));
        assert_eq!(child.field_type.as_deref(), Some("String!"));
        assert_eq!(child.parent_type.as_deref(), Some("Query"));
        assert_eq!(child.start_time, 10);
        assert_eq!(child.end_time, 30);
        assert_eq!(child.errors, vec!["boom".to_owned()]);
    }
}
