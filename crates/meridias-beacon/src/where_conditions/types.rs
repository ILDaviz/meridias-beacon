//! Data structures and directive contracts for `@whereConditions`,
//! `@whereHasConditions`, and `@whereDoesntHaveConditions`.

use std::collections::BTreeMap;

use apollo_compiler::ast;
use apollo_compiler::schema::ExtendedType;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::directives::{ArgDirective, Directive};
use crate::error::{MeridiasBeaconError, Result};

/// SDL definition of `@whereConditions`.
pub const WHERE_CONDITIONS_DIRECTIVE_SDL: &str = "directive @whereConditions(columns: [String!], columnsEnum: String, handler: String) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@whereHasConditions`.
pub const WHERE_HAS_CONDITIONS_DIRECTIVE_SDL: &str = "directive @whereHasConditions(relation: String, columns: [String!], columnsEnum: String, handler: String) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// SDL definition of `@whereDoesntHaveConditions`.
pub const WHERE_DOESNT_HAVE_CONDITIONS_DIRECTIVE_SDL: &str = "directive @whereDoesntHaveConditions(relation: String, columns: [String!], columnsEnum: String, handler: String) on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION";

/// Built-in `@whereConditions` directive marker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhereConditionsDirective;

impl Directive for WhereConditionsDirective {
    fn name(&self) -> &str {
        "whereConditions"
    }

    fn definition(&self) -> &str {
        WHERE_CONDITIONS_DIRECTIVE_SDL
    }
}

impl ArgDirective for WhereConditionsDirective {}

/// Built-in `@whereHasConditions` directive marker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhereHasConditionsDirective;

impl Directive for WhereHasConditionsDirective {
    fn name(&self) -> &str {
        "whereHasConditions"
    }

    fn definition(&self) -> &str {
        WHERE_HAS_CONDITIONS_DIRECTIVE_SDL
    }
}

impl ArgDirective for WhereHasConditionsDirective {}

/// Built-in `@whereDoesntHaveConditions` directive marker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhereDoesntHaveConditionsDirective;

impl Directive for WhereDoesntHaveConditionsDirective {
    fn name(&self) -> &str {
        "whereDoesntHaveConditions"
    }

    fn definition(&self) -> &str {
        WHERE_DOESNT_HAVE_CONDITIONS_DIRECTIVE_SDL
    }
}

impl ArgDirective for WhereDoesntHaveConditionsDirective {}

/// Infers the relation name from an argument or input field name following
/// the `doesntHave{$RELATION}` convention (e.g. `doesntHavePosts` -> `posts`,
/// `doesntHaveUserCompany` -> `userCompany`). Falls back to `name` verbatim
/// when it does not start with `doesntHave`.
#[must_use]
pub fn infer_doesnt_have_relation(name: &str) -> String {
    if let Some(rest) = name.strip_prefix("doesntHave")
        && !rest.is_empty()
    {
        let mut chars = rest.chars();
        if let Some(first) = chars.next() {
            let mut out = String::with_capacity(rest.len());
            for lo in first.to_lowercase() {
                out.push(lo);
            }
            out.push_str(chars.as_str());
            return out;
        }
    }
    name.to_owned()
}

/// Recursive boolean condition tree representing a GraphQL `WhereConditions` input.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WhereConditionNode {
    /// Target database column name (after allowlist / `@enum(value: ...)` resolution).
    pub column: Option<String>,
    /// SQL operator name (e.g. `"EQ"`, `"GT"`, `"IN"`, `"IS_NULL"`; defaults to `"EQ"`).
    pub operator: Option<String>,
    /// Optional comparison value (`Mixed` scalar).
    pub value: Option<JsonValue>,
    /// Conjunction (`AND`) child conditions.
    #[serde(default)]
    pub and: Vec<WhereConditionNode>,
    /// Disjunction (`OR`) child conditions.
    #[serde(default)]
    pub or: Vec<WhereConditionNode>,
    /// Relation existence / count constraint (`HAS`).
    #[serde(default)]
    pub has: Option<Box<HasCondition>>,
}

