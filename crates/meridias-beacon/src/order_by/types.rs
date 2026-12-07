//! Core types and metadata structures for `@orderBy`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{MeridiasBeaconError, Result};

/// Sort direction parsed from GraphQL `SortOrder` (`ASC` / `DESC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SortDirection {
    /// Ascending order (`ASC`).
    #[default]
    Asc,
    /// Descending order (`DESC`).
    Desc,
}

impl SortDirection {
    /// Parses a GraphQL `SortOrder` enum name (`"ASC"` or `"DESC"`, case-insensitive).
    pub fn from_graphql_name(name: &str) -> Result<Self> {
        match name.trim().to_ascii_uppercase().as_str() {
            "ASC" => Ok(Self::Asc),
            "DESC" => Ok(Self::Desc),
            other => Err(MeridiasBeaconError::validation(
                format!("Invalid SortOrder `{other}`; expected `ASC` or `DESC`."),
                BTreeMap::new(),
            )),
        }
    }

    /// Returns the GraphQL `SortOrder` enum member name (`"ASC"` or `"DESC"`).
    #[must_use]
    pub const fn as_graphql_name(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }

    /// Returns the lowercase SQL keyword (`"asc"` or `"desc"`).
    #[must_use]
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

/// Aggregate functions supported for ordering by related models in `@orderBy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OrderByAggregate {
    /// `COUNT` (does not require `column`).
    Count,
    /// `SUM` (requires `column`).
    Sum,
    /// `AVG` (requires `column`).
    Avg,
    /// `MIN` (requires `column`).
    Min,
    /// `MAX` (requires `column`).
    Max,
}

impl OrderByAggregate {
    /// Parses a GraphQL `AggregateFunction` enum name (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`).
    pub fn from_graphql_name(name: &str) -> Result<Self> {
        match name.trim().to_ascii_uppercase().as_str() {
            "COUNT" => Ok(Self::Count),
            "SUM" => Ok(Self::Sum),
            "AVG" => Ok(Self::Avg),
            "MIN" => Ok(Self::Min),
            "MAX" => Ok(Self::Max),
            other => Err(MeridiasBeaconError::validation(
                format!(
                    "Invalid AggregateFunction `{other}`; expected COUNT, SUM, AVG, MIN, or MAX."
                ),
                BTreeMap::new(),
            )),
        }
    }

    /// Returns the GraphQL `AggregateFunction` enum member name.
    #[must_use]
    pub const fn as_graphql_name(self) -> &'static str {
        match self {
            Self::Count => "COUNT",
            Self::Sum => "SUM",
            Self::Avg => "AVG",
            Self::Min => "MIN",
            Self::Max => "MAX",
        }
    }

    /// Returns `true` when this aggregate requires an explicit `column` (`SUM`, `AVG`, `MIN`, `MAX`).
    #[must_use]
    pub const fn requires_column(self) -> bool {
        !matches!(self, Self::Count)
    }

    /// Converts this aggregate to [`crate::orm::AggregateFunction`].
    #[cfg(feature = "database")]
    #[must_use]
    pub const fn to_orm_aggregate(self) -> crate::orm::AggregateFunction {
        match self {
            Self::Count => crate::orm::AggregateFunction::Count,
            Self::Sum => crate::orm::AggregateFunction::Sum,
            Self::Avg => crate::orm::AggregateFunction::Avg,
            Self::Min => crate::orm::AggregateFunction::Min,
            Self::Max => crate::orm::AggregateFunction::Max,
        }
    }
}

#[cfg(feature = "database")]
impl From<OrderByAggregate> for crate::orm::AggregateFunction {
    fn from(value: OrderByAggregate) -> Self {
        value.to_orm_aggregate()
    }
}

/// Configuration for a single relation entry in `@orderBy(relations: [...])`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OrderByRelationConfig {
    /// Exact relation name on the model.
    pub relation: String,
    /// Optional allowlist of columns on the related model.
    pub columns: Option<Vec<String>>,
    /// Optional GraphQL enum type name listing allowed columns on the related model.
    pub columns_enum: Option<String>,
}

