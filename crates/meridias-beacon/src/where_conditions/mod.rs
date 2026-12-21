//! Dynamic `@whereConditions`, `@whereHasConditions`, and
//! `@whereDoesntHaveConditions` query filtering.
//!
//! Provides:
//! - [`Operator`] trait & default [`SQLOperator`] covering all 14 SQL operators
//!   (`EQ`, `NEQ`, `GT`, `GTE`, `LT`, `LTE`, `LIKE`, `NOT_LIKE`, `IN`, `NOT_IN`,
//!   `BETWEEN`, `NOT_BETWEEN`, `IS_NULL`, `IS_NOT_NULL`).
//! - [`WhereConditionNode`], [`HasCondition`], [`WhereConditionsDirectiveConfig`],
//!   [`WhereConditionsDirective`], [`WhereHasConditionsDirective`], and
//!   [`WhereDoesntHaveConditionsDirective`].
//! - [`WhereConditionsManipulator`], [`WhereHasConditionsManipulator`], and
//!   [`WhereDoesntHaveConditionsManipulator`] generating `WhereConditions` /
//!   `WhereHasConditions` / `WhereDoesntHaveConditions` / `WhereConditionsRelation` /
//!   `<Prefix>Column` types in the AST.
//! - [`WhereConditionsHandler`] parsing arguments, enforcing `columns` / `columnsEnum`
//!   allowlists, and compiling recursive `AND` / `OR` / `HAS` trees into `laravel::db::Condition`.

pub mod handler;
pub mod manipulator;
pub mod operator;
pub mod types;

pub use handler::{WhereConditionsHandler, WhereConditionsHandlerCallback};
pub use manipulator::{
    WhereConditionsManipulator, WhereDoesntHaveConditionsManipulator, WhereHasConditionsManipulator,
};
pub use operator::{Operator, SQL_OPERATOR_ENUM_SDL, SQLOperator};
pub use types::{
    HasCondition, WHERE_CONDITIONS_DIRECTIVE_SDL, WHERE_DOESNT_HAVE_CONDITIONS_DIRECTIVE_SDL,
    WHERE_HAS_CONDITIONS_DIRECTIVE_SDL, WhereConditionNode, WhereConditionsDirective,
    WhereConditionsDirectiveConfig, WhereDoesntHaveConditionsDirective,
    WhereHasConditionsDirective, column_to_enum_member, infer_doesnt_have_relation,
};
