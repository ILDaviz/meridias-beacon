//! ORM query specification and all 12 built-in filter directives:
//! `@eq`, `@neq`, `@in`, `@notIn`, `@like`, `@where`, `@whereKey`,
//! `@whereBetween`, `@whereNotBetween`, `@whereNull`, `@whereNotNull`,
//! and `@whereJsonContains`.

use std::collections::BTreeMap;

use apollo_compiler::{Node, Schema, ast};
use laravel::db::{Builder, Condition, Value as DbValue, col};
use serde_json::Value as JsonValue;

use crate::directives::TrashedMode;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{
    Argument, ArgumentSet, ArgumentType, directive_string_arg, directive_string_list_arg,
};
use crate::order_by::{OrderByClause, OrderByHandler};
use crate::scalars::EnumRegistry;
use crate::where_conditions::{
    WhereConditionNode, WhereConditionsDirectiveConfig, WhereConditionsHandler,
    WhereConditionsHandlerCallback,
};

use super::{ErasedModel, ModelRegistry};

/// Dynamic filter applied to a `laravel::db::Builder<M>` query, covering all
/// 12 Fase 5 filter directives.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelFilter {
    /// `@eq`: `column = value` (or `column IS NULL` when `value` is `Null`).
    Eq {
        /// Exact database column name.
        column: String,
        /// Coerced JSON value to bind.
        value: JsonValue,
    },
    /// `@neq`: `column != value` (or `column IS NOT NULL` when `value` is `Null`).
    Neq {
        /// Exact database column name.
        column: String,
        /// Coerced JSON value to bind.
        value: JsonValue,
    },
    /// `@in`: `column IN (values...)`.
    In {
        /// Exact database column name.
        column: String,
        /// List of coerced JSON values.
        values: Vec<JsonValue>,
    },
    /// `@notIn`: `column NOT IN (values...)`.
    NotIn {
        /// Exact database column name.
        column: String,
        /// List of coerced JSON values.
        values: Vec<JsonValue>,
    },
    /// `@like`: `column LIKE pattern` (with optional `template` replacing `{}`).
    Like {
        /// Exact database column name.
        column: String,
        /// Search string argument.
        value: String,
        /// Optional template (e.g. `"%{}%"` or `"{}%"`).
        template: Option<String>,
    },
    /// `@where`: explicit comparison `operator` and optional `clause` modifier.
    Where {
        /// Exact database column name.
        column: String,
        /// SQL comparison operator (`=`, `!=`, `<>`, `>`, `>=`, `<`, `<=`, `like`, `not like`, `in`, `not in`).
        operator: String,
        /// Bound value (from argument or static `@where(value: "...")`).
        value: JsonValue,
        /// Optional clause modifier (`where`, `orWhere`, `whereNull`, `whereNotNull`, `whereJsonContains`, etc.).
        clause: Option<String>,
    },
    /// `@whereKey`: matches against the model's primary key (`=` or `IN` for lists).
    WhereKey {
        /// Primary key value (scalar or array of scalars).
        value: JsonValue,
    },
    /// `@whereBetween`: `column BETWEEN from AND to`.
    WhereBetween {
        /// Exact database column name.
        column: String,
        /// Inclusive lower bound.
        from: JsonValue,
        /// Inclusive upper bound.
        to: JsonValue,
    },
    /// `@whereNotBetween`: `column NOT BETWEEN from AND to`.
    WhereNotBetween {
        /// Exact database column name.
        column: String,
        /// Inclusive lower bound.
        from: JsonValue,
        /// Inclusive upper bound.
        to: JsonValue,
    },
    /// `@whereNull`: `column IS NULL` when `is_null == true`, else `IS NOT NULL`.
    WhereNull {
        /// Exact database column name.
        column: String,
        /// Whether to require `IS NULL` (`true`) or `IS NOT NULL` (`false`).
        is_null: bool,
    },
    /// `@whereNotNull`: `column IS NOT NULL` when `is_not_null == true`, else `IS NULL`.
    WhereNotNull {
        /// Exact database column name.
        column: String,
        /// Whether to require `IS NOT NULL` (`true`) or `IS NULL` (`false`).
        is_not_null: bool,
    },
    /// `@whereJsonContains`: JSON containment check (`column` or `column->path`).
    WhereJsonContains {
        /// JSON column or JSON path expression (e.g. `"tags"` or `"meta->roles"`).
        column: String,
        /// Scalar or array value that must be contained in the JSON document.
        value: JsonValue,
    },
}

/// A named model query scope invocation (from `@all(scopes: [...])` or `@scope`).
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeInvocation {
    /// Exact registered scope name.
    pub name: String,
    /// Optional argument value passed when `@scope` is placed on an argument/input field.
    pub argument: Option<JsonValue>,
}

/// A custom `@builder(method: "...", value: "...")` callback invocation.
#[derive(Debug, Clone, PartialEq)]
pub struct BuilderInvocation {
    /// Exact registered builder callback name.
    pub method: String,
    /// Optional value from `@builder(value: "...")` or the annotated argument's coerced value.
    pub value: Option<JsonValue>,
}

/// Pre-compiled SQL conditions attached to a [`QuerySpec`].
#[derive(Debug, Clone, Default)]
pub struct CompiledConditions(pub Vec<Condition>);

impl PartialEq for CompiledConditions {
    fn eq(&self, other: &Self) -> bool {
        self.0.len() == other.0.len()
    }
}

