//! Operator trait and default [`SQLOperator`] implementation supporting all
//! 14 Lighthouse SQL comparison operators (`EQ` through `IS_NOT_NULL`).

use std::fmt;

#[cfg(feature = "database")]
use laravel::db::{self, Condition, Value as DbValue, col};
#[cfg(feature = "database")]
use serde_json::Value as JsonValue;

#[cfg(feature = "database")]
use crate::error::{MeridiasBeaconError, Result};
#[cfg(feature = "database")]
use crate::orm::json_to_db_value;

/// GraphQL SDL definition for the default `SQLOperator` enum.
pub const SQL_OPERATOR_ENUM_SDL: &str = r#"
"The available SQL operators that are used to filter query results."
enum SQLOperator {
    "Equal operator (`=`)"
    EQ
    "Not equal operator (`!=`)"
    NEQ
    "Greater than operator (`>`)"
    GT
    "Greater than or equal operator (`>=`)"
    GTE
    "Less than operator (`<`)"
    LT
    "Less than or equal operator (`<=`)"
    LTE
    "Simple pattern matching (`LIKE`)"
    LIKE
    "Negation of simple pattern matching (`NOT LIKE`)"
    NOT_LIKE
    "Whether a value is within a set of values (`IN`)"
    IN
    "Whether a value is not within a set of values (`NOT IN`)"
    NOT_IN
    "Whether a value is within a range of values (`BETWEEN`)"
    BETWEEN
    "Whether a value is not within a range of values (`NOT BETWEEN`)"
    NOT_BETWEEN
    "Whether a value is null (`IS NULL`)"
    IS_NULL
    "Whether a value is not null (`IS NOT NULL`)"
    IS_NOT_NULL
}
"#;

/// Contract for dynamic `@whereConditions` comparison operators.
///
/// Mirrors `Nuwave\Lighthouse\WhereConditions\Operator`. Users can implement
/// this trait and register a custom operator via
/// `MeridiasBeaconServiceProvider::register_where_operator(...)` (when
/// `WhereConditionsConfig::allow_custom_operators` is enabled).
pub trait Operator: Send + Sync + fmt::Debug {
    /// Returns the GraphQL SDL `enum ... { ... }` definition for this operator set.
    fn enum_definition(&self) -> &str;

    /// Returns the GraphQL enum type name (defaults to `"SQLOperator"`).
    fn enum_name(&self) -> &str {
        "SQLOperator"
    }

    /// Returns the default operator enum value name when omitted by the client (e.g. `"EQ"`).
    fn default_operator(&self) -> &str;

    /// Returns `true` if `operator` is a valid operator name recognized by this implementation.
    fn is_valid_operator(&self, operator: &str) -> bool;

    /// Builds a [`laravel::db::Condition`] applying `operator` on `column` with optional `value`.
    #[cfg(feature = "database")]
    fn apply_condition(
        &self,
        column: &str,
        operator: &str,
        value: Option<&JsonValue>,
    ) -> Result<Condition>;
}

/// Default Lighthouse SQL operator set supporting all 14 operators:
/// `EQ`, `NEQ`, `GT`, `GTE`, `LT`, `LTE`, `LIKE`, `NOT_LIKE`, `IN`, `NOT_IN`,
/// `BETWEEN`, `NOT_BETWEEN`, `IS_NULL`, `IS_NOT_NULL`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SQLOperator;

impl SQLOperator {
    /// Canonical names of all 14 built-in SQL operators.
    pub const ALL_OPERATORS: &'static [&'static str] = &[
        "EQ",
        "NEQ",
        "GT",
        "GTE",
        "LT",
        "LTE",
        "LIKE",
        "NOT_LIKE",
        "IN",
        "NOT_IN",
        "BETWEEN",
        "NOT_BETWEEN",
        "IS_NULL",
        "IS_NOT_NULL",
    ];
}

impl Operator for SQLOperator {
    fn enum_definition(&self) -> &str {
        SQL_OPERATOR_ENUM_SDL
    }

    fn enum_name(&self) -> &str {
        "SQLOperator"
    }

    fn default_operator(&self) -> &str {
        "EQ"
    }

    fn is_valid_operator(&self, operator: &str) -> bool {
        let upper = operator.trim().to_ascii_uppercase();
        Self::ALL_OPERATORS.contains(&upper.as_str())
    }

