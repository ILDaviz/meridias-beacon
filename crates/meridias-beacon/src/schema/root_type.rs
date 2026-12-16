//! GraphQL root operation types (`Query`, `Mutation`, `Subscription`).

use std::fmt;

use apollo_compiler::ast::OperationType;

/// The three GraphQL root operation types recognized by `meridias-beacon`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RootType {
    /// Root query type (typically `Query`).
    Query,
    /// Root mutation type (typically `Mutation`).
    Mutation,
    /// Root subscription type (typically `Subscription`).
    Subscription,
}

impl RootType {
    /// All three root operation types in specification order.
    pub const ALL: [Self; 3] = [Self::Query, Self::Mutation, Self::Subscription];

    /// Returns the default GraphQL object type name for this root operation.
    #[must_use]
    pub const fn default_type_name(self) -> &'static str {
        match self {
            Self::Query => "Query",
            Self::Mutation => "Mutation",
            Self::Subscription => "Subscription",
        }
    }

    /// Returns the lowercase GraphQL operation keyword (`query`, `mutation`, `subscription`).
    #[must_use]
    pub const fn operation_keyword(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Mutation => "mutation",
            Self::Subscription => "subscription",
        }
    }

    /// Converts to `apollo_compiler::ast::OperationType`.
    #[must_use]
    pub const fn to_operation_type(self) -> OperationType {
        match self {
            Self::Query => OperationType::Query,
            Self::Mutation => OperationType::Mutation,
            Self::Subscription => OperationType::Subscription,
        }
    }

    /// Parses a root type from its default GraphQL type name (`"Query"`, `"Mutation"`, `"Subscription"`).
    #[must_use]
    pub fn from_type_name(name: &str) -> Option<Self> {
        match name {
            "Query" => Some(Self::Query),
            "Mutation" => Some(Self::Mutation),
            "Subscription" => Some(Self::Subscription),
            _ => None,
        }
    }
}

impl From<OperationType> for RootType {
    fn from(op: OperationType) -> Self {
        match op {
            OperationType::Query => Self::Query,
            OperationType::Mutation => Self::Mutation,
            OperationType::Subscription => Self::Subscription,
        }
    }
}

impl fmt::Display for RootType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.default_type_name())
    }
}