/// Unified query specification extracted from field and argument directives for
/// `@all`, `@find`, `@first`, `@count`, `@aggregate`, `@paginate`, and relations.
#[derive(Debug, Clone, PartialEq)]
pub struct QuerySpec {
    /// Ordered filter conditions to apply to the query.
    pub filters: Vec<ModelFilter>,
    /// Optional maximum row limit from `@limit`.
    pub limit: Option<u64>,
    /// Named query scopes to invoke.
    pub scopes: Vec<ScopeInvocation>,
    /// Custom `@builder` callbacks to invoke.
    pub builders: Vec<BuilderInvocation>,
    /// Specific global scope names excluded via `@withoutGlobalScopes(exclude: [...])`.
    pub excluded_global_scopes: Vec<String>,
    /// Whether global scopes are enabled (`false` when bare `@withoutGlobalScopes` is applied).
    pub include_all_global_scopes: bool,
    /// Soft-delete visibility filter (`WITHOUT` by default; `WITH` or `ONLY` via `@trashed` / `@softDeletes`).
    pub trashed: TrashedMode,
    /// Dynamic boolean filter trees from `@whereConditions` and `@whereHasConditions`.
    pub where_conditions: Vec<WhereConditionNode>,
    /// Dynamic sort clauses from `@orderBy`.
    pub order_by: Vec<OrderByClause>,
    /// Optional projected SQL column names populated from `@select`.
    ///
    /// When `None` (default for types without `@select`), queries run `SELECT *` unchanged.
    pub select_columns: Option<Vec<String>>,
    /// Pre-compiled SQL conditions built by [`WhereConditionsHandler`].
    #[doc(hidden)]
    pub compiled_conditions: CompiledConditions,
}

impl Default for QuerySpec {
    fn default() -> Self {
        Self::new()
    }
}

impl QuerySpec {
    /// Creates an empty [`QuerySpec`] with all global scopes enabled and `TrashedMode::Without`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            filters: Vec::new(),
            limit: None,
            scopes: Vec::new(),
            builders: Vec::new(),
            excluded_global_scopes: Vec::new(),
            include_all_global_scopes: true,
            trashed: TrashedMode::Without,
            where_conditions: Vec::new(),
            order_by: Vec::new(),
            select_columns: None,
            compiled_conditions: CompiledConditions::default(),
        }
    }

    /// Sets the soft-delete visibility filter ([`TrashedMode`]).
    #[must_use]
    pub const fn with_trashed(mut self, trashed: TrashedMode) -> Self {
        self.trashed = trashed;
        self
    }

    /// Appends a [`ModelFilter`].
    #[must_use]
    pub fn with_filter(mut self, filter: ModelFilter) -> Self {
        self.filters.push(filter);
        self
    }

    /// Appends a parsed [`WhereConditionNode`].
    #[must_use]
    pub fn with_where_condition(mut self, condition: WhereConditionNode) -> Self {
        self.where_conditions.push(condition);
        self
    }

    /// Appends an [`OrderByClause`].
    #[must_use]
    pub fn with_order_by(mut self, clause: OrderByClause) -> Self {
        self.order_by.push(clause);
        self
    }

    /// Restricts projected SQL `SELECT` columns (populated from `@select`).
    #[must_use]
    pub fn with_select_columns(mut self, columns: Vec<String>) -> Self {
        self.select_columns = Some(columns);
        self
    }

    /// Sets the maximum number of rows (`@limit`).
    #[must_use]
    pub const fn with_limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Appends a no-argument scope invocation.
    #[must_use]
    pub fn with_scope(mut self, name: impl Into<String>) -> Self {
        self.scopes.push(ScopeInvocation {
            name: name.into(),
            argument: None,
        });
        self
    }

    /// Appends a scope invocation carrying an argument value.
    #[must_use]
    pub fn with_arg_scope(mut self, name: impl Into<String>, value: JsonValue) -> Self {
        self.scopes.push(ScopeInvocation {
            name: name.into(),
            argument: Some(value),
        });
        self
    }

    /// Appends a custom `@builder` invocation.
    #[must_use]
    pub fn with_builder(mut self, method: impl Into<String>, value: Option<JsonValue>) -> Self {
        self.builders.push(BuilderInvocation {
            method: method.into(),
            value,
        });
        self
    }

    /// Disables all global scopes (matching bare `@withoutGlobalScopes`).
    #[must_use]
    pub fn without_all_global_scopes(mut self) -> Self {
        self.include_all_global_scopes = false;
        self
    }

    /// Excludes a specific named global scope.
    #[must_use]
    pub fn without_global_scope(mut self, name: impl Into<String>) -> Self {
        self.excluded_global_scopes.push(name.into());
        self
    }

    /// Returns `true` if the named global scope should be applied for this query.
    #[must_use]
    pub fn is_global_scope_active(&self, name: &str) -> bool {
        self.include_all_global_scopes && !self.excluded_global_scopes.iter().any(|ex| ex == name)
    }
}

/// Converts a [`serde_json::Value`] into a bound [`laravel::db::Value`].
#[must_use]
pub fn json_to_db_value(value: &JsonValue) -> DbValue<'static> {
    match value {
        JsonValue::Null => DbValue::Text(None),
        JsonValue::Bool(b) => DbValue::Boolean(Some(*b)),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                DbValue::BigInteger(Some(i))
            } else if let Some(u) = n.as_u64() {
                DbValue::UnsignedInteger(Some(u))
            } else if let Some(f) = n.as_f64() {
                DbValue::Double(Some(f))
            } else {
                DbValue::Text(Some(n.to_string().into()))
            }
        }
        JsonValue::String(s) => DbValue::Text(Some(s.clone().into())),
        other @ (JsonValue::Array(_) | JsonValue::Object(_)) => DbValue::json(other),
    }
}

