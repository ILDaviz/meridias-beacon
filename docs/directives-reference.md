# Directives Quick Reference

`meridias-beacon` ships with **119 built-in directives** in `DEFAULT_SCHEMA` (plus GraphQL's specification directives such as `@deprecated`, `@skip`, `@include`, `@specifiedBy`, and `@oneOf`). Run `cargo run -- meridias:ide-helper` to generate `schema-directives.graphql` with full SDL signatures and docstrings for IDE autocompletion.

- [Schema, Resolvers & Visibility](#schema-resolvers--visibility)
- [Argument Transforms & Context Injection](#argument-transforms--context-injection)
- [Queries, Filters, Sorting & Pagination](#queries-filters-sorting--pagination)
- [Relationships & Eager Loading](#relationships--eager-loading)
- [Mutations, Soft Deletes & Uploads](#mutations-soft-deletes--uploads)
- [Validation, Rate Limiting & Query Security](#validation-rate-limiting--query-security)
- [Authentication, Authorization & Caching](#authentication-authorization--caching)
- [Subscriptions, Async Mutations & `@defer`](#subscriptions-async-mutations--defer)
- [Apollo Federation v1 & v2](#apollo-federation-v1--v2)
- [Relay Global ID, Search, Feature Flags & Tracing](#relay-global-id-search-feature-flags--tracing)

<a name="schema-resolvers--visibility"></a>
## Schema, Resolvers & Visibility

See [Schema & Directives](schema.md) for detailed examples.

| Directive | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- |
| `@model` | `OBJECT` | `class` | Map a GraphQL object type to a registered Rust model name |
| `@field` | `FIELD_DEFINITION` | `resolver!` | Bind a field to a registered Rust resolver |
| `@method` | `FIELD_DEFINITION` | `name!` | Invoke `GraphQLObject::call_method` on the parent object |
| `@event` | `FIELD_DEFINITION` | `dispatch!` | Dispatch a registered async event callback after resolution |
| `@scalar` | `SCALAR` | `class!` | Bind a custom scalar to a registered `GraphQLScalar` |
| `@enum` | `ENUM_VALUE` | `value!` | Map a GraphQL enum member to an internal Rust/DB value |
| `@interface` | `INTERFACE` | `resolveType!` | Bind a custom `TypeResolver` to an interface |
| `@union` | `UNION` | `resolveType!` | Bind a custom `TypeResolver` to a union |
| `@namespace` | `FIELD_DEFINITION`, `OBJECT` | `field`, `models` | Set resolver/model namespace prefixes |
| `@namespaced` | `FIELD_DEFINITION`, `OBJECT` | — | Apply configured namespace prefixes during lookup |
| `@hide` | Types, fields, args, input fields | `env!` | Hide schema element in listed environments (`repeatable`) |
| `@show` | Types, fields, args, input fields | `env!` | Expose schema element only in listed environments (`repeatable`) |
| `@mock` | `FIELD_DEFINITION` | `key` | Resolve field via `MockResolverService` in tests ([Testing](testing.md)) |
| `@void` | `FIELD_DEFINITION` | — | Rewrite field return type to `Void!` and replace any successful resolver result with `"VOID"` |
| `@deprecated` | Spec built-in | `reason` | Mark deprecated fields/args/enum values (tracked by `DetectDeprecatedUsage`) |

<a name="argument-transforms--context-injection"></a>
## Argument Transforms & Context Injection

See [Schema & Directives — Argument Transformation Directives](schema.md#argument-transformation-directives).

| Directive | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- |
| `@rename` | `FIELD_DEFINITION`, `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `attribute!` | Exact SDL ↔ Rust field/column/argument name mapping |
| `@renameArgs` | `FIELD_DEFINITION`, `INPUT_OBJECT` | `case`, `map` | Bulk rename arguments (`snake_case`, `camelCase`, or `from:to` map) |
| `@trim` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION`, `FIELD_DEFINITION`, `INPUT_OBJECT` | — | Trim leading/trailing whitespace from strings |
| `@sanitize` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION`, `FIELD_DEFINITION`, `INPUT_OBJECT` | `mode` | Sanitize strings (`trim`, `lowercase`, `uppercase`, `strip_tags`, `collapse_whitespace`) |
| `@hash` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | — | Hash sensitive string inputs via `laravel::hash` |
| `@convertEmptyStringsToNull` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION`, `FIELD_DEFINITION`, `INPUT_OBJECT` | — | Convert `""` to `null` |
| `@drop` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | — | Drop this argument before resolution |
| `@dropArgs` | `FIELD_DEFINITION`, `INPUT_OBJECT` | `names` | Drop listed arguments before resolution |
| `@spread` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | — | Flatten an input object's fields into its parent argument map |
| `@nest` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `into` | Nest an argument under a sub-object key |
| `@inject` | `FIELD_DEFINITION` | `context!`, `name` | Inject a `GraphQLContext` value into arguments, overwriting client input (`repeatable`) |

<a name="queries-filters-sorting--pagination"></a>
## Queries, Filters, Sorting & Pagination

Requires the `database` feature (plus a database driver feature). See [Models, Relations & Pagination](models.md).

| Directive | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- |
| `@all` | `FIELD_DEFINITION` | `model`, `scopes` | Fetch all matching models |
| `@find` | `FIELD_DEFINITION` | `model`, `scopes`, `fail` | Fetch a single model (errors on multiple; `fail: true` errors when missing) |
| `@first` | `FIELD_DEFINITION` | `model`, `scopes` | Fetch the first matching model (`LIMIT 1`) |
| `@count` | `FIELD_DEFINITION` | `model`, `relation`, `scopes` | Count matching models or related models |
| `@aggregate` | `FIELD_DEFINITION` | `model`, `column!`, `function!`, `relation`, `scopes` | Compute `COUNT`, `SUM`, `AVG`, `MIN`, or `MAX` |
| `@paginate` | `FIELD_DEFINITION` | `type`, `model`, `scopes`, `builder`, `defaultCount`, `maxCount`, `edgeType` | Offset (`PAGINATOR`, `SIMPLE`) or Relay cursor (`CONNECTION`) pagination |
| `@select` | `FIELD_DEFINITION`, `OBJECT` | `columns!` | Opt-in SQL column projection for `@all`, `@find`, `@first`, and `@paginate` |
| `@bind` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION`, `FIELD_DEFINITION` | `model`, `column`, `find` | Bind argument ID(s) to resolved model instance(s) |
| `@scope` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION`, `FIELD_DEFINITION` | `name` | Apply a registered model scope (`repeatable`) |
| `@builder` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION`, `FIELD_DEFINITION` | `method!`, `value` | Apply a registered custom query builder callback (`repeatable`) |
| `@withoutGlobalScopes` | `FIELD_DEFINITION` | `exclude` | Exclude all or named global scopes |
| `@limit` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | — | Apply a client-supplied SQL `LIMIT` |
| `@eq` / `@neq` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `key` | Equality (`=`) / inequality (`!=`) filter |
| `@in` / `@notIn` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `key` | `IN (...)` / `NOT IN (...)` filter |
| `@like` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `key`, `template` | SQL `LIKE` filter (supports `template: "%{}%"`) |
| `@where` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION`, `FIELD_DEFINITION` | `operator`, `key`, `clause`, `value` | Custom SQL comparison or static field filter (`repeatable`) |
| `@whereKey` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | — | Filter by model primary key |
| `@whereBetween` / `@whereNotBetween` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `key` | Inclusive range filter (`{ from, to }` or 2-element list) |
| `@whereNull` / `@whereNotNull` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `key` | `IS NULL` / `IS NOT NULL` filter |
| `@whereJsonContains` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `key` | JSON containment filter (`col` or `col->path`) |
| `@whereConditions` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `columns`, `columnsEnum`, `handler` | Dynamic boolean `AND` / `OR` / `HAS` filter tree (`_` placeholder) |
| `@whereHasConditions` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `relation`, `columns`, `columnsEnum`, `handler` | Dynamic existential relation filter (`_` placeholder) |
| `@whereDoesntHaveConditions` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `relation`, `columns`, `columnsEnum`, `handler` | Dynamic negative existential relation filter (`NOT EXISTS`, `_` placeholder) |
| `@orderBy` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `columns`, `columnsEnum`, `relations` | Dynamic sorting by columns, related columns, or relation aggregates (`_` placeholder) |

<a name="relationships--eager-loading"></a>
## Relationships & Eager Loading

Requires `database`. See [Models, Relations & Pagination — Relationships](models.md#relationships--anti-n1-batch-loading).

| Directive | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- |
| `@belongsTo` / `@hasOne` / `@hasOneThrough` | `FIELD_DEFINITION` | `relation`, `scopes` | Singular relation resolvers with anti-N+1 batching |
| `@hasMany` / `@belongsToMany` / `@hasManyThrough` | `FIELD_DEFINITION` | `relation`, `type`, `scopes`, `defaultCount`, `maxCount`, `edgeType` | List relation resolvers with optional pagination & pivot support |
| `@morphTo` | `FIELD_DEFINITION` | `relation` | Polymorphic inverse relation resolver |
| `@morphOne` | `FIELD_DEFINITION` | `relation`, `scopes` | Polymorphic singular relation resolver |
| `@morphMany` / `@morphToMany` / `@morphedByMany` | `FIELD_DEFINITION` | `relation`, `type`, `scopes`, `defaultCount`, `maxCount`, `edgeType` | Polymorphic list/many-to-many relation resolvers |
| `@with` / `@withRelation` | `FIELD_DEFINITION` | `relation!`, `scopes` | Eager-load a relation on resolved models (`repeatable`) |
| `@withCount` | `FIELD_DEFINITION` | `relation!`, `scopes` | Eager-load `<relation>_count` (`repeatable`) |
| `@lazyLoad` | `FIELD_DEFINITION` | `relations!` | Batch-load multiple relations on already-resolved models |

<a name="mutations-soft-deletes--uploads"></a>
## Mutations, Soft Deletes & Uploads

See [Mutations & Nested Writes](mutations.md).

| Directive | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- |
| `@create` / `@createMany` | `FIELD_DEFINITION`, `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `model`, `relation` | Insert one or many models (and nested relations) |
| `@update` / `@updateMany` | `FIELD_DEFINITION`, `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `model`, `relation` | Update one or many models by primary key |
| `@upsert` / `@upsertMany` | `FIELD_DEFINITION`, `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `model`, `relation` | Create or update one or many models |
| `@delete` | `FIELD_DEFINITION`, `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `model`, `relation`, `globalId` | Delete (or soft-delete) one or many models by ID |
| `@softDeletes` | `FIELD_DEFINITION` | — | Inject `trashed: Trashed` arg and default to non-trashed rows |
| `@trashed` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | — | Mark an explicit `Trashed` (`ONLY` / `WITH` / `WITHOUT`) filter argument |
| `@restore` | `FIELD_DEFINITION` | `model`, `globalId` | Restore soft-deleted model(s) |
| `@forceDelete` | `FIELD_DEFINITION` | `model`, `globalId` | Permanently delete model(s), bypassing soft deletes |
| `@upload` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `disk`, `path`, `public` | Store an `Upload` scalar file and replace the argument with its stored path |

<a name="validation-rate-limiting--query-security"></a>
## Validation, Rate Limiting & Query Security

See [Validation, Rate Limiting & Query Security](validation.md).

| Directive | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- |
| `@rules` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `apply!`, `messages`, `attribute` | Validate scalar values or list items (`repeatable`) |
| `@rulesForArray` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `apply!`, `messages`, `attribute` | Validate a list container itself (`repeatable`) |
| `@validate` | `FIELD_DEFINITION`, `INPUT_OBJECT` | — | Recursively gather and execute validation rules on nested inputs |
| `@validator` | `FIELD_DEFINITION`, `INPUT_OBJECT` | `class` | Attach a registered `Validator` class |
| `@throttle` | `FIELD_DEFINITION` | `name`, `maxAttempts`, `decayMinutes`, `prefix` | Rate-limit field execution |
| `@complexity` | `FIELD_DEFINITION` | `resolver`, `cost` | Override static or dynamic query complexity calculation |

<a name="authentication-authorization--caching"></a>
## Authentication, Authorization & Caching

See [Authentication, Authorization & Caching](auth.md).

| Directive | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- |
| `@guard` | `FIELD_DEFINITION`, `OBJECT` | `with` | Require an authenticated user via configured guard(s) |
| `@auth` | `FIELD_DEFINITION` | `guard` | Return the authenticated user or `null` |
| `@whereAuth` | `FIELD_DEFINITION` | `relation`, `column`, `guard` | Scope query to records owned by the authenticated user |
| `@can` | `FIELD_DEFINITION` | `ability!`, `model`, `find`, `injectArgs`, `args`, `query` | Unified policy/gate authorization (`repeatable`) |
| `@canModel` | `FIELD_DEFINITION` | `ability!`, `model`, `injectArgs`, `args` | Class-level policy authorization before execution (`repeatable`) |
| `@canFind` | `FIELD_DEFINITION` | `ability!`, `find`, `model`, `injectArgs`, `args` | Load model by ID and authorize before execution (`repeatable`) |
| `@canResolved` | `FIELD_DEFINITION` | `ability!`, `model`, `injectArgs`, `args` | Authorize resolved model instance(s) after execution (`repeatable`) |
| `@canRoot` | `FIELD_DEFINITION` | `ability!`, `model`, `injectArgs`, `args` | Authorize child field against parent root object (`repeatable`) |
| `@canQuery` | `FIELD_DEFINITION` | `ability!`, `model`, `injectArgs`, `args` | Scope query via `QueryAuthorization` filter (`repeatable`) |
| `@cache` | `FIELD_DEFINITION` | `maxAge`, `private`, `tags` | Cache resolved field value in `QueryCache` / `laravel::cache` |
| `@cacheKey` | `FIELD_DEFINITION` | — | Mark the parent object identifier field used for cache keys |
| `@clearCache` | `FIELD_DEFINITION` | `type!`, `idSource`, `field`, `tags` | Invalidate cached entries after a mutation (`repeatable`) |
| `@cacheControl` | `FIELD_DEFINITION`, `OBJECT`, `INTERFACE`, `UNION` | `maxAge`, `scope`, `inheritMaxAge` | Contribute to HTTP `Cache-Control` response headers |

<a name="subscriptions-async-mutations--defer"></a>
## Subscriptions, Async Mutations & `@defer`

Feature-gated (`subscriptions`, `async-mutations`, `defer`). See [Subscriptions, Async Mutations & `@defer`](subscriptions.md).

| Directive | Feature | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- | :--- |
| `@subscription` | `subscriptions` | `FIELD_DEFINITION` | `class` | Bind a `Subscription` field to a `GraphQLSubscription` |
| `@broadcast` | `subscriptions` | `FIELD_DEFINITION` | `subscription!`, `shouldQueue` | Broadcast a resolved mutation payload to subscribers (`repeatable`) |
| `@async` | `async-mutations` | `FIELD_DEFINITION` | `queue` | Enqueue mutation onto `AsyncMutationQueue` / `laravel::queue` and return `true` |
| `@defer` | `defer` | `FRAGMENT_SPREAD`, `INLINE_FRAGMENT`, `FIELD` | `if`, `label` | Stream incremental patches over `multipart/mixed` |

<a name="apollo-federation-v1--v2"></a>
## Apollo Federation v1 & v2

Requires the `federation` feature. See [Federation, Global ID, Search, Feature Flags & Tracing](federation.md).

| Directive | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- |
| `@key` | `OBJECT`, `INTERFACE` | `fields!`, `resolvable` | Declare a federated entity primary key `FieldSet` (`repeatable`) |
| `@external` | `FIELD_DEFINITION`, `OBJECT` | — | Mark field/type as owned by another subgraph |
| `@requires` | `FIELD_DEFINITION` | `fields!` | Declare `@external` fields needed to resolve this field |
| `@provides` | `FIELD_DEFINITION` | `fields!` | Declare nested `@external` fields resolved locally |
| `@extends` | `OBJECT`, `INTERFACE` | — | Extend an entity owned by another subgraph (Federation v1) |
| `@shareable` | `OBJECT`, `FIELD_DEFINITION` | — | Allow multiple subgraphs to resolve this field/type (`repeatable`) |
| `@inaccessible` | Most schema definitions | — | Omit element from composed public supergraph |
| `@override` | `FIELD_DEFINITION` | `from!`, `label` | Migrate field ownership from another subgraph |
| `@tag` | Most schema definitions, `SCHEMA` | `name!` | Attach contract metadata tag (`repeatable`) |
| `@link` | `SCHEMA` | `url!`, `as`, `for`, `import` | Link Federation v2 spec into subgraph schema (`repeatable`) |
| `@composeDirective` | `SCHEMA` | `name!` | Preserve custom directive in composed supergraph (`repeatable`) |
| `@interfaceObject` | `OBJECT` | — | Represent a federated entity interface as an object (v2.3+) |
| `@authenticated` | `FIELD_DEFINITION`, `OBJECT`, `INTERFACE`, `SCALAR`, `ENUM` | — | Require authenticated user at Apollo Router (v2.5+; must be imported via `@link`) |
| `@requiresScopes` | `FIELD_DEFINITION`, `OBJECT`, `INTERFACE`, `SCALAR`, `ENUM` | `scopes!` | Require JWT scopes at Apollo Router (v2.5+; must be imported via `@link`) |
| `@policy` | `FIELD_DEFINITION`, `OBJECT`, `INTERFACE`, `SCALAR`, `ENUM` | `policies!` | Require authorization policies at Apollo Router (v2.6+; must be imported via `@link`) |
| `@context` | `OBJECT`, `INTERFACE`, `UNION` | `name!` | Declare named context for descendant arguments (v2.8+; `repeatable`, `@link`) |
| `@fromContext` | `ARGUMENT_DEFINITION` | `field` | Read argument value from a named context (v2.8+; must be imported via `@link`) |
| `@cost` | `ARGUMENT_DEFINITION`, `ENUM`, `FIELD_DEFINITION`, `INPUT_FIELD_DEFINITION`, `OBJECT`, `SCALAR` | `weight!` | Assign demand-control weight for router (v2.9+; must be imported via `@link`) |
| `@listSize` | `FIELD_DEFINITION` | `assumedSize`, `slicingArguments`, `sizedFields`, `requireOneSlicingArgument` | Declare list cardinality for router cost analysis (v2.9+; `@link`) |
| `@cacheTag` | `FIELD_DEFINITION`, `OBJECT` | `format!` | Attach router cache invalidation tag template (v2.12+; `repeatable`, `@link`) |

<a name="relay-global-id-search-feature-flags--tracing"></a>
## Relay Global ID, Search, Feature Flags & Tracing

Feature-gated (`global-id`, `search`, `feature-flags`, `tracing`). See [Federation, Global ID, Search, Feature Flags & Tracing](federation.md).

| Directive | Feature | Locations | Key Arguments | Summary |
| :--- | :--- | :--- | :--- | :--- |
| `@globalId` | `global-id` | `FIELD_DEFINITION`, `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `decode` | Encode output IDs or decode incoming Relay global IDs (`"ID"`, `"TYPE"`, `"ARRAY"`) |
| `@node` | `global-id` | `OBJECT` | `resolver`, `model` | Register type as a Relay `Node` resolvable via `Query.node(id: ID!)` |
| `@search` | `search` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION` | `within` | Full-text search via `SearchEngineAdapter` / `laravel::search` |
| `@scoutBuilder` | `search` | `ARGUMENT_DEFINITION`, `INPUT_FIELD_DEFINITION`, `FIELD_DEFINITION` | `method!` | Enhance a `@search` query with a registered `ScoutEnhancer` |
| `@feature` | `feature-flags` | Types, fields, args, input fields | `name!`, `enabled` | Gate schema visibility and execution by feature flag (`repeatable`) |
| `@tracing` | `tracing` | `FIELD_DEFINITION`, `OBJECT` | — | Emit per-field Apollo / Federated (`ftv1`) / OpenTelemetry trace spans |
