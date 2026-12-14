# Testing GraphQL APIs

- [Testing Overview](#testing-overview)
- [Sending GraphQL Requests (`MakesGraphQLRequests`)](#sending-graphql-requests-makesgraphqlrequests)
  - [Queries, variables & batch requests](#queries-variables--batch-requests)
  - [`GET` requests & file uploads (`multipart_graphql`)](#get-requests--file-uploads-multipart_graphql)
- [Response Assertions (`GraphQLTestResponseExt`)](#response-assertions-graphqltestresponseext)
- [Inline Test Schemas (`UsesTestSchema` & `TestSchemaProvider`)](#inline-test-schemas-usestestschema--testschemaprovider)
- [Mocking Resolvers (`@mock`, `MocksResolvers`, `MockableResolver`)](#mocking-resolvers-mock-mocksresolvers-mockableresolver)
- [Testing Subscriptions (`TestsSubscriptions` & `SubscriptionTestHelper`)](#testing-subscriptions-testssubscriptions--subscriptiontesthelper)
- [Error Rethrowing & Debug Mode (`RethrowingErrorHandler`)](#error-rethrowing--debug-mode-rethrowingerrorhandler)
- [Refreshing Schema Cache (`RefreshesSchemaCache`)](#refreshing-schema-cache-refreshesschemacache)
- [Testing with SQLite In-Memory & `QueryCounter`](#testing-with-sqlite-in-memory--querycounter)

<a name="testing-overview"></a>
## Testing Overview

`meridias_beacon::testing` integrates directly with `laravel::testing` (`#[laravel::test]`, `Application`, `MakesHttpRequests`) so your tests exercise the full HTTP routing, middleware, validation, authorization, and ORM pipeline without binding a TCP port.

<a name="sending-graphql-requests-makesgraphqlrequests"></a>
## Sending GraphQL Requests (`MakesGraphQLRequests`)

Import `meridias_beacon::testing::prelude::*` (which re-exports `meridias_beacon::prelude::*`, all testing traits/helpers, and `serde_json::json`) to call GraphQL helpers directly on `laravel::Application`:

```rust
use laravel::Application;
use meridias_beacon::testing::prelude::*;

#[laravel::test(app = create_test_app)]
async fn lists_published_posts(app: Application) {
    let resp = app
        .graphql("{ posts(first: 5) { data { id title } } }")
        .await;

    resp.assert_graphql_ok()
        .assert_graphql_data_path("posts.data.0.title", "Rust GraphQL Guide");
}
```

<a name="queries-variables--batch-requests"></a>
### Queries, variables & batch requests

- `app.graphql(query)`: Sends `POST /graphql` with `{ "query": query }`.
- `app.graphql_with_variables(query, variables)`: Sends `POST /graphql` with `{ "query": ..., "variables": ... }`.
- `app.graphql_request(payload)`: Sends an arbitrary JSON payload (`operationName`, `extensions`, etc.).
- `app.graphql_batch(operations)`: Sends a batched array of operations (`[{ "query": ... }, ...]`).

Chain standard `TestRequest` methods like `.header("authorization", "Bearer tok-editor")` before `.await`.

<a name="get-requests--file-uploads-multipart_graphql"></a>
### `GET` requests & file uploads (`multipart_graphql`)

- `app.graphql_get(query)` / `app.graphql_get_with(query, op_name, variables)`: Sends `GET /graphql?query=...`.
- `app.multipart_graphql(operations, map, files)`: Sends a `POST multipart/form-data` request matching the GraphQL Multipart Request spec for `@upload`.

<a name="response-assertions-graphqltestresponseext"></a>
## Response Assertions (`GraphQLTestResponseExt`)

`GraphQLTestResponseExt` extends `laravel::testing::TestResponse` with fluent assertions:

- `graphql_data()` / `graphql_errors()`
- `assert_graphql_ok()` — Asserts HTTP `200`, `"data"` present, and `"errors"` empty
- `assert_graphql_data(expected)` — Asserts exact `"data"` equality
- `assert_graphql_data_path("posts.data.0.title", expected)` — Traverses dot-separated object keys and array indices
- `assert_graphql_error(fragment)` — Asserts at least one error message contains `fragment`
- `assert_graphql_error_category("authorization")` — Asserts `extensions.category` matches
- `assert_graphql_error_count(n)` — Asserts exact error count
- `assert_graphql_validation_error("input.email")` — Asserts `extensions.category == "validation"` and `extensions.validation` contains the field key
- `assert_graphql_batch_count(n)` — Asserts batched JSON array length

<a name="inline-test-schemas-usestestschema--testschemaprovider"></a>
## Inline Test Schemas (`UsesTestSchema` & `TestSchemaProvider`)

Spin up isolated test apps or compiled `ExecutableSchema` instances from inline SDL strings (including virtual `#import` files via `.with_file(...)`):

```rust
use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests, UsesTestSchema};

#[laravel::test]
async fn inline_schema_test() {
    let app = UsesTestSchema::provider("type Query { ping: String! }")
        .with_resolver("Query.ping", |_| async { Ok(serde_json::json!("pong")) })
        .into_application();

    app.graphql("{ ping }")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("ping", "pong");
}
```

<a name="mocking-resolvers-mock-mocksresolvers-mockableresolver"></a>
## Mocking Resolvers (`@mock`, `MocksResolvers`, `MockableResolver`)

Annotate schema fields with `@mock(key: "...")` to stub behavior and assert call counts in tests:

```rust
use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests, MockableResolver, MockResolverService};

let mocks = MockResolverService::new();
let mock = MockableResolver::on(&mocks, "stats").returns_json(serde_json::json!(42));

// Pass `.with_mocks(mocks)` to MeridiasBeaconServiceProvider or UsesTestSchema::provider(...)
mock.assert_called_times(1);
```

<a name="testing-subscriptions-testssubscriptions--subscriptiontesthelper"></a>
## Testing Subscriptions (`TestsSubscriptions` & `SubscriptionTestHelper`)

Use `SubscriptionTestHelper` to extract subscription channels, inspect recorded broadcasts across Reverb/Pusher/Echo/Log, and assert delivery:

```rust
use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests, SubscriptionTestHelper};

let helper = SubscriptionTestHelper::from_app(&app).await;

let sub_resp = app
    .graphql("subscription { postPublished { id title } }")
    .header("authorization", "Bearer tok-reader")
    .await;
sub_resp.assert_graphql_ok();

let channel = SubscriptionTestHelper::extract_channel(&sub_resp.json(), Some("postPublished"))
    .expect("subscription channel");

// Trigger a mutation decorated with @broadcast(subscription: "postPublished")
// ...

helper.assert_broadcasted_count(&channel, 1);
```

<a name="error-rethrowing--debug-mode-rethrowingerrorhandler"></a>
## Error Rethrowing & Debug Mode (`RethrowingErrorHandler`)

Because `BEACON_DEBUG` defaults to `0` (`debug == false`), internal errors (`MeridiasBeaconError::Internal`) are redacted to `"Internal server error"` in GraphQL responses unless debug mode is enabled. In tests:

- Set `("BEACON_DEBUG", "1")` on your test application when asserting raw internal or directive error messages.
- Or register `RethrowingErrorHandler::new()` (panics on non-client-safe internal errors) or `RethrowingErrorHandler::all()` (panics on all GraphQL errors) via `.register_error_handler(...)` or `BEACON_ERROR_HANDLERS=RethrowingErrorHandler` so unexpected errors fail loudly with the full underlying error message.

<a name="refreshing-schema-cache-refreshesschemacache"></a>
## Refreshing Schema Cache (`RefreshesSchemaCache`)

Clear file-based `ASTCache` artifacts before/after tests using `RefreshesSchemaCache::clear_for_app(&app).await` or an RAII `SchemaCacheGuard` (`RefreshesSchemaCache::guard(path)`) that cleans up on drop.

<a name="testing-with-sqlite-in-memory--querycounter"></a>
## Testing with SQLite In-Memory & `QueryCounter`

Configure tests with `("DB_CONNECTION", "sqlite")` and `("DATABASE_URL", "sqlite::memory:")` for fast, zero-external-service test runs. When testing custom relation batching or verifying anti-N+1 behavior, inspect SQL query counts with `meridias_beacon::orm::QueryCounter`.

> **Concurrent SQLite tests**: Plain `sqlite::memory:` creates an isolated database per pooled connection, so concurrent tasks opening additional connections can fail with `no such table`. For concurrent or multi-worker SQLite load tests, use a temporary file URL (`sqlite:///path/to/test.sqlite?mode=rwc`) or shared-cache / single-connection pool settings.