/// Parses a JSON value into an exact integer [`DbValue`] suitable for integer primary-key
/// comparisons (preventing PostgreSQL `SQLSTATE[22P02]` errors on non-numeric IDs).
///
/// Accepts JSON integers and canonical decimal strings (e.g. `"42"`, `"-7"`), and rejects
/// non-numeric strings, floats, booleans, objects, and non-canonical spellings (e.g. `"01"`).
#[must_use]
pub fn parse_integer_key_db_value(value: &JsonValue) -> Option<DbValue<'static>> {
    match value {
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(DbValue::BigInteger(Some(i)))
            } else {
                n.as_u64().map(|u| DbValue::UnsignedInteger(Some(u)))
            }
        }
        JsonValue::String(s) => {
            if s.is_empty() {
                return None;
            }
            if let Ok(i) = s.parse::<i64>() {
                return (i.to_string() == *s).then_some(DbValue::BigInteger(Some(i)));
            }
            if let Ok(u) = s.parse::<u64>() {
                return (u.to_string() == *s).then_some(DbValue::UnsignedInteger(Some(u)));
            }
            None
        }
        _ => None,
    }
}

fn empty_match_condition(column: &str) -> Condition {
    col(column).is_in(Vec::<DbValue<'static>>::new())
}

fn always_true_condition(column: &str) -> Condition {
    col(column).is_not_in(Vec::<DbValue<'static>>::new())
}

fn pk_eq_condition(column: &str, value: &JsonValue, has_integer_key: bool) -> Condition {
    if value.is_null() {
        return col(column).is_null();
    }
    if has_integer_key {
        match parse_integer_key_db_value(value) {
            Some(db_val) => col(column).eq(db_val),
            None => empty_match_condition(column),
        }
    } else {
        eq_condition(column, value)
    }
}

fn pk_neq_condition(column: &str, value: &JsonValue, has_integer_key: bool) -> Condition {
    if value.is_null() {
        return col(column).is_not_null();
    }
    if has_integer_key {
        match parse_integer_key_db_value(value) {
            Some(db_val) => col(column).ne(db_val),
            None => always_true_condition(column),
        }
    } else {
        neq_condition(column, value)
    }
}

fn pk_in_condition(column: &str, values: &[JsonValue], has_integer_key: bool) -> Condition {
    let db_vals: Vec<DbValue<'static>> = if has_integer_key {
        values
            .iter()
            .filter_map(parse_integer_key_db_value)
            .collect()
    } else {
        values.iter().map(json_to_db_value).collect()
    };
    col(column).is_in(db_vals)
}

fn pk_not_in_condition(column: &str, values: &[JsonValue], has_integer_key: bool) -> Condition {
    let db_vals: Vec<DbValue<'static>> = if has_integer_key {
        values
            .iter()
            .filter_map(parse_integer_key_db_value)
            .collect()
    } else {
        values.iter().map(json_to_db_value).collect()
    };
    col(column).is_not_in(db_vals)
}

/// Converts a single [`ModelFilter`] into a [`laravel::db::Condition`].
pub fn filter_to_condition(filter: &ModelFilter, primary_key: &str) -> Result<Condition> {
    filter_to_condition_qualified_for_model(filter, primary_key, None, false)
}

fn qualify_col<'a>(column: &'a str, table_name: Option<&str>) -> std::borrow::Cow<'a, str> {
    if let Some(tbl) = table_name
        && !column.contains('.')
        && !column.contains("->")
    {
        return std::borrow::Cow::Owned(format!("{tbl}.{column}"));
    }
    std::borrow::Cow::Borrowed(column)
}

