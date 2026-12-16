# Subscriptions, Async Mutations & `@defer`

- [GraphQL Subscriptions](#graphql-subscriptions)
  - [Feature flag & configuration](#feature-flag--configuration)
  - [Defining a subscription (`#[meridias_beacon::subscription]`)](#defining-a-subscription-meridias_beaconsubscription)
  - [Schema directives (`@subscription` & `@broadcast`)](#schema-directives-subscription--broadcast)
  - [Broadcast drivers (Reverb, Pusher, Echo/SSE, Log)](#broadcast-drivers-reverb-pusher-echosse-log)
  - [HTTP endpoints & channel authorization](#http-endpoints--channel-authorization)
  - [Queued broadcasts](#queued-broadcasts)
- [Async Mutations (`@async`)](#async-mutations-async)
- [Incremental Delivery (`@defer`)](#incremental-delivery-defer)

<a name="graphql-subscriptions"></a>
## GraphQL Subscriptions

`meridias-beacon` provides full GraphQL subscription support with channel authorization, topic partitioning, per-subscriber filtering, and re-execution of each subscriber's GraphQL selection set.

<a name="feature-flag--configuration"></a>
### Feature flag & configuration

Enable the `subscriptions` feature on `meridias-beacon` (and `reverb` on `laravel-rust` when using Laravel Reverb; also add `redis` when using `storage = "redis"` with `RedisSubscriptionStorage`):

```toml
laravel-rust = { version = "0.3.0", default-features = false, features = ["database-sqlite", "reverb"] }
meridias-beacon = { version = "0.1.1", default-features = false, features = ["database-sqlite", "subscriptions"] }
```

Configure `SubscriptionsConfig` on `MeridiasBeaconServiceProvider`:

```rust
use meridias_beacon::config::SubscriptionsConfig;
use meridias_beacon::MeridiasBeaconServiceProvider;

let provider = MeridiasBeaconServiceProvider::new().subscriptions(SubscriptionsConfig {
    broadcaster: "reverb".to_owned(),
    storage: "cache".to_owned(), // or "redis" with `--features redis`
    version: 2,
    queue_broadcasts: false,
    verify_webhook_signature: true,
    webhook_max_age_secs: Some(300),
    ..Default::default()
});
```

Both `CacheSubscriptionStorage` and `RedisSubscriptionStorage` also provide `.strict_production()` to require an active `laravel::context::Context` (and `redis` feature for Redis) rather than falling back to local in-memory indexes.

<a name="defining-a-subscription-meridias_beaconsubscription"></a>
### Defining a subscription (`#[meridias_beacon::subscription]`)

Implement `GraphQLSubscription` on a `Default` struct annotated with `#[meridias_beacon::subscription]`:

```rust
use async_trait::async_trait;
use meridias_beacon::execution::GraphQLContext;
use meridias_beacon::subscriptions::{GraphQLSubscription, Subscriber};
use serde_json::Value as JsonValue;

#[derive(Debug, Clone, Default)]
#[meridias_beacon::subscription(name = "postPublished")]
pub struct PostPublishedSubscription;

#[async_trait]
impl GraphQLSubscription for PostPublishedSubscription {
    fn name(&self) -> &str {
        "postPublished"
    }

    async fn authorize(
        &self,
        _subscriber: &Subscriber,
        ctx: &dyn GraphQLContext,
    ) -> meridias_beacon::Result<bool> {
        Ok(ctx.user_id().is_some())
    }

    async fn filter(
        &self,
        subscriber: &Subscriber,
        root: &JsonValue,
    ) -> meridias_beacon::Result<bool> {
        if let Some(target_author) = subscriber.args.get("authorId").and_then(JsonValue::as_i64) {
            return Ok(root.get("author_id").and_then(JsonValue::as_i64) == Some(target_author));
        }
        Ok(true)
    }

    fn encode_topic(&self, subscriber: &Subscriber) -> String {
        if let Some(author_id) = subscriber.args.get("authorId").and_then(JsonValue::as_i64) {
            format!("POST_PUBLISHED:{author_id}")
        } else {
            "POST_PUBLISHED".to_owned()
        }
    }

    fn decode_topic(&self, _field_name: &str, root: &JsonValue) -> String {
        if let Some(author_id) = root.get("author_id").and_then(JsonValue::as_i64) {
            format!("POST_PUBLISHED:{author_id}")
        } else {
            "POST_PUBLISHED".to_owned()
        }
    }
}
```

<a name="schema-directives-subscription--broadcast"></a>
### Schema directives (`@subscription` & `@broadcast`)

```graphql
type Mutation {
    createPost(input: CreatePostInput! @spread): Post!
        @create
        @broadcast(subscription: "postPublished")
}

type Subscription {
    postPublished(authorId: Int): Post @subscription(class: "postPublished")
}
```

When a client executes `subscription { postPublished(authorId: 2) { id title } }`, `meridias-beacon` authorizes the subscriber, stores the subscription in `SubscriptionStorage` (`CacheSubscriptionStorage` or `RedisSubscriptionStorage`), and returns `extensions.lighthouse_subscriptions` with the private channel name.

When `createPost` executes, `@broadcast` passes the resolved `Post` to `SubscriptionService`, which matches subscribers by topic + `filter()`, re-executes each subscriber's GraphQL selection set, and emits the projected result to their channel.

<a name="broadcast-drivers-reverb-pusher-echosse-log"></a>
### Broadcast drivers (Reverb, Pusher, Echo/SSE, Log)

`BroadcastDriverManager` supports 4 built-in drivers:

| Driver | Config value | Transport & Auth |
| :--- | :--- | :--- |
| `ReverbBroadcaster` | `"reverb"` | Laravel Reverb (`laravel::config::broadcasting::Reverb`), HMAC-SHA256 channel grant |
| `PusherBroadcaster` | `"pusher"` | Pusher REST `/apps/{app_id}/events` with signed queries & HMAC-SHA256 auth |
| `EchoBroadcaster` | `"echo"` | Built-in Server-Sent Events (`text/event-stream` at `/graphql/subscriptions/sse/{channel}`) |
| `LogBroadcaster` | `"log"` | Records broadcasts in memory / logs for local development & diagnostics |

<a name="http-endpoints--channel-authorization"></a>
### HTTP endpoints & channel authorization

When the `subscriptions` feature is enabled, `SubscriptionRouter` automatically mounts:

- `POST /graphql/subscriptions/auth` — Authorizes private channel subscriptions (`{ "channel_name": "...", "socket_id": "..." }`) with cross-user channel isolation (`403` on user mismatch) and returns signed Reverb/Pusher auth grants.
- `POST /graphql/subscriptions/webhook` — Handles `channel_vacated` webhooks to evict disconnected subscribers from storage, verifying HMAC-SHA256 `X-Pusher-Signature` / `X-Pusher-Key` headers and `time_ms` replay window when `verify_webhook_signature` or `webhook_secret` is configured (`401` on invalid/stale requests).
- `GET /graphql/subscriptions/sse/{channel}` — Streams SSE wire frames (`event: lighthouse-subscription`) when using `EchoBroadcaster`, enforcing cross-user channel isolation (`403` on mismatch). See [Security, Threat Model & Hardening](security.md) for deployment details.

<a name="queued-broadcasts"></a>
### Queued broadcasts

Set `queue_broadcasts: true` in `SubscriptionsConfig` or `@broadcast(subscription: "postPublished", shouldQueue: true)` to enqueue `BroadcastSubscriptionJob` into `SubscriptionService::job_queue()` (`BroadcastJobQueue`) and drain asynchronously.

<a name="async-mutations-async"></a>
## Async Mutations (`@async`)

Enable the `async-mutations` feature to offload long-running mutations with `@async`:

```graphql
type Mutation {
    rebuildIndex(scope: String!): Boolean! @async(queue: "search")
}
```

- Calling `rebuildIndex` over `POST /graphql` enqueues an `AsyncMutationRecord` into `AsyncMutationQueue` (capturing the caller's `GraphQLContext` and arguments) and immediately returns `true`.
- Draining `AsyncMutationQueue::drain()` (or `AsyncMutationQueue::drain_with(|job, root, ctx| ...)` for a custom executor) restores `GraphQLContext`, passes `AsyncRoot` to the underlying resolver, re-runs pre-resolution auth checks with `debug: false`, and executes any attached `@event` side effects.
- Configure dispatch behavior via `AsyncDispatchMode` (`InMemory` for tests, `LaravelQueue` for `laravel::queue` workers, or `Both`) and use `AsyncMutationQueue::production()` (equivalent to `AsyncMutationQueue::with_mode(AsyncDispatchMode::LaravelQueue).strict_production()`) so missing queue contexts fail loudly instead of falling back to an in-memory buffer:

```rust
use meridias_beacon::async_mutations::AsyncMutationQueue;
use meridias_beacon::MeridiasBeaconServiceProvider;

let provider = MeridiasBeaconServiceProvider::new()
    .with_async_mutation_queue(AsyncMutationQueue::production());
```

<a name="incremental-delivery-defer"></a>
## Incremental Delivery (`@defer`)

Enable the `defer` feature to stream deferred fields, inline fragments, and named fragment spreads progressively:

```graphql
query ArticleDetails {
    article(id: "1") {
        id
        title
        ... @defer(label: "comments") {
            comments {
                id
                body
            }
        }
    }
}
```

- When `@defer` is active (`if: true`), `POST /graphql` responds with HTTP `200` and `Content-Type: multipart/mixed; boundary="-"`, emitting the initial payload (`"hasNext": true`) followed by incremental patch chunks (`"incremental": [...]`, `"hasNext": true -> false`).
- Passing `@defer(if: false)` skips deferral and returns a standard `application/json` response.