    #[cfg(feature = "database")]
    fn apply_condition(
        &self,
        column: &str,
        operator: &str,
        value: Option<&JsonValue>,
    ) -> Result<Condition> {
        let op = operator.trim().to_ascii_uppercase();
        match op.as_str() {
            "EQ" => match value {
                None | Some(JsonValue::Null) => Ok(col(column).is_null()),
                Some(v) => Ok(col(column).eq(json_to_db_value(v))),
            },
            "NEQ" => match value {
                None | Some(JsonValue::Null) => Ok(col(column).is_not_null()),
                Some(v) => Ok(col(column).ne(json_to_db_value(v))),
            },
            "GT" => {
                let v = require_non_null_value(column, "GT", value)?;
                Ok(col(column).gt(json_to_db_value(v)))
            }
            "GTE" => {
                let v = require_non_null_value(column, "GTE", value)?;
                Ok(col(column).ge(json_to_db_value(v)))
            }
            "LT" => {
                let v = require_non_null_value(column, "LT", value)?;
                Ok(col(column).lt(json_to_db_value(v)))
            }
            "LTE" => {
                let v = require_non_null_value(column, "LTE", value)?;
                Ok(col(column).le(json_to_db_value(v)))
            }
            "LIKE" => {
                let pattern = require_string_value(column, "LIKE", value)?;
                Ok(col(column).like(pattern))
            }
            "NOT_LIKE" => {
                let pattern = require_string_value(column, "NOT_LIKE", value)?;
                Ok(!col(column).like(pattern))
            }
            "IN" => {
                let items = require_array_value(column, "IN", value)?;
                if items.is_empty() {
                    Ok(db::any(std::iter::empty::<Condition>()))
                } else {
                    let db_vals: Vec<DbValue<'static>> =
                        items.iter().map(json_to_db_value).collect();
                    Ok(col(column).is_in(db_vals))
                }
            }
            "NOT_IN" => {
                let items = require_array_value(column, "NOT_IN", value)?;
                if items.is_empty() {
                    Ok(db::all(std::iter::empty::<Condition>()))
                } else {
                    let db_vals: Vec<DbValue<'static>> =
                        items.iter().map(json_to_db_value).collect();
                    Ok(col(column).is_not_in(db_vals))
                }
            }
            "BETWEEN" => {
                let (from, to) = require_between_bounds(column, "BETWEEN", value)?;
                Ok(col(column).between(json_to_db_value(from), json_to_db_value(to)))
            }
            "NOT_BETWEEN" => {
                let (from, to) = require_between_bounds(column, "NOT_BETWEEN", value)?;
                Ok(!col(column).between(json_to_db_value(from), json_to_db_value(to)))
            }
            "IS_NULL" => Ok(col(column).is_null()),
            "IS_NOT_NULL" => Ok(col(column).is_not_null()),
            other => Err(MeridiasBeaconError::validation(
                "Invalid SQL operator in @whereConditions.",
                [(
                    "operator".to_owned(),
                    vec![format!("Unsupported SQLOperator `{other}`.")],
                )]
                .into(),
            )),
        }
    }
}

#[cfg(feature = "database")]
fn require_non_null_value<'a>(
    column: &str,
    operator: &str,
    value: Option<&'a JsonValue>,
) -> Result<&'a JsonValue> {
    match value {
        Some(v) if !v.is_null() => Ok(v),
        _ => Err(MeridiasBeaconError::validation(
            format!("Operator `{operator}` on column `{column}` requires a non-null value."),
            [(
                "value".to_owned(),
                vec![format!(
                    "Operator `{operator}` on column `{column}` requires a non-null value."
                )],
            )]
            .into(),
        )),
    }
}

#[cfg(feature = "database")]
fn require_string_value(
    column: &str,
    operator: &str,
    value: Option<&JsonValue>,
) -> Result<String> {
    match value {
        Some(JsonValue::String(s)) => Ok(s.clone()),
        _ => Err(MeridiasBeaconError::validation(
            format!("Operator `{operator}` on column `{column}` requires a string pattern."),
            [(
                "value".to_owned(),
                vec![format!(
                    "Operator `{operator}` on column `{column}` requires a string value."
                )],
            )]
            .into(),
        )),
    }
}

#[cfg(feature = "database")]
fn require_array_value<'a>(
    column: &str,
    operator: &str,
    value: Option<&'a JsonValue>,
) -> Result<&'a [JsonValue]> {
    match value {
        Some(JsonValue::Array(items)) => Ok(items.as_slice()),
        _ => Err(MeridiasBeaconError::validation(
            format!("Operator `{operator}` on column `{column}` requires a list value."),
            [(
                "value".to_owned(),
                vec![format!(
                    "Operator `{operator}` on column `{column}` requires a list value."
                )],
            )]
            .into(),
        )),
    }
}

#[cfg(feature = "database")]
fn require_between_bounds<'a>(
    column: &str,
    operator: &str,
    value: Option<&'a JsonValue>,
) -> Result<(&'a JsonValue, &'a JsonValue)> {
    match value {
        Some(JsonValue::Array(items)) if items.len() == 2 => Ok((&items[0], &items[1])),
        Some(JsonValue::Object(map)) => {
            if let (Some(from), Some(to)) = (map.get("from"), map.get("to")) {
                Ok((from, to))
            } else {
                Err(MeridiasBeaconError::validation(
                    format!(
                        "Operator `{operator}` on column `{column}` requires a 2-element list `[from, to]`."
                    ),
                    [(
                        "value".to_owned(),
                        vec![format!(
                            "Operator `{operator}` requires a 2-element list `[from, to]`."
                        )],
                    )]
                    .into(),
                ))
            }
        }
        _ => Err(MeridiasBeaconError::validation(
            format!(
                "Operator `{operator}` on column `{column}` requires a 2-element list `[from, to]`."
            ),
            [(
                "value".to_owned(),
                vec![format!(
                    "Operator `{operator}` requires a 2-element list `[from, to]`."
                )],
            )]
            .into(),
        )),
    }
}
