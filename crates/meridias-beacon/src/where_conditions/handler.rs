//! Runtime parsing, column allowlist enforcement, and recursive SQL
//! `laravel::db::Condition` generation for `@whereConditions`,
//! `@whereHasConditions`, and `@whereDoesntHaveConditions`.

use std::fmt;
use std::sync::Arc;

#[cfg(feature = "database")]
use laravel::db::{self, Builder, Condition, col};
use serde_json::Value as JsonValue;

use crate::config::WhereConditionsConfig;
use crate::error::{MeridiasBeaconError, Result};
#[cfg(feature = "database")]
use crate::orm::{ErasedModel, ModelRegistry, RelationKind, RelationSpec};
use crate::scalars::EnumRegistry;

use super::operator::{Operator, SQLOperator};
use super::types::{
    HasCondition, WhereConditionNode, WhereConditionsDirectiveConfig, infer_doesnt_have_relation,
};

/// Custom named `@whereConditions(handler: "...")` / `@whereHasConditions(handler: "...")`
/// callback that can transform or validate a parsed [`WhereConditionNode`] before SQL compilation.
pub type WhereConditionsHandlerCallback = Arc<
    dyn Fn(WhereConditionNode, &WhereConditionsDirectiveConfig) -> Result<WhereConditionNode>
        + Send
        + Sync
        + 'static,
>;

/// Parses dynamic `@whereConditions` / `@whereHasConditions` GraphQL arguments and
/// compiles recursive `AND` / `OR` / `HAS` condition trees into SQL `laravel::db::Condition`s.
///
/// Mirrors `Nuwave\Lighthouse\WhereConditions\WhereConditionsHandler`.
#[derive(Clone)]
pub struct WhereConditionsHandler {
    operator: Arc<dyn Operator>,
    allow_custom_operators: bool,
}

impl fmt::Debug for WhereConditionsHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WhereConditionsHandler")
            .field("operator_enum", &self.operator.enum_name())
            .field("allow_custom_operators", &self.allow_custom_operators)
            .finish()
    }
}

