//! Relay connection [`Cursor`] encoding/decoding using standard RFC 4648 base64
//! (`#![forbid(unsafe_code)]`, byte-compatible with `nuwave/lighthouse`).

use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};

const B64_ENCODE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const KEYSET_PREFIX: &str = "ks1:";

/// Relay opaque cursor encoding either a 0-based item offset (matching `nuwave/lighthouse`'s
/// `Cursor`) or an opt-in keyset tuple (`ks1:[v0, ..., pk]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cursor;

impl Cursor {
    /// Encodes a 0-based `offset` into an RFC 4648 base64 cursor string.
    #[must_use]
    pub fn encode(offset: usize) -> String {
        base64_encode(offset.to_string().as_bytes())
    }

    /// Decodes a base64 offset cursor string back into its 0-based `offset`.
    pub fn decode(cursor: &str) -> Result<usize> {
        let bytes = base64_decode(cursor).ok_or_else(|| {
            MeridiasBeaconError::Execution(format!("Invalid pagination cursor `{cursor}`."))
        })?;
        let text = String::from_utf8(bytes).map_err(|_| {
            MeridiasBeaconError::Execution(format!("Invalid UTF-8 pagination cursor `{cursor}`."))
        })?;
        let trimmed = text.strip_prefix("beacon:cursor:").unwrap_or(&text);
        trimmed.parse::<usize>().map_err(|_| {
            MeridiasBeaconError::Execution(format!(
                "Invalid offset in pagination cursor `{cursor}`."
            ))
        })
    }

    /// Encodes a keyset sort-column tuple (`[order_val_0, ..., pk]`) into an opaque base64 cursor.
    pub fn encode_keyset(values: &[JsonValue]) -> Result<String> {
        let json = serde_json::to_string(values)?;
        let mut payload = String::with_capacity(KEYSET_PREFIX.len() + json.len());
        payload.push_str(KEYSET_PREFIX);
        payload.push_str(&json);
        Ok(base64_encode(payload.as_bytes()))
    }

    /// Decodes a keyset cursor (`ks1:[...]`) back into its sort-column values.
    pub fn decode_keyset(cursor: &str) -> Result<Vec<JsonValue>> {
        let bytes = base64_decode(cursor).ok_or_else(|| {
            MeridiasBeaconError::Execution(format!("Invalid keyset pagination cursor `{cursor}`."))
        })?;
        let text = String::from_utf8(bytes).map_err(|_| {
            MeridiasBeaconError::Execution(format!(
                "Invalid UTF-8 keyset pagination cursor `{cursor}`."
            ))
        })?;
        let raw_json = text.strip_prefix(KEYSET_PREFIX).ok_or_else(|| {
            MeridiasBeaconError::Execution(format!(
                "Expected a keyset pagination cursor (`ks1:...`), got `{cursor}`."
            ))
        })?;
        serde_json::from_str::<Vec<JsonValue>>(raw_json).map_err(|_| {
            MeridiasBeaconError::Execution(format!(
                "Malformed keyset tuple in pagination cursor `{cursor}`."
            ))
        })
    }

    /// Returns `true` when `cursor` decodes to a keyset cursor (`ks1:...`).
    #[must_use]
    pub fn is_keyset(cursor: &str) -> bool {
        base64_decode(cursor)
            .and_then(|b| String::from_utf8(b).ok())
            .is_some_and(|s| s.starts_with(KEYSET_PREFIX))
    }
}

fn base64_encode(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(B64_ENCODE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_ENCODE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_ENCODE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_ENCODE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }

    let bytes = trimmed.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }

    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }

    let mut out = Vec::with_capacity(chunks.len() * 3);
    for chunk in chunks {
        let v0 = decode_b64_byte(chunk[0])?;
        let v1 = decode_b64_byte(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if pad2 && !pad3 {
            return None;
        }
        let v2 = if pad2 { 0 } else { decode_b64_byte(chunk[2])? };
        let v3 = if pad3 { 0 } else { decode_b64_byte(chunk[3])? };

        let triple = (u32::from(v0) << 18)
            | (u32::from(v1) << 12)
            | (u32::from(v2) << 6)
            | u32::from(v3);

        out.push(((triple >> 16) & 0xFF) as u8);
        if !pad2 {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if !pad3 {
            out.push((triple & 0xFF) as u8);
        }
    }
    Some(out)
}

const fn decode_b64_byte(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}
