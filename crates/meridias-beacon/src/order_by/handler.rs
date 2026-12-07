//! Runtime parsing, allowlist/enum validation, SQL column ordering, and batched
//! relation/aggregate sorting for `@orderBy`.

use std::collections::BTreeMap;

use apollo_compiler::Schema;
use apollo_compiler::schema::ExtendedType;
use serde_json::Value as JsonValue;

use crate::ast::ASTHelper;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::Argument;
use crate::scalars::EnumRegistry;

use super::manipulator::{OrderByManipulator, column_to_enum_member};
use super::types::{
    OrderByAggregate, OrderByClause, OrderByDirectiveConfig, OrderByMetadata,
    OrderByRelationConfig, OrderByRelationMetadata, SortDirection,
};

#[cfg(feature = "database")]
use std::cmp::Ordering;
#[cfg(feature = "database")]
use std::sync::Arc;

#[cfg(feature = "database")]
use laravel::db::{Builder, col};

#[cfg(feature = "database")]
use crate::execution::{GraphQLObject, ResolvedValue};
#[cfg(feature = "database")]
use crate::orm::{LoadedRelation, ModelRegistry, ModelsLoader, QuerySpec, SimpleModelsLoader};

/// Runtime handler for `@orderBy` arguments.
#[derive(Debug, Clone, Copy, Default)]
pub struct OrderByHandler;

impl OrderByHandler {
    /// Looks up [`OrderByMetadata`] stored by [`OrderByManipulator`] in `document.metadata`
    /// by exact `(parent_type, field_name, arg_name)` coordinates.
    #[must_use]
    pub fn metadata_for_argument(
        doc_metadata: &BTreeMap<String, JsonValue>,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Option<OrderByMetadata> {
        let key = format!("order_by.{parent_type}.{field_name}.{arg_name}");
        doc_metadata
            .get(&key)
            .and_then(|v| serde_json::from_value::<OrderByMetadata>(v.clone()).ok())
    }

    /// Looks up [`OrderByMetadata`] stored by [`OrderByManipulator`] in `document.metadata`
    /// by generated clause input type name (e.g. `QueryPostsOrderByOrderByClause`).
    #[must_use]
    pub fn metadata_for_clause_type(
        doc_metadata: &BTreeMap<String, JsonValue>,
        clause_type: &str,
    ) -> Option<OrderByMetadata> {
        let key = format!("order_by.type.{clause_type}");
        doc_metadata
            .get(&key)
            .and_then(|v| serde_json::from_value::<OrderByMetadata>(v.clone()).ok())
    }

    /// Parses and validates an [`Argument`] annotated with `@orderBy` into [`OrderByClause`]s.
    pub fn parse_argument(
        arg: &Argument,
        enums: Option<&EnumRegistry>,
        metadata: Option<&OrderByMetadata>,
    ) -> Result<Vec<OrderByClause>> {
        Self::parse_argument_with_schema(arg, enums, None, metadata)
    }

    /// Parses and validates an [`Argument`] annotated with `@orderBy`, also inspecting `schema`
    /// for enum definitions that have no `@enum(value: ...)` directives.
    pub fn parse_argument_with_schema(
        arg: &Argument,
        enums: Option<&EnumRegistry>,
        schema: Option<&Schema>,
        metadata: Option<&OrderByMetadata>,
    ) -> Result<Vec<OrderByClause>> {
        let config = if let Some(dir) = arg.directive("orderBy") {
            OrderByManipulator::parse_directive_config(dir)?
        } else {
            OrderByDirectiveConfig::default()
        };
        Self::parse_value_with_schema(&arg.to_json(), &config, enums, schema, metadata)
    }

    /// Parses and validates a coerced GraphQL JSON value (`[OrderByClause!]`) into [`OrderByClause`]s.
    pub fn parse_value(
        value: &JsonValue,
        config: &OrderByDirectiveConfig,
        enums: Option<&EnumRegistry>,
        metadata: Option<&OrderByMetadata>,
    ) -> Result<Vec<OrderByClause>> {
        Self::parse_value_with_schema(value, config, enums, None, metadata)
    }

    /// Parses and validates a coerced GraphQL JSON value (`[OrderByClause!]`) into [`OrderByClause`]s,
    /// using optional `EnumRegistry`, `Schema`, and `OrderByMetadata` to resolve `@enum(value: ...)`
    /// mappings and enforce column/relation allowlists.
    pub fn parse_value_with_schema(
        value: &JsonValue,
        config: &OrderByDirectiveConfig,
        enums: Option<&EnumRegistry>,
        schema: Option<&Schema>,
        metadata: Option<&OrderByMetadata>,
    ) -> Result<Vec<OrderByClause>> {
        if value.is_null() {
            return Ok(Vec::new());
        }

        let items: &[JsonValue] = match value {
            JsonValue::Array(arr) => arr.as_slice(),
            obj @ JsonValue::Object(_) => std::slice::from_ref(obj),
            other => {
                return Err(validation_error(format!(
                    "@orderBy expects a list of OrderByClause objects, got {other}."
                )));
            }
        };

        let mut clauses = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let clause =
                parse_single_clause(item, idx, config, enums, schema, metadata)?;
            clauses.push(clause);
        }
        Ok(clauses)
    }

