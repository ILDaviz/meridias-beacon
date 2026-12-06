//! Deterministic cache key and tag generation for GraphQL field caching (`@cache` / `@clearCache`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::Value as JsonValue;

use crate::execution::ResolveInfo;

const DEFAULT_KEY_PREFIX: &str = "lighthouse:cache";

/// Input parameters for [`CacheKeyAndTags::key`].
#[derive(Debug, Clone, Copy)]
pub struct CacheKeyParams<'a> {
    /// Authenticated user identifier used to isolate private entries (`None` for guests).
    pub user_id: Option<&'a str>,
    /// Whether the cached field is scoped per-user (`@cache(private: true)`).
    pub is_private: bool,
    /// GraphQL parent type name (e.g. `"Query"` or `"Post"`).
    pub parent_type: &'a str,
    /// Optional parent instance identifier resolved via `@cacheKey`.
    pub parent_id: Option<&'a str>,
    /// GraphQL field name being cached.
    pub field_name: &'a str,
    /// Canonicalized coerced arguments map for the field.
    pub args: &'a BTreeMap<String, JsonValue>,
    /// Optional deterministic fingerprint of requested child selections.
    pub selection_fingerprint: Option<&'a str>,
}

/// Contract for generating deterministic cache keys and invalidation tags for
/// cached GraphQL field resolutions.
///
/// Custom implementations can be registered on
/// `LighthouseServiceProvider::with_cache_key_generator(...)`.
pub trait CacheKeyAndTags: Send + Sync + fmt::Debug {
    /// Generates a deterministic cache key incorporating scope (`private:<user_id>` vs `"public"`),
    /// parent type, optional parent ID (`@cacheKey`), field name, canonical arguments, and
    /// selection-set fingerprint.
    fn key(&self, params: &CacheKeyParams<'_>) -> String;

    /// Generates the cache tag identifying a parent type (or specific parent instance when
    /// `parent_id` is `Some`).
    fn parent_tag(&self, parent_type: &str, parent_id: Option<&str>) -> String;

    /// Generates the cache tag identifying a specific field on a parent type (or instance).
    fn field_tag(&self, parent_type: &str, parent_id: Option<&str>, field_name: &str) -> String;

    /// Generates the full list of invalidation tags attached to a cached field entry.
    fn tags(&self, parent_type: &str, parent_id: Option<&str>, field_name: &str) -> Vec<String> {
        let mut tags = Vec::new();
        tags.push(self.parent_tag(parent_type, parent_id));
        tags.push(self.field_tag(parent_type, parent_id, field_name));
        if parent_id.is_some() {
            // Also attach type-level and type+field-level tags so `@clearCache(type: "Post")`
            // or `@clearCache(type: "Post", field: "comments")` without `idSource` can
            // deterministically invalidate all instances of that type/field.
            tags.push(self.parent_tag(parent_type, None));
            tags.push(self.field_tag(parent_type, None, field_name));
        }
        tags
    }
}

/// Default [`CacheKeyAndTags`] implementation producing collision-free, deterministic
/// keys and hierarchical invalidation tags.
///
/// Key format:
/// `<prefix>:<scope>:<parent_type>:<parent_id>:<field_name>:<args_hash>:<selection_hash>`
///
/// where `<scope>` is `"public"` when `is_private == false`, `"private:user:<user_id>"`
/// when `is_private == true` and an authenticated `user_id` is present, or
/// `"private:guest"` when `is_private == true` and no user is authenticated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKeyAndTagsGenerator {
    prefix: String,
}

impl Default for CacheKeyAndTagsGenerator {
    fn default() -> Self {
        Self::new()
    }
}

impl CacheKeyAndTagsGenerator {
    /// Creates a [`CacheKeyAndTagsGenerator`] with the default `"lighthouse:cache"` prefix.
    #[must_use]
    pub fn new() -> Self {
        Self {
            prefix: DEFAULT_KEY_PREFIX.to_owned(),
        }
    }

    /// Creates a [`CacheKeyAndTagsGenerator`] using a custom key/tag prefix.
    #[must_use]
    pub fn with_prefix(prefix: impl Into<String>) -> Self {
        let trimmed = prefix.into();
        Self {
            prefix: if trimmed.is_empty() {
                DEFAULT_KEY_PREFIX.to_owned()
            } else {
                trimmed
            },
        }
    }

