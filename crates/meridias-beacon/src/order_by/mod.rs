//! Dynamic `@orderBy` AST manipulation, validation, SQL column ordering, and
//! batched relation/aggregate sorting (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`).

pub mod handler;
pub mod manipulator;
pub mod types;

pub use handler::{DEFAULT_MAX_IN_MEMORY_ORDER_BY_ROWS, OrderByHandler};
pub use manipulator::OrderByManipulator;
pub use types::{
    OrderByAggregate, OrderByClause, OrderByDirectiveConfig, OrderByMetadata,
    OrderByRelationConfig, OrderByRelationMetadata, SortDirection,
};