impl WhereConditionNode {
    /// Creates a leaf column comparison condition.
    #[must_use]
    pub fn leaf(
        column: impl Into<String>,
        operator: impl Into<String>,
        value: Option<JsonValue>,
    ) -> Self {
        Self {
            column: Some(column.into()),
            operator: Some(operator.into()),
            value,
            and: Vec::new(),
            or: Vec::new(),
            has: None,
        }
    }

    /// Creates a conjunction (`AND`) node.
    #[must_use]
    pub fn and(nodes: Vec<WhereConditionNode>) -> Self {
        Self {
            and: nodes,
            ..Self::default()
        }
    }

    /// Creates a disjunction (`OR`) node.
    #[must_use]
    pub fn or(nodes: Vec<WhereConditionNode>) -> Self {
        Self {
            or: nodes,
            ..Self::default()
        }
    }

    /// Creates a relation `HAS` node.
    #[must_use]
    pub fn has(condition: HasCondition) -> Self {
        Self {
            has: Some(Box::new(condition)),
            ..Self::default()
        }
    }

    /// Returns `true` when this node carries no column predicate, `AND`, `OR`, or `HAS` clause.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.column.is_none()
            && self.and.is_empty()
            && self.or.is_empty()
            && self.has.is_none()
    }
}

/// Relation existence / count constraint (`HAS` inside `@whereConditions` or
/// root of `@whereHasConditions`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HasCondition {
    /// Exact relation name on the current model.
    pub relation: String,
    /// Comparison operator applied to the matching related row count (defaults to `"GTE"`).
    pub operator: String,
    /// Threshold row count (defaults to `1`).
    pub amount: i64,
    /// Optional recursive condition tree applied to the related model.
    pub condition: Option<Box<WhereConditionNode>>,
}

impl HasCondition {
    /// Creates a [`HasCondition`] with defaults (`operator = "GTE"`, `amount = 1`, `condition = None`).
    #[must_use]
    pub fn new(relation: impl Into<String>) -> Self {
        Self {
            relation: relation.into(),
            operator: "GTE".to_owned(),
            amount: 1,
            condition: None,
        }
    }

    /// Sets the count comparison operator (`EQ`, `NEQ`, `GT`, `GTE`, `LT`, `LTE`).
    #[must_use]
    pub fn with_operator(mut self, operator: impl Into<String>) -> Self {
        self.operator = operator.into();
        self
    }

    /// Sets the count threshold `amount`.
    #[must_use]
    pub const fn with_amount(mut self, amount: i64) -> Self {
        self.amount = amount;
        self
    }

    /// Sets the nested [`WhereConditionNode`] filter on the related model.
    #[must_use]
    pub fn with_condition(mut self, condition: WhereConditionNode) -> Self {
        self.condition = Some(Box::new(condition));
        self
    }
}

/// Extracted configuration for a `@whereConditions` or `@whereHasConditions` directive.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhereConditionsDirectiveConfig {
    /// Explicit allowlist of permitted database column names (`columns: [...]`).
    pub columns: Option<Vec<String>>,
    /// Referenced GraphQL enum name restricting permitted columns (`columnsEnum: "..."`).
    pub columns_enum: Option<String>,
    /// Optional custom handler name (`handler: "..."`).
    pub handler: Option<String>,
    /// Optional explicit relation name (used by `@whereHasConditions(relation: "...")`).
    pub relation: Option<String>,
    /// Map from GraphQL enum member name (e.g. `"CREATED_AT"`) to internal SQL column name
    /// (e.g. `"created_at"`), populated from `columns` or `columnsEnum` `@enum(value: ...)`.
    #[serde(default)]
    pub enum_value_map: BTreeMap<String, String>,
}

