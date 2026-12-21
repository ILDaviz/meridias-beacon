# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.2] - 2026-12-21

### Fixed

- **GraphQL `ID` scalar serialization**: `ID` and `ID!` fields backed by integer values (`i64`/`u64`) now always serialize as JSON strings (per the GraphQL specification) across both the generic and hoisted fast paths.
- **Paginated query complexity DoS protection**: `MaxQueryComplexityRule` now multiplies `child_complexity` by `first`/`last` (falling back to `defaultCount`/arg default, with saturating arithmetic and `first: 0` costing `1`) on `@paginate` and paginated relation fields (`hasMany`, `belongsToMany`, `hasManyThrough`, `morphMany`, `morphToMany`, `morphedByMany` with `type:`). Explicit `@complexity(...)` directives continue to override the default multiplier.
- **Generator stubs**: Fixed minor stub issues alongside docs/reference updates.

### Performance

- **SQL pushdown & keyset cursors**: Pushed `@orderBy` relation/aggregate clauses and `PaginatedModelsLoader` window queries (`ROW_NUMBER()`/`COUNT(*) OVER`) down to SQL, completed `COUNT(*)` elision across fragments/aliases/`@skip`/`@include`/`first: 0`, and added opt-in `CursorMode::Keyset` (`@paginate(cursorMode: KEYSET)` / `BEACON_PAGINATION_CURSOR_MODE`).
- **Auth, cache & scalar hot paths**: Memoized auth guards per request, skipped guards on unprotected scalars, optimized Redis subscription storage (`MGET`/pipeline), reduced `QueryCache` lock contention, bounded query/subscription logs, and added zero-copy hoisted scalar execution.

### Changed

- **Console CLI commands**: Renamed `beacon:*` console commands to `meridias:*`.
- **Documentation**: Completed user guides, rustdoc, and directives quick reference.

## [0.1.1] - 2026-12-17

### Added

- **`redis` Cargo feature & live `RedisSubscriptionStorage`**: Added optional `redis` feature (`laravel-rust/redis`, included in `full`) backing `RedisSubscriptionStorage` with `laravel::redis`, plus `strict_production()` guardrails on both `CacheSubscriptionStorage` and `RedisSubscriptionStorage`.
- **Ergonomic preludes**: Added slim `meridias_beacon::prelude` and `meridias_beacon::testing::prelude` (`json!`, testing traits, and helpers).
- **Security documentation & verification suites**: Added [SECURITY.md](SECURITY.md), [docs/security.md](docs/security.md), `security_verification`, and `load_and_soak` integration suites.
- **`#[meridias_beacon::resolver]` field resolver registration**: `(root, args, ctx)` resolvers now also register a `FieldResolverRegistration` supporting `ResolvedValue`, `JsonValue`, and `serde::Deserialize` root types as well as `GraphQLContext` injection.

### Performance

- **Zero-`COUNT(*)` pagination fast path**: Forward Relay `@paginate(type: CONNECTION)` queries that do not select `pageInfo { total / lastPage }` now fetch `LIMIT (first + 1)` in a single SQL query, and `@paginate(type: PAGINATOR)` skips `COUNT(*)` when `paginatorInfo` is omitted.
- **SQL `GROUP BY` relation counting**: `CountModelsLoader` (`@count(relation: "...")`) now executes a single aggregated `SELECT <fk>, COUNT(*) ... GROUP BY <fk>` query for unfiltered `HasMany`/`HasOne` relations instead of hydrating full child models into memory.
- **O(1) batch loader cache**: Switched `RelationBatchLoader` internal cache from `BTreeMap` to `HashMap`.
- **Concurrent subscription fan-out**: Added a zero-dependency same-task bounded concurrency combinator (`join_all_bounded`) for `BroadcastSubscriptionJob::execute`, preserving `laravel::context::Context` task-locals on multi-connection network pools.
- **Bounded memory & non-blocking logging**: Replaced unbounded `Vec` recorders in `LifecycleEventBus` and all 4 subscription broadcasters (`LogBroadcaster`, `ReverbBroadcaster`, `PusherBroadcaster`, `EchoBroadcaster`) with bounded `VecDeque` ring buffers (`with_max_recorded(usize)`), added a lock-free `AtomicBool` fast path on `LifecycleEventBus`, and lowered `LogBroadcaster` emission to `tracing::debug!`.
- **Zero-allocation executor fast paths**: Skipped redundant JSON variable coercion round-trips when an operation has no variables, and bypassed `BTreeMap`/`String` allocations in `merge_repeated_fields` when all response keys are distinct.