    /// Returns `true` if any clause in `clauses` requires relation loading or aggregation.
    #[must_use]
    pub fn has_relation_clauses(clauses: &[OrderByClause]) -> bool {
        clauses.iter().any(OrderByClause::is_relation)
    }

    /// Applies direct SQL `ORDER BY` clauses onto `query` for all [`OrderByClause::Column`] entries.
    #[cfg(feature = "database")]
    pub fn apply_column_orders<M>(
        clauses: &[OrderByClause],
        mut query: Builder<M>,
    ) -> Builder<M> {
        for clause in clauses {
            if let OrderByClause::Column { column, direction } = clause {
                let order = match direction {
                    SortDirection::Asc => col(column).asc(),
                    SortDirection::Desc => col(column).desc(),
                };
                query = query.order_by(order);
            }
        }
        query
    }

    /// Computes batched relation column and aggregate (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`)
    /// sort keys across all 11 relation kinds (respecting soft deletes) and applies a stable
    /// multi-key sort to `objects`.
    #[cfg(feature = "database")]
    pub async fn sort_objects_by_relations(
        objects: &mut Vec<Arc<dyn GraphQLObject>>,
        parent_model: &str,
        clauses: &[OrderByClause],
        models: &ModelRegistry,
    ) -> Result<()> {
        if objects.is_empty() || clauses.is_empty() {
            return Ok(());
        }

        let needs_relations = Self::has_relation_clauses(clauses);
        let parent_meta = if needs_relations {
            Some(models.get(parent_model).ok_or_else(|| {
                MeridiasBeaconError::Execution(format!(
                    "Model `{parent_model}` is not registered for @orderBy relation sorting."
                ))
            })?)
        } else {
            None
        };

        // Batch-load each distinct referenced relation once per cohort.
        let mut loaded_relations: BTreeMap<String, Vec<Vec<Arc<dyn GraphQLObject>>>> =
            BTreeMap::new();

        for clause in clauses {
            let rel_name = match clause {
                OrderByClause::Column { .. } => continue,
                OrderByClause::RelationColumn { relation, .. }
                | OrderByClause::RelationAggregate { relation, .. } => relation,
            };

            if loaded_relations.contains_key(rel_name) {
                continue;
            }

            let meta = parent_meta.expect("checked when needs_relations is true");
            let rel_spec = meta.relation_spec(rel_name).ok_or_else(|| {
                MeridiasBeaconError::Execution(format!(
                    "Unknown relation `{rel_name}` on model `{parent_model}` for @orderBy."
                ))
            })?;

            let loader =
                SimpleModelsLoader::new(parent_model, rel_spec, QuerySpec::new());
            let loaded = loader.load(objects, models).await?;
            let grouped: Vec<Vec<Arc<dyn GraphQLObject>>> = loaded
                .into_iter()
                .map(|entry| match entry {
                    LoadedRelation::Single(Some(obj)) => vec![obj],
                    LoadedRelation::Single(None) => Vec::new(),
                    LoadedRelation::Many(items) => items,
                    _ => Vec::new(),
                })
                .collect();

            loaded_relations.insert(rel_name.clone(), grouped);
        }

        // Compute one SortKey per (object, clause).
        let mut sort_keys: Vec<Vec<SortKey>> = vec![Vec::with_capacity(clauses.len()); objects.len()];
        for clause in clauses {
            match clause {
                OrderByClause::Column { column, .. } => {
                    for (idx, obj) in objects.iter().enumerate() {
                        sort_keys[idx].push(extract_sort_key(obj.as_ref(), column));
                    }
                }
                OrderByClause::RelationColumn {
                    relation,
                    column,
                    direction,
                } => {
                    let grouped = &loaded_relations[relation];
                    for (idx, items) in grouped.iter().enumerate() {
                        let key = relation_column_sort_key(items, column, *direction);
                        sort_keys[idx].push(key);
                    }
                }
                OrderByClause::RelationAggregate {
                    relation,
                    aggregate,
                    column,
                    ..
                } => {
                    let grouped = &loaded_relations[relation];
                    for (idx, items) in grouped.iter().enumerate() {
                        let key =
                            relation_aggregate_sort_key(items, *aggregate, column.as_deref());
                        sort_keys[idx].push(key);
                    }
                }
            }
        }

        let mut indices: Vec<usize> = (0..objects.len()).collect();
        indices.sort_by(|&a, &b| {
            for (clause_idx, clause) in clauses.iter().enumerate() {
                let ord = cmp_sort_key(&sort_keys[a][clause_idx], &sort_keys[b][clause_idx]);
                let directed = match clause.direction() {
                    SortDirection::Asc => ord,
                    SortDirection::Desc => ord.reverse(),
                };
                if directed != Ordering::Equal {
                    return directed;
                }
            }
            Ordering::Equal
        });

        let snapshot = std::mem::take(objects);
        let mut slots: Vec<Option<Arc<dyn GraphQLObject>>> = snapshot.into_iter().map(Some).collect();
        objects.reserve(indices.len());
        for idx in indices {
            if let Some(item) = slots[idx].take() {
                objects.push(item);
            }
        }

        Ok(())
    }
}

