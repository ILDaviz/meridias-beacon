# Models, Relations & Pagination

- [Defining Models](#defining-models)
  - [Column mapping & attributes](#column-mapping--attributes)
  - [Scopes (`#[meridias_beacon::scope]` & `@builder`)](#scopes-meridias_beaconscope--builder)
- [Query Directives](#query-directives)
  - [Aggregates & limits](#aggregates--limits)
- [Filter Directives](#filter-directives)
- [Dynamic Filtering (`@whereConditions` & `@whereHasConditions`)](#dynamic-filtering-whereconditions--wherehasconditions)
- [Dynamic Sorting (`@orderBy`)](#dynamic-sorting-orderby)
- [Relationships & Anti-N+1 Batch Loading](#relationships--anti-n1-batch-loading)
  - [Supported relationships](#supported-relationships)
  - [Eager loading directives](#eager-loading-directives)
- [Pagination (`@paginate`)](#pagination-paginate)
  - [Offset pagination (`PAGINATOR` & `SIMPLE`)](#offset-pagination-paginator--simple)
  - [Relay cursor pagination (`CONNECTION`)](#relay-cursor-pagination-connection)
  - [Paginating relationships](#paginating-relationships)

<a name="defining-models"></a>
## Defining Models

Annotate your `laravel::model::model` struct with `#[meridias_beacon::model]` (in either order) to generate `GraphQLObject`, `GraphQLModel`, and `inventory` auto-discovery:

```rust
use laravel::model::{BelongsTo, BelongsToMany, HasMany, model};

#[meridias_beacon::model]
#[model(table = "posts")]
pub struct Post {
    pub id: i64,
    pub author_id: Option<i64>,
    pub title: String,
    pub body: String,
    pub published: bool,
    pub views: i64,

    #[belongs_to(foreign_key = "author_id", owner_key = "id")]
    pub author: BelongsTo<Option<User>>,

    #[has_many(foreign_key = "post_id", local_key = "id")]
    pub comments: HasMany<Comment>,

    #[belongs_to_many(
        table = "post_tag",
        foreign_join_key = "post_id",
        related_join_key = "tag_id"
    )]
    #[meridias_beacon(relation(pivot_columns = ["featured"]))]
    pub tags: BelongsToMany<Tag>,
}
```

<a name="column-mapping--attributes"></a>
### Column mapping & attributes

`#[meridias_beacon::model(...)]` accepts optional arguments:

- `name = "CustomName"`: Override the GraphQL/model name (defaults to the Rust struct name).
- `soft_deletes` or `soft_deletes = "archived_at"`: Enable soft-delete filtering (`deleted_at` by default).
- `timestamps = true|false`: Override `GraphQLModel::has_timestamps`.
- `connection = "analytics"`: Override `GraphQLModel::connection_name`.

In SDL, `meridias-beacon` matches the GraphQL type name to the registered model name, or you can specify `@model(class: "Post")` on the object type or field directive (`@all(model: "Post")`).

<a name="scopes-meridias_beaconscope--builder"></a>
### Scopes (`#[meridias_beacon::scope]` & `@builder`)

Define reusable query scopes inside a `#[meridias_beacon::scopes]` inherent `impl` block or as standalone `#[meridias_beacon::scope(model = ...)]` functions:

```rust
use laravel::db::{Builder, col};
use serde_json::Value as JsonValue;

#[meridias_beacon::scopes]
impl Post {
    #[meridias_beacon::scope]
    pub fn published(query: Builder<Self>) -> Builder<Self> {
        query.filter(col("published").eq(true))
    }

    #[meridias_beacon::scope(name = "minViews")]
    pub fn min_views(query: Builder<Self>, min: JsonValue) -> Builder<Self> {
        let threshold = min.as_i64().unwrap_or(0);
        query.filter(col("views").ge(threshold))
    }
}
```

Apply scopes in SDL using `@all(scopes: ["published"])`, `@paginate(scopes: ["published"])`, or on arguments with `@scope(name: "minViews")`. Mark always-on scopes with `#[meridias_beacon::scope(global)]` (or `register_model_global_scope`), exclude them with `@withoutGlobalScopes`, or supply custom builders via `@builder(method: "...")` (`register_model_builder`) and `@paginate(builder: "...")` (`register_paginated_builder`).

<a name="query-directives"></a>
## Query Directives

| Directive | Return Shape | Description |
| :--- | :--- | :--- |
| `@all` | `[Model!]!` | Fetch all matching rows |
| `@find` | `Model` | Fetch a single row by unique filter; errors if multiple rows match (`fail: true` returns `modelNotFound` instead of `null`) |
| `@first` | `Model` | Fetch the first matching row (`LIMIT 1`) |
| `@select` | Field/Object | Opt-in SQL column projection for `@all`, `@find`, `@first`, and `@paginate` |
| `@bind` | Field/Arg | Route/argument model binding before field resolution |
| `@limit` | Argument | Applies a client-controlled `LIMIT` |

<a name="column-projection--select"></a>
### Column projection (`@select`)

By default, `@all`, `@find`, `@first`, and `@paginate` select every column declared on the model (`laravel-rust` 0.3.0's default behavior). Annotating a type or any of its fields with `@select(columns: [...])` opts that type into projecting only the database columns required by the client's selection set:

```graphql
type Query {
    users: [User!]! @all
}

type User {
    id: ID! @select(columns: ["id"])
    name: String! @select(columns: ["name"])
    email: String! @select(columns: ["email"])
    fullName: String! @select(columns: ["first_name", "last_name"])
    posts: [Post!]! @hasMany
}
```

Rules and automatic inclusions:

- Types without `@select` keep executing `SELECT *` unchanged.
- Once a type opts in, every field must declare `@select(columns: [...])` (use `@select(columns: [])` for fields needing no columns) unless resolved by a relation directive (`@belongsTo`, `@hasMany`, ...), `@count`, or `@aggregate` without a `builder` argument.
- Eager-load directives (`@with`, `@withCount`, `@withRelation`, `@lazyLoad`) add their parent key columns automatically, but the field still needs `@select` for its own value.
- The primary key, type-level `@select(columns: [...])` columns, foreign/local/morph key columns required by requested relations, and `@cacheKey` field columns on types with `@cache` fields are always included automatically.
- Keyset pagination (`cursorMode: KEYSET`) automatically merges its sort columns so cursors encode cleanly even when the client omits sort fields from the selection set.
- `@canRoot` / `@can(root: true)` and `@canResolved` / `@can(resolved: true)` on opted-in types require `@select` on the object type itself so policy columns are always loaded.
- Columns are qualified with the model table name using the driver's identifier quoting (backticks for SQLite/MySQL/MariaDB, double quotes for PostgreSQL).
- Phase 1 applies projection to `@all`, `@find`, `@first`, and `@paginate`; relation queries loaded in subsequent batches still use `SELECT *`.

<a name="aggregates--limits"></a>
### Aggregates & limits

Compute SQL aggregates directly in SDL:

```graphql
type Query {
    postsCount(published: Boolean @eq): Int! @count(model: "Post")
    totalViews: Float @aggregate(model: "Post", function: SUM, column: "views")
}
```

Supported `@aggregate` functions: `COUNT`, `SUM`, `AVG`, `MIN`, `MAX`. Both `@count` and `@aggregate` also work on model relation fields (`@count(relation: "posts")`, `@aggregate(relation: "posts", column: "views", function: SUM)`).

<a name="filter-directives"></a>
## Filter Directives

Apply declarative argument filters to `@all`, `@find`, `@first`, `@paginate`, `@count`, and `@aggregate`:

- `@eq`, `@neq`: Equality / inequality (`column = value` / `column != value`; defaults to argument name unless `key:` is passed)
- `@in`, `@notIn`: Membership (`WHERE column IN (...)` / `NOT IN (...)`)
- `@like`: SQL `LIKE` pattern match
- `@where(operator: "...", key: "...")`: Arbitrary comparison operator
- `@whereKey`: Filter by model primary key
- `@whereBetween`, `@whereNotBetween`: Range filters (`from` / `to`)
- `@whereNull`, `@whereNotNull`: Nullability checks
- `@whereJsonContains`: JSON containment checks

<a name="dynamic-filtering-whereconditions--wherehasconditions"></a>
## Dynamic Filtering (`@whereConditions` & `@whereHasConditions`)

Use the `_` placeholder type with `@whereConditions` and `@whereHasConditions` to let `WhereConditionsManipulator` generate recursive boolean `AND` / `OR` / `HAS` input types:

```graphql
type Query {
    posts(
        where: _ @whereConditions(columns: ["id", "title", "published", "views"])
        hasComments: _ @whereHasConditions(relation: "comments", columns: ["body"])
    ): [Post!]! @paginate
}
```

Clients can query with nested boolean trees across all 14 `SQLOperator` variants (`EQ`, `NEQ`, `GT`, `GTE`, `LT`, `LTE`, `LIKE`, `NOT_LIKE`, `IN`, `NOT_IN`, `BETWEEN`, `NOT_BETWEEN`, `IS_NULL`, `IS_NOT_NULL`):

```graphql
query {
  posts(
    where: {
      AND: [
        { column: PUBLISHED, operator: EQ, value: true }
        {
          OR: [
            { column: VIEWS, operator: GTE, value: 100 }
            { column: TITLE, operator: LIKE, value: "%Rust%" }
          ]
        }
      ]
    }
    hasComments: {
      condition: { column: BODY, operator: LIKE, value: "%GraphQL%" }
    }
  ) {
    data { id title }
  }
}
```

> [!NOTE]
> When `columns` or `columnsEnum` is specified on `@whereConditions` / `@whereHasConditions` / `@whereDoesntHaveConditions` / `@orderBy`, `column` expects an unquoted GraphQL enum member (such as `PUBLISHED` or `VIEWS`); when omitted, `column` accepts any column name as a `String`.

Use `@whereDoesntHaveConditions` as the negative counterpart to `@whereHasConditions` to filter records by the absence of related models matching client-supplied conditions (compiled as a `HAS` check with `operator: LT, amount: 1` / `NOT EXISTS`):

```graphql
type Query {
    posts(
        doesntHaveComments: _ @whereDoesntHaveConditions(columns: ["body"])
    ): [Post!]! @paginate
}
```

- When `relation` is omitted, a leading `doesntHave` prefix on the argument name is stripped and lower-camel-cased (`doesntHaveComments` → `comments`, `doesntHaveUserCompany` → `userCompany`).
- Passing a condition object (such as `{ column: BODY, operator: LIKE, value: "%spam%" }`) excludes records that have any matching related row, while keeping records with no related rows at all.
- Passing `{}` returns only records with no related rows; passing `null` leaves the query unchanged.
- Dot notation such as `relation: "user.company"` is supported for nested relation traversal.

You can also lock allowed columns via `columnsEnum: "MyEnum"`, wrap incoming trees via `@whereConditions(handler: "...")` (`MeridiasBeaconServiceProvider::register_where_conditions_handler`), or register custom operators via `Operator` + `WhereConditionsConfig { allow_custom_operators: true }`.

<a name="dynamic-sorting-orderby"></a>
## Dynamic Sorting (`@orderBy`)

Use `orderBy: _ @orderBy(...)` to generate typed `OrderByClause` inputs supporting columns, `columnsEnum`, related model columns, and relation aggregates (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`):

```graphql
enum PostSortColumn {
    ID @enum(value: "id")
    TITLE @enum(value: "title")
    VIEWS @enum(value: "views")
}

type Query {
    posts(
        orderBy: _ @orderBy(
            columnsEnum: "PostSortColumn",
            relations: [{ relation: "author", columns: ["name"] }]
        )
    ): [Post!]! @all
}
```

```graphql
query {
  posts(orderBy: [
    { author: { column: NAME }, order: ASC }
    { column: VIEWS, order: DESC }
  ]) {
    id
    title
  }
}
```

<a name="relationships--anti-n1-batch-loading"></a>
## Relationships & Anti-N+1 Batch Loading

When `MeridiasBeaconConfig::batchload_relations` is `true` (the default), `RelationBatchLoader` automatically groups sibling relation queries by cohort and executes a single batched SQL query instead of N+1 queries.

<a name="supported-relationships"></a>
### Supported relationships

All 11 Laravel relationship directives are supported:

- `@belongsTo`, `@hasOne`, `@hasMany`
- `@belongsToMany` (including pivot fields via `pivot: PivotType` and `#[meridias_beacon(relation(pivot_columns = [...]))]`)
- `@hasOneThrough`, `@hasManyThrough`
- `@morphTo`, `@morphOne`, `@morphMany`, `@morphToMany`, `@morphedByMany` (with `#[morph]` enums and `register_morph_type`)

<a name="eager-loading-directives"></a>
### Eager loading directives

- `@with(relation: "...")`: Preload a relation before field execution.
- `@withCount(relation: "...")`: Preload `<relation>_count`.
- `@withRelation(relation: "...", scopes: [...])`: Eager load with custom scopes.
- `@lazyLoad(relations: ["..."])`: Batch-load multiple relations on resolved models.

<a name="pagination-paginate"></a>
## Pagination (`@paginate`)

`@paginate` transforms `[Model!]!` fields into paginated wrapper types at schema-build time (`PaginationManipulator`).

<a name="offset-pagination-paginator--simple"></a>
### Offset pagination (`PAGINATOR` & `SIMPLE`)

- `type: PAGINATOR` (default): Generates `<Model>Paginator` (`data` + `paginatorInfo: PaginatorInfo!`) and injects `first: Int` and `page: Int` arguments.
- `type: SIMPLE`: Generates `<Model>SimplePaginator` (`data` + `paginatorInfo: SimplePaginatorInfo!`) without a total count query.

```graphql
type Query {
    posts: [Post!]! @paginate(defaultCount: 10, maxCount: 50)
    simplePosts: [Post!]! @paginate(type: SIMPLE)
}
```

<a name="relay-cursor-pagination-connection"></a>
### Relay cursor pagination (`CONNECTION`)

- `type: CONNECTION`: Generates `<Model>Connection`, `<Model>Edge` (`cursor`, `node`), and `PageInfo`, injecting `first`, `after`, `last`, and `before` arguments (with RFC 4648 base64 cursors):

```graphql
type Query {
    postsConnection: [Post!]! @paginate(type: CONNECTION, defaultCount: 10)
}
```

<a name="paginating-relationships"></a>
### Paginating relationships

All list relationship directives (`@hasMany`, `@belongsToMany`, `@hasManyThrough`, `@morphMany`, `@morphToMany`, `@morphedByMany`) accept `type`, `defaultCount`, `maxCount`, `allowUnlimited`, and `edgeType`:

```graphql
type User {
    id: ID!
    posts: [Post!]! @hasMany(type: PAGINATOR, defaultCount: 5, maxCount: 20)
    roles: [Role!]! @belongsToMany(type: CONNECTION, edgeType: "CustomRoleEdge")
}
```

<a name="unlimited-pagination"></a>
### Unlimited results (`allowUnlimited`)

Enable `allowUnlimited: true` on `@paginate` or a paginated relation directive (or set `PaginationConfig::allow_unlimited` / `BEACON_PAGINATION_ALLOW_UNLIMITED=true`) to generate a nullable `first: Int` argument instead of `first: Int!`. Passing `first: null` returns all matching items on a single page without running a `COUNT(*)` query (and batch-loads all children in a single unwindowed query for nested relations).

Combining `allowUnlimited: true` with a non-null `maxCount` is rejected at schema build time (and `first: null` is rejected at runtime if `max_count` is set after schema caching). Because `PaginationConfig::default()` sets `max_count: Some(100)`, either configure `max_count: None` or explicitly override it per field with `maxCount: null`:

```graphql
type Query {
    allPosts: [Post!]! @paginate(allowUnlimited: true, maxCount: null)
}
```