impl WhereConditionsDirectiveConfig {
    /// Extracts directive arguments from an AST `@whereConditions` or `@whereHasConditions`
    /// directive, optionally resolving enum value mappings from `schema`.
    pub fn from_directive(
        directive: &ast::Directive,
        schema: Option<&apollo_compiler::Schema>,
    ) -> Result<Self> {
        let mut columns = None;
        let mut columns_enum = None;
        let mut handler = None;
        let mut relation = None;

        if let Some(arg) = directive.specified_argument_by_name("columns") {
            match arg.as_ref() {
                ast::Value::List(items) => {
                    let mut list = Vec::with_capacity(items.len());
                    for item in items {
                        let Some(s) = item.as_str() else {
                            return Err(MeridiasBeaconError::definition(format!(
                                "@{}: `columns` entries must be strings.",
                                directive.name
                            )));
                        };
                        list.push(s.to_owned());
                    }
                    columns = Some(list);
                }
                ast::Value::Null => {}
                _ => {
                    return Err(MeridiasBeaconError::definition(format!(
                        "@{}: `columns` must be a list of strings.",
                        directive.name
                    )));
                }
            }
        }

        if let Some(arg) = directive.specified_argument_by_name("columnsEnum") {
            match arg.as_ref() {
                ast::Value::String(s) => columns_enum = Some(s.clone()),
                ast::Value::Null => {}
                _ => {
                    return Err(MeridiasBeaconError::definition(format!(
                        "@{}: `columnsEnum` must be a string.",
                        directive.name
                    )));
                }
            }
        }

        if let Some(arg) = directive.specified_argument_by_name("handler") {
            match arg.as_ref() {
                ast::Value::String(s) => handler = Some(s.clone()),
                ast::Value::Null => {}
                _ => {
                    return Err(MeridiasBeaconError::definition(format!(
                        "@{}: `handler` must be a string.",
                        directive.name
                    )));
                }
            }
        }

        if let Some(arg) = directive.specified_argument_by_name("relation") {
            match arg.as_ref() {
                ast::Value::String(s) => relation = Some(s.clone()),
                ast::Value::Null => {}
                _ => {
                    return Err(MeridiasBeaconError::definition(format!(
                        "@{}: `relation` must be a string.",
                        directive.name
                    )));
                }
            }
        }

        if columns.is_some() && columns_enum.is_some() {
            return Err(MeridiasBeaconError::definition(format!(
                "@{}: `columns` and `columnsEnum` are mutually exclusive.",
                directive.name
            )));
        }

        let mut enum_value_map = BTreeMap::new();
        if let Some(cols) = &columns {
            for col_name in cols {
                enum_value_map.insert(column_to_enum_member(col_name), col_name.clone());
            }
        }

        if let (Some(enum_name), Some(schema)) = (&columns_enum, schema) {
            let Some(ExtendedType::Enum(enum_def)) = schema.types.get(enum_name.as_str()) else {
                return Err(MeridiasBeaconError::definition(format!(
                    "@{}: `columnsEnum` `{enum_name}` does not exist or is not an enum.",
                    directive.name
                )));
            };
            for (member_name, member_def) in &enum_def.values {
                let internal = member_def
                    .directives
                    .get("enum")
                    .and_then(|d| d.specified_argument_by_name("value"))
                    .and_then(|v| v.as_str())
                    .map_or_else(|| member_name.as_str().to_owned(), str::to_owned);
                enum_value_map.insert(member_name.as_str().to_owned(), internal);
            }
        }

        Ok(Self {
            columns,
            columns_enum,
            handler,
            relation,
            enum_value_map,
        })
    }

    /// Returns `true` if column access is restricted via `columns` or `columnsEnum`.
    #[must_use]
    pub fn is_restricted(&self) -> bool {
        self.columns.is_some() || self.columns_enum.is_some()
    }