impl Default for WhereConditionsHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl WhereConditionsHandler {
    /// Creates a [`WhereConditionsHandler`] using the default [`SQLOperator`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            operator: Arc::new(SQLOperator),
            allow_custom_operators: false,
        }
    }

    /// Creates a [`WhereConditionsHandler`] backed by a custom [`Operator`].
    #[must_use]
    pub fn with_operator(operator: Arc<dyn Operator>) -> Self {
        Self {
            operator,
            allow_custom_operators: true,
        }
    }

    /// Builds a [`WhereConditionsHandler`] respecting [`WhereConditionsConfig::allow_custom_operators`].
    pub fn from_config(
        config: &WhereConditionsConfig,
        custom_operator: Option<Arc<dyn Operator>>,
    ) -> Result<Self> {
        match custom_operator {
            Some(op) => {
                if !config.allow_custom_operators && op.enum_name() != "SQLOperator" {
                    return Err(MeridiasBeaconError::directive(
                        "Custom @whereConditions operators are disabled (`where_conditions.allow_custom_operators = false`).",
                    ));
                }
                Ok(Self {
                    operator: op,
                    allow_custom_operators: config.allow_custom_operators,
                })
            }
            None => Ok(Self {
                operator: Arc::new(SQLOperator),
                allow_custom_operators: config.allow_custom_operators,
            }),
        }
    }

    /// Returns the active [`Operator`] implementation.
    #[must_use]
    pub fn operator(&self) -> &dyn Operator {
        self.operator.as_ref()
    }

    /// Returns whether custom operators are enabled on this handler.
    #[must_use]
    pub const fn allows_custom_operators(&self) -> bool {
        self.allow_custom_operators
    }

    /// Parses a coerced GraphQL `WhereConditions` JSON input into a [`WhereConditionNode`],
    /// validating columns against `config` (`columns` / `columnsEnum`).
    pub fn parse_value(
        &self,
        raw: &JsonValue,
        config: &WhereConditionsDirectiveConfig,
    ) -> Result<WhereConditionNode> {
        self.parse_value_with_enums(raw, config, None)
    }

    /// Parses a coerced GraphQL `WhereConditions` JSON input into a [`WhereConditionNode`],
    /// optionally resolving `columnsEnum` members through `enums`.
    pub fn parse_value_with_enums(
        &self,
        raw: &JsonValue,
        config: &WhereConditionsDirectiveConfig,
        enums: Option<&EnumRegistry>,
    ) -> Result<WhereConditionNode> {
        let Some(map) = raw.as_object() else {
            return Err(MeridiasBeaconError::validation(
                "@whereConditions argument must be an input object.",
                [(
                    "where".to_owned(),
                    vec!["Expected an input object for @whereConditions.".to_owned()],
                )].into(),
            ));
        };

        let column = match map.get("column") {
            Some(JsonValue::String(raw_col)) => {
                let resolved = resolve_column_with_enums(raw_col, config, enums)?;
                Some(resolved)
            }
            Some(JsonValue::Null) | None => None,
            Some(_) => {
                return Err(MeridiasBeaconError::validation(
                    "Invalid `column` value in @whereConditions.",
                    [(
                        "column".to_owned(),
                        vec!["`column` must be a string or enum value.".to_owned()],
                    )].into(),
                ));
            }
        };

        let operator = match map.get("operator") {
            Some(JsonValue::String(op)) => {
                if !self.operator.is_valid_operator(op) {
                    return Err(MeridiasBeaconError::validation(
                        format!("Unsupported operator `{op}` in @whereConditions."),
                        [(
                            "operator".to_owned(),
                            vec![format!("Unsupported operator `{op}`.")],
                        )].into(),
                    ));
                }
                Some(op.trim().to_ascii_uppercase())
            }
            Some(JsonValue::Null) | None => {
                if column.is_some() {
                    Some(self.operator.default_operator().to_owned())
                } else {
                    None
                }
            }
            Some(_) => {
                return Err(MeridiasBeaconError::validation(
                    "Invalid `operator` value in @whereConditions.",
                    [(
                        "operator".to_owned(),
                        vec!["`operator` must be an operator enum string.".to_owned()],
                    )].into(),
                ));
            }
        };

        let value = map.get("value").cloned();

        let mut and = Vec::new();
        if let Some(and_val) = map.get("AND")
            && !and_val.is_null()
        {
            let Some(items) = and_val.as_array() else {
                return Err(MeridiasBeaconError::validation(
                    "`AND` in @whereConditions must be a list of condition objects.",
                    [(
                        "AND".to_owned(),
                        vec!["`AND` must be a list of condition objects.".to_owned()],
                    )].into(),
                ));
            };
            for item in items {
                and.push(self.parse_value_with_enums(item, config, enums)?);
            }
        }

        let mut or = Vec::new();
        if let Some(or_val) = map.get("OR")
            && !or_val.is_null()
        {
            let Some(items) = or_val.as_array() else {
                return Err(MeridiasBeaconError::validation(
                    "`OR` in @whereConditions must be a list of condition objects.",
                    [(
                        "OR".to_owned(),
                        vec!["`OR` must be a list of condition objects.".to_owned()],
                    )].into(),
                ));
            };
            for item in items {
                or.push(self.parse_value_with_enums(item, config, enums)?);
            }
        }

        let has = if let Some(has_val) = map.get("HAS")
            && !has_val.is_null()
        {
            Some(Box::new(self.parse_relation_has_object(has_val, enums)?))
        } else {
            None
        };

        Ok(WhereConditionNode {
            column,
            operator,
            value,
            and,
            or,
            has,
        })
    }

    /// Parses a coerced GraphQL `@whereHasConditions` argument value into a [`HasCondition`].
    ///
    /// Supports both:
    /// - Direct condition syntax: `{ column: "status", operator: "EQ", value: "published" }`
    ///   (implicitly `operator: "GTE", amount: 1`)
    /// - Explicit count + nested condition syntax:
    ///   `{ operator: "GTE", amount: 2, condition: { column: "status", value: "published" } }`
    ///   or `{ operator: "EQ", amount: 0 }`.
    pub fn parse_has_value(
        &self,
        raw: &JsonValue,
        default_relation: &str,
        config: &WhereConditionsDirectiveConfig,
        enums: Option<&EnumRegistry>,
    ) -> Result<HasCondition> {
        let relation = config
            .relation
            .as_deref()
            .unwrap_or(default_relation)
            .to_owned();

        let Some(map) = raw.as_object() else {
            return Err(MeridiasBeaconError::validation(
                "@whereHasConditions argument must be an input object.",
                [(
                    "whereHas".to_owned(),
                    vec!["Expected an input object for @whereHasConditions.".to_owned()],
                )].into(),
            ));
        };

        let explicit_count_shape = map.contains_key("amount") || map.contains_key("condition");
        if explicit_count_shape {
            let amount = match map.get("amount") {
                Some(JsonValue::Number(n)) => n.as_i64().ok_or_else(|| {
                    MeridiasBeaconError::validation(
                        "`amount` in @whereHasConditions must be an integer.",
                        [(
                            "amount".to_owned(),
                            vec!["`amount` must be an integer.".to_owned()],
                        )].into(),
                    )
                })?,
                Some(JsonValue::Null) | None => 1,
                Some(_) => {
                    return Err(MeridiasBeaconError::validation(
                        "`amount` in @whereHasConditions must be an integer.",
                        [(
                            "amount".to_owned(),
                            vec!["`amount` must be an integer.".to_owned()],
                        )].into(),
                    ));
                }
            };

            let has_inline_column = map.get("column").is_some_and(|v| !v.is_null());
            let operator = if has_inline_column {
                "GTE".to_owned()
            } else {
                parse_count_operator(map.get("operator"))?
            };

            let condition = if let Some(cond_val) = map.get("condition")
                && !cond_val.is_null()
            {
                Some(Box::new(self.parse_value_with_enums(
                    cond_val, config, enums,
                )?))
            } else if has_inline_column
                || map.get("AND").is_some_and(|v| !v.is_null())
                || map.get("OR").is_some_and(|v| !v.is_null())
                || map.get("HAS").is_some_and(|v| !v.is_null())
            {
                Some(Box::new(self.parse_value_with_enums(raw, config, enums)?))
            } else {
                None
            };

            return Ok(HasCondition {
                relation,
                operator,
                amount,
                condition,
            });
        }

        let node = self.parse_value_with_enums(raw, config, enums)?;
        let condition = if node.is_empty() {
            None
        } else {
            Some(Box::new(node))
        };

        Ok(HasCondition {
            relation,
            operator: "GTE".to_owned(),
            amount: 1,
            condition,
        })
    }

    /// Parses a coerced GraphQL `@whereDoesntHaveConditions` argument value into a
    /// negated [`HasCondition`] (`operator: "LT"`, `amount: 1`).
    ///
    /// An empty input object `{}` produces `condition: None`, matching only parent
    /// records that have no related records at all.
    pub fn parse_doesnt_have_value(
        &self,
        raw: &JsonValue,
        default_relation: &str,
        config: &WhereConditionsDirectiveConfig,
        enums: Option<&EnumRegistry>,
    ) -> Result<HasCondition> {
        let relation = config
            .relation
            .as_deref()
            .map_or_else(|| infer_doesnt_have_relation(default_relation), str::to_owned);

        if !raw.is_object() {
            return Err(MeridiasBeaconError::validation(
                "@whereDoesntHaveConditions argument must be an input object.",
                [(
                    "whereDoesntHave".to_owned(),
                    vec!["Expected an input object for @whereDoesntHaveConditions.".to_owned()],
                )]
                .into(),
            ));
        }

        let node = self.parse_value_with_enums(raw, config, enums)?;
        let condition = if node.is_empty() {
            None
        } else {
            Some(Box::new(node))
        };

        Ok(HasCondition {
            relation,
            operator: "LT".to_owned(),
            amount: 1,
            condition,
        })
    }

    fn parse_relation_has_object(
        &self,
        raw: &JsonValue,
        enums: Option<&EnumRegistry>,
    ) -> Result<HasCondition> {
        let Some(map) = raw.as_object() else {
            return Err(MeridiasBeaconError::validation(
                "`HAS` in @whereConditions must be an input object.",
                [(
                    "HAS".to_owned(),
                    vec!["`HAS` must be an input object.".to_owned()],
                )].into(),
            ));
        };

        let relation = map
            .get("relation")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                MeridiasBeaconError::validation(
                    "`HAS.relation` is required in @whereConditions.",
                    [(
                        "HAS.relation".to_owned(),
                        vec!["`relation` must be a non-empty string.".to_owned()],
                    )].into(),
                )
            })?
            .to_owned();

        let operator = parse_count_operator(map.get("operator"))?;

        let amount = match map.get("amount") {
            Some(JsonValue::Number(n)) => n.as_i64().ok_or_else(|| {
                MeridiasBeaconError::validation(
                    "`HAS.amount` must be an integer.",
                    [(
                        "HAS.amount".to_owned(),
                        vec!["`amount` must be an integer.".to_owned()],
                    )].into(),
                )
            })?,
            Some(JsonValue::Null) | None => 1,
            Some(_) => {
                return Err(MeridiasBeaconError::validation(
                    "`HAS.amount` must be an integer.",
                    [(
                        "HAS.amount".to_owned(),
                        vec!["`amount` must be an integer.".to_owned()],
                    )].into(),
                ));
            }
        };

        let condition = if let Some(cond_val) = map.get("condition")
            && !cond_val.is_null()
        {
            // Nested HAS condition targets the related model (not the parent model's column allowlist).
            let nested_cfg = WhereConditionsDirectiveConfig::default();
            Some(Box::new(self.parse_value_with_enums(
                cond_val,
                &nested_cfg,
                enums,
            )?))
        } else {
            None
        };

        Ok(HasCondition {
            relation,
            operator,
            amount,
            condition,
        })
    }

    /// Compiles a [`WhereConditionNode`] tree into a [`laravel::db::Condition`] scoped to `model`.
    #[cfg(feature = "database")]
    pub fn build_condition(
        &self,
        node: &WhereConditionNode,
        model: &dyn ErasedModel,
        models: &ModelRegistry,
    ) -> Result<Condition> {
        let mut alias_counter = 0usize;
        self.build_condition_in_scope(
            node,
            model,
            model.table_name(),
            models,
            &mut alias_counter,
        )
    }

    /// Compiles a [`HasCondition`] into a correlated SQL `EXISTS` / scalar `COUNT(*)`
    /// [`laravel::db::Condition`] scoped to `model`.
    #[cfg(feature = "database")]
    pub fn build_has_condition(
        &self,
        has: &HasCondition,
        model: &dyn ErasedModel,
        models: &ModelRegistry,
    ) -> Result<Condition> {
        let mut alias_counter = 0usize;
        self.build_has_condition_in_scope(
            has,
            model,
            model.table_name(),
            models,
            &mut alias_counter,
        )
    }

    /// Applies a [`WhereConditionNode`] directly onto a [`laravel::db::Builder<M>`].
    #[cfg(feature = "database")]
    pub fn apply_to_builder<M>(
        &self,
        query: Builder<M>,
        node: &WhereConditionNode,
        model: &dyn ErasedModel,
        models: &ModelRegistry,
    ) -> Result<Builder<M>> {
        if node.is_empty() {
            return Ok(query);
        }
        let cond = self.build_condition(node, model, models)?;
        Ok(query.filter(cond))
    }

    #[cfg(feature = "database")]
    fn build_condition_in_scope(
        &self,
        node: &WhereConditionNode,
        model: &dyn ErasedModel,
        qualifier: &str,
        models: &ModelRegistry,
        alias_counter: &mut usize,
    ) -> Result<Condition> {
        let mut parts: Vec<Condition> = Vec::new();

        if let Some(column) = &node.column {
            let op = node
                .operator
                .as_deref()
                .unwrap_or_else(|| self.operator.default_operator());
            let qualified = qualify_column(qualifier, column);
            parts.push(
                self.operator
                    .apply_condition(&qualified, op, node.value.as_ref())?,
            );
        }

        if !node.and.is_empty() {
            let mut and_parts = Vec::with_capacity(node.and.len());
            for child in &node.and {
                if !child.is_empty() {
                    and_parts.push(self.build_condition_in_scope(
                        child,
                        model,
                        qualifier,
                        models,
                        alias_counter,
                    )?);
                }
            }
            if !and_parts.is_empty() {
                parts.push(db::all(and_parts));
            }
        }

        if !node.or.is_empty() {
            let mut or_parts = Vec::with_capacity(node.or.len());
            for child in &node.or {
                if !child.is_empty() {
                    or_parts.push(self.build_condition_in_scope(
                        child,
                        model,
                        qualifier,
                        models,
                        alias_counter,
                    )?);
                }
            }
            if !or_parts.is_empty() {
                parts.push(db::any(or_parts));
            }
        }

        if let Some(has) = &node.has {
            parts.push(self.build_has_condition_in_scope(
                has,
                model,
                qualifier,
                models,
                alias_counter,
            )?);
        }

        match parts.len() {
            0 => Ok(db::all(std::iter::empty::<Condition>())),
            1 => Ok(parts.pop().expect("single condition")),
            _ => Ok(db::all(parts)),
        }
    }

    #[cfg(feature = "database")]
    fn build_has_condition_in_scope(
        &self,
        has: &HasCondition,
        parent_model: &dyn ErasedModel,
        parent_qualifier: &str,
        models: &ModelRegistry,
        alias_counter: &mut usize,
    ) -> Result<Condition> {
        if let Some((head, rest)) = has.relation.split_once('.') {
            let nested = HasCondition {
                relation: rest.to_owned(),
                operator: "GTE".to_owned(),
                amount: 1,
                condition: has.condition.clone(),
            };
            let rewritten = HasCondition {
                relation: head.to_owned(),
                operator: has.operator.clone(),
                amount: has.amount,
                condition: Some(Box::new(WhereConditionNode::has(nested))),
            };
            return self.build_has_condition_in_scope(
                &rewritten,
                parent_model,
                parent_qualifier,
                models,
                alias_counter,
            );
        }

        let spec = parent_model
            .relation_spec(&has.relation)
            .ok_or_else(|| {
                MeridiasBeaconError::validation(
                    format!(
                        "Unknown relation `{}` on model `{}` in HAS / @whereHasConditions.",
                        has.relation,
                        parent_model.model_name()
                    ),
                    [(
                        "relation".to_owned(),
                        vec![format!(
                            "Relation `{}` is not defined on `{}`.",
                            has.relation,
                            parent_model.model_name()
                        )],
                    )].into(),
                )
            })?
            .clone();

        if spec.kind == RelationKind::MorphTo {
            return self.build_morph_to_has_condition(
                has,
                &spec,
                parent_qualifier,
                models,
                alias_counter,
            );
        }

        let target_model = models.get(&spec.target).ok_or_else(|| {
            MeridiasBeaconError::Execution(format!(
                "Target model `{}` for relation `{}.{}` is not registered.",
                spec.target,
                parent_model.model_name(),
                spec.name
            ))
        })?;

        let id = *alias_counter;
        *alias_counter += 1;
        let target_alias = format!("__lh_has_{id}");

        let mut subquery = build_correlated_subquery(
            &spec,
            parent_model,
            parent_qualifier,
            target_model.as_ref(),
            &target_alias,
            id,
        )?;

        if let Some(del_col) = target_model.soft_delete_column() {
            subquery = subquery.filter(col(format!("{target_alias}.{del_col}")).is_null());
        }

        if let Some(nested) = &has.condition
            && !nested.is_empty()
        {
            let nested_cond = self.build_condition_in_scope(
                nested,
                target_model.as_ref(),
                &target_alias,
                models,
                alias_counter,
            )?;
            subquery = subquery.filter(nested_cond);
        }

        apply_has_count_operator(subquery, &has.operator, has.amount)
    }

    #[cfg(feature = "database")]
    fn build_morph_to_has_condition(
        &self,
        has: &HasCondition,
        spec: &RelationSpec,
        parent_qualifier: &str,
        models: &ModelRegistry,
        alias_counter: &mut usize,
    ) -> Result<Condition> {
        let morph_type_col = spec.effective_morph_type();
        let morph_id_col = spec.effective_morph_id();

        let mut branches = Vec::new();
        for name in models.names() {
            let Some(target_model) = models.get(name) else {
                continue;
            };
            let id = *alias_counter;
            *alias_counter += 1;
            let target_alias = format!("__lh_has_{id}");
            let target_pk = target_model.primary_key();

            let mut sub = db::table(format!("{} as {target_alias}", target_model.table_name()))
                .filter(
                    col(format!("{target_alias}.{target_pk}"))
                        .eq(col(format!("{parent_qualifier}.{morph_id_col}"))),
                );
            if let Some(del_col) = target_model.soft_delete_column() {
                sub = sub.filter(col(format!("{target_alias}.{del_col}")).is_null());
            }
            if let Some(nested) = &has.condition
                && !nested.is_empty()
            {
                let nested_cond = self.build_condition_in_scope(
                    nested,
                    target_model.as_ref(),
                    &target_alias,
                    models,
                    alias_counter,
                )?;
                sub = sub.filter(nested_cond);
            }

            let exists_cond = db::exists(sub.select([db::expr(1)]));
            let morph_match = col(format!("{parent_qualifier}.{morph_type_col}"))
                .eq(target_model.morph_name());
            branches.push(morph_match & exists_cond);
        }

        let any_match = db::any(branches);
        let op = has.operator.trim().to_ascii_uppercase();
        match (op.as_str(), has.amount) {
            ("GTE", 1) | ("GT", 0) | ("EQ", 1) => Ok(any_match),
            ("EQ", 0) | ("LT", 1) | ("LTE", 0) => Ok(!any_match),
            ("GTE", a) if a <= 0 => Ok(db::all(std::iter::empty::<Condition>())),
            ("GT", a) if a >= 1 => Ok(db::any(std::iter::empty::<Condition>())),
            ("GTE", a) if a > 1 => Ok(db::any(std::iter::empty::<Condition>())),
            ("EQ", a) if !(0..=1).contains(&a) => Ok(db::any(std::iter::empty::<Condition>())),
            ("NEQ", 0) => Ok(any_match),
            ("NEQ", 1) => Ok(!any_match),
            ("LTE", a) if a >= 1 => Ok(db::all(std::iter::empty::<Condition>())),
            ("LT", a) if a > 1 => Ok(db::all(std::iter::empty::<Condition>())),
            _ => Ok(any_match),
        }
    }
}

