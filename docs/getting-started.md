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

`meridias-beacon` is an SDL-first GraphQL server framework built on top of [`laravel-rust`](https://crates.io/crates/laravel-rust) (`0.2.0`). Instead of defining your GraphQL types imperatively in Rust code, you write standard GraphQL Schema Definition Language (`.graphql`) files annotated with Lighthouse directives (`@all`, `@paginate`, `@create`, `@guard`, `@rules`, `@whereConditions`, `@subscription`, and more).

During application boot, `MeridiasBeaconServiceProvider` loads and validates your schema, runs AST manipulators to generate pagination/filtering/federation types, wires auto-discovered models, policies, resolvers, scalars, and validators, and mounts the `POST` and `GET` GraphQL endpoints on Laravel's router.

<a name="installation"></a>
## Installation

Add `meridias-beacon` and `laravel-rust` to your application's `Cargo.toml`. In accordance with `laravel-rust` package conventions, depend on `laravel-rust = "0.2.0"` with `default-features = false` and enable only the features your application needs:

```toml
[package]
name = "my-app"
version = "0.1.0"
edition = "2024"
rust-version = "1.99"

[dependencies]
laravel-rust = { version = "0.2.0", default-features = false, features = ["database-sqlite"] }
meridias-beacon = { version = "0.1.0", default-features = false, features = ["database-sqlite"] }
serde_json = "1"
```

<a name="feature-flags"></a>
### Feature flags

`meridias-beacon` enables `["database"]` by default. You can tailor compilation with Cargo features:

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

`MeridiasBeaconConfig` is a `laravel::config::Section` with typed defaults and `.env` overrides.

<a name="environment-variables"></a>
### Environment variables

| Variable | Default | Description |
| :--- | :--- | :--- |
| `BEACON_ROUTE_URI` | `"/graphql"` | GraphQL HTTP endpoint path |
| `BEACON_ROUTE_NAME` | `"graphql"` | Named route identifier |
| `BEACON_ROUTE_PREFIX` | `""` | Optional route URI prefix |
| `BEACON_ROUTE_DOMAIN` | `None` | Optional domain constraint |
| `BEACON_ROUTE_MIDDLEWARE` | `"AcceptJson"` | Comma-separated route middleware names |
| `BEACON_SCHEMA_PATH` | `"graphql/schema.graphql"` | Root `.graphql` file path |
| `BEACON_SCHEMA_CACHE_ENABLE` | `false` | Enable compiled schema AST caching |
| `BEACON_SCHEMA_CACHE_PATH` | `"bootstrap/cache/beacon-schema.graphql"` | Cached schema file path |
| `BEACON_QUERY_CACHE_ENABLE` | `true` | Enable executable query document cache |
| `BEACON_QUERY_CACHE_TTL` | `1800` | Query cache TTL in seconds |
| `BEACON_GUARDS` | `"web"` | Comma-separated default `@guard` names |
| `BEACON_BATCHLOAD_RELATIONS` | `true` | Enable anti-N+1 relation batch loading |
| `BEACON_TRANSACTIONAL_MUTATIONS` | `true` | Wrap ORM mutations in DB transactions |
| `BEACON_PAGINATION_DEFAULT_COUNT` | `None` | Default `@paginate` page size |
| `BEACON_PAGINATION_MAX_COUNT` | `None` | Maximum `@paginate` page size |
| `BEACON_SECURITY_MAX_QUERY_COMPLEXITY` | `0` | Max query complexity (`0` = unlimited) |
| `BEACON_SECURITY_MAX_QUERY_DEPTH` | `0` | Max query depth (`0` = unlimited) |
| `BEACON_SECURITY_DISABLE_INTROSPECTION` | `false` | Disable `__schema` / `__type` introspection |
| `BEACON_BROADCASTER` | `"reverb"` | Subscription driver (`reverb`, `pusher`, `echo`, `log`) |
| `BEACON_SUBSCRIPTIONS_STORAGE` | `"cache"` | Subscription storage (`cache`, `redis`) |
| `BEACON_SUBSCRIPTIONS_VERSION` | `2` | Subscription extension format (`1` or `2`) |
| `BEACON_TRACING_DRIVER` | `"apollo"` | Tracing driver (`apollo`, `federated`) |
| `BEACON_TRACING_ENABLED` | `false` | Enable global query tracing |
| `BEACON_DEBUG` | `1` | Debug level controlling internal error exposure |

<a name="configuring-via-rust"></a>
### Configuring via Rust

You can customize `MeridiasBeaconConfig` directly on `MeridiasBeaconServiceProvider` or via `Application::configure()`:

```rust
use meridias_beacon::MeridiasBeaconServiceProvider;
use meridias_beacon::config::{PaginationConfig, SecurityConfig};

let provider = MeridiasBeaconServiceProvider::new()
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

Register `MeridiasBeaconServiceProvider` inside `Application::configure().with_providers(...)`:

```rust
use std::process::ExitCode;

use laravel::Application;
use meridias_beacon::MeridiasBeaconServiceProvider;

fn main() -> ExitCode {
    Application::configure()
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(meridias_beacon::include_schema!("graphql/schema.graphql")),
            );
        })
        .run()
}
```

<a name="auto-discovery-vs-explicit-registration"></a>
### Auto-discovery vs explicit registration

By default (`auto_discovery(true)`), `MeridiasBeaconServiceProvider` collects every component annotated with `#[meridias_beacon::model]`, `#[meridias_beacon::policy]`, `#[meridias_beacon::resolver]`, `#[meridias_beacon::directive]`, `#[meridias_beacon::scalar]`, `#[meridias_beacon::enum_type]`, `#[meridias_beacon::validator]`, `#[meridias_beacon::scope]`, `#[meridias_beacon::scopes]`, and `#[meridias_beacon::subscription]` via `inventory`.

You can always register or override components explicitly on `MeridiasBeaconServiceProvider`:

```rust
let provider = MeridiasBeaconServiceProvider::new()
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

2. Implement a `#[meridias_beacon::resolver]`:

```rust
use meridias_beacon::Result;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct HelloArgs {
    name: String,
}

#[meridias_beacon::resolver(name = "Query.hello")]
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
> `MeridiasBeaconServiceProvider` mounts both `POST /graphql` and `GET /graphql` directly on Laravel's router without `/api` prefixing or CSRF middleware.

<a name="console-commands"></a>
## Console Commands

`MeridiasBeaconServiceProvider` registers 16 `beacon:*` commands with `laravel::console`:

- **Schema & caching**: `beacon:validate-schema`, `beacon:print-schema`, `beacon:cache`, `beacon:clear-cache`, `beacon:clear-schema-cache`, `beacon:clear-query-cache`, `beacon:ide-helper`
- **Code generators**: `beacon:query`, `beacon:mutation`, `beacon:subscription`, `beacon:field`, `beacon:directive`, `beacon:scalar`, `beacon:interface`, `beacon:union`, `beacon:validator`

For example, to validate your schema or print the compiled SDL:

```shell
cargo run -- beacon:validate-schema
cargo run -- beacon:print-schema --write
cargo run -- beacon:ide-helper
```