fn parse_single_clause(
    item: &JsonValue,
    idx: usize,
    config: &OrderByDirectiveConfig,
    enums: Option<&EnumRegistry>,
    schema: Option<&Schema>,
    metadata: Option<&OrderByMetadata>,
) -> Result<OrderByClause> {
    let Some(map) = item.as_object() else {
        return Err(validation_error(format!(
            "@orderBy entry #{idx} must be an OrderByClause object."
        )));
    };

    let raw_order = map
        .get("order")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            validation_error(format!(
                "@orderBy entry #{idx} requires an `order` direction (`ASC` or `DESC`)."
            ))
        })?;
    let direction = SortDirection::from_graphql_name(raw_order)?;

    let has_column = map.get("column").is_some_and(|v| !v.is_null());
    let mut selected_relations: Vec<(&str, &JsonValue)> = Vec::new();

    for (key, val) in map {
        if key == "column" || key == "order" {
            continue;
        }
        let is_known_relation = metadata
            .map(|m| m.relations.contains_key(key))
            .unwrap_or(false)
            || config.relations.iter().any(|r| r.relation == *key);

        if !is_known_relation {
            return Err(validation_error(format!(
                "Disallowed or unknown @orderBy field/relation `{key}`."
            )));
        }
        if !val.is_null() {
            selected_relations.push((key.as_str(), val));
        }
    }

    let target_count = usize::from(has_column) + selected_relations.len();
    if target_count == 0 {
        return Err(validation_error(format!(
            "@orderBy entry #{idx} must specify either `column` or a configured relation."
        )));
    }
    if target_count > 1 {
        return Err(validation_error(format!(
            "@orderBy entry #{idx} must specify only one of `column` or a single relation."
        )));
    }

    if has_column {
        let raw_col = map
            .get("column")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| {
                validation_error(format!("@orderBy entry #{idx} `column` must be a string."))
            })?;

        let resolved_col = resolve_column(
            raw_col,
            ColumnPolicy {
                columns: config.columns.as_deref(),
                columns_enum: config.columns_enum.as_deref(),
                meta_allowed: metadata.and_then(|m| m.allowed_columns.as_deref()),
                meta_enum_name: metadata.and_then(|m| m.column_enum.as_deref()),
                meta_enum_map: metadata.map(|m| &m.enum_value_map),
            },
            enums,
            schema,
            "orderBy",
        )?;

        return Ok(OrderByClause::Column {
            column: resolved_col,
            direction,
        });
    }

    let (rel_name, rel_val) = selected_relations[0];
    let Some(rel_map) = rel_val.as_object() else {
        return Err(validation_error(format!(
            "@orderBy relation `{rel_name}` must be an object."
        )));
    };

    for key in rel_map.keys() {
        if key != "aggregate" && key != "column" {
            return Err(validation_error(format!(
                "Unknown field `{key}` in @orderBy relation `{rel_name}`."
            )));
        }
    }

    let aggregate = match rel_map.get("aggregate") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(s)) => Some(OrderByAggregate::from_graphql_name(s)?),
        Some(_) => {
            return Err(validation_error(format!(
                "@orderBy relation `{rel_name}` `aggregate` must be an AggregateFunction enum value."
            )));
        }
    };

    let raw_rel_col = match rel_map.get("column") {
        None | Some(JsonValue::Null) => None,
        Some(JsonValue::String(s)) => Some(s.as_str()),
        Some(_) => {
            return Err(validation_error(format!(
                "@orderBy relation `{rel_name}` `column` must be a string."
            )));
        }
    };

    let rel_cfg: Option<&OrderByRelationConfig> =
        config.relations.iter().find(|r| r.relation == rel_name);
    let rel_meta: Option<&OrderByRelationMetadata> =
        metadata.and_then(|m| m.relations.get(rel_name));

    let resolved_rel_col = match raw_rel_col {
        Some(raw) => Some(resolve_column(
            raw,
            ColumnPolicy {
                columns: rel_cfg.and_then(|r| r.columns.as_deref()),
                columns_enum: rel_cfg.and_then(|r| r.columns_enum.as_deref()),
                meta_allowed: rel_meta.and_then(|m| m.allowed_columns.as_deref()),
                meta_enum_name: rel_meta.and_then(|m| m.column_enum.as_deref()),
                meta_enum_map: rel_meta.map(|m| &m.enum_value_map),
            },
            enums,
            schema,
            &format!("relation `{rel_name}`"),
        )?),
        None => None,
    };

    match (aggregate, resolved_rel_col) {
        (Some(agg), Some(col_name)) => Ok(OrderByClause::RelationAggregate {
            relation: rel_name.to_owned(),
            aggregate: agg,
            column: Some(col_name),
            direction,
        }),
        (Some(OrderByAggregate::Count), None) => Ok(OrderByClause::RelationAggregate {
            relation: rel_name.to_owned(),
            aggregate: OrderByAggregate::Count,
            column: None,
            direction,
        }),
        (Some(agg), None) => Err(validation_error(format!(
            "@orderBy aggregate `{}` on relation `{rel_name}` requires a `column`.",
            agg.as_graphql_name()
        ))),
        (None, Some(col_name)) => Ok(OrderByClause::RelationColumn {
            relation: rel_name.to_owned(),
            column: col_name,
            direction,
        }),
        (None, None) => Err(validation_error(format!(
            "@orderBy relation `{rel_name}` requires either `column` or `aggregate`."
        ))),
    }
}