fn resolve_column_with_enums(
    raw_col: &str,
    config: &WhereConditionsDirectiveConfig,
    enums: Option<&EnumRegistry>,
) -> Result<String> {
    if let (Some(enum_name), Some(registry)) = (&config.columns_enum, enums)
        && let Some(gql_enum) = registry.get(enum_name)
    {
        if let Some(JsonValue::String(internal)) = gql_enum.resolve_graphql_name(raw_col) {
            return Ok(internal);
        }
        let mut enriched = config.clone();
        for variant in gql_enum.variants() {
            let internal = variant
                .value
                .as_str()
                .map_or(variant.graphql_name.as_str(), |s| s);
            enriched
                .enum_value_map
                .entry(variant.graphql_name.clone())
                .or_insert_with(|| internal.to_owned());
        }
        return enriched.resolve_column(raw_col);
    }
    config.resolve_column(raw_col)
}

fn parse_count_operator(val: Option<&JsonValue>) -> Result<String> {
    let op = match val {
        Some(JsonValue::String(s)) => s.trim().to_ascii_uppercase(),
        Some(JsonValue::Null) | None => "GTE".to_owned(),
        Some(_) => {
            return Err(MeridiasBeaconError::validation(
                "Invalid count operator in HAS / @whereHasConditions.",
                [(
                    "operator".to_owned(),
                    vec!["`operator` must be a valid SQL comparison operator.".to_owned()],
                )].into(),
            ));
        }
    };
    if matches!(op.as_str(), "EQ" | "NEQ" | "GT" | "GTE" | "LT" | "LTE") {
        Ok(op)
    } else {
        Err(MeridiasBeaconError::validation(
            format!("Unsupported count operator `{op}` in HAS / @whereHasConditions; expected EQ, NEQ, GT, GTE, LT, or LTE."),
            [(
                "operator".to_owned(),
                vec![format!("Unsupported count operator `{op}`.")],
            )].into(),
        ))
    }
}

