//! Grouped integration tests for relations, pagination, batch loading, ORM mutations, soft deletes, and nested mutations.

#![forbid(unsafe_code)]

mod mutations_and_nested_e2e;
#[cfg(feature = "database")]
mod nested_mutations;
mod orm_mutations_and_soft_deletes;
mod pagination_and_batch_loader;
mod relation_macros;
mod relations_and_pagination_e2e;
