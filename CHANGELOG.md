# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-07

### Added

- Initial release of **`meridias-beacon`** and **`meridias-beacon-macros`** (`0.1.0`) for [`laravel-rust`](https://crates.io/crates/laravel-rust) (`0.2.0`), inspired by [`nuwave/lighthouse`](https://github.com/nuwave/lighthouse).
- **SDL-first GraphQL engine**: Schema stitching (`#import` with globs, diamond deduplication, and cycle detection), compile-time `meridias_beacon::include_schema!(...)`, mutable `DocumentAST` with `ASTCache`, `SchemaValidator`, `SchemaPrinter`, and full GraphQL execution (`query`, `mutation`, introspection, batched queries, multipart uploads).
- **119 built-in directives**: Full parity across query/model directives (`@all`, `@find`, `@first`, `@count`, `@aggregate`, `@paginate`, `@bind`, `@scope`, `@builder`), filters (`@eq`, `@neq`, `@in`, `@notIn`, `@like`, `@where`, `@whereKey`, `@whereBetween`, `@whereNotBetween`, `@whereNull`, `@whereNotNull`, `@whereJsonContains`, `@whereConditions`, `@whereHasConditions`), `@orderBy`, all 11 ORM relations with anti-N+1 batch loading, nested mutations (`@create`, `@update`, `@upsert`, `@delete`), soft deletes, argument transforms, validation (`@rules`, `@rulesForArray`, `@validate`, `@validator`), query complexity/depth/throttle security, auth/policies (`@guard`, `@auth`, `@whereAuth`, `@can*`), caching (`@cache`, `@cacheKey`, `@clearCache`, `@cacheControl`), subscriptions (`@subscription`, `@broadcast`), `@async`, `@defer`, Relay `@globalId`/`@node`, Apollo Federation v1/v2 (12 directives), `@search`, `@feature`, and `@tracing`.
- **Proc-macros**: `#[meridias_beacon::model]`, `#[meridias_beacon::policy]`, `#[meridias_beacon::resolver]`, `#[meridias_beacon::directive]`, `#[meridias_beacon::scalar]`, `#[meridias_beacon::enum_type]`, `#[meridias_beacon::validator]`, `#[meridias_beacon::scope]`, `#[meridias_beacon::scopes]`, `#[meridias_beacon::subscription]`, and `include_schema!`.
- **Real-time & enterprise integrations**: Reverb / Pusher / Echo SSE / Log subscription broadcasters, `@defer` `multipart/mixed` incremental streaming, queued `@async` mutations, Apollo/Federated `ftv1` tracing, OpenTelemetry bridge, and all 16 `beacon:*` Artisan console commands.
- **Documentation & example app**: User guides in `docs/` and runnable SQLite showcase in `examples/blog-api`.