pub(crate) fn filter_to_condition_qualified_for_model(
    filter: &ModelFilter,
    primary_key: &str,
    table_name: Option<&str>,
    has_integer_key: bool,
) -> Result<Condition> {
    match filter {
        ModelFilter::Eq { column, value } => {
            let c = qualify_col(column, table_name);
            let is_int_pk = has_integer_key && column == primary_key;
            Ok(pk_eq_condition(c.as_ref(), value, is_int_pk))
        }
        ModelFilter::Neq { column, value } => {
            let c = qualify_col(column, table_name);
            let is_int_pk = has_integer_key && column == primary_key;
            Ok(pk_neq_condition(c.as_ref(), value, is_int_pk))
        }
        ModelFilter::In { column, values } => {
            let c = qualify_col(column, table_name);
            let is_int_pk = has_integer_key && column == primary_key;
            Ok(pk_in_condition(c.as_ref(), values, is_int_pk))
        }
        ModelFilter::NotIn { column, values } => {
            let c = qualify_col(column, table_name);
            let is_int_pk = has_integer_key && column == primary_key;
            Ok(pk_not_in_condition(c.as_ref(), values, is_int_pk))
        }
        ModelFilter::Like {
            column,
            value,
            template,
        } => {
            let c = qualify_col(column, table_name);
            let pattern = match template {
                Some(tpl) => tpl.replace("{}", value),
                None => value.clone(),
            };
            Ok(col(c.as_ref()).like(pattern))
        }
        ModelFilter::Where {
            column,
            operator,
            value,
            clause,
        } => {
            let c = qualify_col(column, table_name);
            if has_integer_key && column == primary_key {
                let op = operator.trim().to_ascii_lowercase();
                let clause_lc = clause.as_deref().map(str::to_ascii_lowercase);
                match (clause_lc.as_deref(), op.as_str()) {
                    (Some("wherein"), _) | (None | Some("where" | "orwhere"), "in") => {
                        let slice = match value {
                            JsonValue::Array(items) => items.as_slice(),
                            other => std::slice::from_ref(other),
                        };
                        return Ok(pk_in_condition(c.as_ref(), slice, true));
                    }
                    (Some("wherenotin"), _)
                    | (None | Some("where" | "orwhere"), "not in" | "not_in") => {
                        let slice = match value {
                            JsonValue::Array(items) => items.as_slice(),
                            other => std::slice::from_ref(other),
                        };
                        return Ok(pk_not_in_condition(c.as_ref(), slice, true));
                    }
                    (None | Some("where" | "orwhere"), "=" | "==") => {
                        return Ok(pk_eq_condition(c.as_ref(), value, true));
                    }
                    (None | Some("where" | "orwhere"), "!=" | "<>") => {
                        return Ok(pk_neq_condition(c.as_ref(), value, true));
                    }
                    _ => {}
                }
            }
            where_condition(c.as_ref(), operator, value, clause.as_deref())
        }
        ModelFilter::WhereKey { value } => {
            let c = qualify_col(primary_key, table_name);
            if let JsonValue::Array(items) = value {
                Ok(pk_in_condition(c.as_ref(), items, has_integer_key))
            } else {
                Ok(pk_eq_condition(c.as_ref(), value, has_integer_key))
            }
        }
        ModelFilter::WhereBetween { column, from, to } => {
            let c = qualify_col(column, table_name);
            Ok(col(c.as_ref()).between(json_to_db_value(from), json_to_db_value(to)))
        }
        ModelFilter::WhereNotBetween { column, from, to } => {
            let c = qualify_col(column, table_name);
            Ok(!col(c.as_ref()).between(json_to_db_value(from), json_to_db_value(to)))
        }
        ModelFilter::WhereNull { column, is_null } => {
            let c = qualify_col(column, table_name);
            if *is_null {
                Ok(col(c.as_ref()).is_null())
            } else {
                Ok(col(c.as_ref()).is_not_null())
            }
        }
        ModelFilter::WhereNotNull {
            column,
            is_not_null,
        } => {
            let c = qualify_col(column, table_name);
            if *is_not_null {
                Ok(col(c.as_ref()).is_not_null())
            } else {
                Ok(col(c.as_ref()).is_null())
            }
        }
        ModelFilter::WhereJsonContains { column, value } => {
            let c = qualify_col(column, table_name);
            Ok(col(c.as_ref()).json_contains(json_to_db_value(value)))
        }
    }
}

/// Applies all filters in `filters` onto `query`, honoring `@where(clause: "orWhere")`.
pub fn apply_filters<M>(
    query: Builder<M>,
    filters: &[ModelFilter],
    primary_key: &str,
) -> Result<Builder<M>> {
    apply_filters_qualified_for_model(query, filters, primary_key, None, false)
}

/// Applies all filters in `filters` onto `query`, optionally qualifying bare column names with
/// `table_name` so `LEFT JOIN`s never introduce ambiguous column references, and coercing/filtering
/// integer primary-key comparisons when `has_integer_key` is `true`.
pub(crate) fn apply_filters_qualified_for_model<M>(
    mut query: Builder<M>,
    filters: &[ModelFilter],
    primary_key: &str,
    table_name: Option<&str>,
    has_integer_key: bool,
) -> Result<Builder<M>> {
    let mut pending_condition: Option<Condition> = None;

    for filter in filters {
        let is_or = matches!(
            filter,
            ModelFilter::Where {
                clause: Some(c),
                ..
            } if c.eq_ignore_ascii_case("orWhere")
        );
        let cond = filter_to_condition_qualified_for_model(
            filter,
            primary_key,
            table_name,
            has_integer_key,
        )?;

        pending_condition = match pending_condition {
            None => Some(cond),
            Some(prev) if is_or => Some(prev | cond),
            Some(prev) => {
                query = query.filter(prev);
                Some(cond)
            }
        };
    }

    if let Some(last) = pending_condition {
        query = query.filter(last);
    }

    Ok(query)
}

/// Optional schema/enum/handler context passed to [`extract_query_spec_with_context`]
/// for full Fase 8 `@whereConditions`, `@whereHasConditions`, and `@orderBy` extraction.
#[derive(Default, Clone)]
pub struct QueryExtractContext<'a> {
    /// Validated `apollo-compiler` schema for enum `@enum(value: ...)` lookups.
    pub schema: Option<&'a Schema>,
    /// Runtime [`EnumRegistry`] mapping custom enum values.
    pub enums: Option<&'a EnumRegistry>,
    /// Schema AST manipulation metadata (`order_by.*`, `whereConditions:*`).
    pub doc_metadata: Option<&'a BTreeMap<String, JsonValue>>,
    /// Configured [`WhereConditionsHandler`] (with custom operator / config).
    pub where_handler: Option<&'a WhereConditionsHandler>,
    /// Named custom `@whereConditions(handler: "...")` callbacks.
    pub custom_handlers: Option<&'a BTreeMap<String, WhereConditionsHandlerCallback>>,
    /// GraphQL parent type coordinate for metadata lookup (e.g. `"Query"`, `"User"`).
    pub parent_type: Option<&'a str>,
    /// GraphQL field coordinate for metadata lookup.
    pub field_name: Option<&'a str>,
}

