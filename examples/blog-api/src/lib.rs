#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]
//! Complete Blog API showcase structured with `laravel-rust`'s canonical directory layout:
//! - `src/app.rs`: `Application::configure()`, `migrations!`, providers, and seeders
//! - `src/models/`: `User`, `Post`, `Comment`, `Tag` (`#[model]` + `#[meridias_beacon::model]`)
//! - `src/policies/`: `PostPolicy` (`#[meridias_beacon::policy]` + `#[laravel_policy]`)
//! - `src/graphql/`: `MeridiasBeaconServiceProvider` wiring and Reverb subscriptions
//! - `database/migrations/` & `database/seeders/`: embedded Laravel migrations and `#[seeder]`
//! - `graphql/schema.graphql`: SDL-first GraphQL schema

pub mod app;
#[path = "../database/mod.rs"]
pub mod database;
pub mod graphql;
pub mod models;
pub mod policies;
