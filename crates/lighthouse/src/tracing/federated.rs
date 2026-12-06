//! Apollo Federated Tracing v1 (`extensions.ftv1`) driver with pure safe Rust protobuf wire encoding.

use std::collections::BTreeMap;

use http::HeaderMap;
use serde_json::Value as JsonValue;

use crate::error::{LighthouseError, Result};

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
        let mut out = Vec::new();
        let (end_secs, end_nanos) = TracingUtilities::system_time_to_unix_parts(trace.end_time);
        let (start_secs, start_nanos) =
            TracingUtilities::system_time_to_unix_parts(trace.start_time);

        // Field 3: end_time (google.protobuf.Timestamp)
        write_len_delimited(&mut out, 3, &encode_timestamp(end_secs, end_nanos));
        // Field 4: start_time (google.protobuf.Timestamp)
        write_len_delimited(&mut out, 4, &encode_timestamp(start_secs, start_nanos));
        // Field 11: duration_ns (uint64)
        write_varint_field(&mut out, 11, trace.duration_ns);

        // Field 14: root (Trace.Node)
        let root = build_node_tree(&trace.resolvers);
        let root_bytes = encode_node(&root);
        write_len_delimited(&mut out, 14, &root_bytes);

        out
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
        Ok(JsonValue::String(base64_encode(&proto)))
    }
}

#[derive(Debug, Default)]
struct ProtoNode {
    response_name: Option<String>,
    index: Option<u32>,
    original_field_name: Option<String>,
    field_type: Option<String>,
    parent_type: Option<String>,
    start_time: u64,
    end_time: u64,
    errors: Vec<String>,
    children: Vec<ProtoNode>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PathSegment {
    Field(String),
    Index(u32),
}

fn build_node_tree(resolvers: &[ResolverSpanRecord]) -> ProtoNode {
    let mut root = ProtoNode::default();
    for resolver in resolvers {
        insert_resolver(&mut root, resolver);
    }
    root
}

fn insert_resolver(root: &mut ProtoNode, resolver: &ResolverSpanRecord) {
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
        let child_pos = current.children.iter().position(|child| match segment {
            PathSegment::Field(name) => child.response_name.as_deref() == Some(name.as_str()),
            PathSegment::Index(i) => child.index == Some(*i),
        });

        let pos = match child_pos {
            Some(existing) => existing,
            None => {
                let node = match segment {
                    PathSegment::Field(name) => ProtoNode {
                        response_name: Some(name.clone()),
                        ..ProtoNode::default()
                    },
                    PathSegment::Index(i) => ProtoNode {
                        index: Some(*i),
                        ..ProtoNode::default()
                    },
                };
                current.children.push(node);
                current.children.len() - 1
            }
        };

        current = &mut current.children[pos];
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
                current.errors.push(err.clone());
            }
        }
    }
}

fn encode_timestamp(seconds: i64, nanos: i32) -> Vec<u8> {
    let mut out = Vec::new();
    if seconds != 0 {
        write_varint_field(&mut out, 1, seconds as u64);
    }
    if nanos != 0 {
        write_varint_field(&mut out, 2, nanos as u64);
    }
    out
}

fn encode_node(node: &ProtoNode) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(name) = &node.response_name {
        write_len_delimited(&mut out, 1, name.as_bytes());
    }
    if let Some(index) = node.index {
        write_varint_field(&mut out, 2, u64::from(index));
    }
    if let Some(ty) = &node.field_type {
        write_len_delimited(&mut out, 3, ty.as_bytes());
    }
    if node.start_time != 0 {
        write_varint_field(&mut out, 8, node.start_time);
    }
    if node.end_time != 0 {
        write_varint_field(&mut out, 9, node.end_time);
    }
    for err in &node.errors {
        let mut err_buf = Vec::new();
        write_len_delimited(&mut err_buf, 1, err.as_bytes());
        write_len_delimited(&mut out, 11, &err_buf);
    }
    for child in &node.children {
        let child_bytes = encode_node(child);
        write_len_delimited(&mut out, 12, &child_bytes);
    }
    if let Some(parent) = &node.parent_type {
        write_len_delimited(&mut out, 13, parent.as_bytes());
    }
    if let Some(orig) = &node.original_field_name {
        write_len_delimited(&mut out, 14, orig.as_bytes());
    }
    out
}

