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
- [HTTP Middleware & Request Context](#http-middleware--request-context)
- [Console Commands](#console-commands)
- [Troubleshooting & Common Pitfalls](#troubleshooting--common-pitfalls)

<a name="introduction"></a>
## Introduction

`meridias-beacon` is an SDL-first GraphQL server framework built on top of [`laravel-rust`](https://crates.io/crates/laravel-rust) (`0.3.0`). Instead of defining your GraphQL types imperatively in Rust code, you write standard GraphQL Schema Definition Language (`.graphql`) files annotated with Lighthouse directives (`@all`, `@paginate`, `@create`, `@guard`, `@rules`, `@whereConditions`, `@subscription`, and more).

During application boot, `MeridiasBeaconServiceProvider` loads and validates your schema, runs AST manipulators to generate pagination/filtering/federation types, wires auto-discovered models, policies, resolvers, scalars, and validators, and mounts the `POST` and `GET` GraphQL endpoints on Laravel's router.

<a name="installation"></a>
## Installation

Add `meridias-beacon` and `laravel-rust` to your application's `Cargo.toml`. In accordance with `laravel-rust` package conventions, depend on `laravel-rust = "0.3.0"` with `default-features = false` and enable only the features your application needs:

```toml
[package]
name = "my-app"
version = "0.1.0"
edition = "2024"
rust-version = "1.99"

[dependencies]
laravel-rust = { version = "0.3.0", default-features = false, features = ["database-sqlite"] }
meridias-beacon = { version = "0.1.2", default-features = false, features = ["database-sqlite"] }
serde_json = "1"
```

> [!IMPORTANT]
> Enabling `database`, `search`, or `full` activates `laravel-rust/database`, which requires at least one concrete driver feature (`database-sqlite`, `database-postgres`, or `database-mysql`) to compile. Always pair `database`, `search`, or `full` with your target database driver feature(s).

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
| `redis` | `laravel-rust/redis` | Live Redis persistence for `RedisSubscriptionStorage` via `laravel::redis` |
| `federation` | — | Apollo Federation v1/v2 (`_service`, `_entities`, `BatchedEntityResolver`) |
| `defer` | — | `@defer` incremental delivery (`multipart/mixed`) |
| `async-mutations` | — | `@async` queued mutations (`AsyncMutationQueue`) |
| `tracing` | — | `@tracing`, `ApolloTracing`, `FederatedTracing` (`ftv1`) |
| `opentelemetry` | `tracing`, `laravel-rust/opentelemetry` | OpenTelemetry span attributes & `OpenTelemetryBridge` |
| `search` | `database`, `laravel-rust/search` | `@search`, `@scoutBuilder`, `LaravelSearchableAdapter` |
| `feature-flags` | — | `@feature` schema visibility & runtime gating |
| `global-id` | — | Relay `@globalId`, `@node`, `Base64GlobalId`, `Query.node` |
| `full` | All non-driver features | Enables `database`, `subscriptions`, `redis`, `federation`, `defer`, `async-mutations`, `tracing`, `search`, `feature-flags`, `global-id`, `opentelemetry` |

<a name="configuration"></a>
## Configuration

`MeridiasBeaconConfig` is a `laravel::config::Section` with typed defaults and `.env` overrides.

<a name="environment-variables"></a>
### Environment variables

| Variable | Default | Description |
| :--- | :--- | :--- |
| `BEACON_ROUTE_URI` | `"/graphql"` | GraphQL HTTP endpoint path (also accepts `BEACON_ROUTE` fallback) |
| `BEACON_ROUTE_NAME` | `"graphql"` | Named route identifier |
| `BEACON_ROUTE_PREFIX` | `""` | Optional route URI prefix |
| `BEACON_ROUTE_DOMAIN` | `None` | Optional domain constraint |
| `BEACON_ROUTE_MIDDLEWARE` | `"AcceptJson"` | Comma-separated route middleware (`AcceptJson`, `AttemptAuthentication`, `EnsureXHR`, `LogGraphQLQueries`) |
| `BEACON_SCHEMA_PATH` | `"graphql/schema.graphql"` | Root `.graphql` file path |
| `BEACON_SCHEMA_CACHE_ENABLE` | `false` | Enable compiled schema AST caching |
| `BEACON_SCHEMA_CACHE_PATH` | `"bootstrap/cache/beacon-schema.graphql"` | Cached schema file path |
| `BEACON_QUERY_CACHE_ENABLE` | `true` | Enable executable query document cache |
| `BEACON_QUERY_CACHE_STORE` | `None` | Optional `laravel::cache` store name for field caching |
| `BEACON_QUERY_CACHE_TTL` | `1800` | Query cache TTL in seconds |
| `BEACON_QUERY_CACHE_MAX_DOCUMENTS` | `1024` | Max parsed documents kept in memory (`0` = unlimited) |
| `BEACON_QUERY_CACHE_MAX_ENTRIES` | `4096` | Max fallback field-cache entries kept in memory (`0` = unlimited) |
| `BEACON_NAMESPACES_MODELS` | `"crate::models"` | Comma-separated model namespaces |
| `BEACON_NAMESPACES_QUERIES` | `"crate::graphql::queries"` | Comma-separated query resolver namespaces |
| `BEACON_NAMESPACES_MUTATIONS` | `"crate::graphql::mutations"` | Comma-separated mutation resolver namespaces |
| `BEACON_ERROR_HANDLERS` | `"AuthenticationErrorHandler,AuthorizationErrorHandler,ValidationErrorHandler,ReportingErrorHandler"` | Comma-separated error handler pipeline (`RethrowingErrorHandler`, `AlwaysReportingErrorHandler`, etc.) |
| `BEACON_GUARDS` | `"web"` | Comma-separated default `@guard` names |
| `BEACON_PAGINATION_DEFAULT_COUNT` | `None` | Default `@paginate` page size |
| `BEACON_PAGINATION_MAX_COUNT` | `100` | Maximum `@paginate` page size |
| `BEACON_ORDER_BY_MOST_RECENT_COLUMN` | `"created_at"` | Default column for `@orderBy` most-recent ordering |
| `BEACON_WHERE_CONDITIONS_ALLOW_CUSTOM_OPERATORS` | `false` | Allow custom `Operator` handlers in `@whereConditions` |
| `BEACON_BATCHLOAD_RELATIONS` | `true` | Enable anti-N+1 relation batch loading |
| `BEACON_TRANSACTIONAL_MUTATIONS` | `true` | Wrap ORM mutations in DB transactions |
| `BEACON_SUBSCRIPTIONS_STORAGE` | `"cache"` | Subscription storage (`cache`, `redis`) |
| `BEACON_BROADCASTER` | `"reverb"` | Subscription driver (`reverb`, `pusher`, `echo`, `log`) |
| `BEACON_SUBSCRIPTIONS_STORAGE_TTL` | `None` | Optional subscriber storage TTL in seconds |
| `BEACON_SUBSCRIPTIONS_EXCLUDE_EMPTY` | `false` | Skip broadcasting when no subscribers match the topic |
| `BEACON_SUBSCRIPTIONS_QUEUE_BROADCASTS` | `false` | Dispatch subscription broadcasts onto `laravel::queue` |
| `BEACON_SUBSCRIPTIONS_BROADCASTS_QUEUE_NAME` | `None` | Optional queue name for queued broadcasts |
| `BEACON_SUBSCRIPTIONS_VERSION` | `2` | Subscription extension format (`1` or `2`) |
| `BEACON_SUBSCRIPTIONS_VERIFY_WEBHOOK_SIGNATURE` | `false` | Require HMAC-SHA256 verification on `/graphql/subscriptions/webhook` (`true` in `production()`) |
| `BEACON_SUBSCRIPTIONS_WEBHOOK_SECRET` | `None` | Explicit HMAC secret for webhooks (defaults to active Reverb/Pusher secret) |
| `BEACON_SUBSCRIPTIONS_WEBHOOK_MAX_AGE` | `300` | Max webhook `time_ms` age in seconds (`0` disables replay window) |
| `BEACON_FEDERATION_ENTITIES_NAMESPACE` | `"crate::graphql::entities"` | Namespace prefix for federated entity resolvers |
| `BEACON_TRACING_DRIVER` | `"apollo"` | Tracing driver (`apollo`, `federated`) |
| `BEACON_TRACING_ENABLED` | `false` | Enable global query tracing |
| `BEACON_TRACING_ALLOW_FTV1_HEADER` | `true` | Allow `apollo-federation-include-trace: ftv1` header (`false` in `production()`) |
| `BEACON_SECURITY_MAX_QUERY_COMPLEXITY` | `500` | Max query complexity (`0` = unlimited) |
| `BEACON_SECURITY_MAX_QUERY_DEPTH` | `15` | Max query depth (`0` = unlimited) |
| `BEACON_SECURITY_DISABLE_INTROSPECTION` | `false` | Disable `__schema` / `__type` introspection (`true` in `production()`) |
| `BEACON_SECURITY_MAX_BATCH_SIZE` | `20` | Max operations in a batched GraphQL request (`0` = unlimited) |
| `BEACON_SECURITY_MAX_BATCH_COMPLEXITY` | `None` | Aggregate batch complexity cap (inherits `max_query_complexity`; `0` = unlimited) |
| `BEACON_SECURITY_MAX_BODY_BYTES` | `2097152` | Max HTTP JSON body size in bytes (2 MiB) |
| `BEACON_SECURITY_MAX_UPLOAD_FILE_BYTES` | `10485760` | Max byte size per uploaded multipart file (10 MiB) |
| `BEACON_SECURITY_MAX_UPLOAD_FILES` | `20` | Max uploaded files per multipart request |
| `BEACON_SECURITY_MAX_UPLOAD_TOTAL_BYTES` | `20971520` | Max combined byte size of uploaded files per request (20 MiB) |
| `BEACON_DEBUG` | `0` | Debug level (`0` redacts internal errors; `> 0` exposes internal details) |

<a name="configuring-via-rust"></a>
### Configuring via Rust

You can customize `MeridiasBeaconConfig` directly on `MeridiasBeaconServiceProvider` or via `Application::configure()`. For production deployments, start from `MeridiasBeaconConfig::production()` (see [Security, Threat Model & Hardening](security.md)):

```rust
use meridias_beacon::prelude::*;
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
        ..Default::default()
    })
    .batchload_relations(true)
    .transactional_mutations(true);
```

> [!TIP]
> `use meridias_beacon::prelude::*;` imports everyday traits, macros, and `MeridiasBeaconServiceProvider` without shadowing `std::result::Result`. Import `meridias_beacon::Result` and `MeridiasBeaconError` explicitly when writing resolvers.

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

3. Boot the server (`cargo run -- serve`) and send a query to `POST /graphql`:

```shell
curl -X POST http://127.0.0.1:8000/graphql \
  -H "Content-Type: application/json" \
  -d '{"query":"{ hello(name: \"Beacon\") }"}'
```

> [!NOTE]
> `MeridiasBeaconServiceProvider` mounts both `POST /graphql` and `GET /graphql` directly on Laravel's router without `/api` prefixing or CSRF middleware.

<a name="http-middleware--request-context"></a>
## HTTP Middleware & Request Context

Configure route middleware with `BEACON_ROUTE_MIDDLEWARE` (or `RouteConfig::middleware`). Built-in middleware:

| Middleware | Behavior |
| :--- | :--- |
| `AcceptJson` | Default. Ensures incoming requests declare `Accept: application/json` so Laravel error/auth handlers always respond with JSON. |
| `AttemptAuthentication` | Resolves the current `laravel::auth` identity or `Authorization: Bearer` token without rejecting guests, attaching `AttemptedAuth` to request extensions. |
| `EnsureXHR` | Blocks simple cross-site requests unless `X-Requested-With: XMLHttpRequest` or `Content-Type: application/json` (on non-`GET`) is present (`EnsureXHR::strict()` requires `X-Requested-With` on every request). |
| `LogGraphQLQueries` | Records executed GraphQL requests (method, URI, operation, status, duration) into the container's shared `GraphQLQueryLog` service. |

Resolvers and directives access request headers, method, URI, authenticated user, and arbitrary JSON attributes via `&dyn GraphQLContext` (constructed from `ContextRequest` in `HttpGraphQLContext` / `UserGraphQLContext`), which also powers `@inject(context: "...")` and `@guard`.

<a name="console-commands"></a>
## Console Commands

`MeridiasBeaconServiceProvider` registers 16 `meridias:*` commands with `laravel::console`:

- **Schema & caching**:
  - `meridias:validate-schema [--schema <path>]` — Stitch and validate the GraphQL schema (including Federation checks when `federation` is enabled).
  - `meridias:print-schema [--federation | -F] [--write | -W] [--output <path>] [--schema <path>]` — Print the compiled SDL (defaults `--output` to `beacon-schema.graphql`).
  - `meridias:cache [--schema <path>] [--cache-path <path>]` — Compile and warm the persistent `ASTCache` file.
  - `meridias:clear-cache [--cache-path <path>]` — Clear both the schema AST cache and the executable query cache.
  - `meridias:clear-schema-cache [--cache-path <path>]` — Clear only the schema AST cache.
  - `meridias:clear-query-cache` — Clear only the parsed-query and `@cache` result cache.
  - `meridias:ide-helper [--dir <dir>] [--schema-directives-file <name>] [--ide-helper-file <name>]` — Generate `schema-directives.graphql` (all built-in + custom directives) and `_ide_helper.rs`.
- **Code generators** (all accept `--dir <path>` and `--force` to overwrite; `meridias:field` also accepts `--type-name <Type>`):
  - `meridias:query <field>`, `meridias:mutation <field>`, `meridias:subscription <field>`, `meridias:field <Type.field>`, `meridias:directive <Name>`, `meridias:scalar <Name>`, `meridias:interface <Name>`, `meridias:union <Name>`, `meridias:validator <Name>`.

For example, to validate your schema, generate IDE helpers, or scaffold a resolver:

```shell
cargo run -- meridias:validate-schema
cargo run -- meridias:print-schema --write --output schema-compiled.graphql
cargo run -- meridias:ide-helper
cargo run -- meridias:query recentPosts
```

<a name="troubleshooting--common-pitfalls"></a>
## Troubleshooting & Common Pitfalls

- **Compile error when enabling `database`, `search`, or `full`**: `laravel-rust/database` requires at least one concrete driver feature. Always pair them with `database-sqlite`, `database-postgres`, or `database-mysql` (e.g. `features = ["full", "database-sqlite"]`).
- **Field fails to resolve between `camelCase` SDL and `snake_case` Rust**: `meridias-beacon` uses strict 1:1 exact name matching with zero implicit case conversion. Add `@rename(attribute: "created_at")` on the SDL field or argument.
- **GraphQL responses only show `"Internal server error"`**: `BEACON_DEBUG` defaults to `0` so internal infrastructure errors are redacted in production. Set `BEACON_DEBUG=1` locally (or register `RethrowingErrorHandler` in tests) to inspect full error details.
- **`no such table` in concurrent SQLite tests**: Plain `sqlite::memory:` creates an isolated database per pooled connection. For concurrent or multi-worker SQLite tests, use a temporary file URL (`sqlite:///path/to/test.sqlite?mode=rwc`).
