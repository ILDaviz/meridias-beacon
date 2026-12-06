//! Relay Global Object Identification (`GlobalId`, `Base64GlobalId`, `@globalId`, `@node`, `NodeRegistry`).

pub mod directives;
pub mod node;

use std::fmt;

use crate::error::{LighthouseError, Result};

pub use directives::{
    GLOBAL_ID_DIRECTIVE_SDL, GlobalIdDecodeMode, GlobalIdDirective, NODE_DIRECTIVE_SDL,
    NodeDirective,
};
pub use node::{BoxNodeFuture, NodeManipulator, NodeRegistry, NodeResolverFn};

/// Contract for encoding and decoding Relay-style opaque global identifiers (`Type:id`).
///
/// Mirrors `Nuwave\Lighthouse\GlobalId\GlobalId`.
pub trait GlobalId: Send + Sync + fmt::Debug {
    /// Encodes a GraphQL type name and local identifier into an opaque global ID string.
    fn encode(&self, type_name: &str, id: &str) -> String;

    /// Decodes an opaque global ID string back into `(type_name, id)`.
    fn decode(&self, global_id: &str) -> Result<(String, String)>;

    /// Decodes only the GraphQL type name from an opaque global ID string.
    fn decode_type(&self, global_id: &str) -> Result<String> {
        self.decode(global_id).map(|(ty, _)| ty)
    }

    /// Decodes only the local identifier from an opaque global ID string.
    fn decode_id(&self, global_id: &str) -> Result<String> {
        self.decode(global_id).map(|(_, id)| id)
    }
}

/// Default RFC 4648 base64 [`GlobalId`] encoder/decoder using the standard Relay `"Type:id"` format.
///
/// Mirrors `Nuwave\Lighthouse\GlobalId\Base64GlobalId`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Base64GlobalId;

impl Base64GlobalId {
    /// Creates a new [`Base64GlobalId`] codec.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Decodes `global_id` and verifies that its embedded GraphQL type matches `expected_type`.
    pub fn decode_for_type(&self, global_id: &str, expected_type: &str) -> Result<String> {
        let (ty, id) = self.decode(global_id)?;
        if ty != expected_type {
            return Err(LighthouseError::Execution(format!(
                "Global ID `{global_id}` has type `{ty}`, expected `{expected_type}`."
            )));
        }
        Ok(id)
    }
}

impl GlobalId for Base64GlobalId {
    fn encode(&self, type_name: &str, id: &str) -> String {
        let raw = format!("{type_name}:{id}");
        encode_base64(raw.as_bytes())
    }

    fn decode(&self, global_id: &str) -> Result<(String, String)> {
        let bytes = decode_base64(global_id).ok_or_else(|| {
            LighthouseError::Execution(format!("Invalid base64 global ID `{global_id}`."))
        })?;
        let decoded = String::from_utf8(bytes).map_err(|_| {
            LighthouseError::Execution(format!("Invalid UTF-8 in global ID `{global_id}`."))
        })?;
        let Some((ty, id)) = decoded.split_once(':') else {
            return Err(LighthouseError::Execution(format!(
                "Invalid global ID `{global_id}`: expected `Type:id`."
            )));
        };
        if ty.is_empty() || id.is_empty() {
            return Err(LighthouseError::Execution(format!(
                "Invalid global ID `{global_id}`: type name and id must be non-empty."
            )));
        }
        Ok((ty.to_owned(), id.to_owned()))
    }
}

/// Encodes raw bytes using standard RFC 4648 base64 with `=` padding.
#[must_use]
pub fn encode_base64(input: &[u8]) -> String {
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

/// Decodes RFC 4648 base64 (standard or URL-safe, padded or unpadded).
#[must_use]
pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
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
        let a = vals[i];
        let b = vals[i + 1];
        let c = vals[i + 2];
        let d = vals[i + 3];
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        out.push((c << 6) | d);
        i += 4;
    }
    match vals.len() - i {
        0 => {}
        2 => {
            let a = vals[i];
            let b = vals[i + 1];
            out.push((a << 2) | (b >> 4));
        }
        3 => {
            let a = vals[i];
            let b = vals[i + 1];
            let c = vals[i + 2];
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        }
        _ => return None,
    }
    Some(out)
}
