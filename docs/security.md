# Security, Threat Model & Hardening Guide

This document defines the security model, trust boundaries, shared responsibilities, production defaults, and operational verification procedures for `meridias-beacon`. For vulnerability reporting, see [SECURITY.md](../SECURITY.md).

## 1. Threat Model & Trust Boundaries

| Boundary | Untrusted Inputs | Library Protections |
|---|---|---|
| HTTP GraphQL Endpoint | Query text, JSON/batch payloads, variables, HTTP headers (`Content-Type`, `apollographql-client-*`, `ftv1`) | Body byte cap, media-type check (`application/json` / `multipart/form-data`), empty batch rejection, pre-execution `max_batch_size` and `effective_max_batch_complexity` limits, `ftv1` trace header gating (`TracingConfig::allow_ftv1_header`). |
| Multipart Uploads | `operations`, `map`, file part names, filenames, MIME types, file sizes | Duplicate part rejection, incremental file count / per-file / total byte enforcement (`max_upload_files`, `max_upload_file_bytes`, `max_upload_total_bytes`), `variables.*` / `<idx>.variables.*` map path validation, existing-key-only variable injection, ASCII alphanumeric `UploadedFile::extension()` sanitization, path-traversal rejection in `UploadDirective::store_upload`. |
| GraphQL AST & Cache | Repeated/distinct queries, nested selections, aliases, fragments, `@include`/`@skip` | Rejected queries are never inserted into the parsed-document cache; query cache enforces bounded LRU capacity (`max_documents`, `max_entries`) and active TTL expiration (`prune_expired_documents`, `purge_expired`). |
| Auth, Directives & Execution | Client arguments colliding with `@inject`, nested fields behind fragments/aliases | Pre-resolution auth scans fragments/inline fragments/aliases/`@include`/`@skip`; `@inject` overwrites client inputs (including after `@spread` and `@rename`); async queued mutations re-run `enforce_pre_resolution_auth` with `debug: false`. |
| ORM & Dynamic Filters | `@whereConditions`, `@orderBy`, Relation keys, Global IDs, Federation `_entities` | Strict SQL column identifier check (`is_safe_column_identifier`), parameterized queries, Relay `ensure_schema_node_type` validation against `@node` types, Federation `is_federated_entity_type` + strict `@key` representation matching. |
| Subscriptions & Webhooks | Broadcast channel subscriptions, SSE endpoints, webhook HTTP POST callbacks | Cross-user channel isolation on `/auth` and `/sse/{channel}` (403 on mismatch), constant-time HMAC signature verification (`verify_pusher_webhook_signature`) and timestamp replay window (`webhook_max_age_secs`, 401 on invalid/stale). |
| Errors & Telemetry | Database/cache/upload/broadcaster failures, tracing spans | Internal infrastructure errors map to `MeridiasBeaconError::Internal(...)` (`is_client_safe() == false`) and are redacted when `debug == false` (`BEACON_DEBUG=0` default). |

## 2. Shared Responsibility Matrix

`meridias-beacon` hardens GraphQL execution, but host applications and ingress proxies own perimeter controls:

| Control | Responsibility | Guidance |
|---|---|---|
| TLS / HTTPS termination | Reverse proxy / Ingress | Enforce TLS 1.2+ and HSTS; reject plaintext callbacks handling secrets or bearer tokens. |
| Authentication & Session Binding | Host Application Middleware | Populate `GraphQLContext` authenticated user from verified JWT/session tokens; never trust raw `X-User-Id` headers in production. |
| CORS & CSRF / Origin Checks | Host Application / Proxy | Restrict `Access-Control-Allow-Origin` to trusted origins; require non-simple requests or CSRF tokens on cookie-auth endpoints; validate `Origin`/`Referer` on SSE/WebSocket handshakes. |
| Playground / GraphiQL / Introspection | Host App + `SecurityConfig` | Disable interactive Playground routes in production builds/environments; disable introspection via `SecurityConfig` when schema exposure is undesired. |
| Per-IP / Perimeter Rate Limiting | Proxy + App (`@throttle`) | Apply connection/IP rate limits at ingress; back `@throttle` with a shared Redis/Laravel store in multi-instance deployments (fallback in-memory limiter is per-process only). |
| Request & Upstream Timeouts | HTTP Server / Proxy / DB Pool | Configure server request body read timeouts, DB connection acquire/statement timeouts, and proxy upstream timeouts alongside GraphQL complexity/depth limits. |
| Dependency & Container Hygiene | Operations / CI | Run `cargo audit` / `cargo deny`, keep base images minimal, inject secrets via vault/environment rather than source control. |