### Changed

- **Upgraded `laravel-rust` to `0.3.0`**: Updated workspace, `meridias-beacon`, and `examples/blog-api` dependencies and migrations.
- **`include_schema!` enhancements**: Added `# import` whitespace syntax support and pre-declared `scalar _` so schemas using `@whereConditions`, `@whereHasConditions`, and `@orderBy` `_` placeholders validate at compile time.
- **`@inject` scalar coercion**: Context `user.id` / `user_id` values injected via `@inject` now coerce cleanly to `Int` when the target argument, spread input field, or return field is typed as `Int`.

### Security

- **Hardened production defaults (`MeridiasBeaconConfig::production()`)**: Default `BEACON_DEBUG=0` error redaction, bounded `SecurityConfig` defaults (`max_query_complexity = 500`, `max_query_depth = 15`, `max_batch_size = 20`, `max_body_bytes`, and multipart upload limits), bounded LRU+TTL `QueryCache` (`max_documents`, `max_entries`, `CacheFallbackMode::StrictContext`), `SubscriptionsConfig` webhook HMAC-SHA256 verification and replay window (`verify_webhook_signature`, `webhook_max_age_secs`), cross-user channel isolation on `/graphql/subscriptions/{auth,sse/{channel}}`, and `TracingConfig::allow_ftv1_header` gating.

## [0.1.0] - 2026-12-07

### Added

- Initial release of **`meridias-beacon`** and **`meridias-beacon-macros`** (`0.1.0`) for [`laravel-rust`](https://crates.io/crates/laravel-rust) (`0.2.0`), inspired by [`nuwave/lighthouse`](https://github.com/nuwave/lighthouse).
- **SDL-first GraphQL engine**: Schema stitching (`#import` with globs, diamond deduplication, and cycle detection), compile-time `meridias_beacon::include_schema!(...)`, mutable `DocumentAST` with `ASTCache`, `SchemaValidator`, `SchemaPrinter`, and full GraphQL execution (`query`, `mutation`, introspection, batched queries, multipart uploads).
- **119 built-in directives**: Full parity across query/model directives (`@all`, `@find`, `@first`, `@count`, `@aggregate`, `@paginate`, `@bind`, `@scope`, `@builder`), filters (`@eq`, `@neq`, `@in`, `@notIn`, `@like`, `@where`, `@whereKey`, `@whereBetween`, `@whereNotBetween`, `@whereNull`, `@whereNotNull`, `@whereJsonContains`, `@whereConditions`, `@whereHasConditions`), `@orderBy`, all 11 ORM relations with anti-N+1 batch loading, nested mutations (`@create`, `@update`, `@upsert`, `@delete`), soft deletes, argument transforms, validation (`@rules`, `@rulesForArray`, `@validate`, `@validator`), query complexity/depth/throttle security, auth/policies (`@guard`, `@auth`, `@whereAuth`, `@can*`), caching (`@cache`, `@cacheKey`, `@clearCache`, `@cacheControl`), subscriptions (`@subscription`, `@broadcast`), `@async`, `@defer`, Relay `@globalId`/`@node`, Apollo Federation v1/v2 (12 directives), `@search`, `@feature`, and `@tracing`.
- **Proc-macros**: `#[meridias_beacon::model]`, `#[meridias_beacon::policy]`, `#[meridias_beacon::resolver]`, `#[meridias_beacon::directive]`, `#[meridias_beacon::scalar]`, `#[meridias_beacon::enum_type]`, `#[meridias_beacon::validator]`, `#[meridias_beacon::scope]`, `#[meridias_beacon::scopes]`, `#[meridias_beacon::subscription]`, and `include_schema!`.
- **Real-time & enterprise integrations**: Reverb / Pusher / Echo SSE / Log subscription broadcasters, `@defer` `multipart/mixed` incremental streaming, queued `@async` mutations, Apollo/Federated `ftv1` tracing, OpenTelemetry bridge, and all 16 `beacon:*` Artisan console commands.
- **Documentation & example app**: User guides in `docs/` and runnable SQLite showcase in `examples/blog-api`.
