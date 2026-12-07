# Schema & Directives

- [Schema Loading](#schema-loading)
  - [Multi-file schemas with `#import`](#multi-file-schemas-with-import)
  - [Compile-time stitching with `include_schema!`](#compile-time-stitching-with-include_schema)
  - [Schema caching (`ASTCache`)](#schema-caching-astcache)
- [Strict Exact Name Matching](#strict-exact-name-matching)
- [Built-in Scalars & Enums](#built-in-scalars--enums)
  - [Custom scalars (`#[meridias_beacon::scalar]`)](#custom-scalars-lighthousescalar)
  - [Mapped enums (`#[meridias_beacon::enum_type]` & `@enum`)](#mapped-enums-lighthouseenum_type--enum)
- [Custom Resolvers & Directives](#custom-resolvers--directives)
  - [Resolvers (`#[meridias_beacon::resolver]`)](#resolvers-lighthouseresolver)
  - [Field middleware directives (`#[meridias_beacon::directive]`)](#field-middleware-directives-lighthousedirective)
  - [Interfaces, unions & methods](#interfaces-unions--methods)
- [Argument Transformation Directives](#argument-transformation-directives)
- [Visibility & Deprecation](#visibility--deprecation)

<a name="schema-loading"></a>
## Schema Loading

`meridias-beacon` supports both runtime schema loading from disk (`MeridiasBeaconConfig::schema_path`) and compile-time embedding via `meridias_beacon::include_schema!`. In both modes, your user schema is automatically stitched with `meridias_beacon::DEFAULT_SCHEMA` (`crates/meridias-beacon/resources/default-schema.graphql`), which declares all built-in scalars, enums, and 119 directives.

<a name="multi-file-schemas-with-import"></a>
### Multi-file schemas with `#import`

Split large schemas across files using `#import` comments (supports relative paths and globs, with deterministic sorted ordering, diamond deduplication, and cycle detection):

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
> `include_schema!` validates raw SDL via `apollo-compiler` at compile time before AST manipulators run. If your schema uses Lighthouse's `_` placeholder type for `@whereConditions`, `@whereHasConditions`, or `@orderBy`, load it with `.schema("graphql/schema.graphql")` or `.schema_sdl(include_str!("../graphql/schema.graphql"))` so `SchemaBuilder` expands those placeholders prior to validation.

<a name="schema-caching-astcache"></a>
### Schema caching (`ASTCache`)

For runtime `.graphql` loading with large schemas, enable `BEACON_SCHEMA_CACHE_ENABLE=true` (or warm the cache via `beacon:cache`) so `ASTCache` stores the expanded, manipulated SDL and metadata on disk (`bootstrap/cache/beacon-schema.graphql`).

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

<a name="custom-scalars-lighthousescalar"></a>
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

<a name="mapped-enums-lighthouseenum_type--enum"></a>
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

<a name="custom-resolvers--directives"></a>
## Custom Resolvers & Directives

<a name="resolvers-lighthouseresolver"></a>
### Resolvers (`#[meridias_beacon::resolver]`)

`#[meridias_beacon::resolver]` turns an `async fn` into an auto-discovered GraphQL field resolver. It supports `()`, `(args)`, or `(root, args, ctx)` parameter signatures and typed `serde::Deserialize` / `serde::Serialize` structs:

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

Bind it in SDL with `@field(resolver: "Query.echo")` or match the default `"TypeName.fieldName"` convention (or use `@namespace` / `@namespaced` to set a module prefix).

<a name="field-middleware-directives-lighthousedirective"></a>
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

- `@interface(resolveType: "...")` and `@union(resolveType: "...")`: Register custom `TypeResolver` implementations via `MeridiasBeaconServiceProvider::register_type_resolver(...)`.
- `@method(name: "...")`: Invoke a field method registered on the parent object.
- `@event(dispatch: "...")`: Dispatch an async side-effect registered via `MeridiasBeaconServiceProvider::register_event_dispatcher(...)`.

<a name="argument-transformation-directives"></a>
## Argument Transformation Directives

Transform and normalize `ArgumentSet` values before validation and resolution:

| Directive | Scope | Behavior |
| :--- | :--- | :--- |
| `@trim` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Trims leading/trailing whitespace on strings |
| `@sanitize` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Sanitizes HTML/whitespace input |
| `@hash` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Hashes sensitive inputs (e.g. passwords via `laravel::hash`) |
| `@convertEmptyStringsToNull` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Converts `""` into `null` |
| `@rename(attribute: "...")` | `FIELD_DEFINITION \| ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Maps SDL name to exact Rust field/column name |
| `@renameArgs` | `FIELD_DEFINITION` | Renames arguments on a field |
| `@drop` / `@dropArgs` | `ARGUMENT_DEFINITION` / `FIELD_DEFINITION` | Drops arguments before resolver execution |
| `@spread` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Flattens a nested input object's fields into the parent argument map |
| `@nest` | `ARGUMENT_DEFINITION \| INPUT_FIELD_DEFINITION` | Nests flat arguments under a target key |
| `@inject(context: "...", name: "...")` | `FIELD_DEFINITION` | Injects values from `GraphQLContext` (e.g. authenticated `user_id`) into arguments |

<a name="visibility--deprecation"></a>
## Visibility & Deprecation

- `@hide(env: ["production"])` and `@show(env: ["local", "staging"])`: Control schema visibility in introspection and execution based on `MeridiasBeaconRegistry::app_env` (`MeridiasBeaconServiceProvider::app_env(...)`).
- `@deprecated(reason: "...")`: Standard GraphQL deprecation tracked by `DetectDeprecatedUsage`.