    /// Resolves and validates an incoming column identifier against `columns` / `columnsEnum`
    /// restrictions and `@enum(value: ...)` mappings.
    ///
    /// Rejects unauthorized columns with a client-safe [`MeridiasBeaconError::Validation`].
    pub fn resolve_column(&self, raw: &str) -> Result<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(MeridiasBeaconError::validation(
                "Column name in @whereConditions cannot be empty.",
                [(
                    "column".to_owned(),
                    vec!["Column name cannot be empty.".to_owned()],
                )]
                .into(),
            ));
        }

        // First check explicit enum member -> internal column mapping (covers both
        // `columnsEnum` with `@enum(value: ...)` and generated `columns` enums).
        if let Some(mapped) = self.enum_value_map.get(trimmed) {
            return Ok(mapped.clone());
        }

        // If `columns` allowlist is configured, accept either an exact allowlisted column name
        // or its uppercase enum member name.
        if let Some(allowed) = &self.columns {
            if let Some(exact) = allowed.iter().find(|c| c.as_str() == trimmed) {
                return Ok(exact.clone());
            }
            let upper = column_to_enum_member(trimmed);
            if let Some(mapped) = self.enum_value_map.get(&upper) {
                return Ok(mapped.clone());
            }
            return Err(MeridiasBeaconError::validation(
                format!("Column `{trimmed}` is not allowed in @whereConditions."),
                [(
                    "column".to_owned(),
                    vec![format!(
                        "Column `{trimmed}` is not in the allowed columns list."
                    )],
                )]
                .into(),
            ));
        }

        // If `columnsEnum` is configured, accept either a mapped enum member or an already-coerced
        // internal value from that enum.
        if let Some(enum_name) = &self.columns_enum {
            if self.enum_value_map.values().any(|v| v == trimmed) {
                return Ok(trimmed.to_owned());
            }
            return Err(MeridiasBeaconError::validation(
                format!(
                    "Column `{trimmed}` is not a valid member of `{enum_name}` in @whereConditions."
                ),
                [(
                    "column".to_owned(),
                    vec![format!(
                        "Column `{trimmed}` is not allowed by `{enum_name}`."
                    )],
                )]
                .into(),
            ));
        }

        // Unrestricted: validate identifier safety (letters, digits, `_`, `.`, `->`).
        if !is_safe_column_identifier(trimmed) {
            return Err(MeridiasBeaconError::validation(
                format!("Invalid column identifier `{trimmed}` in @whereConditions."),
                [(
                    "column".to_owned(),
                    vec![format!("Invalid column identifier `{trimmed}`.")],
                )]
                .into(),
            ));
        }

        Ok(trimmed.to_owned())
    }
}

/// Converts a SQL column name (e.g. `"created_at"`, `"users.email"`) into a valid
/// GraphQL `UPPER_SNAKE_CASE` enum member name (`"CREATED_AT"`, `"USERS_EMAIL"`).
#[must_use]
pub fn column_to_enum_member(column: &str) -> String {
    let mut out = String::with_capacity(column.len());
    for (idx, ch) in column.chars().enumerate() {
        let mapped = if ch.is_ascii_alphanumeric() || ch == '_' {
            ch.to_ascii_uppercase()
        } else {
            '_'
        };
        if idx == 0 && mapped.is_ascii_digit() {
            out.push('_');
        }
        out.push(mapped);
    }
    if out.is_empty() {
        "_".to_owned()
    } else {
        out
    }
}

fn is_valid_sql_ident(seg: &str) -> bool {
    let mut chars = seg.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_safe_column_identifier(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut json_segments = name.split("->");
    let Some(first) = json_segments.next() else {
        return false;
    };
    // First segment may be `column` or `table.column`.
    let base_ok = match first.split_once('.') {
        Some((tbl, col)) => is_valid_sql_ident(tbl) && is_valid_sql_ident(col),
        None => is_valid_sql_ident(first),
    };
    if !base_ok {
        return false;
    }
    json_segments.all(is_valid_sql_ident)
}