impl std::fmt::Debug for QueryExtractContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryExtractContext")
            .field("has_schema", &self.schema.is_some())
            .field("has_enums", &self.enums.is_some())
            .field("has_doc_metadata", &self.doc_metadata.is_some())
            .field("parent_type", &self.parent_type)
            .field("field_name", &self.field_name)
            .finish()
    }
}

/// Compiles any pending [`QuerySpec::where_conditions`] into SQL [`Condition`]s using the
/// provided `handler`, target `model`, and `models` registry.
pub fn resolve_where_conditions_into_spec(
    spec: &mut QuerySpec,
    handler: &WhereConditionsHandler,
    model: &dyn ErasedModel,
    models: &ModelRegistry,
) -> Result<()> {
    if spec.where_conditions.is_empty() || !spec.compiled_conditions.0.is_empty() {
        return Ok(());
    }
    let mut compiled = Vec::with_capacity(spec.where_conditions.len());
    for node in &spec.where_conditions {
        if node.is_empty() {
            continue;
        }
        compiled.push(handler.build_condition(node, model, models)?);
    }
    spec.compiled_conditions = CompiledConditions(compiled);
    Ok(())
}

/// Appends additional dynamic [`WhereConditionNode`] filters (such as `@whereAuth(relation: ...)`
/// or `@canQuery` predicates) to `spec`, compiling them immediately into `spec.compiled_conditions`.
pub fn append_where_conditions_to_spec(
    spec: &mut QuerySpec,
    nodes: &[WhereConditionNode],
    handler: &WhereConditionsHandler,
    model: &dyn ErasedModel,
    models: &ModelRegistry,
) -> Result<()> {
    if nodes.is_empty() {
        return Ok(());
    }
    resolve_where_conditions_into_spec(spec, handler, model, models)?;
    for node in nodes {
        if node.is_empty() {
            continue;
        }
        spec.where_conditions.push(node.clone());
        let compiled = handler.build_condition(node, model, models)?;
        spec.compiled_conditions.0.push(compiled);
    }
    Ok(())
}

/// Converts a string [`AuthenticatedUser`](crate::auth::AuthenticatedUser) identifier
/// into an integer [`JsonValue`] when canonical (e.g. `"42"` -> `42`) or preserves
/// non-numeric strings (such as UUIDs) verbatim.
#[must_use]
pub fn normalize_auth_user_id(user_id: &str) -> JsonValue {
    if let Ok(parsed) = user_id.parse::<i64>()
        && parsed.to_string() == user_id
    {
        return JsonValue::from(parsed);
    }
    JsonValue::String(user_id.to_owned())
}

/// Extracts a complete [`QuerySpec`] from field-level directives and an [`ArgumentSet`].
///
/// Supports:
/// - Field directives: `@all`/`@find`/`@first`/`@count`/`@aggregate` (`scopes`),
///   `@scope`, `@builder`, `@withoutGlobalScopes`, `@softDeletes`, and field-level `@where`.
/// - Argument/input-field directives: all 12 filter directives (`@eq`, `@neq`, `@in`, `@notIn`,
///   `@like`, `@where`, `@whereKey`, `@whereBetween`, `@whereNotBetween`, `@whereNull`,
///   `@whereNotNull`, `@whereJsonContains`), `@limit`, `@scope`, `@builder`, `@trashed`,
///   `@whereConditions`, `@whereHasConditions`, and `@orderBy`.
pub fn extract_query_spec(
    field_directives: &[Node<ast::Directive>],
    arg_set: &ArgumentSet,
    primary_key: &str,
) -> Result<QuerySpec> {
    extract_query_spec_with_context(
        field_directives,
        arg_set,
        primary_key,
        &QueryExtractContext::default(),
    )
}

/// Extracts a complete [`QuerySpec`] with schema, enum, metadata, and handler context
/// for full Fase 8 `@whereConditions`, `@whereHasConditions`, and `@orderBy` support.
pub fn extract_query_spec_with_context(
    field_directives: &[Node<ast::Directive>],
    arg_set: &ArgumentSet,
    primary_key: &str,
    ctx: &QueryExtractContext<'_>,
) -> Result<QuerySpec> {
    let mut spec = QuerySpec::new();

    for dir in field_directives {
        match dir.name.as_str() {
            "all" | "find" | "first" | "count" | "aggregate" => {
                for scope_name in directive_string_list_arg(dir, "scopes") {
                    spec.scopes.push(ScopeInvocation {
                        name: scope_name,
                        argument: None,
                    });
                }
            }
            "scope" => {
                let name = directive_string_arg(dir, "name").ok_or_else(|| {
                    MeridiasBeaconError::directive(
                        "@scope on a field definition requires a `name` argument.",
                    )
                })?;
                spec.scopes.push(ScopeInvocation {
                    name,
                    argument: None,
                });
            }
            "builder" => {
                let method = directive_string_arg(dir, "method").ok_or_else(|| {
                    MeridiasBeaconError::directive("@builder requires a `method` argument.")
                })?;
                let value = directive_string_arg(dir, "value").map(JsonValue::String);
                spec.builders.push(BuilderInvocation { method, value });
            }
            "withoutGlobalScopes" => {
                let excluded = directive_string_list_arg(dir, "exclude");
                if excluded.is_empty() {
                    spec.include_all_global_scopes = false;
                } else {
                    spec.excluded_global_scopes.extend(excluded);
                }
            }
            "where" => {
                let column = directive_string_arg(dir, "key").ok_or_else(|| {
                    MeridiasBeaconError::directive(
                        "@where on a field definition requires a `key` argument.",
                    )
                })?;
                let operator =
                    directive_string_arg(dir, "operator").unwrap_or_else(|| "=".to_owned());
                let clause = directive_string_arg(dir, "clause");
                let raw_val = directive_string_arg(dir, "value");
                let value = match raw_val {
                    Some(s) => parse_static_where_value(&s),
                    None => JsonValue::Null,
                };
                spec.filters.push(ModelFilter::Where {
                    column,
                    operator,
                    value,
                    clause,
                });
            }
            _ => {}
        }
    }

    let has_soft_deletes = field_directives.iter().any(|d| d.name == "softDeletes");
    extract_from_argument_set(&mut spec, arg_set, primary_key, has_soft_deletes, ctx)?;
    Ok(spec)
}