fn write_varint(buf: &mut Vec<u8>, mut val: u64) {
    loop {
        let byte = (val & 0x7f) as u8;
        val >>= 7;
        if val == 0 {
            buf.push(byte);
            break;
        }
        buf.push(byte | 0x80);
    }
}

fn write_varint_field(buf: &mut Vec<u8>, field_number: u32, val: u64) {
    write_varint(buf, u64::from(field_number << 3));
    write_varint(buf, val);
}

fn write_len_delimited(buf: &mut Vec<u8>, field_number: u32, payload: &[u8]) {
    write_varint(buf, u64::from((field_number << 3) | 2));
    write_varint(buf, payload.len() as u64);
    buf.extend_from_slice(payload);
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
    let bytes = base64_decode(encoded).ok_or_else(|| {
        LighthouseError::Execution("Invalid base64 payload in `extensions.ftv1`.".to_owned())
    })?;
    let mut trace = DecodedFtv1Trace::default();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let (tag, next) = read_varint(&bytes, cursor)?;
        cursor = next;
        let field_number = (tag >> 3) as u32;
        let wire_type = (tag & 0x07) as u8;
        match (field_number, wire_type) {
            (3, 2) => {
                let (slice, next) = read_len_delimited(&bytes, cursor)?;
                cursor = next;
                trace.end_time = decode_timestamp(slice)?;
            }
            (4, 2) => {
                let (slice, next) = read_len_delimited(&bytes, cursor)?;
                cursor = next;
                trace.start_time = decode_timestamp(slice)?;
            }
            (11, 0) => {
                let (val, next) = read_varint(&bytes, cursor)?;
                cursor = next;
                trace.duration_ns = val;
            }
            (14, 2) => {
                let (slice, next) = read_len_delimited(&bytes, cursor)?;
                cursor = next;
                trace.root = decode_node(slice)?;
            }
            (_, wt) => {
                cursor = skip_wire_field(&bytes, cursor, wt)?;
                *trace.extra_fields.entry(field_number).or_insert(0) += 1;
            }
        }
    }
    Ok(trace)
}

fn decode_timestamp(bytes: &[u8]) -> Result<(i64, i32)> {
    let mut secs = 0i64;
    let mut nanos = 0i32;
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let (tag, next) = read_varint(bytes, cursor)?;
        cursor = next;
        let field_number = (tag >> 3) as u32;
        let wire_type = (tag & 0x07) as u8;
        match (field_number, wire_type) {
            (1, 0) => {
                let (v, next) = read_varint(bytes, cursor)?;
                cursor = next;
                secs = v as i64;
            }
            (2, 0) => {
                let (v, next) = read_varint(bytes, cursor)?;
                cursor = next;
                nanos = v as i32;
            }
            (_, wt) => {
                cursor = skip_wire_field(bytes, cursor, wt)?;
            }
        }
    }
    Ok((secs, nanos))
}

fn decode_node(bytes: &[u8]) -> Result<DecodedFtv1Node> {
    let mut node = DecodedFtv1Node::default();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let (tag, next) = read_varint(bytes, cursor)?;
        cursor = next;
        let field_number = (tag >> 3) as u32;
        let wire_type = (tag & 0x07) as u8;
        match (field_number, wire_type) {
            (1, 2) => {
                let (slice, next) = read_len_delimited(bytes, cursor)?;
                cursor = next;
                node.response_name = Some(decode_utf8(slice)?);
            }
            (2, 0) => {
                let (v, next) = read_varint(bytes, cursor)?;
                cursor = next;
                node.index = u32::try_from(v).ok();
            }
            (3, 2) => {
                let (slice, next) = read_len_delimited(bytes, cursor)?;
                cursor = next;
                node.field_type = Some(decode_utf8(slice)?);
            }
            (8, 0) => {
                let (v, next) = read_varint(bytes, cursor)?;
                cursor = next;
                node.start_time = v;
            }
            (9, 0) => {
                let (v, next) = read_varint(bytes, cursor)?;
                cursor = next;
                node.end_time = v;
            }
            (11, 2) => {
                let (slice, next) = read_len_delimited(bytes, cursor)?;
                cursor = next;
                node.errors.push(decode_error_message(slice)?);
            }
            (12, 2) => {
                let (slice, next) = read_len_delimited(bytes, cursor)?;
                cursor = next;
                node.children.push(decode_node(slice)?);
            }
            (13, 2) => {
                let (slice, next) = read_len_delimited(bytes, cursor)?;
                cursor = next;
                node.parent_type = Some(decode_utf8(slice)?);
            }
            (14, 2) => {
                let (slice, next) = read_len_delimited(bytes, cursor)?;
                cursor = next;
                node.original_field_name = Some(decode_utf8(slice)?);
            }
            (_, wt) => {
                cursor = skip_wire_field(bytes, cursor, wt)?;
            }
        }
    }
    Ok(node)
}

