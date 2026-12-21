# Federation, Relay Global ID, Search, Feature Flags & Tracing

- [Apollo Federation v1 & v2 (`federation`)](#apollo-federation-v1--v2-federation)
  - [Federated SDL & directives](#federated-sdl--directives)
  - [Router trust model](#router-trust-model)
  - [Entity resolvers & batching (`BatchedEntityResolver`)](#entity-resolvers--batching-batchedentityresolver)
  - [Subgraph SDL printing (`FederationPrinter`)](#subgraph-sdl-printing-federationprinter)
- [Relay Global Object Identification (`global-id`)](#relay-global-object-identification-global-id)
  - [`@globalId` encoding and decoding](#globalid-encoding-and-decoding)
  - [`@node` and `Query.node(id: ID!)`](#node-and-querynodeid-id)
- [Full-Text Search (`search`)](#full-text-search-search)
- [Feature Flags (`feature-flags`)](#feature-flags-feature-flags)
- [Tracing & OpenTelemetry (`tracing` & `opentelemetry`)](#tracing--opentelemetry-tracing--opentelemetry)

<a name="apollo-federation-v1--v2-federation"></a>
## Apollo Federation v1 & v2 (`federation`)

Enable the `federation` feature on `meridias-beacon`:

```toml
meridias-beacon = { version = "0.1.2", default-features = false, features = ["federation", "database-sqlite"] }
```

<a name="federated-sdl--directives"></a>
### Federated SDL & directives

`DEFAULT_SCHEMA` includes all 12 core Apollo Federation v1 & v2 directives (`@key`, `@external`, `@requires`, `@provides`, `@extends`, `@shareable`, `@inaccessible`, `@override`, `@tag`, `@link`, `@composeDirective`, and `@interfaceObject`) plus the 8 Apollo Federation v2 router directives (`@authenticated`, `@requiresScopes`, `@policy`, `@context`, `@fromContext`, `@cost`, `@listSize`, and `@cacheTag`). `@tag` is also supported on `SCHEMA`.

```graphql
extend schema
    @link(
        url: "https://specs.apollo.dev/federation/v2.12",
        for: EXECUTION,
        import: [
            "@authenticated",
            "@cacheTag",
            "@composeDirective",
            "@context",
            "@cost",
            "@extends",
            "@external",
            "@fromContext",
            "@inaccessible",
            "@interfaceObject",
            "@key",
            "@listSize",
            "@override",
            "@policy",
            "@provides",
            "@requires",
            "@requiresScopes",
            "@shareable",
            "@tag"
        ]
    )

type Product
    @key(fields: "id")
    @shareable
    @authenticated
    @cacheTag(format: "product-{$key.id}")
    @tag(name: "catalog") {
    id: ID!
    sku: String!
    name: String! @requiresScopes(scopes: [["read:products"], ["admin"]])
    price: Int! @override(from: "legacy-catalog", label: "percent(100)") @cost(weight: 2)
    secretMargin: Int @inaccessible
}
```

Use Federation v2.5+ for `@authenticated` and `@requiresScopes`, v2.6+ for `@policy`, v2.7+ for `@override(label:)`, v2.8+ for `@context` and `@fromContext`, v2.9+ for `@cost` and `@listSize`, and v2.12+ for `@cacheTag`.

Using any of the 8 import-gated Federation v2 directives without importing it through a Federation v2 `@link` returns a schema validation error during schema build/validation instead of silently dropping it from `_service.sdl` (which could leave a restricted field public). Application-defined directives sharing the same name remain allowed and are preserved as custom directives.

When federated types are present, `ASTManipulator` automatically injects `_Any`, `_Service`, `_Entity`, `Query._service: _Service!`, and `Query._entities(representations: [_Any!]!): [_Entity]!`. `FederationSchemaValidator` validates `@key`, `@requires`, `@provides`, `@override`, `@external`, `@extends`, `@inaccessible`, `@interfaceObject`, `@link` imports, and the arguments of imported Federation v2 router directives.

<a name="router-trust-model"></a>
#### Router trust model

`meridias-beacon` does **not** enforce `@authenticated`, `@requiresScopes`, or `@policy`—the Apollo Router does. The subgraph trusts that every incoming request has passed through the router. If clients can reach the subgraph directly without going through the router, none of these directives are enforced and the annotated fields are effectively public.

Ensure the subgraph is only reachable by the router (for example, via network policies, mTLS, or a shared secret header), and combine Federation authorization directives with `meridias-beacon`'s own `@guard` and `@can` directives for defense in depth:

```graphql
type User @key(fields: "id") {
    id: ID!
    email: String! @authenticated @guard
    salary: Int @policy(policies: [["payroll:read"]]) @can(ability: "viewSalary")
}
```

<a name="entity-resolvers--batching-batchedentityresolver"></a>
### Entity resolvers & batching (`BatchedEntityResolver`)

Register single or batched entity resolvers on `MeridiasBeaconServiceProvider`:

```rust
use meridias_beacon::execution::ResolvedValue;
use meridias_beacon::MeridiasBeaconServiceProvider;
use serde_json::{Value as JsonValue, json};

let provider = MeridiasBeaconServiceProvider::new()
    .schema_sdl(sdl)
    .register_batched_entity_resolver_fn("Product", |reps, _ctx| async move {
        let results = reps
            .into_iter()
            .map(|rep| {
                let id = rep.get("id").and_then(JsonValue::as_str).unwrap_or("0");
                ResolvedValue::from_json(json!({
                    "__typename": "Product",
                    "id": id,
                    "sku": format!("SKU-{id}"),
                    "price": 100
                }))
            })
            .collect();
        Ok(results)
    });
```

`EntityResolverProvider` groups interleaved `_entities` representations by `__typename` into a single batched call per type while preserving the exact input order. For ORM models (`#[meridias_beacon::model]`), if no custom entity resolver is registered, `EntityResolverProvider` automatically falls back to querying the registered `ModelRegistry` by key fields.

<a name="subgraph-sdl-printing-federationprinter"></a>
### Subgraph SDL printing (`FederationPrinter`)

`Query._service { sdl }` (and `meridias:print-schema --federation`) uses `FederationPrinter` to emit clean subgraph SDL preserving `@link` and Federation directives while stripping internal directives and boilerplate (`_Service`, `_Any`, `_Entity`).

<a name="relay-global-object-identification-global-id"></a>
## Relay Global Object Identification (`global-id`)

Enable the `global-id` feature for Relay `@globalId` and `@node`.

<a name="globalid-encoding-and-decoding"></a>
### `@globalId` encoding and decoding

`Base64GlobalId` encodes `(TypeName, id)` as RFC 4648 base64 `"TypeName:id"`:

```graphql
type Account @node {
    id: ID! @globalId
    name: String!
}

type Query {
    account(id: ID! @globalId(decode: "ID")): Account
    inspect(id: ID! @globalId(decode: "ARRAY")): String!
}
```

- Output fields annotated with `@globalId` automatically encode local IDs into Relay global IDs.
- Argument/input fields annotated with `@globalId(decode: "ID" | "TYPE" | "ARRAY")` decode incoming global IDs into the local ID (`"ID"`), the type name (`"TYPE"`), or `["TypeName", "id"]` (`"ARRAY"`).

<a name="node-and-querynodeid-id"></a>
### `@node` and `Query.node(id: ID!)`

`NodeManipulator` injects `interface Node { id: ID! }` and `Query.node(id: ID!): Node` whenever any type has `@node`. Register custom lookup callbacks via `MeridiasBeaconServiceProvider::register_node_resolver("Account", |id, ctx| ...)`—or let `NodeRegistry` fall back automatically to `ModelRegistry` for `#[meridias_beacon::model]` types!

<a name="full-text-search-search"></a>
## Full-Text Search (`search`)

Enable the `search` feature (`database` + `laravel-rust/search`) to use `@search` and `@scoutBuilder`:

```graphql
type Query {
    articles(
        q: String! @search(within: "articles")
        published: Boolean @scoutBuilder(method: "onlyPublished")
    ): [Article!]! @paginate(defaultCount: 10)
}
```

Register a `SearchEngineAdapter` (`InMemorySearchEngine` for tests or `LaravelSearchableAdapter<M>` for `laravel::search::Searchable` models) and `ScoutEnhancer` callbacks on `MeridiasBeaconServiceProvider` via `register_search_engine`, `with_default_search_engine`, and `register_scout_builder_fn`. `@search` composes seamlessly with `@all` and `@paginate` (`PAGINATOR`, `SIMPLE`, `CONNECTION`):

```rust
use meridias_beacon::search::{InMemorySearchEngine, SearchFilter};
use meridias_beacon::MeridiasBeaconServiceProvider;
use serde_json::json;

let engine = InMemorySearchEngine::new();
engine.index_document("articles", json!({ "id": 1, "title": "Rust GraphQL", "published": true }));

let provider = MeridiasBeaconServiceProvider::new()
    .register_search_engine("articles", engine)
    .register_scout_builder_fn("onlyPublished", |query, arg, _ctx| {
        if arg.and_then(|v| v.as_bool()) == Some(true) {
            query.add_filter(SearchFilter::eq("published", true));
        }
        Ok(())
    });
```

In production, wire `LaravelSearchableAdapter::<Article>::new()` (and `SearchRegistry::new().strict_production()` when building standalone registries) so missing search engines fail loudly instead of silently returning empty results.

<a name="feature-flags-feature-flags"></a>
## Feature Flags (`feature-flags`)

Enable the `feature-flags` feature to gate types, fields, arguments, and input fields with `@feature`:

```graphql
type Query {
    betaSearch(q: String!): [String!]! @feature(name: "search_v2")
}
```

Register static or context-aware async flags on `MeridiasBeaconServiceProvider`:

```rust
let provider = MeridiasBeaconServiceProvider::new()
    .register_feature_flag("search_v2", true)
    .register_feature_flag_fn("admin_beta", |ctx| async move {
        Ok(ctx.user_id() == Some("1"))
    });
```

Disabled `@feature` items are automatically hidden from GraphQL introspection (`IntrospectionFilter`) and return an error if queried directly.

<a name="tracing--opentelemetry-tracing--opentelemetry"></a>
## Tracing & OpenTelemetry (`tracing` & `opentelemetry`)

Enable `tracing` (and optionally `opentelemetry`) to record per-phase and per-resolver timings:

- **Apollo Tracing (`driver: "apollo"`)**: Populates `extensions.tracing` when `TracingConfig::enabled` is `true` or on fields decorated with `@tracing`.
- **Federated Tracing (`driver: "federated"` or header `apollo-federation-include-trace: ftv1`)**: Encodes `extensions.ftv1` using the Apollo protobuf wire format (on-demand `ftv1` header tracing is controlled by `TracingConfig::allow_ftv1_header` / `BEACON_TRACING_ALLOW_FTV1_HEADER`, set to `false` in `MeridiasBeaconConfig::production()`).
- **Native `tracing` & OpenTelemetry**: Use `operation_span`, `field_span`, `record_span_error`, and `OpenTelemetryBridge` (`OpenTelemetryGraphQLConfig`) to export GraphQL spans into `laravel-rust`'s OpenTelemetry pipeline:

```rust
use meridias_beacon::config::TracingConfig;
use meridias_beacon::MeridiasBeaconServiceProvider;

let provider = MeridiasBeaconServiceProvider::new().tracing(TracingConfig {
    driver: "apollo".to_owned(), // or "federated"
    enabled: true,
    allow_ftv1_header: false,
});
```

With the `opentelemetry` feature enabled, build an `OpenTelemetryBridge` from Laravel's OpenTelemetry configuration to emit operation and per-resolver child spans over `::tracing`:

```rust
use laravel::config::Env;
use meridias_beacon::tracing::{OpenTelemetryBridge, OpenTelemetryGraphQLConfig};

let env = Env::from_iter([
    ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318"),
    ("OTEL_SERVICE_NAME", "my-graphql-api"),
]);
let otel_cfg = OpenTelemetryGraphQLConfig::from_env(&env);
let bridge = OpenTelemetryBridge::new(otel_cfg);
let _span = bridge.start_operation_span("query", Some("GetPosts"), None);
```