fn extract_from_argument_set(
    spec: &mut QuerySpec,
    arg_set: &ArgumentSet,
    primary_key: &str,
    has_soft_deletes: bool,
    ctx: &QueryExtractContext<'_>,
) -> Result<()> {
    for arg in arg_set.arguments.values() {
        extract_from_argument(spec, arg, primary_key, has_soft_deletes, ctx)?;
    }
    Ok(())
}

fn extract_from_argument(
    spec: &mut QuerySpec,
    arg: &Argument,
    primary_key: &str,
    has_soft_deletes: bool,
    ctx: &QueryExtractContext<'_>,
) -> Result<()> {
    let default_col = arg
        .directive("rename")
        .and_then(|d| directive_string_arg(d, "attribute"))
        .unwrap_or_else(|| arg.name.clone());

    let val = arg.to_json();

    // Honor `trashed: Trashed` argument when `@softDeletes` is present on the field even if `@trashed` wasn't manually written.
    if has_soft_deletes && arg.name == "trashed" && !arg.has_directive("trashed") && !val.is_null() {
        let raw = json_to_string(&val).ok_or_else(|| {
            MeridiasBeaconError::directive("`trashed` argument expects a Trashed enum value.")
        })?;
        spec.trashed = TrashedMode::from_graphql_name(&raw)?;
    }

    for dir in &arg.directives {
        match dir.name.as_str() {
            "eq" => {
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                spec.filters.push(ModelFilter::Eq {
                    column,
                    value: val.clone(),
                });
            }
            "neq" => {
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                spec.filters.push(ModelFilter::Neq {
                    column,
                    value: val.clone(),
                });
            }
            "in" => {
                if val.is_null() {
                    continue;
                }
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                let values = match &val {
                    JsonValue::Array(items) => items.clone(),
                    other => vec![other.clone()],
                };
                spec.filters.push(ModelFilter::In { column, values });
            }
            "notIn" => {
                if val.is_null() {
                    continue;
                }
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                let values = match &val {
                    JsonValue::Array(items) => items.clone(),
                    other => vec![other.clone()],
                };
                spec.filters.push(ModelFilter::NotIn { column, values });
            }
            "like" => {
                if val.is_null() {
                    continue;
                }
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                let template = directive_string_arg(dir, "template");
                let text = json_to_string(&val).ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "@like on argument `{}` expects a string value.",
                        arg.name
                    ))
                })?;
                spec.filters.push(ModelFilter::Like {
                    column,
                    value: text,
                    template,
                });
            }
            "where" => {
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                let operator =
                    directive_string_arg(dir, "operator").unwrap_or_else(|| "=".to_owned());
                let clause = directive_string_arg(dir, "clause");
                let bound_val = match directive_string_arg(dir, "value") {
                    Some(static_v) => parse_static_where_value(&static_v),
                    None => val.clone(),
                };
                spec.filters.push(ModelFilter::Where {
                    column,
                    operator,
                    value: bound_val,
                    clause,
                });
            }
            "whereKey" => {
                if val.is_null() {
                    continue;
                }
                spec.filters.push(ModelFilter::WhereKey { value: val.clone() });
            }
            "whereBetween" => {
                if val.is_null() {
                    continue;
                }
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                let (from, to) = extract_between_bounds(&val, &arg.name, "@whereBetween")?;
                spec.filters
                    .push(ModelFilter::WhereBetween { column, from, to });
            }
            "whereNotBetween" => {
                if val.is_null() {
                    continue;
                }
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                let (from, to) = extract_between_bounds(&val, &arg.name, "@whereNotBetween")?;
                spec.filters
                    .push(ModelFilter::WhereNotBetween { column, from, to });
            }
            "whereNull" => {
                if val.is_null() {
                    continue;
                }
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                let is_null = val.as_bool().ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "@whereNull on argument `{}` expects a Boolean value.",
                        arg.name
                    ))
                })?;
                spec.filters.push(ModelFilter::WhereNull { column, is_null });
            }
            "whereNotNull" => {
                if val.is_null() {
                    continue;
                }
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                let is_not_null = val.as_bool().ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "@whereNotNull on argument `{}` expects a Boolean value.",
                        arg.name
                    ))
                })?;
                spec.filters.push(ModelFilter::WhereNotNull {
                    column,
                    is_not_null,
                });
            }
            "whereJsonContains" => {
                if val.is_null() {
                    continue;
                }
                let column = directive_string_arg(dir, "key").unwrap_or_else(|| default_col.clone());
                spec.filters.push(ModelFilter::WhereJsonContains {
                    column,
                    value: val.clone(),
                });
            }
            "limit" => {
                if val.is_null() {
                    continue;
                }
                let limit = val
                    .as_i64()
                    .and_then(|v| u64::try_from(v).ok())
                    .or_else(|| val.as_u64())
                    .ok_or_else(|| {
                        MeridiasBeaconError::directive(format!(
                            "@limit on argument `{}` expects a non-negative integer.",
                            arg.name
                        ))
                    })?;
                spec.limit = Some(limit);
            }
            "scope" => {
                let name = directive_string_arg(dir, "name").unwrap_or_else(|| arg.name.clone());
                spec.scopes.push(ScopeInvocation {
                    name,
                    argument: Some(val.clone()),
                });
            }
            "builder" => {
                let method = directive_string_arg(dir, "method").ok_or_else(|| {
                    MeridiasBeaconError::directive("@builder requires a `method` argument.")
                })?;
                let bound_val = directive_string_arg(dir, "value")
                    .map(|s| parse_static_where_value(&s))
                    .or_else(|| Some(val.clone()));
                spec.builders.push(BuilderInvocation {
                    method,
                    value: bound_val,
                });
            }
            "trashed" => {
                if val.is_null() {
                    continue;
                }
                let raw = json_to_string(&val).ok_or_else(|| {
                    MeridiasBeaconError::directive(format!(
                        "@trashed on argument `{}` expects a Trashed enum value (ONLY, WITH, or WITHOUT).",
                        arg.name
                    ))
                })?;
                spec.trashed = TrashedMode::from_graphql_name(&raw)?;
            }
            "whereConditions" => {
                if val.is_null() {
                    continue;
                }
                let config = WhereConditionsDirectiveConfig::from_directive(dir, ctx.schema)?;
                let default_handler = WhereConditionsHandler::new();
                let handler = ctx.where_handler.unwrap_or(&default_handler);
                let mut node = handler.parse_value_with_enums(&val, &config, ctx.enums)?;
                if let Some(handler_name) = &config.handler {
                    let cb = ctx
                        .custom_handlers
                        .and_then(|map| map.get(handler_name.as_str()))
                        .ok_or_else(|| {
                            MeridiasBeaconError::directive(format!(
                                "Custom @whereConditions handler `{handler_name}` on `{}` is not registered.",
                                arg.name
                            ))
                        })?;
                    node = cb(node, &config)?;
                }
                if !node.is_empty() {
                    spec.where_conditions.push(node);
                }
            }
            "whereHasConditions" => {
                if val.is_null() {
                    continue;
                }
                let config = WhereConditionsDirectiveConfig::from_directive(dir, ctx.schema)?;
                let default_handler = WhereConditionsHandler::new();
                let handler = ctx.where_handler.unwrap_or(&default_handler);
                let default_rel = config.relation.clone().unwrap_or_else(|| arg.name.clone());
                let has = handler.parse_has_value(&val, &default_rel, &config, ctx.enums)?;
                let mut node = WhereConditionNode::has(has);
                if let Some(handler_name) = &config.handler {
                    let cb = ctx
                        .custom_handlers
                        .and_then(|map| map.get(handler_name.as_str()))
                        .ok_or_else(|| {
                            MeridiasBeaconError::directive(format!(
                                "Custom @whereHasConditions handler `{handler_name}` on `{}` is not registered.",
                                arg.name
                            ))
                        })?;
                    node = cb(node, &config)?;
                }
                if !node.is_empty() {
                    spec.where_conditions.push(node);
                }
            }
            "whereDoesntHaveConditions" => {
                if val.is_null() {
                    continue;
                }
                let config = WhereConditionsDirectiveConfig::from_directive(dir, ctx.schema)?;
                let default_handler = WhereConditionsHandler::new();
                let handler = ctx.where_handler.unwrap_or(&default_handler);
                let has = handler.parse_doesnt_have_value(&val, &arg.name, &config, ctx.enums)?;
                let mut node = WhereConditionNode::has(has);
                if let Some(handler_name) = &config.handler {
                    let cb = ctx
                        .custom_handlers
                        .and_then(|map| map.get(handler_name.as_str()))
                        .ok_or_else(|| {
                            MeridiasBeaconError::directive(format!(
                                "Custom @whereDoesntHaveConditions handler `{handler_name}` on `{}` is not registered.",
                                arg.name
                            ))
                        })?;
                    node = cb(node, &config)?;
                }
                if !node.is_empty() {
                    spec.where_conditions.push(node);
                }
            }
            "orderBy" => {
                if val.is_null() {
                    continue;
                }
                let metadata = ctx.doc_metadata.and_then(|doc_meta| {
                    ctx.parent_type
                        .zip(ctx.field_name)
                        .and_then(|(p, f)| {
                            OrderByHandler::metadata_for_argument(doc_meta, p, f, &arg.name)
                        })
                        .or_else(|| {
                            OrderByHandler::metadata_for_clause_type(
                                doc_meta,
                                unwrap_arg_type_name(&arg.type_info),
                            )
                        })
                });
                let clauses = OrderByHandler::parse_argument_with_schema(
                    arg,
                    ctx.enums,
                    ctx.schema,
                    metadata.as_ref(),
                )?;
                spec.order_by.extend(clauses);
            }
            _ => {}
        }
    }

    // Recurse into nested input objects so nested filter inputs work cleanly,
    // except when the current argument itself consumed the input object (e.g. `@whereBetween`).
    let consumed_nested = arg.directives.iter().any(|d| {
        matches!(
            d.name.as_str(),
            "whereBetween"
                | "whereNotBetween"
                | "whereJsonContains"
                | "eq"
                | "neq"
                | "whereConditions"
                | "whereHasConditions"
                | "whereDoesntHaveConditions"
                | "orderBy"
        )
    });
    if !consumed_nested && let Some(nested) = &arg.nested {
        extract_from_argument_set(spec, nested, primary_key, false, ctx)?;
    }

    Ok(())
}

