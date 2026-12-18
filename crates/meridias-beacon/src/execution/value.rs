//! Hybrid execution values (`ResolvedValue`), typed object trait (`GraphQLObject`),
//! and unified sync/async [`Resolved`] wrapper.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value as JsonValue;

use crate::error::Result;

/// A typed Rust object (such as a `#[meridias_beacon::model]`) flowing directly through
/// the GraphQL execution tree without intermediate JSON serialization.
///
/// Field lookups use **strict exact name matching** against Rust field names;
/// mapping `camelCase` SDL fields to `snake_case` Rust fields requires `@rename`.
pub trait GraphQLObject: Any + Send + Sync + fmt::Debug {
    /// Returns the GraphQL / Rust type name for this object (e.g. `"Post"`).
    fn type_name(&self) -> &str;

    /// Resolves a field by its exact Rust attribute/field name.
    ///
    /// Returns:
    /// - `Ok(Some(value))` when the field exists on the Rust type (including `ResolvedValue::Null`
    ///   for `Option::None` or SQL `NULL`).
    /// - `Ok(None)` when no field with that exact name exists on the Rust type.
    fn resolve_field(&self, field_name: &str) -> Result<Option<ResolvedValue>>;

    /// Exposes `self` as `&dyn Any` for typed downcasting in relation loaders,
    /// `@method`, and `@canRoot`.
    fn as_any(&self) -> &dyn Any;

    /// Invokes a named method on this object (powers `@method(name: "...")`).
    ///
    /// Returns:
    /// - `Ok(Some(value))` when the method exists and produced a value.
    /// - `Ok(None)` when no method with that exact name exists (the default).
    ///
    /// The default implementation returns `Ok(None)`, so existing `GraphQLObject`
    /// implementations keep compiling unchanged.
    fn call_method(
        &self,
        method_name: &str,
        args: &super::arguments::ArgumentSet,
        ctx: &dyn super::context::GraphQLContext,
    ) -> Result<Option<ResolvedValue>> {
        let _ = (method_name, args, ctx);
        Ok(None)
    }
}

/// Hybrid value flowing between parent and child GraphQL resolvers.
///
/// Mirrors the architecture decision to keep typed `#[model]` structs as
/// `Arc<dyn GraphQLObject>` while allowing scalars, lists, and dynamic maps
/// to pass through without allocation overhead.
#[derive(Debug, Clone)]
pub enum ResolvedValue {
    /// GraphQL null value.
    Null,
    /// Scalar JSON value (`Bool`, `Number`, `String`).
    Scalar(JsonValue),
    /// Ordered list of resolved values.
    List(Vec<ResolvedValue>),
    /// Dynamic key-value map (used for inline objects or custom resolver payloads).
    Map(BTreeMap<String, ResolvedValue>),
    /// Typed Rust object (`#[meridias_beacon::model]` or custom struct).
    Object(Arc<dyn GraphQLObject>),
}

impl ResolvedValue {
    /// Returns `true` if this value represents GraphQL `null`.
    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null | Self::Scalar(JsonValue::Null))
    }

    /// Converts a `serde_json::Value` recursively into a `ResolvedValue`.
    #[must_use]
    pub fn from_json(value: JsonValue) -> Self {
        match value {
            JsonValue::Null => Self::Null,
            JsonValue::Bool(_) | JsonValue::Number(_) | JsonValue::String(_) => {
                Self::Scalar(value)
            }
            JsonValue::Array(items) => {
                Self::List(items.into_iter().map(Self::from_json).collect())
            }
            JsonValue::Object(map) => Self::Map(
                map.into_iter()
                    .map(|(k, v)| (k, Self::from_json(v)))
                    .collect(),
            ),
        }
    }

    /// Converts scalar/list/map values directly to `serde_json::Value` when no
    /// sub-selection set applies (e.g. scalar/enum leaves).
    #[must_use]
    pub fn into_scalar_json(&self) -> JsonValue {
        match self {
            Self::Null => JsonValue::Null,
            Self::Scalar(v) => v.clone(),
            Self::List(items) => {
                JsonValue::Array(items.iter().map(Self::into_scalar_json).collect())
            }
            Self::Map(map) => JsonValue::Object(
                map.iter()
                    .map(|(k, v)| (k.clone(), v.into_scalar_json()))
                    .collect(),
            ),
            Self::Object(obj) => JsonValue::String(format!("<{}>", obj.type_name())),
        }
    }

    /// Consumes `self` and converts scalar/list/map values to `serde_json::Value`
    /// without cloning inner `JsonValue` strings or numbers.
    #[must_use]
    pub fn into_scalar_json_owned(self) -> JsonValue {
        match self {
            Self::Null => JsonValue::Null,
            Self::Scalar(v) => v,
            Self::List(items) => {
                JsonValue::Array(items.into_iter().map(Self::into_scalar_json_owned).collect())
            }
            Self::Map(map) => JsonValue::Object(
                map.into_iter()
                    .map(|(k, v)| (k, v.into_scalar_json_owned()))
                    .collect(),
            ),
            Self::Object(obj) => JsonValue::String(format!("<{}>", obj.type_name())),
        }
    }
}