#[cfg(feature = "database")]
fn qualify_column(qualifier: &str, column: &str) -> String {
    if column.contains('.') {
        column.to_owned()
    } else {
        format!("{qualifier}.{column}")
    }
}

#[cfg(feature = "database")]
fn build_correlated_subquery(
    spec: &RelationSpec,
    parent_model: &dyn ErasedModel,
    parent_qualifier: &str,
    target_model: &dyn ErasedModel,
    target_alias: &str,
    alias_id: usize,
) -> Result<Builder> {
    let target_table_aliased = format!("{} as {target_alias}", target_model.table_name());
    let local_key = spec.effective_local_key(parent_model.primary_key());
    let owner_key = spec.effective_owner_key(target_model.primary_key());

    match spec.kind {
        RelationKind::BelongsTo => {
            let fk = spec.effective_belongs_to_fk();
            Ok(db::table(target_table_aliased).filter(
                col(format!("{target_alias}.{owner_key}"))
                    .eq(col(format!("{parent_qualifier}.{fk}"))),
            ))
        }
        RelationKind::HasOne | RelationKind::HasMany => {
            let fk = spec.effective_has_fk(parent_model.model_name());
            Ok(db::table(target_table_aliased).filter(
                col(format!("{target_alias}.{fk}"))
                    .eq(col(format!("{parent_qualifier}.{local_key}"))),
            ))
        }
        RelationKind::MorphOne | RelationKind::MorphMany => {
            let morph_type = spec.effective_morph_type();
            let morph_id = spec.effective_morph_id();
            Ok(db::table(target_table_aliased).filter(
                col(format!("{target_alias}.{morph_type}")).eq(parent_model.morph_name())
                    & col(format!("{target_alias}.{morph_id}"))
                        .eq(col(format!("{parent_qualifier}.{local_key}"))),
            ))
        }
        RelationKind::BelongsToMany | RelationKind::MorphToMany | RelationKind::MorphedByMany => {
            let pivot_table =
                spec.effective_pivot_table(parent_model.model_name(), target_model.model_name());
            let pivot_alias = format!("__lh_piv_{alias_id}");
            let foreign_pivot = spec.effective_foreign_pivot_key(parent_model.model_name());
            let related_pivot = spec.effective_related_pivot_key(target_model.model_name());

            let mut query = db::table(target_table_aliased)
                .join(
                    format!("{pivot_table} as {pivot_alias}"),
                    col(format!("{pivot_alias}.{related_pivot}"))
                        .eq(col(format!("{target_alias}.{owner_key}"))),
                )
                .filter(
                    col(format!("{pivot_alias}.{foreign_pivot}"))
                        .eq(col(format!("{parent_qualifier}.{local_key}"))),
                );

            if spec.kind == RelationKind::MorphToMany {
                let morph_type = spec.effective_morph_type();
                query = query.filter(
                    col(format!("{pivot_alias}.{morph_type}")).eq(parent_model.morph_name()),
                );
            } else if spec.kind == RelationKind::MorphedByMany {
                let morph_type = spec.effective_morph_type();
                query = query.filter(
                    col(format!("{pivot_alias}.{morph_type}")).eq(target_model.morph_name()),
                );
            }

            Ok(query)
        }
        RelationKind::HasOneThrough | RelationKind::HasManyThrough => {
            let through_table = spec.through_table.as_deref().ok_or_else(|| {
                MeridiasBeaconError::Execution(format!(
                    "Through relation `{}.{}` is missing `through_table`.",
                    parent_model.model_name(),
                    spec.name
                ))
            })?;
            let through_alias = format!("__lh_thr_{alias_id}");
            let first_key = spec
                .first_key
                .clone()
                .unwrap_or_else(|| spec.effective_has_fk(parent_model.model_name()));
            let second_local_key = spec.second_local_key.as_deref().unwrap_or("id");
            let second_key = spec
                .second_key
                .clone()
                .unwrap_or_else(|| format!("{}_id", through_table.trim_end_matches('s')));

            Ok(db::table(target_table_aliased)
                .join(
                    format!("{through_table} as {through_alias}"),
                    col(format!("{target_alias}.{second_key}"))
                        .eq(col(format!("{through_alias}.{second_local_key}"))),
                )
                .filter(
                    col(format!("{through_alias}.{first_key}"))
                        .eq(col(format!("{parent_qualifier}.{local_key}"))),
                ))
        }
        RelationKind::MorphTo => Err(MeridiasBeaconError::Execution(
            "MorphTo must be handled via `build_morph_to_has_condition`.".to_owned(),
        )),
    }
}