fn unwrap_arg_type_name(ty: &ArgumentType) -> &str {
    match ty {
        ArgumentType::Named(n) => &n.name,
        ArgumentType::List(l) => unwrap_arg_type_name(&l.element_type),
    }
}

fn eq_condition(column: &str, value: &JsonValue) -> Condition {
    let expr = col(column);
    if value.is_null() {
        expr.is_null()
    } else {
        expr.eq(json_to_db_value(value))
    }
}

fn neq_condition(column: &str, value: &JsonValue) -> Condition {
    let expr = col(column);
    if value.is_null() {
        expr.is_not_null()
    } else {
        expr.ne(json_to_db_value(value))
    }
}

fn where_condition(
    column: &str,
    operator: &str,
    value: &JsonValue,
    clause: Option<&str>,
) -> Result<Condition> {
    if let Some(clause_name) = clause {
        match clause_name.to_ascii_lowercase().as_str() {
            "wherenull" => return Ok(col(column).is_null()),
            "wherenotnull" => return Ok(col(column).is_not_null()),
            "wherejsoncontains" => return Ok(col(column).json_contains(json_to_db_value(value))),
            "wherein" => {
                let vals = match value {
                    JsonValue::Array(items) => items.iter().map(json_to_db_value).collect(),
                    other => vec![json_to_db_value(other)],
                };
                return Ok(col(column).is_in(vals));
            }
            "wherenotin" => {
                let vals = match value {
                    JsonValue::Array(items) => items.iter().map(json_to_db_value).collect(),
                    other => vec![json_to_db_value(other)],
                };
                return Ok(col(column).is_not_in(vals));
            }
            "wherebetween" => {
                let (from, to) = extract_between_bounds(value, column, "@where(whereBetween)")?;
                return Ok(col(column).between(json_to_db_value(&from), json_to_db_value(&to)));
            }
            "wherenotbetween" => {
                let (from, to) = extract_between_bounds(value, column, "@where(whereNotBetween)")?;
                return Ok(!col(column).between(json_to_db_value(&from), json_to_db_value(&to)));
            }
            "where" | "orwhere" => {}
            other => {
                return Err(MeridiasBeaconError::directive(format!(
                    "Unsupported @where clause `{other}`."
                )));
            }
        }
    }

    let op = operator.trim().to_ascii_lowercase();
    match op.as_str() {
        "=" | "==" => Ok(eq_condition(column, value)),
        "!=" | "<>" => Ok(neq_condition(column, value)),
        ">" => Ok(col(column).gt(json_to_db_value(value))),
        ">=" => Ok(col(column).ge(json_to_db_value(value))),
        "<" => Ok(col(column).lt(json_to_db_value(value))),
        "<=" => Ok(col(column).le(json_to_db_value(value))),
        "like" | "ilike" => {
            let pattern = json_to_string(value).unwrap_or_default();
            Ok(col(column).like(pattern))
        }
        "not like" | "not_like" => {
            let pattern = json_to_string(value).unwrap_or_default();
            Ok(!col(column).like(pattern))
        }
        "in" => {
            let vals = match value {
                JsonValue::Array(items) => items.iter().map(json_to_db_value).collect(),
                other => vec![json_to_db_value(other)],
            };
            Ok(col(column).is_in(vals))
        }
        "not in" | "not_in" => {
            let vals = match value {
                JsonValue::Array(items) => items.iter().map(json_to_db_value).collect(),
                other => vec![json_to_db_value(other)],
            };
            Ok(col(column).is_not_in(vals))
        }
        _ => Err(MeridiasBeaconError::directive(format!(
            "Unsupported @where operator `{operator}` on column `{column}`."
        ))),
    }
}

