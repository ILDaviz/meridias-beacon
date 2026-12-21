//! Grouped integration tests for ORM models, queries, filters, compatibility matrix, `@whereConditions`, and `@orderBy`.

#![forbid(unsafe_code)]

mod database_compatibility_matrix;
mod model_and_scope_macros;
mod order_by;
#[cfg(feature = "database")]
mod orm_models_and_filters;
mod orm_queries_and_filters_e2e;
mod orm_vertical_slice;
#[cfg(feature = "database")]
mod select;
mod where_conditions;
mod where_conditions_and_order_by_e2e;
