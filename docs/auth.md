# Authentication, Policies & Caching

- [Authentication Guards (`@guard` & `@auth`)](#authentication-guards-guard--auth)
  - [Registering guards](#registering-guards)
  - [Error handling (`AuthenticationErrorHandler`)](#error-handling-authenticationerrorhandler)
- [Query Scoping (`@whereAuth`)](#query-scoping-whereauth)
- [Authorization Policies (`#[meridias_beacon::policy]`)](#authorization-policies-meridias_beaconpolicy)
  - [Bridging `#[laravel::auth::policy]`](#bridging-laravelauthpolicy)
  - [All 6 `@can*` directives](#all-6-can-directives)
  - [Query-level policies (`@canQuery`)](#query-level-policies-canquery)
- [Query & Field Caching (`@cache`, `@cacheKey`, `@clearCache`)](#query--field-caching-cache-cachekey-clearcache)
- [HTTP `Cache-Control` Headers (`@cacheControl`)](#http-cache-control-headers-cachecontrol)

<a name="authentication-guards-guard--auth"></a>
## Authentication Guards (`@guard` & `@auth`)

- `@guard`: Rejects unauthenticated requests with an `authentication` error (`Unauthenticated.`) and `extensions.guards`. Can be placed on `FIELD_DEFINITION` or `OBJECT` types (`type SecretBox @guard { ... }`). Accepts `with: ["web", "api"]` to override `MeridiasBeaconConfig::guards`.
- `@auth`: Returns the currently authenticated user object (`AuthenticatedUser`) or `null` for guests without failing the request. Accepts an optional `guard: "api"`.

```graphql
type Query {
    me: User @auth(guard: "bearer")
    secret: String! @guard(with: ["bearer"])
}
```

<a name="registering-guards"></a>
### Registering guards

Register async `AuthGuard` implementations or closure-based guards with `register_guard_fn`:

```rust
use meridias_beacon::auth::AuthenticatedUser;
use meridias_beacon::MeridiasBeaconServiceProvider;

let provider = MeridiasBeaconServiceProvider::new()
    .guards(vec!["bearer".to_owned()])
    .register_guard_fn("bearer", |ctx| {
        let token = ctx
            .request_headers()
            .and_then(|h| h.get("authorization"))
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::to_owned);
        Box::pin(async move {
            let Some(token) = token else {
                return Ok(None);
            };
            // Look up your #[meridias_beacon::model] User and wrap in AuthenticatedUser:
            let user: Option<User> = User::query()
                .filter(laravel::db::col("api_token").eq(token))
                .first()
                .await
                .map_err(|e| meridias_beacon::MeridiasBeaconError::Execution(e.to_string()))?;
            Ok(user.map(|u| AuthenticatedUser::from_object(u.id.to_string(), "bearer", u)))
        })
    });
```

Also available: `ContextAuthGuard` (reads pre-populated `AuthenticatedUser`, `Arc<dyn GraphQLObject>`, or `user_id` from `HttpGraphQLContext` / `UserGraphQLContext`), `AuthenticatedUser::from_any` / `from_id`, and `AttemptAuthentication` route middleware.

<a name="error-handling-authenticationerrorhandler"></a>
### Error handling (`AuthenticationErrorHandler`)

Unauthenticated `@guard` failures produce `extensions.category = "authentication"` and `extensions.guards` listing the checked guard names.

<a name="query-scoping-whereauth"></a>
## Query Scoping (`@whereAuth`)

`@whereAuth` restricts `@all`, `@find`, `@first`, `@count`, `@aggregate`, and `@paginate` queries to rows owned by the authenticated user:

```graphql
type Query {
    myPosts: [Post!]! @all @guard @whereAuth(column: "author_id")
    myPostsByAuthor: [Post!]! @all @guard @whereAuth(relation: "author")
}
```

- `column: "author_id"` injects `WHERE author_id = <user_id>`.
- `relation: "author"` applies an existential relation constraint against the user ID.

<a name="authorization-policies-meridias_beaconpolicy"></a>
## Authorization Policies (`#[meridias_beacon::policy]`)

<a name="bridging-laravelauthpolicy"></a>
### Bridging `#[laravel::auth::policy]`

Annotate your standard Laravel Rust `#[laravel::auth::policy]` `impl` block with `#[meridias_beacon::policy]` (in either order) to expose every policy ability and `before` hook to GraphQL:

```rust
use laravel::auth::{Access, policy as laravel_policy};

#[derive(Debug, Default)]
pub struct PostPolicy;

#[meridias_beacon::policy(name = "PostPolicy", model = "Post")]
#[laravel_policy]
impl PostPolicy {
    pub fn before(user: &User) -> Option<bool> {
        (user.role == "admin").then_some(true)
    }

    pub fn view(user: Option<&User>, post: &Post) -> Access {
        if post.published || user.is_some_and(|u| post.author_id == Some(u.id)) {
            Access::allow()
        } else {
            Access::deny("Only the author or an admin may view drafts.")
        }
    }

    pub fn create(user: &User) -> Access {
        if user.role == "editor" {
            Access::allow()
        } else {
            Access::deny("Only editors may create posts.")
        }
    }

    pub fn update(user: &User, post: &Post) -> Access {
        if post.author_id == Some(user.id) {
            Access::allow()
        } else {
            Access::deny("You do not own this post.")
        }
    }
}
```

Authorization denials return `extensions.category = "authorization"` with the `Access::deny(...)` message preserved (handled by `AuthorizationErrorHandler`).

<a name="all-6-can-directives"></a>
### All 6 `@can*` directives

| Directive | Timing & Target |
| :--- | :--- |
| `@canModel(ability: "create", model: "Post")` | Checks class-level ability before execution |
| `@canFind(ability: "update", find: "id", model: "Post")` | Loads target model by `find` arg before mutation/query and checks instance ability |
| `@canResolved(ability: "view", model: "Post")` | Checks instance ability after the field resolves its model |
| `@canRoot(ability: "view_secret", model: "Post")` | Checks instance ability against the parent `root` object on a child field |
| `@canQuery(ability: "visible", model: "Post")` | Applies a `QueryAuthorization` filter to the query builder |
| `@can(ability: "...", model: "...", find: "...", query: false, injectArgs: false, args: {...})` | Unified authorization directive covering model, find, and query modes |

<a name="query-level-policies-canquery"></a>
### Query-level policies (`@canQuery`)

Return `QueryAuthorization::allow()`, `QueryAuthorization::deny("...")`, or `QueryAuthorization::allow_with_condition(WhereConditionNode::...)` from a policy method or `MeridiasBeaconServiceProvider::register_query_policy(...)` to inject row-level security conditions directly into SQL queries. For standalone ability checks without a model policy struct, register callbacks with `MeridiasBeaconServiceProvider::register_gate(...)`.

<a name="query--field-caching-cache-cachekey-clearcache"></a>
## Query & Field Caching (`@cache`, `@cacheKey`, `@clearCache`)

`meridias-beacon` supports both parsed query document caching (`QueryCacheConfig`) and field-level result caching:

```graphql
type User {
    id: ID! @cacheKey
    cachedStats(kind: String!): String! @cache(maxAge: 60, private: true, tags: ["stats"])
}

type Query {
    publicFeed: [Post!]! @all @cache(maxAge: 60, tags: ["posts-feed"])
}

type Mutation {
    updatePost(id: ID!, title: String!): Post!
        @update
        @clearCache(type: "Post", idSource: { argument: "id" })
        @clearCache(type: "Query", field: "publicFeed")
}
```

- `@cache(maxAge, private, tags)`: Caches field responses per argument/parent key (and per user when `private: true`).
- `@cacheKey`: Marks the identifier field used to compute parent object cache keys.
- `@clearCache`: Invalidates cache entries by `type` + `idSource` (`{ argument: "..." }` or `{ field: "..." }`), `field`, or `tags`.
- **`QueryCache` & `QueryCacheConfig`**: Bounds in-memory document and fallback entry counts (`max_documents`, `max_entries`) with active TTL pruning, supports targeting a named `laravel::cache` store (`store`), custom `CacheKeyAndTags` via `with_cache_key_generator`, and `CacheFallbackMode::StrictContext` (`QueryCache::strict(...)`) in production.

<a name="http-cache-control-headers-cachecontrol"></a>
## HTTP `Cache-Control` Headers (`@cacheControl`)

Annotate types or fields with `@cacheControl(maxAge: ..., scope: PUBLIC | PRIVATE, inheritMaxAge: ...)`:

- `meridias-beacon` computes the effective HTTP `Cache-Control` header across all executed fields (taking the minimum `maxAge` and narrowing `PUBLIC` to `PRIVATE` whenever `@guard`, `@auth`, or `@cache(private: true)` runs).
- `maxAge: 0` emits `no-cache` (or `no-cache, private` on authenticated/guarded responses).
