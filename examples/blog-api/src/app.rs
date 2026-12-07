//! Application bootstrapping matching `laravel-rust`'s canonical `src/app.rs` entrypoint.

use laravel::Application;
use laravel::foundation::ApplicationBuilder;

laravel::db::migrations!(fn migrations = "database/migrations");

/// Configures the Blog API application with embedded migrations, seeders, and `LighthouseServiceProvider`.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_providers(|providers| {
            providers.add(crate::graphql::blog_lighthouse_provider());
        })
        .with_seeders(|seeders, _| {
            seeders.discover(env!("CARGO_CRATE_NAME"));
        })
}

/// Builds an isolated [`Application`] for `#[laravel::test]` integration tests.
///
/// Uses `"sqlite::memory:"` so tests stay fast and cross-platform; each test runs
/// the embedded `database/migrations/` and default `#[seeder(default)]` via `migrate --seed`.
#[must_use]
pub fn create_test_app() -> Application {
    configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .create()
}