/// Configuration parsed from `@orderBy(columns: [...], columnsEnum: "...", relations: [...])`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OrderByDirectiveConfig {
    /// Optional allowlist of columns on the target model.
    pub columns: Option<Vec<String>>,
    /// Optional GraphQL enum type name listing allowed columns on the target model.
    pub columns_enum: Option<String>,
    /// Optional list of related-model ordering configurations.
    pub relations: Vec<OrderByRelationConfig>,
}

impl OrderByDirectiveConfig {
    /// Returns `true` when no column or relation restrictions are configured.
    #[must_use]
    pub fn is_unrestricted(&self) -> bool {
        self.columns.is_none() && self.columns_enum.is_none() && self.relations.is_empty()
    }
}

/// Parsed runtime ordering clause produced by [`crate::order_by::OrderByHandler`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderByClause {
    /// Order by a column directly on the queried model.
    Column {
        /// Exact database column name.
        column: String,
        /// Sort direction (`Asc` or `Desc`).
        direction: SortDirection,
    },
    /// Order by a column on a related model.
    RelationColumn {
        /// Exact relation name on the parent model.
        relation: String,
        /// Exact column name on the related model.
        column: String,
        /// Sort direction (`Asc` or `Desc`).
        direction: SortDirection,
    },
    /// Order by an aggregate (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`) over a related model.
    RelationAggregate {
        /// Exact relation name on the parent model.
        relation: String,
        /// Aggregate function to evaluate per parent.
        aggregate: OrderByAggregate,
        /// Target column on the related model (optional for `COUNT`, required for others).
        column: Option<String>,
        /// Sort direction (`Asc` or `Desc`).
        direction: SortDirection,
    },
}

impl OrderByClause {
    /// Returns `true` if this clause sorts by a column on the parent model.
    #[must_use]
    pub const fn is_column(&self) -> bool {
        matches!(self, Self::Column { .. })
    }

    /// Returns `true` if this clause sorts by a relation column or relation aggregate.
    #[must_use]
    pub const fn is_relation(&self) -> bool {
        !self.is_column()
    }

    /// Returns the sort direction of this clause.
    #[must_use]
    pub const fn direction(&self) -> SortDirection {
        match self {
            Self::Column { direction, .. }
            | Self::RelationColumn { direction, .. }
            | Self::RelationAggregate { direction, .. } => *direction,
        }
    }
}

/// Metadata persisted in [`crate::ast::DocumentAST::metadata`] for a generated relation
/// ordering input type (`<Prefix><Relation>OrderByRelation`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OrderByRelationMetadata {
    /// Exact relation name on the parent model.
    pub relation: String,
    /// Generated input object type name.
    pub input_type: String,
    /// Column enum type name when `columns` or `columnsEnum` was configured.
    pub column_enum: Option<String>,
    /// Allowlisted internal column names (when `columns` or `columnsEnum` was configured).
    pub allowed_columns: Option<Vec<String>>,
    /// Mapping from GraphQL enum member name to underlying column name.
    pub enum_value_map: BTreeMap<String, String>,
    /// Whether `columnsEnum` was explicitly supplied by the schema author.
    pub uses_custom_enum: bool,
}

/// Metadata persisted in [`crate::ast::DocumentAST::metadata`] for a manipulated `@orderBy`
/// argument, allowing runtime validation to enforce allowlists and `@enum(value: ...)` mappings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OrderByMetadata {
    /// Generated or generic input clause type name (e.g. `OrderByClause` or `QueryPostsOrderByOrderByClause`).
    pub clause_type: String,
    /// Column enum type name when `columns` or `columnsEnum` was configured.
    pub column_enum: Option<String>,
    /// Allowlisted internal column names (when `columns` or `columnsEnum` was configured).
    pub allowed_columns: Option<Vec<String>>,
    /// Mapping from GraphQL enum member name to underlying column name.
    pub enum_value_map: BTreeMap<String, String>,
    /// Whether `columnsEnum` was explicitly supplied by the schema author.
    pub uses_custom_enum: bool,
    /// Per-relation ordering metadata keyed by exact relation name.
    pub relations: BTreeMap<String, OrderByRelationMetadata>,
}
