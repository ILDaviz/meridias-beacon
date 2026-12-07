#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]
//! Complete Blog API showcase structured with `laravel-rust`'s canonical directory layout:
//! - `src/app.rs`: `Application::configure()`, `migrations!`, providers, and seeders
//! - `src/models/`: `User`, `Post`, `Comment`, `Tag` (`#[model]` + `#[lighthouse::model]`)
//! - `src/policies/`: `PostPolicy` (`#[lighthouse::policy]` + `#[laravel_policy]`)
//! - `src/graphql/`: `LighthouseServiceProvider` wiring and Reverb subscriptions
//! - `database/migrations/` & `database/seeders/`: embedded Laravel migrations and `#[seeder]`
//! - `graphql/schema.graphql`: SDL-first GraphQL schema

pub mod app;
#[path = "../database/mod.rs"]
pub mod database;
pub mod graphql;
pub mod models;
pub mod policies;
