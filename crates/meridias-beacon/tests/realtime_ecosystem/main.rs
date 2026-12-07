//! Grouped integration tests for subscriptions, async mutations, `@defer`, Apollo Federation, global ID, search, feature flags, and tracing.

#![forbid(unsafe_code)]

mod apollo_federation;
mod async_mutations_and_defer;
mod federation_and_ecosystem_e2e;
mod global_id_search_feature_tracing;
mod subscriptions;
mod subscriptions_async_defer_e2e;
