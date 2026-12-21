# meridias-beacon 

> PRE - ALPHA

An SDL-first GraphQL server framework for [Laravel Rust](https://crates.io/crates/laravel-rust) (`laravel-rust = "0.3.0"`), inspired by [`nuwave/lighthouse`](https://github.com/nuwave/lighthouse).

`meridias-beacon` pairs a native schema-first GraphQL engine (built on `apollo-compiler` and Tokio) with Laravel Rust's `ServiceProvider`, `#[model]` ORM, `#[policy]` authorization, validation rules, Reverb broadcasting, caching, queues, and console CLI.

## Highlights

- **SDL-First Native Engine**: Your `.graphql` schema is the single source of truth. Built-in AST manipulators rewrite `@paginate`, `@whereConditions`, `@orderBy`, `@softDeletes`, `@node`, and Apollo Federation types automatically.
- **Strict Exact SDL ↔ Rust Matching**: Field and argument names match Rust structs and models 1:1 with zero implicit case conversion; use `@rename(attribute: "...")` whenever SDL names differ.
- **Zero-Ceremony Proc-Macros + Explicit Overrides**: Auto-discover components via `#[meridias_beacon::model]`, `#[meridias_beacon::policy]`, `#[meridias_beacon::resolver]`, `#[meridias_beacon::directive]`, `#[meridias_beacon::scalar]`, `#[meridias_beacon::enum_type]`, `#[meridias_beacon::validator]`, `#[meridias_beacon::scope]`, `#[meridias_beacon::subscription]`, and compile-time `include_schema!("...")`, or register/override explicitly on `MeridiasBeaconServiceProvider`.
- **Full ORM & Anti-N+1 Batching**: `@all`, `@find`, `@first`, `@count`, `@aggregate`, `@paginate` (`PAGINATOR`, `SIMPLE`, `CONNECTION`), all 11 relationship directives (`@belongsTo`, `@hasOne`, `@hasMany`, `@belongsToMany`, `*Through`, `Morph*`) with automatic cohort batch loading, nested mutations (`@create`, `@update`, `@upsert`, `@delete`), and soft deletes (`@softDeletes`, `@trashed`, `@restore`, `@forceDelete`).
- **Real-Time & Enterprise Ready**: Laravel Reverb / Pusher / Echo SSE / Log subscriptions (`@subscription`, `@broadcast`), `@defer` incremental `multipart/mixed` streaming, `@async` queued mutations, Apollo Federation v1/v2, Relay `@globalId`/`@node`, `@search`, `@feature`, Apollo/Federated `ftv1` tracing & OpenTelemetry, and all 16 `meridias:*` console commands.
- **Strict Rust Safety**: `edition = "2024"`, `rust-version = "1.99"`, `#![forbid(unsafe_code)]`, `missing_docs`, `missing_debug_implementations`, and Clippy clean.

## Quickstart

Add `meridias-beacon` and `laravel-rust` (`default-features = false`) to `Cargo.toml`. Because `database` activates `laravel-rust/database`, always enable at least one concrete database driver feature (`database-sqlite`, `database-postgres`, or `database-mysql`):

```toml
[package]
edition = "2024"
rust-version = "1.99"

[dependencies]
laravel-rust = { version = "0.3.0", default-features = false, features = ["database-sqlite"] }
meridias-beacon = { version = "0.1.2", default-features = false, features = ["database-sqlite"] }
serde_json = "1"
```

Define your `graphql/schema.graphql`:

```graphql
type Post {
    id: ID!
    title: String!
    published: Boolean!
    createdAt: String! @rename(attribute: "created_at")
}

type Query {
    posts(published: Boolean @eq): [Post!]! @paginate(defaultCount: 10)
    post(id: ID! @eq): Post @find
}
```

Define your `#[model]` + `#[meridias_beacon::model]` and register `MeridiasBeaconServiceProvider`:

```rust
use std::process::ExitCode;

use laravel::Application;
use laravel::model::model;
use meridias_beacon::MeridiasBeaconServiceProvider;

#[meridias_beacon::model]
#[model(table = "posts")]
pub struct Post {
    pub id: i64,
    pub title: String,
    pub published: bool,
    pub created_at: String,
}

fn main() -> ExitCode {
    Application::configure()
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(meridias_beacon::include_schema!("graphql/schema.graphql"))
                    .register_model::<Post>(),
            );
        })
        .run()
}
```

`MeridiasBeaconServiceProvider` automatically mounts `POST /graphql` and `GET /graphql` (configurable via `MeridiasBeaconConfig` / `BEACON_ROUTE_URI`), loads `.env` overrides, and registers console commands.

Configure `.env` (for example `DB_CONNECTION=sqlite` and `DATABASE_URL=sqlite:database.sqlite?mode=rwc`), run your database migrations (`cargo run -- migrate`), and start the HTTP server:

```shell
cargo run -- serve
```

> See [examples/blog-api](examples/blog-api/README.md) for a complete, runnable application with migrations, seeders, authentication, policies, nested mutations, and subscriptions.

## Cargo Feature Flags

`meridias-beacon` enables `["database"]` by default. For application crates, follow `laravel-rust` conventions by disabling default features and enabling only what you use:

| Feature | Implies | Description |
| :--- | :--- | :--- |
| `default` | `database` | Default feature set |
| `database` | `laravel-rust/database` | Core ORM integration (`GraphQLModel`, `@all`, `@find`, `@paginate`, relations, mutations, `@whereConditions`, `@orderBy`) |
| `database-sqlite` | `database`, `laravel-rust/database-sqlite` | SQLite driver support |
| `database-postgres` | `database`, `laravel-rust/database-postgres` | PostgreSQL driver support |
| `database-mysql` | `database`, `laravel-rust/database-mysql` | MySQL / MariaDB driver support |
| `subscriptions` | `laravel-rust/reverb` | `@subscription`, `@broadcast`, Reverb / Pusher / Echo SSE / Log drivers, `/graphql/subscriptions/*` routes |
| `redis` | `laravel-rust/redis` | Live Redis persistence for `RedisSubscriptionStorage` via `laravel::redis` |
| `federation` | — | Apollo Federation v1/v2 (`_service`, `_entities`, `BatchedEntityResolver`, all 12 Federation directives) |
| `defer` | — | `@defer` incremental delivery over `multipart/mixed` |
| `async-mutations` | — | `@async` queued mutations via `AsyncMutationQueue` |
| `tracing` | — | `@tracing`, `ApolloTracing` (`extensions.tracing`), `FederatedTracing` (`ftv1`), `tracing` spans |
| `opentelemetry` | `tracing`, `laravel-rust/opentelemetry` | OpenTelemetry span attributes and bridge (`OpenTelemetryBridge`) |
| `search` | `database`, `laravel-rust/search` | `@search`, `@scoutBuilder`, `SearchRegistry`, `LaravelSearchableAdapter` |
| `feature-flags` | — | `@feature`, `FeatureFlagRegistry`, `IntrospectionFilter` |
| `global-id` | — | Relay `@globalId`, `@node`, `Base64GlobalId`, `NodeRegistry`, `Query.node(id:)` |
| `full` | All non-driver features above | Enables `database`, `subscriptions`, `redis`, `federation`, `defer`, `async-mutations`, `tracing`, `search`, `feature-flags`, `global-id`, `opentelemetry` |

## Console CLI (`meridias:*`)

`MeridiasBeaconServiceProvider` registers 16 `laravel::console` commands for schema inspection, caching, and code generation:

- **Schema & Cache**:
  - `meridias:validate-schema` — Stitch and validate the GraphQL schema (including Federation rules when `federation` is enabled).
  - `meridias:print-schema` — Print the compiled SDL (`--federation`, `--write`).
  - `meridias:cache` — Compile and warm the `ASTCache` file.
  - `meridias:clear-cache` — Clear both schema AST cache and query cache.
  - `meridias:clear-schema-cache` — Clear only the schema AST cache.
  - `meridias:clear-query-cache` — Clear only the executable query cache.
  - `meridias:ide-helper` — Generate `schema-directives.graphql` (all 119 built-in directives) and `_ide_helper.rs`.
- **Generators**:
  - `meridias:query`, `meridias:mutation`, `meridias:subscription`, `meridias:field`, `meridias:directive`, `meridias:scalar`, `meridias:interface`, `meridias:union`, `meridias:validator`.

## Documentation & Examples

- **Documentation Index**: [docs/README.md](docs/README.md)
  - [Getting Started](docs/getting-started.md)
  - [Schema & Directives](docs/schema.md)
  - [Directives Quick Reference](docs/directives-reference.md)
  - [Models, Relations & Pagination](docs/models.md)
  - [Mutations & Nested Writes](docs/mutations.md)
  - [Validation, Rate Limiting & Query Security](docs/validation.md)
  - [Authentication, Authorization & Caching](docs/auth.md)
  - [Security, Threat Model & Hardening](docs/security.md) ([Security Policy](SECURITY.md))
  - [Subscriptions, Async Mutations & `@defer`](docs/subscriptions.md)
  - [Federation, Global ID, Search, Feature Flags & Tracing](docs/federation.md)
  - [Testing GraphQL APIs](docs/testing.md)
- **Complete Runnable Example**: [examples/blog-api](examples/blog-api/README.md) — SQLite Blog API with auth/policies, offset & cursor pagination, nested mutations, `@whereConditions`/`@orderBy`, and Laravel Reverb subscriptions.

## Verification Commands

```shell
# Core workspace tests & lints
cargo test --no-default-features
cargo test --all-features
cargo clippy --all-targets --all-features -- -D warnings

# Standalone Blog API example
cargo test --manifest-path examples/blog-api/Cargo.toml
cargo clippy --manifest-path examples/blog-api/Cargo.toml --all-targets -- -D warnings
```

## License

MIT
