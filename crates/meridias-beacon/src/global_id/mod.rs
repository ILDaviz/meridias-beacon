//! Relay Global Object Identification (`GlobalId`, `Base64GlobalId`, `@globalId`, `@node`, `NodeRegistry`).

pub mod directives;
pub mod node;

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

use crate::error::{MeridiasBeaconError, Result};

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
///
/// ```
/// use meridias_beacon::global_id::{Base64GlobalId, GlobalId};
///
/// let codec = Base64GlobalId::new();
/// let encoded = codec.encode("User", "42");
/// assert_eq!(codec.decode(&encoded).unwrap(), ("User".to_owned(), "42".to_owned()));
/// assert_eq!(codec.decode_for_type(&encoded, "User").unwrap(), "42");
/// ```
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
            return Err(MeridiasBeaconError::Execution(format!(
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
            MeridiasBeaconError::Execution(format!("Invalid base64 global ID `{global_id}`."))
        })?;
        let decoded = String::from_utf8(bytes).map_err(|_| {
            MeridiasBeaconError::Execution(format!("Invalid UTF-8 in global ID `{global_id}`."))
        })?;
        let Some((ty, id)) = decoded.split_once(':') else {
            return Err(MeridiasBeaconError::Execution(format!(
                "Invalid global ID `{global_id}`: expected `Type:id`."
            )));
        };
        if ty.is_empty() || id.is_empty() {
            return Err(MeridiasBeaconError::Execution(format!(
                "Invalid global ID `{global_id}`: type name and id must be non-empty."
            )));
        }
        Ok((ty.to_owned(), id.to_owned()))
    }
}

/// Encodes raw bytes using standard RFC 4648 base64 with `=` padding.
#[must_use]
pub fn encode_base64(input: &[u8]) -> String {
    STANDARD.encode(input)
}

/// Decodes RFC 4648 base64 (standard or URL-safe, padded or unpadded).
#[must_use]
pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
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
    use super::*;

    #[test]
    fn base64_codec_handles_standard_and_urlsafe_padded_and_unpadded() {
        let raw = b"User:42\xfb\xff";
        let std_enc = encode_base64(raw);
        assert_eq!(decode_base64(&std_enc).as_deref(), Some(raw.as_slice()));
        let unpadded = std_enc.trim_end_matches('=');
        assert_eq!(decode_base64(unpadded).as_deref(), Some(raw.as_slice()));
        let url_safe = unpadded.replace('+', "-").replace('/', "_");
        assert_eq!(decode_base64(&url_safe).as_deref(), Some(raw.as_slice()));
        assert_eq!(decode_base64("   "), None);
    }
}