impl From<JsonValue> for ResolvedValue {
    fn from(value: JsonValue) -> Self {
        Self::from_json(value)
    }
}

impl From<bool> for ResolvedValue {
    fn from(value: bool) -> Self {
        Self::Scalar(JsonValue::Bool(value))
    }
}

impl From<i64> for ResolvedValue {
    fn from(value: i64) -> Self {
        Self::Scalar(JsonValue::from(value))
    }
}

impl From<u64> for ResolvedValue {
    fn from(value: u64) -> Self {
        Self::Scalar(JsonValue::from(value))
    }
}

impl From<f64> for ResolvedValue {
    fn from(value: f64) -> Self {
        JsonValue::from(value)
            .as_f64()
            .map_or(Self::Null, |n| Self::Scalar(JsonValue::from(n)))
    }
}

impl From<String> for ResolvedValue {
    fn from(value: String) -> Self {
        Self::Scalar(JsonValue::String(value))
    }
}

impl From<&str> for ResolvedValue {
    fn from(value: &str) -> Self {
        Self::Scalar(JsonValue::String(value.to_owned()))
    }
}

impl<T: Into<ResolvedValue>> From<Option<T>> for ResolvedValue {
    fn from(value: Option<T>) -> Self {
        match value {
            Some(v) => v.into(),
            None => Self::Null,
        }
    }
}

impl<T: GraphQLObject + 'static> From<Arc<T>> for ResolvedValue {
    fn from(value: Arc<T>) -> Self {
        Self::Object(value)
    }
}

/// Unified synchronous or asynchronous field resolution value, mirroring
/// Lighthouse's `Resolved` abstraction (including deferred/batch promises).
pub enum Resolved {
    /// Already-resolved synchronous value or error.
    Sync(Result<ResolvedValue>),
    /// Asynchronous future producing a [`ResolvedValue`] when awaited.
    Async(Pin<Box<dyn Future<Output = Result<ResolvedValue>> + Send>>),
}

impl fmt::Debug for Resolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sync(res) => f.debug_tuple("Resolved::Sync").field(res).finish(),
            Self::Async(_) => f.write_str("Resolved::Async(<future>)"),
        }
    }
}

impl Resolved {
    /// Wraps an already-resolved [`ResolvedValue`].
    #[must_use]
    pub fn value(value: ResolvedValue) -> Self {
        Self::Sync(Ok(value))
    }

    /// Wraps a synchronous `Result<ResolvedValue>`.
    #[must_use]
    pub fn sync(result: Result<ResolvedValue>) -> Self {
        Self::Sync(result)
    }

    /// Wraps an async future producing `Result<ResolvedValue>`.
    #[must_use]
    pub fn async_fut<F>(fut: F) -> Self
    where
        F: Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        Self::Async(Box::pin(fut))
    }

    /// Resolves either synchronous or asynchronous branches uniformly.
    pub async fn resolve(self) -> Result<ResolvedValue> {
        match self {
            Self::Sync(res) => res,
            Self::Async(fut) => fut.await,
        }
    }
}

impl From<ResolvedValue> for Resolved {
    fn from(value: ResolvedValue) -> Self {
        Self::value(value)
    }
}

impl From<Result<ResolvedValue>> for Resolved {
    fn from(result: Result<ResolvedValue>) -> Self {
        Self::sync(result)
    }
}