## 3. Production Configuration & Breaking Default Changes

Use `MeridiasBeaconConfig::production()` as the baseline for production deployments:

- **`BEACON_DEBUG=0` (`debug: false` by default)**:
  - **Migration note**: Development and test suites that assert raw internal/directive error messages must explicitly enable `BEACON_DEBUG=1` (e.g. local integration tests) instead of relying on permissive defaults.
  - All internal infrastructure errors (`MeridiasBeaconError::Internal`) are redacted to a safe generic message in GraphQL `errors` responses and telemetry spans when `debug == false`.
- **`QueryCacheConfig`**:
  - Bounded `max_documents` and `max_entries` with active TTL pruning prevent unbounded cache growth under high-cardinality distinct or expired queries.
- **`SecurityConfig` & HTTP Controller (`GraphQLService::security()`)**:
  - Enforces query depth, query complexity, batch size (`max_batch_size`), aggregate batch complexity (`effective_max_batch_complexity`), HTTP body cap (`max_body_bytes`), and multipart upload limits (`max_upload_files`, `max_upload_file_bytes`, `max_upload_total_bytes`).
- **`SubscriptionsConfig`**:
  - `MeridiasBeaconConfig::production()` sets `verify_webhook_signature: true` and enforces `webhook_max_age_secs` against `webhook_secret` (`verify_pusher_webhook_signature`) to block forged or replayed webhook deliveries.
- **`TracingConfig`**:
  - `MeridiasBeaconConfig::production()` sets `allow_ftv1_header: false` so untrusted clients cannot trigger on-demand Apollo `ftv1` trace generation via request headers when tracing is disabled.

## 4. Operational Guarantees, Consistency & Multi-Instance Limitations

1. **Cargo Feature Composition (`database`, `search`, `full`)**:
   - Enabling `database`, `search`, or `full` activates upstream `laravel-rust-database` (`0.3.0`), which requires at least one concrete database driver feature (`database-sqlite`, `database-postgres`, or `database-mysql`) to compile. Always pair `database`, `search`, or `full` with the target database driver feature(s) (or `--all-features` during workspace checks).
2. **In-Memory Fallback Stores vs. Multi-Instance Deployments**:
   - The built-in in-memory query cache, `@cache` store, and `@throttle` state are **process-local**. For horizontal scaling across multiple workers/pods, configure shared Redis / `laravel-rust` cache and rate-limit stores; otherwise per-instance limits multiply by replica count and cache invalidations (`@clearCache` / `@cache(tags: [...])`) remain local.
3. **Transactions, Events & Async Mutations**:
   - Mutation DB transactions wrap ORM writes; model/lifecycle events and queued async mutations execute inside the configured Laravel-compatible runtime abstractions. Failures roll back DB changes and surface redacted internal errors to unprivileged clients.
   - Queued async mutations do **not** inherit developer `debug: true` output and re-run `enforce_pre_resolution_auth` against the captured user context before execution.
4. **Tracing & PII Hygiene**:
   - Do not log raw authorization headers, webhook secrets, or unredacted PII in custom `TracingConfig` or observer hooks. When `debug == false`, exception details recorded on spans are sanitized.

## 5. Verification, Monitoring & Periodic Review

- **Monitoring**: Track HTTP `400`/`401`/`403`/`413`/`415`/`429` rates, GraphQL error categories (`internal` vs. `validation` vs. `authentication`), query cache entry/document counts, batch rejection spikes, and webhook verification failures.
- **Automated CI Gates**: `.github/workflows/ci.yml` enforces `permissions: contents: read`, workspace `cargo clippy --all-targets --all-features -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc`, `cargo test --no-default-features`, `cargo test --all-features`, and `examples/blog-api` tests.
- **Periodic & Post-Change Checks**:
  - Re-run `cargo test --all-features --test security_verification --test load_and_soak` after any change to `config`, `http`, `cache`, `execution`, `auth`, `directives`, `subscriptions`, `federation`, or `global_id`.
  - Run `cargo audit` in CI/release environments where `cargo-audit` and advisory database access are available, and re-verify opt-in Postgres/MySQL compatibility matrices (`database-postgres`, `database-mysql`) before releases.