fn decode_error_message(bytes: &[u8]) -> Result<String> {
    let mut cursor = 0usize;
    let mut message = String::new();
    while cursor < bytes.len() {
        let (tag, next) = read_varint(bytes, cursor)?;
        cursor = next;
        let field_number = (tag >> 3) as u32;
        let wire_type = (tag & 0x07) as u8;
        if field_number == 1 && wire_type == 2 {
            let (slice, next) = read_len_delimited(bytes, cursor)?;
            cursor = next;
            message = decode_utf8(slice)?;
        } else {
            cursor = skip_wire_field(bytes, cursor, wire_type)?;
        }
    }
    Ok(message)
}

fn decode_utf8(slice: &[u8]) -> Result<String> {
    std::str::from_utf8(slice)
        .map(str::to_owned)
        .map_err(|_| LighthouseError::Execution("Invalid UTF-8 in `ftv1` protobuf string.".to_owned()))
}

fn read_varint(bytes: &[u8], mut cursor: usize) -> Result<(u64, usize)> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        if cursor >= bytes.len() || shift >= 64 {
            return Err(LighthouseError::Execution(
                "Truncated or malformed varint in `ftv1` protobuf.".to_owned(),
            ));
        }
        let byte = bytes[cursor];
        cursor += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Ok((result, cursor));
        }
        shift += 7;
    }
}

fn read_len_delimited(bytes: &[u8], cursor: usize) -> Result<(&[u8], usize)> {
    let (len, start) = read_varint(bytes, cursor)?;
    let len = usize::try_from(len).map_err(|_| {
        LighthouseError::Execution("Protobuf length overflows usize in `ftv1`.".to_owned())
    })?;
    let end = start.checked_add(len).ok_or_else(|| {
        LighthouseError::Execution("Protobuf length overflow in `ftv1`.".to_owned())
    })?;
    if end > bytes.len() {
        return Err(LighthouseError::Execution(
            "Truncated length-delimited field in `ftv1` protobuf.".to_owned(),
        ));
    }
    Ok((&bytes[start..end], end))
}

fn skip_wire_field(bytes: &[u8], cursor: usize, wire_type: u8) -> Result<usize> {
    match wire_type {
        0 => Ok(read_varint(bytes, cursor)?.1),
        1 => cursor
            .checked_add(8)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| LighthouseError::Execution("Truncated 64-bit field in `ftv1`.".to_owned())),
        2 => Ok(read_len_delimited(bytes, cursor)?.1),
        5 => cursor
            .checked_add(4)
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| LighthouseError::Execution("Truncated 32-bit field in `ftv1`.".to_owned())),
        other => Err(LighthouseError::Execution(format!(
            "Unsupported protobuf wire type `{other}` in `ftv1`."
        ))),
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };

        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Some(Vec::new());
    }
    let mut vals = Vec::with_capacity(trimmed.len());
    let mut padding = 0usize;
    for byte in trimmed.bytes() {
        if byte == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return None;
        }
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        vals.push(val);
    }
    if padding > 2 || vals.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i + 3 < vals.len() {
        let (a, b, c, d) = (vals[i], vals[i + 1], vals[i + 2], vals[i + 3]);
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        out.push((c << 6) | d);
        i += 4;
    }
    match vals.len() - i {
        0 => {}
        2 => out.push((vals[i] << 2) | (vals[i + 1] >> 4)),
        3 => {
            out.push((vals[i] << 2) | (vals[i + 1] >> 4));
            out.push((vals[i + 1] << 4) | (vals[i + 2] >> 2));
        }
        _ => return None,
    }
    Some(out)
}
