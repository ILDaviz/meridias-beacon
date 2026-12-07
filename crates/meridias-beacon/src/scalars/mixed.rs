//! Built-in `Mixed` GraphQL scalar allowing arbitrary JSON values
//! (used by `@whereConditions` `value: Mixed`).

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::ResolvedValue;
use crate::scalars::GraphQLScalar;

/// Built-in `Mixed` scalar passing through any valid GraphQL / JSON value
/// (strings, numbers, booleans, arrays, objects, or `null`).
///
/// Mirrors `MLL\GraphQLScalars\Mixed` used by `nuwave/lighthouse`'s `@whereConditions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MixedScalar;

impl GraphQLScalar for MixedScalar {
    fn name(&self) -> &str {
        "Mixed"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        resolved_to_json(value)
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        Ok(value.clone())
    }
}

fn resolved_to_json(value: &ResolvedValue) -> Result<JsonValue> {
    match value {
        ResolvedValue::Null => Ok(JsonValue::Null),
        ResolvedValue::Scalar(v) => Ok(v.clone()),
        ResolvedValue::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(resolved_to_json(item)?);
            }
            Ok(JsonValue::Array(out))
        }
        ResolvedValue::Map(entries) => {
            let mut map = JsonMap::with_capacity(entries.len());
            for (k, v) in entries {
                map.insert(k.clone(), resolved_to_json(v)?);
            }
            Ok(JsonValue::Object(map))
        }
        ResolvedValue::Object(obj) => Err(MeridiasBeaconError::Execution(format!(
            "Cannot serialize typed GraphQLObject `{}` directly as Mixed scalar.",
            obj.type_name()
        ))),
    }
}