    /// Returns the configured key/tag prefix.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Computes a deterministic fingerprint string from requested child selection fields.
    #[must_use]
    pub fn selection_fingerprint(selection_fields: &[String]) -> String {
        if selection_fields.is_empty() {
            return String::new();
        }
        let sorted: BTreeSet<&str> = selection_fields.iter().map(String::as_str).collect();
        sorted.into_iter().collect::<Vec<_>>().join(",")
    }

    /// Serializes coerced field arguments into a canonical, key-order-independent string.
    #[must_use]
    pub fn canonicalize_args(args: &BTreeMap<String, JsonValue>) -> String {
        if args.is_empty() {
            return "{}".to_owned();
        }
        let mut out = String::from("{");
        for (idx, (k, v)) in args.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\"")));
            out.push(':');
            write_canonical_json(v, &mut out);
        }
        out.push('}');
        out
    }

    /// Convenience helper building a cache key directly from an execution [`ResolveInfo`].
    #[must_use]
    pub fn key_from_resolve_info(
        &self,
        is_private: bool,
        parent_id: Option<&str>,
        info: &ResolveInfo,
    ) -> String {
        let sel = Self::selection_fingerprint(&info.selection_fields);
        let sel_opt = (!sel.is_empty()).then_some(sel.as_str());
        self.key(&CacheKeyParams {
            user_id: info.context.user_id(),
            is_private,
            parent_type: &info.parent_type,
            parent_id,
            field_name: &info.field_name,
            args: &info.args,
            selection_fingerprint: sel_opt,
        })
    }
}

impl CacheKeyAndTags for CacheKeyAndTagsGenerator {
    fn key(&self, params: &CacheKeyParams<'_>) -> String {
        let scope_segment = if params.is_private {
            match params.user_id.filter(|id| !id.is_empty()) {
                Some(uid) => format!("private:user:{}", encode_segment(uid)),
                None => "private:guest".to_owned(),
            }
        } else {
            "public".to_owned()
        };

        let parent_id_segment = match params.parent_id.filter(|id| !id.is_empty()) {
            Some(id) => format!("id:{}", encode_segment(id)),
            None => "none".to_owned(),
        };

        let canonical_args = Self::canonicalize_args(params.args);
        let args_hash = fnv1a_128_hex(canonical_args.as_bytes());

        let selection_hash = match params.selection_fingerprint.filter(|s| !s.is_empty()) {
            Some(sel) => fnv1a_128_hex(sel.as_bytes()),
            None => "none".to_owned(),
        };

        format!(
            "{}:{}:{}:{}:{}:{}:{}",
            self.prefix,
            scope_segment,
            encode_segment(params.parent_type),
            parent_id_segment,
            encode_segment(params.field_name),
            args_hash,
            selection_hash,
        )
    }

    fn parent_tag(&self, parent_type: &str, parent_id: Option<&str>) -> String {
        match parent_id.filter(|id| !id.is_empty()) {
            Some(id) => format!(
                "{}:tag:{}:{}",
                self.prefix,
                encode_segment(parent_type),
                encode_segment(id)
            ),
            None => format!("{}:tag:{}", self.prefix, encode_segment(parent_type)),
        }
    }

    fn field_tag(&self, parent_type: &str, parent_id: Option<&str>, field_name: &str) -> String {
        match parent_id.filter(|id| !id.is_empty()) {
            Some(id) => format!(
                "{}:tag:{}:{}:{}",
                self.prefix,
                encode_segment(parent_type),
                encode_segment(id),
                encode_segment(field_name),
            ),
            None => format!(
                "{}:tag:{}:{}",
                self.prefix,
                encode_segment(parent_type),
                encode_segment(field_name),
            ),
        }
    }
}

fn write_canonical_json(value: &JsonValue, out: &mut String) {
    match value {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        JsonValue::Number(n) => out.push_str(&n.to_string()),
        JsonValue::String(s) => {
            out.push_str(&serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\"")));
        }
        JsonValue::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        JsonValue::Object(map) => {
            let sorted: BTreeMap<&str, &JsonValue> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            out.push('{');
            for (idx, (k, v)) in sorted.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| format!("\"{k}\"")));
                out.push(':');
                write_canonical_json(v, out);
            }
            out.push('}');
        }
    }
}

fn encode_segment(raw: &str) -> String {
    if raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
    {
        raw.to_owned()
    } else {
        format!("h_{}", fnv1a_128_hex(raw.as_bytes()))
    }
}

pub(crate) fn fnv1a_128_hex(bytes: &[u8]) -> String {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

    let mut hash = OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:032x}")
}