#[cfg(feature = "database")]
fn apply_has_count_operator(subquery: Builder, operator: &str, amount: i64) -> Result<Condition> {
    let op = operator.trim().to_ascii_uppercase();
    match (op.as_str(), amount) {
        ("GTE", 1) | ("GT", 0) => Ok(db::exists(subquery.select([db::expr(1)]))),
        ("EQ", 0) | ("LT", 1) | ("LTE", 0) => Ok(!db::exists(subquery.select([db::expr(1)]))),
        ("NEQ", 0) => Ok(db::exists(subquery.select([db::expr(1)]))),
        ("GTE", a) if a <= 0 => Ok(db::all(std::iter::empty::<Condition>())),
        ("LT", a) if a <= 0 => Ok(db::any(std::iter::empty::<Condition>())),
        ("EQ", a) if a < 0 => Ok(db::any(std::iter::empty::<Condition>())),
        _ => {
            let count_expr = db::expr(subquery.select([col("*").count()]));
            match op.as_str() {
                "EQ" => Ok(count_expr.eq(amount)),
                "NEQ" => Ok(count_expr.ne(amount)),
                "GT" => Ok(count_expr.gt(amount)),
                "GTE" => Ok(count_expr.ge(amount)),
                "LT" => Ok(count_expr.lt(amount)),
                "LTE" => Ok(count_expr.le(amount)),
                other => Err(MeridiasBeaconError::validation(
                    format!("Unsupported count operator `{other}` in HAS / @whereHasConditions."),
                    [(
                        "operator".to_owned(),
                        vec![format!("Unsupported count operator `{other}`.")],
                    )].into(),
                )),
            }
        }
    }
}
