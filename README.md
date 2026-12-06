# lighthouse-rust

An SDL-first GraphQL server framework for [Laravel for Rust](https://laravel.com/rust) (`laravel-rust = "0.1.4"`), inspired by [`nuwave/lighthouse`](https://github.com/nuwave/lighthouse).

`lighthouse-rust` pairs a native schema-first GraphQL engine (built on `apollo-compiler` and Tokio) with Laravel Rust's `ServiceProvider`, `#[model]` ORM, `#[policy]` authorization, validation rules, Reverb broadcasting, caching, queues, and console CLI.

## Highlights

- **SDL-First Native Engine**: Your `.graphql` schema is the single source of truth. Built-in AST manipulators rewrite `@paginate`, `@whereConditions`, `@orderBy`, `@softDeletes`, `@node`, and Apollo Federation types automatically.
- **Strict Exact SDL ↔ Rust Matching**: Field and argument names match Rust structs and models 1:1 with zero implicit case conversion; use `@rename(attribute: "...")` whenever SDL names differ.
- **Zero-Ceremony Proc-Macros + Explicit Overrides**: Auto-discover components via `#[lighthouse::model]`, `#[lighthouse::policy]`, `#[lighthouse::resolver]`, `#[lighthouse::directive]`, `#[lighthouse::scalar]`, `#[lighthouse::enum_type]`, `#[lighthouse::validator]`, `#[lighthouse::scope]`, `#[lighthouse::subscription]`, and compile-time `include_schema!("...")`, or register/override explicitly on `LighthouseServiceProvider`.
- **Full ORM & Anti-N+1 Batching**: `@all`, `@find`, `@first`, `@count`, `@aggregate`, `@paginate` (`PAGINATOR`, `SIMPLE`, `CONNECTION`), all 11 relationship directives (`@belongsTo`, `@hasOne`, `@hasMany`, `@belongsToMany`, `*Through`, `Morph*`) with automatic cohort batch loading, nested mutations (`@create`, `@update`, `@upsert`, `@delete`), and soft deletes (`@softDeletes`, `@trashed`, `@restore`, `@forceDelete`).
- **Real-Time & Enterprise Ready**: Laravel Reverb / Pusher / Echo SSE / Log subscriptions (`@subscription`, `@broadcast`), `@defer` incremental `multipart/mixed` streaming, `@async` queued mutations, Apollo Federation v1/v2, Relay `@globalId`/`@node`, `@search`, `@feature`, Apollo/Federated `ftv1` tracing & OpenTelemetry, and all 16 `lighthouse:*` console commands.
- **Strict Rust Safety**: `edition = "2024"`, `rust-version = "1.99"`, `#![forbid(unsafe_code)]`, `missing_docs`, `missing_debug_implementations`, and Clippy clean.

## Quickstart

Add `lighthouse` and `laravel-rust` (`default-features = false`) to `Cargo.toml`:

```toml
[package]
edition = "2024"
rust-version = "1.99"

[dependencies]
laravel-rust = { version = "0.1.4", default-features = false, features = ["database-sqlite"] }
lighthouse = { version = "0.1.0", default-features = false, features = ["database-sqlite"] }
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

Define your `#[model]` + `#[lighthouse::model]` and register `LighthouseServiceProvider`:

```rust
use std::process::ExitCode;

use laravel::Application;
use laravel::model::model;
use lighthouse::LighthouseServiceProvider;

#[lighthouse::model]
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
                LighthouseServiceProvider::new()
                    .schema_sdl(lighthouse::include_schema!("graphql/schema.graphql"))
                    .register_model::<Post>(),
            );
        })
        .run()
}
```

`LighthouseServiceProvider` automatically mounts `POST /graphql` and `GET /graphql` (configurable via `LighthouseConfig` / `LIGHTHOUSE_ROUTE_URI`), loads `.env` overrides, and registers console commands.

## Cargo Feature Flags

`lighthouse` enables `["database"]` by default. For application crates, follow `laravel-rust` conventions by disabling default features and enabling only what you use:

| Feature | Implies | Description |
| :--- | :--- | :--- |
| `default` | `database` | Default feature set |
| `database` | `laravel-rust/database` | Core ORM integration (`GraphQLModel`, `@all`, `@find`, `@paginate`, relations, mutations, `@whereConditions`, `@orderBy`) |
| `database-sqlite` | `database`, `laravel-rust/database-sqlite` | SQLite driver support |
| `database-postgres` | `database`, `laravel-rust/database-postgres` | PostgreSQL driver support |
| `database-mysql` | `database`, `laravel-rust/database-mysql` | MySQL / MariaDB driver support |
| `subscriptions` | `laravel-rust/reverb` | `@subscription`, `@broadcast`, Reverb / Pusher / Echo SSE / Log drivers, `/graphql/subscriptions/*` routes |
| `federation` | — | Apollo Federation v1/v2 (`_service`, `_entities`, `BatchedEntityResolver`, all 12 Federation directives) |
| `defer` | — | `@defer` incremental delivery over `multipart/mixed` |
| `async-mutations` | — | `@async` queued mutations via `AsyncMutationQueue` |
| `tracing` | — | `@tracing`, `ApolloTracing` (`extensions.tracing`), `FederatedTracing` (`ftv1`), `tracing` spans |
| `opentelemetry` | `tracing`, `laravel-rust/opentelemetry` | OpenTelemetry span attributes and bridge (`OpenTelemetryBridge`) |
| `search` | `database`, `laravel-rust/search` | `@search`, `@scoutBuilder`, `SearchRegistry`, `LaravelSearchableAdapter` |
| `feature-flags` | — | `@feature`, `FeatureFlagRegistry`, `IntrospectionFilter` |
| `global-id` | — | Relay `@globalId`, `@node`, `Base64GlobalId`, `NodeRegistry`, `Query.node(id:)` |
| `full` | All non-driver features above | Enables `database`, `subscriptions`, `federation`, `defer`, `async-mutations`, `tracing`, `search`, `feature-flags`, `global-id`, `opentelemetry` |

## Console CLI (`lighthouse:*`)

`LighthouseServiceProvider` registers 16 `laravel::console` commands for schema inspection, caching, and code generation:

- **Schema & Cache**:
  - `lighthouse:validate-schema` — Stitch and validate the GraphQL schema (including Federation rules when `federation` is enabled).
  - `lighthouse:print-schema` — Print the compiled SDL (`--federation`, `--write`).
  - `lighthouse:cache` — Compile and warm the `ASTCache` file.
  - `lighthouse:clear-cache` — Clear both schema AST cache and query cache.
  - `lighthouse:clear-schema-cache` — Clear only the schema AST cache.
  - `lighthouse:clear-query-cache` — Clear only the executable query cache.
  - `lighthouse:ide-helper` — Generate `schema-directives.graphql` (all 119 built-in directives) and `_ide_helper.rs`.
- **Generators**:
  - `lighthouse:query`, `lighthouse:mutation`, `lighthouse:subscription`, `lighthouse:field`, `lighthouse:directive`, `lighthouse:scalar`, `lighthouse:interface`, `lighthouse:union`, `lighthouse:validator`.

## Documentation & Examples

- **Documentation Index**: [docs/README.md](docs/README.md)
  - [Getting Started](docs/getting-started.md)
  - [Schema & Directives](docs/schema.md)
  - [Models, Relations & Pagination](docs/models.md)
  - [Mutations & Nested Writes](docs/mutations.md)
  - [Validation, Rate Limiting & Query Security](docs/validation.md)
  - [Authentication, Authorization & Caching](docs/auth.md)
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
