# Getting Started

- [Introduction](#introduction)
- [Installation](#installation)
  - [Feature flags](#feature-flags)
- [Configuration](#configuration)
  - [Environment variables](#environment-variables)
  - [Configuring via Rust](#configuring-via-rust)
- [Registering the Service Provider](#registering-the-service-provider)
  - [Auto-discovery vs explicit registration](#auto-discovery-vs-explicit-registration)
- [Your First GraphQL Endpoint](#your-first-graphql-endpoint)
- [Console Commands](#console-commands)

<a name="introduction"></a>
## Introduction

`lighthouse-rust` is an SDL-first GraphQL server framework built on top of [`laravel-rust`](https://crates.io/crates/laravel-rust) (`0.2.0`). Instead of defining your GraphQL types imperatively in Rust code, you write standard GraphQL Schema Definition Language (`.graphql`) files annotated with Lighthouse directives (`@all`, `@paginate`, `@create`, `@guard`, `@rules`, `@whereConditions`, `@subscription`, and more).

During application boot, `LighthouseServiceProvider` loads and validates your schema, runs AST manipulators to generate pagination/filtering/federation types, wires auto-discovered models, policies, resolvers, scalars, and validators, and mounts the `POST` and `GET` GraphQL endpoints on Laravel's router.

<a name="installation"></a>
## Installation

Add `lighthouse` and `laravel-rust` to your application's `Cargo.toml`. In accordance with `laravel-rust` package conventions, depend on `laravel-rust = "0.2.0"` with `default-features = false` and enable only the features your application needs:

```toml
[package]
name = "my-app"
version = "0.1.0"
edition = "2024"
rust-version = "1.99"

[dependencies]
laravel-rust = { version = "0.2.0", default-features = false, features = ["database-sqlite"] }
lighthouse = { version = "0.1.0", default-features = false, features = ["database-sqlite"] }
serde_json = "1"
```

<a name="feature-flags"></a>
### Feature flags

`lighthouse` enables `["database"]` by default. You can tailor compilation with Cargo features:

| Feature | Enables | Purpose |
| :--- | :--- | :--- |
| `database` | `laravel-rust/database` | ORM models (`GraphQLModel`), queries, relations, pagination, mutations |
| `database-sqlite` | `database`, `laravel-rust/database-sqlite` | SQLite database driver |
| `database-postgres` | `database`, `laravel-rust/database-postgres` | PostgreSQL database driver |
| `database-mysql` | `database`, `laravel-rust/database-mysql` | MySQL / MariaDB database driver |
| `subscriptions` | `laravel-rust/reverb` | `@subscription`, `@broadcast`, Reverb/Pusher/Echo SSE/Log drivers |
| `federation` | — | Apollo Federation v1/v2 (`_service`, `_entities`, `BatchedEntityResolver`) |
| `defer` | — | `@defer` incremental delivery (`multipart/mixed`) |
| `async-mutations` | — | `@async` queued mutations (`AsyncMutationQueue`) |
| `tracing` | — | `@tracing`, `ApolloTracing`, `FederatedTracing` (`ftv1`) |
| `opentelemetry` | `tracing`, `laravel-rust/opentelemetry` | OpenTelemetry span attributes & `OpenTelemetryBridge` |
| `search` | `database`, `laravel-rust/search` | `@search`, `@scoutBuilder`, `LaravelSearchableAdapter` |
| `feature-flags` | — | `@feature` schema visibility & runtime gating |
| `global-id` | — | Relay `@globalId`, `@node`, `Base64GlobalId`, `Query.node` |
| `full` | All non-driver features | Enables every optional subsystem above |

<a name="configuration"></a>
## Configuration

`LighthouseConfig` is a `laravel::config::Section` with typed defaults and `.env` overrides.

<a name="environment-variables"></a>
### Environment variables

| Variable | Default | Description |
| :--- | :--- | :--- |
| `LIGHTHOUSE_ROUTE_URI` | `"/graphql"` | GraphQL HTTP endpoint path |
| `LIGHTHOUSE_ROUTE_NAME` | `"graphql"` | Named route identifier |
| `LIGHTHOUSE_ROUTE_PREFIX` | `""` | Optional route URI prefix |
| `LIGHTHOUSE_ROUTE_DOMAIN` | `None` | Optional domain constraint |
| `LIGHTHOUSE_ROUTE_MIDDLEWARE` | `"AcceptJson"` | Comma-separated route middleware names |
| `LIGHTHOUSE_SCHEMA_PATH` | `"graphql/schema.graphql"` | Root `.graphql` file path |
| `LIGHTHOUSE_SCHEMA_CACHE_ENABLE` | `false` | Enable compiled schema AST caching |
| `LIGHTHOUSE_SCHEMA_CACHE_PATH` | `"bootstrap/cache/lighthouse-schema.graphql"` | Cached schema file path |
| `LIGHTHOUSE_QUERY_CACHE_ENABLE` | `true` | Enable executable query document cache |
| `LIGHTHOUSE_QUERY_CACHE_TTL` | `1800` | Query cache TTL in seconds |
| `LIGHTHOUSE_GUARDS` | `"web"` | Comma-separated default `@guard` names |
| `LIGHTHOUSE_BATCHLOAD_RELATIONS` | `true` | Enable anti-N+1 relation batch loading |
| `LIGHTHOUSE_TRANSACTIONAL_MUTATIONS` | `true` | Wrap ORM mutations in DB transactions |
| `LIGHTHOUSE_PAGINATION_DEFAULT_COUNT` | `None` | Default `@paginate` page size |
| `LIGHTHOUSE_PAGINATION_MAX_COUNT` | `None` | Maximum `@paginate` page size |
| `LIGHTHOUSE_SECURITY_MAX_QUERY_COMPLEXITY` | `0` | Max query complexity (`0` = unlimited) |
| `LIGHTHOUSE_SECURITY_MAX_QUERY_DEPTH` | `0` | Max query depth (`0` = unlimited) |
| `LIGHTHOUSE_SECURITY_DISABLE_INTROSPECTION` | `false` | Disable `__schema` / `__type` introspection |
| `LIGHTHOUSE_BROADCASTER` | `"reverb"` | Subscription driver (`reverb`, `pusher`, `echo`, `log`) |
| `LIGHTHOUSE_SUBSCRIPTIONS_STORAGE` | `"cache"` | Subscription storage (`cache`, `redis`) |
| `LIGHTHOUSE_SUBSCRIPTIONS_VERSION` | `2` | Subscription extension format (`1` or `2`) |
| `LIGHTHOUSE_TRACING_DRIVER` | `"apollo"` | Tracing driver (`apollo`, `federated`) |
| `LIGHTHOUSE_TRACING_ENABLED` | `false` | Enable global query tracing |
| `LIGHTHOUSE_DEBUG` | `1` | Debug level controlling internal error exposure |

<a name="configuring-via-rust"></a>
### Configuring via Rust

You can customize `LighthouseConfig` directly on `LighthouseServiceProvider` or via `Application::configure()`:

```rust
use lighthouse::LighthouseServiceProvider;
use lighthouse::config::{PaginationConfig, SecurityConfig};

let provider = LighthouseServiceProvider::new()
    .schema("graphql/schema.graphql")
    .pagination(PaginationConfig {
        default_count: Some(15),
        max_count: Some(100),
    })
    .security(SecurityConfig {
        max_query_complexity: 250,
        max_query_depth: 10,
        disable_introspection: false,
    })
    .batchload_relations(true)
    .transactional_mutations(true);
```

<a name="registering-the-service-provider"></a>
## Registering the Service Provider

Register `LighthouseServiceProvider` inside `Application::configure().with_providers(...)`:

```rust
use std::process::ExitCode;

use laravel::Application;
use lighthouse::LighthouseServiceProvider;

fn main() -> ExitCode {
    Application::configure()
        .with_providers(|providers| {
            providers.add(
                LighthouseServiceProvider::new()
                    .schema_sdl(lighthouse::include_schema!("graphql/schema.graphql")),
            );
        })
        .run()
}
```

<a name="auto-discovery-vs-explicit-registration"></a>
### Auto-discovery vs explicit registration

By default (`auto_discovery(true)`), `LighthouseServiceProvider` collects every component annotated with `#[lighthouse::model]`, `#[lighthouse::policy]`, `#[lighthouse::resolver]`, `#[lighthouse::directive]`, `#[lighthouse::scalar]`, `#[lighthouse::enum_type]`, `#[lighthouse::validator]`, `#[lighthouse::scope]`, `#[lighthouse::scopes]`, and `#[lighthouse::subscription]` via `inventory`.

You can always register or override components explicitly on `LighthouseServiceProvider`:

```rust
let provider = LighthouseServiceProvider::new()
    .auto_discovery(false)
    .schema_sdl(sdl)
    .register_model::<Post>()
    .register_policy::<PostPolicy>()
    .register_resolver("Query.hello", |args| async move {
        let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("world");
        Ok(serde_json::json!(format!("Hello, {name}!")))
    });
```

Explicit registrations always take precedence over auto-discovered entries when names match.

<a name="your-first-graphql-endpoint"></a>
## Your First GraphQL Endpoint

1. Create `graphql/schema.graphql`:

```graphql
type Query {
    hello(name: String = "world"): String!
}
```

2. Implement a `#[lighthouse::resolver]`:

```rust
use lighthouse::Result;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct HelloArgs {
    name: String,
}

#[lighthouse::resolver(name = "Query.hello")]
pub async fn hello(args: HelloArgs) -> Result<String> {
    Ok(format!("Hello, {}!", args.name))
}
```

3. Boot the server (`cargo run`) and send a query to `POST /graphql`:

```shell
curl -X POST http://127.0.0.1:8000/graphql \
  -H "Content-Type: application/json" \
  -d '{"query":"{ hello(name: \"Lighthouse\") }"}'
```

> [!NOTE]
> `LighthouseServiceProvider` mounts both `POST /graphql` and `GET /graphql` directly on Laravel's router without `/api` prefixing or CSRF middleware.

<a name="console-commands"></a>
## Console Commands

`LighthouseServiceProvider` registers 16 `lighthouse:*` commands with `laravel::console`:

- **Schema & caching**: `lighthouse:validate-schema`, `lighthouse:print-schema`, `lighthouse:cache`, `lighthouse:clear-cache`, `lighthouse:clear-schema-cache`, `lighthouse:clear-query-cache`, `lighthouse:ide-helper`
- **Code generators**: `lighthouse:query`, `lighthouse:mutation`, `lighthouse:subscription`, `lighthouse:field`, `lighthouse:directive`, `lighthouse:scalar`, `lighthouse:interface`, `lighthouse:union`, `lighthouse:validator`

For example, to validate your schema or print the compiled SDL:

```shell
cargo run -- lighthouse:validate-schema
cargo run -- lighthouse:print-schema --write
cargo run -- lighthouse:ide-helper
```