struct ColumnPolicy<'a> {
    columns: Option<&'a [String]>,
    columns_enum: Option<&'a str>,
    meta_allowed: Option<&'a [String]>,
    meta_enum_name: Option<&'a str>,
    meta_enum_map: Option<&'a BTreeMap<String, String>>,
}

fn resolve_column(
    raw_col: &str,
    policy: ColumnPolicy<'_>,
    enums: Option<&EnumRegistry>,
    schema: Option<&Schema>,
    context_label: &str,
) -> Result<String> {
    if raw_col.trim().is_empty() {
        return Err(validation_error(format!(
            "Column name cannot be empty in {context_label}."
        )));
    }

    // 1. Metadata map generated by `OrderByManipulator` (covers both `columns` and `columnsEnum`).
    if let Some(enum_map) = policy.meta_enum_map
        && !enum_map.is_empty()
    {
        if let Some(mapped) = enum_map.get(raw_col) {
            validate_safe_column_identifier(mapped, context_label)?;
            return Ok(mapped.clone());
        }
        // Accept already-coerced internal column values (HTTP query coercion maps `@enum(value: ...)`
        // via `EnumRegistry` before `ArgumentSet` reaches `OrderByHandler`).
        if enum_map.values().any(|v| v == raw_col)
            || policy
                .meta_allowed
                .is_some_and(|allowed| allowed.iter().any(|c| c == raw_col))
        {
            validate_safe_column_identifier(raw_col, context_label)?;
            return Ok(raw_col.to_owned());
        }
        return Err(validation_error(format!(
            "Column `{raw_col}` is not allowed for {context_label}."
        )));
    }

    // 2. Explicit `columnsEnum` resolved via `EnumRegistry` or `Schema`.
    let enum_name = policy.columns_enum.or(policy.meta_enum_name);
    if let Some(enum_name) = enum_name {
        if let Some(reg) = enums
            && let Some(enum_def) = reg.get(enum_name)
        {
            if let Some(val) = enum_def.resolve_graphql_name(raw_col) {
                let resolved = json_enum_value_to_string(&val).ok_or_else(|| {
                    validation_error(format!(
                        "Enum `{enum_name}` member `{raw_col}` did not resolve to a column string."
                    ))
                })?;
                validate_safe_column_identifier(&resolved, context_label)?;
                return Ok(resolved);
            }
            if enum_def
                .variants()
                .iter()
                .any(|v| json_enum_value_to_string(&v.value).as_deref() == Some(raw_col))
            {
                validate_safe_column_identifier(raw_col, context_label)?;
                return Ok(raw_col.to_owned());
            }
            return Err(validation_error(format!(
                "Column `{raw_col}` is not a valid member of `{enum_name}` for {context_label}."
            )));
        }

        if let Some(schema) = schema
            && let Some(ExtendedType::Enum(enum_def)) = schema.types.get(enum_name)
        {
            if let Some(member_def) = enum_def.values.get(raw_col) {
                let resolved = ASTHelper::find_directive(&member_def.directives, "enum")
                    .and_then(|d| ASTHelper::directive_arg_string(d, "value"))
                    .unwrap_or_else(|| raw_col.to_owned());
                validate_safe_column_identifier(&resolved, context_label)?;
                return Ok(resolved);
            }
            let matches_mapped_value = enum_def.values.iter().any(|(member_name, member_def)| {
                let internal = ASTHelper::find_directive(&member_def.directives, "enum")
                    .and_then(|d| ASTHelper::directive_arg_string(d, "value"))
                    .unwrap_or_else(|| member_name.as_str().to_owned());
                internal == raw_col
            });
            if matches_mapped_value {
                validate_safe_column_identifier(raw_col, context_label)?;
                return Ok(raw_col.to_owned());
            }
            return Err(validation_error(format!(
                "Column `{raw_col}` is not a valid member of `{enum_name}` for {context_label}."
            )));
        }
    }

    // 3. Explicit `columns: [...]` allowlist without metadata.
    if let Some(allowed) = policy.columns.or(policy.meta_allowed) {
        if allowed.iter().any(|c| c == raw_col) {
            validate_safe_column_identifier(raw_col, context_label)?;
            return Ok(raw_col.to_owned());
        }
        if let Some(found) = allowed
            .iter()
            .find(|c| column_to_enum_member(c) == raw_col)
        {
            validate_safe_column_identifier(found, context_label)?;
            return Ok(found.clone());
        }
        return Err(validation_error(format!(
            "Column `{raw_col}` is not in the allowed columns list for {context_label}."
        )));
    }

    // 4. Unrestricted `String` column: guard against SQL injection tokens.
    validate_safe_column_identifier(raw_col, context_label)?;
    Ok(raw_col.to_owned())
}

