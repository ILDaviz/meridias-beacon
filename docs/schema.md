# Schema & Directives

- [Schema Loading](#schema-loading)
  - [Multi-file schemas with `#import`](#multi-file-schemas-with-import)
  - [Compile-time stitching with `include_schema!`](#compile-time-stitching-with-include_schema)
  - [Schema caching (`ASTCache`)](#schema-caching-astcache)
- [Strict Exact Name Matching](#strict-exact-name-matching)
- [Built-in Scalars & Enums](#built-in-scalars--enums)
  - [Custom scalars (`#[meridias_beacon::scalar]`)](#custom-scalars-meridias_beaconscalar)
  - [Mapped enums (`#[meridias_beacon::enum_type]` & `@enum`)](#mapped-enums-meridias_beaconenum_type--enum)
- [Custom Resolvers & Directives](#custom-resolvers--directives)
  - [Resolvers (`#[meridias_beacon::resolver]`)](#resolvers-meridias_beaconresolver)
  - [Field middleware directives (`#[meridias_beacon::directive]`)](#field-middleware-directives-meridias_beacondirective)
  - [Interfaces, unions & methods](#interfaces-unions--methods)
- [Argument Transformation Directives](#argument-transformation-directives)
- [Visibility & Deprecation](#visibility--deprecation)
- [Lifecycle Events & Error Handlers](#lifecycle-events--error-handlers)

<a name="schema-loading"></a>
## Schema Loading

`meridias-beacon` supports both runtime schema loading from disk (`MeridiasBeaconConfig::schema_path`) and compile-time embedding via `meridias_beacon::include_schema!`. In both modes, your user schema is automatically stitched with `meridias_beacon::DEFAULT_SCHEMA` (`crates/meridias-beacon/resources/default-schema.graphql`), which declares 119 built-in directives (plus GraphQL's built-in `@deprecated` = 120 directives total) alongside built-in scalars and enums.

<a name="multi-file-schemas-with-import"></a>
### Multi-file schemas with `#import`

Split large schemas across files using `#import` (or `# import`) comments (supports relative paths and globs, with deterministic sorted ordering, diamond deduplication, and cycle detection):

```graphql
# graphql/schema.graphql
#import ./types/*.graphql
#import ./inputs/post.graphql

type Query {
    posts: [Post!]! @paginate
}
```

<a name="compile-time-stitching-with-include_schema"></a>
### Compile-time stitching with `include_schema!`

For single-binary deployments (and tests without CWD dependencies), `meridias_beacon::include_schema!` resolves all `#import` directives relative to `CARGO_MANIFEST_DIR`, validates the stitched SDL at compile time, and embeds it as a `&'static str`:

```rust
pub const SCHEMA_SDL: &str = meridias_beacon::include_schema!("graphql/schema.graphql");
```

Cargo automatically tracks every imported `.graphql` file and recompiles whenever any imported file changes.

> [!NOTE]
> `include_schema!` pre-declares `scalar _` during compile-time validation so schemas using the `_` placeholder type with `@whereConditions`, `@whereHasConditions`, `@whereDoesntHaveConditions`, or `@orderBy` compile cleanly; at application boot, `SchemaBuilder` expands those placeholders into concrete generated input types.

<a name="schema-caching-astcache"></a>
### Schema caching (`ASTCache`)

For runtime `.graphql` loading with large schemas, enable `BEACON_SCHEMA_CACHE_ENABLE=true` (or warm the cache via `meridias:cache`) so `ASTCache` stores the expanded, manipulated SDL and metadata on disk (`bootstrap/cache/beacon-schema.graphql`).

<a name="strict-exact-name-matching"></a>
## Strict Exact Name Matching

`meridias-beacon` enforces **strict exact name matching** between GraphQL SDL fields/arguments and Rust struct/model fields—no implicit `camelCase ↔ snake_case` conversion occurs.

If a Rust model has `created_at: String` and you want to expose `createdAt` in SDL, use `@rename(attribute: "created_at")`:

```graphql
type Post {
    id: ID!
    title: String!
    createdAt: String! @rename(attribute: "created_at")
}
```

> [!WARNING]
> Querying `createdAt` on a Rust `GraphQLObject` that only exposes `created_at` without `@rename(attribute: "created_at")` will fail resolution with an explicit message instructing you to add `@rename`.

<a name="built-in-scalars--enums"></a>
## Built-in Scalars & Enums

`DEFAULT_SCHEMA` registers 6 built-in scalars:

| Scalar | Format / Behavior |
| :--- | :--- |
| `Date` | Calendar date (`YYYY-MM-DD`) |
| `DateTime` | `YYYY-MM-DD HH:MM:SS` |
| `DateTimeUtc` | RFC 3339 / ISO-8601 UTC timestamp |
| `DateTimeTz` | ISO-8601 timestamp with timezone offset |
| `Mixed` | Arbitrary JSON scalar value (used in `@can(args: ...)`, `@whereConditions(value: ...)`) |
| `Upload` | Multipart file upload (`UploadedFile`, `@upload`) following the GraphQL Multipart Request spec |

<a name="custom-scalars-meridias_beaconscalar"></a>
### Custom scalars (`#[meridias_beacon::scalar]`)

Implement `GraphQLScalar` and annotate the struct with `#[meridias_beacon::scalar]`:

```rust
use meridias_beacon::scalars::GraphQLScalar;
use meridias_beacon::execution::ResolvedValue;
use meridias_beacon::{MeridiasBeaconError, Result};
use serde_json::Value as JsonValue;

#[derive(Debug)]
#[meridias_beacon::scalar]
pub struct Email;

impl GraphQLScalar for Email {
    fn name(&self) -> &str {
        "Email"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        match value.into_scalar_json() {
            JsonValue::String(s) if s.contains('@') => Ok(JsonValue::String(s)),
            other => Err(MeridiasBeaconError::Execution(format!("Invalid Email: {other}"))),
        }
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        let raw = value
            .as_str()
            .ok_or_else(|| MeridiasBeaconError::Execution("Email expects a string".into()))?;
        let normalized = raw.trim().to_lowercase();
        if !normalized.contains('@') {
            return Err(MeridiasBeaconError::Execution(format!("Invalid Email `{raw}`")));
        }
        Ok(JsonValue::String(normalized))
    }
}
```

In SDL, declare `scalar Email` (or bind an external implementation with `@scalar(class: "Email")`).

<a name="mapped-enums-meridias_beaconenum_type--enum"></a>
### Mapped enums (`#[meridias_beacon::enum_type]` & `@enum`)

Map GraphQL enum members to custom internal Rust/DB values using `#[meridias_beacon::enum_type]` in Rust or `@enum(value: ...)` in SDL:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[meridias_beacon::enum_type]
pub enum Role {
    #[graphql(name = "ADMIN", value = "admin_role")]
    Admin,
    #[graphql(name = "MEMBER", value = "member_role")]
    Member,
}
```

Or directly in SDL (great for `@whereConditions(columnsEnum: ...)` and `@orderBy(columnsEnum: ...)`):

```graphql
enum PostSortColumn {
    ID @enum(value: "id")
    VIEWS @enum(value: "views")
}
```

### Unit return type (`Void` & `@void`)

`DEFAULT_SCHEMA` also includes the unit enum `Void` and the `@void` directive (following [`graphql/graphql-spec#906`](https://github.com/graphql/graphql-spec/issues/906) and `nuwave/lighthouse#1992`) to unify mutations and fields that complete without a meaningful return value:

```graphql
"""
Returned by fields that complete without a value.

It is a [unit type](https://en.wikipedia.org/wiki/Unit_type), so it has only one value.
"""
enum Void {
    "The field completed successfully."
    VOID
}

directive @void on FIELD_DEFINITION
```

Annotate a field with `@void` (you can use the `_` placeholder or any existing return type):

```graphql
type Mutation {
    fireAndForget: _ @void
}
```

`VoidManipulator` rewrites the field's return type to `Void!`. During execution, the underlying resolver and post-resolution hooks (`@canResolved`, `@event`, `@clearCache`, `@broadcast`) still run normally; any successful return value (including `null`) is replaced with `"VOID"`, while errors propagate as usual.

> [!NOTE]
> Existing schemas that explicitly declare their own `scalar Void`, `enum Void`, `type Void`, or `directive @void` continue to work unchanged: `DocumentAST::from_sdl` gives precedence to user-declared definitions over `DEFAULT_SCHEMA`.

<a name="custom-resolvers--directives"></a>
## Custom Resolvers & Directives

<a name="resolvers-meridias_beaconresolver"></a>
### Resolvers (`#[meridias_beacon::resolver]`)

`#[meridias_beacon::resolver]` turns an `async fn` into an auto-discovered GraphQL resolver. It supports `()`, `(args)`, or `(root, args, ctx)` parameter signatures, `Result<T>`, `T`, or `()` return types, and typed `serde::Deserialize` / `serde::Serialize` structs (omit `name = "..."` to default to the function name):

```rust
use meridias_beacon::Result;
use meridias_beacon::execution::{GraphQLContext, ResolvedValue};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct EchoArgs {
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct EchoPayload {
    pub echoed: String,
}

#[meridias_beacon::resolver(name = "Query.echo")]
pub async fn echo(
    _root: &ResolvedValue,
    args: EchoArgs,
    _ctx: &dyn GraphQLContext,
) -> Result<EchoPayload> {
    Ok(EchoPayload {
        echoed: args.message,
    })
}
```

When using the 3-argument `(root, args, ctx)` signature, the macro also registers a `FieldResolverRegistration` that receives the live parent `root` (`ResolvedValue`, `serde_json::Value`, or any `serde::Deserialize` struct) and `GraphQLContext` (`&dyn GraphQLContext`, `&Arc<dyn GraphQLContext>`, or `Arc<dyn GraphQLContext>`). Bind resolvers in SDL with `@field(resolver: "Query.echo")` or match the default `"TypeName.fieldName"` coordinate (or use `@namespace` / `@namespaced` to set a module prefix).

<a name="field-middleware-directives-meridias_beacondirective"></a>
### Field middleware directives (`#[meridias_beacon::directive]`)

Implement `Directive` and `FieldMiddleware` on a unit struct (or `Default` struct) and attach `#[meridias_beacon::directive]`:

```rust
use async_trait::async_trait;
use meridias_beacon::Result;
use meridias_beacon::directives::{Directive, FieldMiddleware, FieldValue, NextField};
use meridias_beacon::execution::ResolvedValue;
use serde_json::Value as JsonValue;

#[derive(Debug)]
#[meridias_beacon::directive]
pub struct UpperCaseDirective;

impl Directive for UpperCaseDirective {
    fn name(&self) -> &str {
        "upperCase"
    }

    fn definition(&self) -> &str {
        "directive @upperCase on FIELD_DEFINITION"
    }
}

#[async_trait]
impl FieldMiddleware for UpperCaseDirective {
    async fn handle_field(
        &self,
        field: FieldValue,
        next: NextField<'_>,
    ) -> Result<ResolvedValue> {
        let value = next.run(field).await?;
        Ok(match value {
            ResolvedValue::Scalar(JsonValue::String(s)) => {
                ResolvedValue::Scalar(JsonValue::String(s.to_uppercase()))
            }
            other => other,
        })
    }
}
```

<a name="interfaces-unions--methods"></a>
### Interfaces, unions & methods

- **`@interface(resolveType: "...")` & `@union(resolveType: "...")`**: Implement `TypeResolver` and register it with `MeridiasBeaconServiceProvider::register_type_resolver(...)`:

```rust
use meridias_beacon::directives::TypeResolver;
use meridias_beacon::execution::{GraphQLContext, ResolvedValue};
use meridias_beacon::{MeridiasBeaconError, MeridiasBeaconServiceProvider, Result};

#[derive(Debug)]
pub struct SearchResultTypeResolver;

impl TypeResolver for SearchResultTypeResolver {
    fn resolve_type(&self, value: &ResolvedValue, _ctx: &dyn GraphQLContext) -> Result<String> {
        match value {
            ResolvedValue::Object(obj) => Ok(obj.type_name().to_owned()),
            _ => Err(MeridiasBeaconError::Execution(
                "Unable to resolve concrete type for SearchResult".to_owned(),
            )),
        }
    }
}

let provider = MeridiasBeaconServiceProvider::new()
    .register_type_resolver("SearchResult", SearchResultTypeResolver);
```

- **`@method(name: "...")`**: Override `GraphQLObject::call_method` on a custom `GraphQLObject` to expose computed methods directly in SDL (e.g. `fullName: String! @method(name: "full_name")`).
- **`@event(dispatch: "...")`**: Register an async side-effect callback invoked after the field resolves:

```rust
use meridias_beacon::MeridiasBeaconServiceProvider;

let provider = MeridiasBeaconServiceProvider::new()
    .register_event_dispatcher("PostCreated", |resolved, _args| async move {
        tracing::info!(?resolved, "PostCreated event dispatched");
        Ok(())
    });
```

<a name="argument-transformation-directives"></a>
## Argument Transformation Directives

Transform and normalize `ArgumentSet` values before validation and resolution:

| Directive | Scope | Behavior |
| :--- | :--- | :--- |
| `@trim` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION \| FIELD_DEFINITION \| INPUT_OBJECT` | Trims leading/trailing whitespace on strings |
| `@sanitize(mode: "...")` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION \| FIELD_DEFINITION \| INPUT_OBJECT` | Sanitizes strings (`trim`, `lowercase`, `uppercase`, `strip_tags`, `collapse_whitespace`) |
| `@hash` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Hashes sensitive inputs (e.g. passwords via `laravel::hash`) |
| `@convertEmptyStringsToNull` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION \| FIELD_DEFINITION \| INPUT_OBJECT` | Converts `""` into `null` |
| `@rename(attribute: "...")` | `FIELD_DEFINITION \| ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Maps SDL name to exact Rust field/column name |
| `@renameArgs(case: ..., map: ...)` | `FIELD_DEFINITION \| INPUT_OBJECT` | Renames arguments on a field or input object (`snake_case`, `camelCase`, or explicit `from:to` map) |
| `@drop` / `@dropArgs(names: [...])` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` / `FIELD_DEFINITION \| INPUT_OBJECT` | Drops arguments before resolver execution |
| `@spread` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Flattens a nested input object's fields into the parent argument map |
| `@nest(into: "...")` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Nests an argument under a sub-object key |
| `@inject(context: "...", name: "...")` | `FIELD_DEFINITION` | Injects values from `GraphQLContext` (overwriting client values; coerces `user_id` / `user.id` strings to `Int` when target field/arg is `Int`) |

<a name="visibility--deprecation"></a>
## Visibility & Deprecation

- `@hide(env: ["production"])` and `@show(env: ["local", "staging"])`: Control schema visibility in introspection and execution based on `MeridiasBeaconRegistry::app_env` (`MeridiasBeaconServiceProvider::app_env(...)`).
- `@deprecated(reason: "...")`: Standard GraphQL deprecation tracked by `DetectDeprecatedUsage`.

<a name="lifecycle-events--error-handlers"></a>
## Lifecycle Events & Error Handlers

- **Lifecycle Events (`events::LifecycleEventBus`)**: Emits all 12 GraphQL lifecycle events (`StartRequest`, `StartOperationOrOperations`, `StartExecution`, `BuildSchemaString`, `ManipulateAST`, `RegisterDirectiveNamespaces`, `ValidateSchema`, `BuildExtensionsResponse`, `ManipulateResult`, `EndExecution`, `EndOperationOrOperations`, `EndRequest`), integrated with `laravel::event`. Attach a listener or adjust ring-buffer retention (`with_max_recorded(0)` disables recording in high-throughput production):

```rust
use std::sync::Arc;
use meridias_beacon::events::LifecycleEventBus;
use meridias_beacon::MeridiasBeaconServiceProvider;

let bus = LifecycleEventBus::new().with_max_recorded(0);
bus.listen(Arc::new(|event| {
    tracing::debug!(event = event.name(), "GraphQL lifecycle event");
}));

let provider = MeridiasBeaconServiceProvider::new().with_events(bus);
```

- **Error Handlers (`execution::ErrorHandler`)**: Configure via `BEACON_ERROR_HANDLERS` or `MeridiasBeaconServiceProvider::register_error_handler(...)`. Built-in handlers include `AuthenticationErrorHandler`, `AuthorizationErrorHandler`, `ValidationErrorHandler`, `ReportingErrorHandler`, `AlwaysReportingErrorHandler`, and `RethrowingErrorHandler`. Non-client-safe `MeridiasBeaconError::Internal` errors (`ClientSafe::is_client_safe() == false`) are automatically redacted to `"Internal server error"` when `BEACON_DEBUG=0`:

```rust
use meridias_beacon::ClientSafe;
use meridias_beacon::execution::ReportingErrorHandler;
use meridias_beacon::MeridiasBeaconServiceProvider;

let provider = MeridiasBeaconServiceProvider::new().register_error_handler(
    ReportingErrorHandler::with_reporter(|err| {
        tracing::error!(category = err.get_category(), %err, "GraphQL internal failure");
    }),
);
```