fn extract_between_bounds(
    value: &JsonValue,
    arg_name: &str,
    directive_label: &str,
) -> Result<(JsonValue, JsonValue)> {
    match value {
        JsonValue::Object(map) => {
            let from = map.get("from").cloned().ok_or_else(|| {
                MeridiasBeaconError::directive(format!(
                    "{directive_label} on `{arg_name}` requires a `from` field."
                ))
            })?;
            let to = map.get("to").cloned().ok_or_else(|| {
                MeridiasBeaconError::directive(format!(
                    "{directive_label} on `{arg_name}` requires a `to` field."
                ))
            })?;
            Ok((from, to))
        }
        JsonValue::Array(items) if items.len() == 2 => Ok((items[0].clone(), items[1].clone())),
        _ => Err(MeridiasBeaconError::directive(format!(
            "{directive_label} on `{arg_name}` expects an input object `{{ from, to }}` or a 2-element list."
        ))),
    }
}

fn json_to_string(value: &JsonValue) -> Option<String> {
    match value {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        JsonValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn parse_static_where_value(raw: &str) -> JsonValue {
    if raw.eq_ignore_ascii_case("true") {
        return JsonValue::Bool(true);
    }
    if raw.eq_ignore_ascii_case("false") {
        return JsonValue::Bool(false);
    }
    if raw.eq_ignore_ascii_case("null") {
        return JsonValue::Null;
    }
    if let Ok(i) = raw.parse::<i64>() {
        return JsonValue::from(i);
    }
    if let Ok(f) = raw.parse::<f64>() {
        return JsonValue::from(f);
    }
    JsonValue::String(raw.to_owned())
}