fn json_enum_value_to_string(val: &JsonValue) -> Option<String> {
    match val {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn validate_safe_column_identifier(col_name: &str, context_label: &str) -> Result<()> {
    let mut chars = col_name.chars();
    let Some(first) = chars.next() else {
        return Err(validation_error(format!(
            "Column name cannot be empty in {context_label}."
        )));
    };
    let valid_first = first.is_ascii_alphabetic() || first == '_';
    let valid_rest = chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !valid_first || !valid_rest {
        return Err(validation_error(format!(
            "Invalid column identifier `{col_name}` in {context_label}."
        )));
    }
    Ok(())
}

fn validation_error(message: impl Into<String>) -> MeridiasBeaconError {
    MeridiasBeaconError::validation(message, BTreeMap::new())
}

#[cfg(feature = "database")]
#[derive(Debug, Clone, PartialEq)]
enum SortKey {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

#[cfg(feature = "database")]
fn extract_sort_key(obj: &dyn GraphQLObject, column: &str) -> SortKey {
    match obj.resolve_field(column) {
        Ok(Some(ResolvedValue::Scalar(v))) => json_to_sort_key(&v),
        _ => SortKey::Null,
    }
}

#[cfg(feature = "database")]
fn json_to_sort_key(val: &JsonValue) -> SortKey {
    match val {
        JsonValue::Null => SortKey::Null,
        JsonValue::Bool(b) => SortKey::Bool(*b),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                SortKey::Int(i)
            } else if let Some(u) = n.as_u64() {
                if let Ok(i) = i64::try_from(u) {
                    SortKey::Int(i)
                } else {
                    SortKey::Float(u as f64)
                }
            } else if let Some(f) = n.as_f64() {
                SortKey::Float(f)
            } else {
                SortKey::Text(n.to_string())
            }
        }
        JsonValue::String(s) => SortKey::Text(s.clone()),
        other => SortKey::Text(other.to_string()),
    }
}

#[cfg(feature = "database")]
fn cmp_sort_key(a: &SortKey, b: &SortKey) -> Ordering {
    match (a, b) {
        (SortKey::Null, SortKey::Null) => Ordering::Equal,
        // Match SQLite default ordering (`NULL` sorts smallest: first in ASC, last in DESC).
        (SortKey::Null, _) => Ordering::Less,
        (_, SortKey::Null) => Ordering::Greater,
        (SortKey::Bool(x), SortKey::Bool(y)) => x.cmp(y),
        (SortKey::Int(x), SortKey::Int(y)) => x.cmp(y),
        (SortKey::Float(x), SortKey::Float(y)) => x.total_cmp(y),
        (SortKey::Int(x), SortKey::Float(y)) => (*x as f64).total_cmp(y),
        (SortKey::Float(x), SortKey::Int(y)) => x.total_cmp(&(*y as f64)),
        (SortKey::Text(x), SortKey::Text(y)) => x.cmp(y),
        (left, right) => sort_key_to_text(left).cmp(&sort_key_to_text(right)),
    }
}

#[cfg(feature = "database")]
fn sort_key_to_text(key: &SortKey) -> String {
    match key {
        SortKey::Null => String::new(),
        SortKey::Bool(b) => b.to_string(),
        SortKey::Int(i) => i.to_string(),
        SortKey::Float(f) => f.to_string(),
        SortKey::Text(s) => s.clone(),
    }
}

#[cfg(feature = "database")]
fn relation_column_sort_key(
    items: &[Arc<dyn GraphQLObject>],
    column: &str,
    direction: SortDirection,
) -> SortKey {
    if items.is_empty() {
        return SortKey::Null;
    }
    if items.len() == 1 {
        return extract_sort_key(items[0].as_ref(), column);
    }

    let mut best: Option<SortKey> = None;
    for item in items {
        let key = extract_sort_key(item.as_ref(), column);
        if matches!(key, SortKey::Null) {
            continue;
        }
        best = Some(match best {
            None => key,
            Some(prev) => {
                let ord = cmp_sort_key(&key, &prev);
                let replace = match direction {
                    SortDirection::Asc => ord == Ordering::Less,
                    SortDirection::Desc => ord == Ordering::Greater,
                };
                if replace { key } else { prev }
            }
        });
    }
    best.unwrap_or(SortKey::Null)
}

#[cfg(feature = "database")]
fn relation_aggregate_sort_key(
    items: &[Arc<dyn GraphQLObject>],
    aggregate: OrderByAggregate,
    column: Option<&str>,
) -> SortKey {
    match aggregate {
        OrderByAggregate::Count => {
            let count = match column {
                None | Some("*") => items.len() as i64,
                Some(col_name) => items
                    .iter()
                    .filter(|item| !matches!(extract_sort_key(item.as_ref(), col_name), SortKey::Null))
                    .count() as i64,
            };
            SortKey::Int(count)
        }
        OrderByAggregate::Sum => {
            let Some(col_name) = column else {
                return SortKey::Null;
            };
            let mut int_sum: i128 = 0;
            let mut float_sum: f64 = 0.0;
            let mut has_float = false;
            let mut count = 0usize;

            for item in items {
                match extract_sort_key(item.as_ref(), col_name) {
                    SortKey::Int(i) => {
                        int_sum += i128::from(i);
                        float_sum += i as f64;
                        count += 1;
                    }
                    SortKey::Float(f) => {
                        has_float = true;
                        float_sum += f;
                        count += 1;
                    }
                    SortKey::Text(s) => {
                        if let Ok(f) = s.parse::<f64>() {
                            has_float = true;
                            float_sum += f;
                            count += 1;
                        }
                    }
                    SortKey::Bool(_) | SortKey::Null => {}
                }
            }

            if count == 0 {
                SortKey::Null
            } else if !has_float && let Ok(exact) = i64::try_from(int_sum) {
                SortKey::Int(exact)
            } else {
                SortKey::Float(float_sum)
            }
        }
        OrderByAggregate::Avg => {
            let Some(col_name) = column else {
                return SortKey::Null;
            };
            let mut sum = 0.0_f64;
            let mut count = 0usize;
            for item in items {
                match extract_sort_key(item.as_ref(), col_name) {
                    SortKey::Int(i) => {
                        sum += i as f64;
                        count += 1;
                    }
                    SortKey::Float(f) => {
                        sum += f;
                        count += 1;
                    }
                    SortKey::Text(s) => {
                        if let Ok(f) = s.parse::<f64>() {
                            sum += f;
                            count += 1;
                        }
                    }
                    SortKey::Bool(_) | SortKey::Null => {}
                }
            }
            if count == 0 {
                SortKey::Null
            } else {
                SortKey::Float(sum / (count as f64))
            }
        }
        OrderByAggregate::Min => {
            let Some(col_name) = column else {
                return SortKey::Null;
            };
            let mut best: Option<SortKey> = None;
            for item in items {
                let key = extract_sort_key(item.as_ref(), col_name);
                if matches!(key, SortKey::Null) {
                    continue;
                }
                best = Some(match best {
                    None => key,
                    Some(prev) => {
                        if cmp_sort_key(&key, &prev) == Ordering::Less {
                            key
                        } else {
                            prev
                        }
                    }
                });
            }
            best.unwrap_or(SortKey::Null)
        }
        OrderByAggregate::Max => {
            let Some(col_name) = column else {
                return SortKey::Null;
            };
            let mut best: Option<SortKey> = None;
            for item in items {
                let key = extract_sort_key(item.as_ref(), col_name);
                if matches!(key, SortKey::Null) {
                    continue;
                }
                best = Some(match best {
                    None => key,
                    Some(prev) => {
                        if cmp_sort_key(&key, &prev) == Ordering::Greater {
                            key
                        } else {
                            prev
                        }
                    }
                });
            }
            best.unwrap_or(SortKey::Null)
        }
    }
}
