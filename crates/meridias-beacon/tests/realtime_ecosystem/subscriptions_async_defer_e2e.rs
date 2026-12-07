//! Fase 10 end-to-end HTTP, driver, ORM, and feature-gate integration tests:
//! - Real-time GraphQL Subscriptions (`POST /graphql` `subscription { ... }` handshake,
//!   `@subscription`, `@broadcast(subscription: ..., shouldQueue: ...)`, `TestsSubscriptions`,
//!   Laravel Reverb `ReverbBroadcaster`, Echo/SSE `GET /graphql/subscriptions/sse/{channel}`,
//!   channel auth `POST /graphql/subscriptions/auth`, and ORM `@create @broadcast`)
//! - Async Mutations (`@async(queue: ...)` over `POST /graphql` returning `true`, queue inspection,
//!   draining via `AsyncMutationQueue::drain()` restoring `GraphQLContext` + passing `AsyncRoot`
//!   plus delayed `@event` side-effect execution)
//! - Incremental Delivery (`@defer` on `FIELD`, `INLINE_FRAGMENT`, `FRAGMENT_SPREAD`, nested
//!   `@defer` returning HTTP `200` `multipart/mixed; boundary="-"` with `hasNext: true -> false`,
//!   `@defer(if: false)` falling back to `application/json`, and per-chunk error isolation)
//! - `SchemaValidator` Fase 10 directive rules and `--no-default-features` feature-gate safety.

use meridias_beacon::ast::DocumentAST;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::schema::SchemaValidator;

#[test]
fn schema_validator_validates_and_rejects_phase10_directives() {
    let valid_sdl = r#"
        type Query {
            ping: String!
            profile: User!
        }

        type User {
            id: ID!
            name: String!
            bio: String!
        }

        type Mutation {
            updateUser(id: ID!, name: String!): User!
                @broadcast(subscription: "userUpdated", shouldQueue: true)
            rebuildSearch(scope: String!): Boolean!
                @async(queue: "search")
        }

        type Subscription {
            userUpdated(id: ID): User @subscription(class: "UserUpdated")
            userCreated: User @subscription
        }
    "#;

    let valid_doc = DocumentAST::from_sdl(valid_sdl).expect("valid Fase 10 SDL parses");
    SchemaValidator::new()
        .validate(&valid_doc)
        .expect("valid Fase 10 SDL validates cleanly");

    let invalid_cases = [
        (
            "@subscription outside Subscription root",
            r#"type Query { ping: String! @subscription }"#,
        ),
        (
            "empty @subscription(class: \"\")",
            r#"type Query { ping: String! } type Subscription { updated: String @subscription(class: "") }"#,
        ),
        (
            "@broadcast outside Mutation root",
            r#"type Query { ping: String! @broadcast(subscription: "x") }"#,
        ),
        (
            "empty @broadcast(subscription: \"\")",
            r#"type Query { ping: String! } type Mutation { save: Boolean! @broadcast(subscription: "") }"#,
        ),
        (
            "@async outside Mutation root",
            r#"type Query { ping: Boolean! @async }"#,
        ),
        (
            "empty @async(queue: \"\")",
            r#"type Query { ping: String! } type Mutation { job: Boolean! @async(queue: "") }"#,
        ),
    ];

    for (label, bad_sdl) in invalid_cases {
        let doc = DocumentAST::from_sdl(bad_sdl).expect("SDL parses before custom validator");
        let err = SchemaValidator::new()
            .validate(&doc)
            .expect_err(&format!("expected SchemaValidator error for {label}"));
        assert!(
            matches!(
                err,
                MeridiasBeaconError::Validation { .. } | MeridiasBeaconError::Directive(_)
            ),
            "unexpected error variant for {label}: {err:?}"
        );
    }
}

#[cfg(not(feature = "subscriptions"))]
#[tokio::test]
async fn feature_gate_subscriptions_disabled_returns_clean_error() {
    use std::sync::Arc;

    use meridias_beacon::execution::{
        ExecutableSchema, ExecutionRequest, UserGraphQLContext, execute_query_with_context,
    };
    use serde_json::json;

    let sdl = r#"
        type Query {
            ping: String!
        }

        type Mutation {
            emitEvent: Boolean! @mock(key: "emit")
            broadcasted: Boolean! @broadcast(subscription: "ev")
        }

        type Subscription {
            ev: String @subscription
        }
    "#;

    let schema = ExecutableSchema::parse(sdl).expect("schema parses");
    let ctx = Arc::new(UserGraphQLContext::new());

    let sub_resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("subscription { ev }"),
        ctx.clone(),
        true,
    )
    .await
    .to_json();
    let sub_msg = sub_resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        sub_msg.contains("subscriptions"),
        "expected feature error for subscription, got: {sub_resp}"
    );

    let bc_resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("mutation { broadcasted }"),
        ctx,
        true,
    )
    .await
    .to_json();
    assert_eq!(bc_resp["data"]["broadcasted"], json!(null));
    let bc_msg = bc_resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        bc_msg.contains("subscriptions"),
        "expected feature error for @broadcast, got: {bc_resp}"
    );
}

#[cfg(not(feature = "async-mutations"))]
#[tokio::test]
async fn feature_gate_async_mutations_disabled_returns_clean_error() {
    use std::sync::Arc;

    use meridias_beacon::execution::{
        ExecutableSchema, ExecutionRequest, UserGraphQLContext, execute_query_with_context,
    };
    use serde_json::json;

    let sdl = r#"
        type Query {
            ping: String!
        }

        type Mutation {
            runLater: Boolean! @async(queue: "jobs")
        }
    "#;

    let schema = ExecutableSchema::parse(sdl).expect("schema parses");
    let resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("mutation { runLater }"),
        Arc::new(UserGraphQLContext::new()),
        true,
    )
    .await
    .to_json();

    assert_eq!(resp["data"]["runLater"], json!(null));
    let msg = resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("async-mutations"),
        "expected feature error for @async, got: {resp}"
    );
}

#[cfg(not(feature = "defer"))]
#[tokio::test]
async fn feature_gate_defer_disabled_errors_only_when_active() {
    use std::sync::Arc;

    use meridias_beacon::execution::{
        ExecutableSchema, ExecutionRequest, UserGraphQLContext, execute_query_with_context,
    };
    use meridias_beacon::provider::MeridiasBeaconRegistry;
    use serde_json::json;

    let sdl = r#"
        type Query {
            fast: String! @mock(key: "fast")
            slow: String! @mock(key: "slow")
        }
    "#;

    let registry = MeridiasBeaconRegistry::default();
    registry.mocks.register("fast", |_| async { Ok("ok".into()) });
    registry.mocks.register("slow", |_| async { Ok("done".into()) });
    let valid_doc = DocumentAST::from_sdl(sdl).unwrap().validate().unwrap();
    let schema = ExecutableSchema::from_valid_schema(valid_doc, &registry);
    let ctx = Arc::new(UserGraphQLContext::new());

    let err_resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("query { fast slow @defer }"),
        ctx.clone(),
        true,
    )
    .await
    .to_json();
    let msg = err_resp["errors"][0]["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("defer"),
        "expected feature error for active @defer, got: {err_resp}"
    );

    let eager_resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("query { fast slow @defer(if: false) }"),
        ctx,
        true,
    )
    .await
    .to_json();
    assert!(eager_resp.get("errors").is_none(), "got {eager_resp}");
    assert_eq!(eager_resp["data"]["fast"], json!("ok"));
    assert_eq!(eager_resp["data"]["slow"], json!("done"));
}

#[cfg(feature = "subscriptions")]
mod end_to_end_subscriptions {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use laravel::Application;
    use laravel::config::broadcasting::Reverb as ReverbSettings;
    use laravel::testing::MakesHttpRequests;
    use meridias_beacon::config::SubscriptionsConfig;
    use meridias_beacon::execution::{GraphQLContext, ResolveInfo, ResolvedValue};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::subscriptions::{
        GraphQLSubscription, ReverbBroadcaster, Subscriber, SubscriptionBroadcaster,
    };
    use meridias_beacon::testing::{
        GraphQLTestResponseExt, MakesGraphQLRequests, MockResolverService, SubscriptionTestHelper,
    };
    use serde_json::{Value as JsonValue, json};

    fn header_str<'a>(ctx: &'a dyn GraphQLContext, name: &str) -> Option<&'a str> {
        ctx.request_headers()
            .and_then(|h| h.get(name))
            .and_then(|v| v.to_str().ok())
    }

    #[derive(Debug, Clone, Default)]
    struct PostUpdatedHttpSub {
        resolved_calls: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl GraphQLSubscription for PostUpdatedHttpSub {
        fn name(&self) -> &str {
            "postUpdated"
        }

        async fn authorize(
            &self,
            _subscriber: &Subscriber,
            ctx: &dyn GraphQLContext,
        ) -> meridias_beacon::Result<bool> {
            Ok(header_str(ctx, "x-deny-sub").is_none())
        }

        async fn filter(
            &self,
            subscriber: &Subscriber,
            root: &JsonValue,
        ) -> meridias_beacon::Result<bool> {
            let wanted = subscriber.args.get("authorId").and_then(JsonValue::as_str);
            let actual = root.get("authorId").and_then(JsonValue::as_str);
            Ok(match wanted {
                Some(w) => actual == Some(w),
                None => true,
            })
        }

        async fn resolve(
            &self,
            root: &JsonValue,
            _info: &ResolveInfo,
            ctx: &dyn GraphQLContext,
        ) -> meridias_beacon::Result<ResolvedValue> {
            if let Ok(mut guard) = self.resolved_calls.lock() {
                guard.push(header_str(ctx, "x-subscriber").unwrap_or("anon").to_owned());
            }
            Ok(ResolvedValue::from_json(root.clone()))
        }
    }

    fn echo_subscriptions_app() -> Application {
        let sdl = r#"
            type Post {
                id: ID!
                authorId: ID!
                title: String!
                secretInternal: String!
            }

            type Query {
                ping: String!
            }

            type Mutation {
                updatePost(id: ID!, authorId: ID!, title: String!): Post!
                    @mock(key: "updatePost")
                    @broadcast(subscription: "postUpdated")
            }

            type Subscription {
                postUpdated(authorId: ID): Post @subscription(class: "postUpdated")
            }
        "#;

        let mocks = MockResolverService::new();
        mocks.register("updatePost", |fv| async move {
            Ok(ResolvedValue::from_json(json!({
                "id": fv.args.get("id").cloned().unwrap_or(json!("1")),
                "authorId": fv.args.get("authorId").cloned().unwrap_or(json!("42")),
                "title": fv.args.get("title").cloned().unwrap_or(json!("Untitled")),
                "secretInternal": "never-leaked"
            })))
        });

        let sub = Arc::new(PostUpdatedHttpSub::default());

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .subscriptions(SubscriptionsConfig {
                            broadcaster: "echo".to_owned(),
                            storage: "cache".to_owned(),
                            version: 1,
                            queue_broadcasts: false,
                            ..Default::default()
                        })
                        .register_subscription_instance("postUpdated", sub.clone())
                        .with_mocks(mocks.clone()),
                );
            })
            .create()
    }

    #[laravel::test(app = echo_subscriptions_app)]
    async fn http_subscription_handshake_broadcast_auth_and_echo_sse(app: Application) {
        let helper = SubscriptionTestHelper::from_app(&app).await;

        // 1. Unauthorized subscribe rejected cleanly
        let denied = app
            .graphql("subscription { postUpdated { id title } }")
            .header("x-deny-sub", "1")
            .await;
        denied.assert_graphql_error("not authorized");

        // 2. Authorized subscribe for authorId = "42"
        let sub_42 = app
            .graphql_with_variables(
                "subscription Post42($authorId: ID) { postUpdated(authorId: $authorId) { id title } }",
                json!({ "authorId": "42" }),
            )
            .header("x-subscriber", "alice")
            .await;
        sub_42.assert_graphql_ok();
        let sub_42_json = sub_42.json();
        assert_eq!(sub_42_json["data"]["postUpdated"], json!(null));
        let ch_42 = SubscriptionTestHelper::extract_channel(&sub_42_json, Some("postUpdated"))
            .expect("v1 subscription channel returned");
        assert!(ch_42.starts_with("private-beacon-postUpdated-"));

        // 3. Second subscriber for authorId = "99"
        let sub_99 = app
            .graphql_with_variables(
                "subscription Post99($authorId: ID) { postUpdated(authorId: $authorId) { id title } }",
                json!({ "authorId": "99" }),
            )
            .header("x-subscriber", "bob")
            .await;
        sub_99.assert_graphql_ok();
        let ch_99 = SubscriptionTestHelper::extract_channel(&sub_99.json(), Some("postUpdated"))
            .expect("second subscription channel");
        assert_ne!(ch_42, ch_99);

        // 4. Channel authorization via POST /graphql/subscriptions/auth
        let auth_ok = app
            .post("/graphql/subscriptions/auth")
            .json(json!({ "channel_name": ch_42, "socket_id": "10.20" }))
            .await;
        assert_eq!(auth_ok.status(), http::StatusCode::OK);
        assert_eq!(auth_ok.json()["authorized"], json!(true));

        let auth_bad = app
            .post("/graphql/subscriptions/auth")
            .json(json!({ "channel_name": "private-missing", "socket_id": "10.20" }))
            .await;
        assert_eq!(auth_bad.status(), http::StatusCode::FORBIDDEN);

        // 5. Execute GraphQL mutation decorated with @broadcast(subscription: "postUpdated")
        let mut_resp = app
            .graphql(
                r#"mutation {
                    updatePost(id: "7", authorId: "42", title: "Live GraphQL") {
                        id
                        title
                    }
                }"#,
            )
            .await;
        mut_resp.assert_graphql_ok();
        mut_resp.assert_graphql_data_path("updatePost.title", "Live GraphQL");

        // Matching subscriber receives re-executed GraphQL projection (only id & title!)
        helper.assert_broadcasted_count(&ch_42, 1);
        helper.assert_broadcasted_count(&ch_99, 0);
        let records = helper.broadcasts_for_channel(&ch_42);
        assert_eq!(
            records[0].payload["result"]["data"],
            json!({
                "postUpdated": {
                    "id": "7",
                    "title": "Live GraphQL"
                }
            })
        );
        assert!(
            records[0].payload["result"]["data"]["postUpdated"]
                .get("secretInternal")
                .is_none()
        );

        // 6. Echo/SSE endpoint serves the emitted broadcast wire frame
        let sse = app
            .get(format!("/graphql/subscriptions/sse/{ch_42}"))
            .await;
        assert_eq!(sse.status(), http::StatusCode::OK);
        let ct = sse.header("content-type").expect("SSE content-type");
        assert!(ct.starts_with("text/event-stream"), "got {ct}");
        let body = sse.text();
        assert!(body.contains("event: lighthouse-subscription"));
        assert!(body.contains("Live GraphQL"));
    }

    fn reverb_queued_subscriptions_app(reverb: ReverbBroadcaster) -> Application {
        let sdl = r#"
            type Notice {
                id: ID!
                message: String!
            }

            type Query {
                ping: String!
            }

            type Mutation {
                publishNotice(id: ID!, message: String!): Notice!
                    @mock(key: "publishNotice")
                    @broadcast(subscription: "noticePublished", shouldQueue: true)
            }

            type Subscription {
                noticePublished: Notice @subscription(class: "noticePublished")
            }
        "#;

        let mocks = MockResolverService::new();
        mocks.register("publishNotice", |fv| async move {
            Ok(ResolvedValue::from_json(json!({
                "id": fv.args.get("id").cloned().unwrap_or(json!("1")),
                "message": fv.args.get("message").cloned().unwrap_or(json!("Hello Reverb")),
            })))
        });

        let sub = Arc::new(NoticePublishedSub);
        let broadcaster: Arc<dyn SubscriptionBroadcaster> = Arc::new(reverb);

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .subscriptions(SubscriptionsConfig {
                            broadcaster: "reverb".to_owned(),
                            storage: "cache".to_owned(),
                            version: 2,
                            queue_broadcasts: false,
                            ..Default::default()
                        })
                        .register_subscription_instance("noticePublished", sub.clone())
                        .with_subscription_broadcaster(broadcaster.clone())
                        .with_mocks(mocks.clone()),
                );
            })
            .create()
    }

    #[derive(Debug, Clone, Default)]
    struct NoticePublishedSub;

    #[async_trait]
    impl GraphQLSubscription for NoticePublishedSub {
        fn name(&self) -> &str {
            "noticePublished"
        }

        async fn authorize(
            &self,
            _subscriber: &Subscriber,
            _ctx: &dyn GraphQLContext,
        ) -> meridias_beacon::Result<bool> {
            Ok(true)
        }

        async fn filter(
            &self,
            _subscriber: &Subscriber,
            _root: &JsonValue,
        ) -> meridias_beacon::Result<bool> {
            Ok(true)
        }
    }

    fn custom_reverb_app() -> Application {
        let reverb = ReverbBroadcaster::new(ReverbSettings::new(
            "app-99",
            "key-reverb",
            "secret-reverb",
        ));
        reverb_queued_subscriptions_app(reverb)
    }

    #[laravel::test(app = custom_reverb_app)]
    async fn http_reverb_v2_handshake_queued_broadcast_and_drain(app: Application) {
        let helper = SubscriptionTestHelper::from_app(&app).await;

        let sub_resp = app
            .graphql("subscription { noticePublished { id message } }")
            .await;
        sub_resp.assert_graphql_ok();
        let sub_json = sub_resp.json();
        assert_eq!(
            sub_json["extensions"]["lighthouse_subscriptions"]["version"],
            json!(2)
        );
        let channel = SubscriptionTestHelper::extract_channel(&sub_json, None)
            .expect("v2 channel returned");

        // Signed Reverb HMAC-SHA256 channel auth grant
        let auth_resp = app
            .post("/graphql/subscriptions/auth")
            .json(json!({ "channel_name": channel, "socket_id": "44.55" }))
            .await;
        assert_eq!(auth_resp.status(), http::StatusCode::OK);
        let auth_str = auth_resp.json()["auth"].as_str().unwrap_or("").to_owned();
        assert!(
            auth_str.starts_with("key-reverb:"),
            "expected Reverb key prefix in auth grant, got: {auth_str}"
        );

        // Mutation with @broadcast(shouldQueue: true) enqueues rather than broadcasting immediately
        let mut_resp = app
            .graphql(r#"mutation { publishNotice(id: "3", message: "Queued Reverb") { id message } }"#)
            .await;
        mut_resp.assert_graphql_ok();

        assert_eq!(helper.service().job_queue().len(), 1);
        helper.assert_broadcasted_count(&channel, 0);

        let delivered = helper
            .service()
            .drain_queued_broadcasts()
            .await
            .expect("queued broadcast drains");
        assert_eq!(delivered, 1);
        assert_eq!(helper.service().job_queue().len(), 0);
        helper.assert_broadcasted_count(&channel, 1);

        let records = helper.broadcasts_for_channel(&channel);
        assert_eq!(records[0].driver, "reverb");
        assert_eq!(
            records[0].payload["result"]["data"],
            json!({
                "noticePublished": {
                    "id": "3",
                    "message": "Queued Reverb"
                }
            })
        );
    }

    #[cfg(feature = "database")]
    mod orm_broadcast {
        use std::sync::Arc;

        use async_trait::async_trait;
        use laravel::Application;
        use laravel::db::DatabaseManager;
        use laravel::model::model;
        use meridias_beacon::config::SubscriptionsConfig;
        use meridias_beacon::execution::GraphQLContext;
        use meridias_beacon::provider::MeridiasBeaconServiceProvider;
        use meridias_beacon::subscriptions::{GraphQLSubscription, Subscriber};
        use meridias_beacon::testing::{
            GraphQLTestResponseExt, MakesGraphQLRequests, SubscriptionTestHelper,
        };
        use serde_json::{Value as JsonValue, json};

        #[meridias_beacon::model]
        #[model(table = "phase10_posts")]
        pub struct Phase10Post {
            pub id: i64,
            pub title: String,
        }

        #[derive(Debug, Clone, Default)]
        struct PostCreatedSub;

        #[async_trait]
        impl GraphQLSubscription for PostCreatedSub {
            fn name(&self) -> &str {
                "postCreated"
            }

            async fn authorize(
                &self,
                _subscriber: &Subscriber,
                _ctx: &dyn GraphQLContext,
            ) -> meridias_beacon::Result<bool> {
                Ok(true)
            }

            async fn filter(
                &self,
                _subscriber: &Subscriber,
                _root: &JsonValue,
            ) -> meridias_beacon::Result<bool> {
                Ok(true)
            }
        }

        fn orm_broadcast_app() -> Application {
            let sdl = r#"
                type Phase10Post @model(class: "Phase10Post") {
                    id: ID!
                    title: String!
                }

                input CreatePostInput {
                    title: String!
                }

                type Query {
                    posts: [Phase10Post!]! @all(model: "Phase10Post")
                }

                type Mutation {
                    createPost(input: CreatePostInput! @spread): Phase10Post!
                        @create(model: "Phase10Post")
                        @broadcast(subscription: "postCreated")
                }

                type Subscription {
                    postCreated: Phase10Post @subscription(class: "postCreated")
                }
            "#;

            Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_envs([
                    ("DB_CONNECTION", "sqlite"),
                    ("DATABASE_URL", "sqlite::memory:"),
                ])
                .with_providers(move |providers| {
                    providers.add(
                        MeridiasBeaconServiceProvider::new()
                            .schema_sdl(sdl)
                            .subscriptions(SubscriptionsConfig {
                                broadcaster: "log".to_owned(),
                                storage: "cache".to_owned(),
                                version: 1,
                                ..Default::default()
                            })
                            .register_model::<Phase10Post>()
                            .register_subscription_instance(
                                "postCreated",
                                Arc::new(PostCreatedSub),
                            ),
                    );
                })
                .create()
        }

        #[laravel::test(app = orm_broadcast_app)]
        async fn orm_create_mutation_broadcasts_model_object_to_subscription(app: Application) {
            let db = app.resolve::<DatabaseManager>().await;
            let conn = db.default_connection().expect("sqlite connection");
            conn.schema()
                .create("phase10_posts", |t| {
                    t.id();
                    t.string("title");
                })
                .await
                .expect("create phase10_posts table");

            let helper = SubscriptionTestHelper::from_app(&app).await;
            let sub_resp = app.graphql("subscription { postCreated { id title } }").await;
            sub_resp.assert_graphql_ok();
            let channel =
                SubscriptionTestHelper::extract_channel(&sub_resp.json(), Some("postCreated"))
                    .expect("subscription channel");

            let mut_resp = app
                .graphql(r#"mutation { createPost(input: { title: "Stored Row" }) { id title } }"#)
                .await;
            mut_resp.assert_graphql_ok();
            mut_resp.assert_graphql_data_path("createPost.title", "Stored Row");

            helper.assert_broadcasted_count(&channel, 1);
            let records = helper.broadcasts_for_channel(&channel);
            assert_eq!(
                records[0].payload["result"]["data"]["postCreated"]["title"],
                json!("Stored Row")
            );
        }
    }
}

#[cfg(feature = "async-mutations")]
mod end_to_end_async_mutations {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use async_trait::async_trait;
    use laravel::Application;
    use meridias_beacon::async_mutations::{AsyncMutationQueue, AsyncRoot};
    use meridias_beacon::directives::Directive;
    use meridias_beacon::directives::contracts::{FieldMiddleware, FieldValue, NextField};
    use meridias_beacon::execution::{GraphQLContext, ResolvedValue};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use serde_json::{Value as JsonValue, json};

    #[derive(Debug, Clone)]
    struct RecordedAsyncRun {
        field_name: String,
        queue: Option<String>,
        tenant_header: Option<String>,
        title_arg: String,
    }

    #[derive(Debug, Clone)]
    struct CaptureAsyncRootMiddleware {
        runs: Arc<Mutex<Vec<RecordedAsyncRun>>>,
    }

    impl Directive for CaptureAsyncRootMiddleware {
        fn name(&self) -> &str {
            "captureAsyncRoot"
        }

        fn definition(&self) -> &str {
            "directive @captureAsyncRoot on FIELD_DEFINITION"
        }
    }

    #[async_trait]
    impl FieldMiddleware for CaptureAsyncRootMiddleware {
        async fn handle_field(
            &self,
            field: FieldValue,
            next: NextField<'_>,
        ) -> meridias_beacon::Result<ResolvedValue> {
            if field.field_name == "sendReport" {
                let root = AsyncRoot::from_resolved(&field.root)
                    .expect("queued execution must pass AsyncRoot as $root");
                let title_arg = field
                    .args
                    .get("title")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned();
                let tenant_header = field
                    .context
                    .as_deref()
                    .and_then(|c| c.downcast_ref::<Arc<dyn GraphQLContext>>())
                    .and_then(|ctx| ctx.request_headers())
                    .and_then(|h| h.get("x-tenant"))
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                if let Ok(mut guard) = self.runs.lock() {
                    guard.push(RecordedAsyncRun {
                        field_name: root.field_name.clone(),
                        queue: root.queue.clone(),
                        tenant_header,
                        title_arg,
                    });
                }
            }
            next.run(field).await
        }
    }

    fn async_mutation_app(
        queue: AsyncMutationQueue,
        runs: Arc<Mutex<Vec<RecordedAsyncRun>>>,
    ) -> Application {
        let sdl = r#"
            type Query {
                ping: String!
            }

            type Mutation {
                sendReport(title: String! @trim): Boolean!
                    @async(queue: "reports")
                    @field(resolver: "sendReport")
            }
        "#;

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                let provider = MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .with_async_mutation_queue(queue.clone())
                    .register_field_middleware(CaptureAsyncRootMiddleware {
                        runs: Arc::clone(&runs),
                    })
                    .register_resolver("sendReport", |_args| async { Ok(json!(true)) });

                providers.add(provider);
            })
            .create()
    }

    #[tokio::test]
    async fn http_async_mutation_enqueues_and_drain_executes_with_async_root_and_context() {
        let queue = AsyncMutationQueue::new();
        let runs = Arc::new(Mutex::new(Vec::new()));
        let app = async_mutation_app(queue.clone(), Arc::clone(&runs));

        let resp = app
            .graphql(r#"mutation { sendReport(title: "  Quarterly Summary  ") }"#)
            .header("x-tenant", "acme-corp")
            .await;
        resp.assert_graphql_ok();
        resp.assert_graphql_data(json!({ "sendReport": true }));

        // Enqueued only: actual resolver has NOT run yet
        assert_eq!(runs.lock().expect("lock").len(), 0);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.pending_for_queue("reports").len(), 1);

        let records = queue.drain().await.expect("drain async mutations");
        assert_eq!(records.len(), 1);
        assert_eq!(queue.len(), 0);

        let captured = runs.lock().expect("lock");
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].field_name, "sendReport");
        assert_eq!(captured[0].queue.as_deref(), Some("reports"));
        assert_eq!(captured[0].tenant_header.as_deref(), Some("acme-corp"));
        assert_eq!(captured[0].title_arg, "Quarterly Summary");
    }

    #[derive(Debug, Clone)]
    struct CaptureUserMiddleware {
        users: Arc<Mutex<Vec<Option<String>>>>,
    }

    impl Directive for CaptureUserMiddleware {
        fn name(&self) -> &str {
            "captureUser"
        }

        fn definition(&self) -> &str {
            "directive @captureUser on FIELD_DEFINITION"
        }
    }

    #[async_trait]
    impl FieldMiddleware for CaptureUserMiddleware {
        async fn handle_field(
            &self,
            field: FieldValue,
            next: NextField<'_>,
        ) -> meridias_beacon::Result<ResolvedValue> {
            if field.field_name == "rebuildCache" {
                assert!(AsyncRoot::is_async_root(&field.root));
                let uid = field
                    .context
                    .as_deref()
                    .and_then(|c| c.downcast_ref::<Arc<dyn GraphQLContext>>())
                    .and_then(|ctx| ctx.user_id().map(str::to_owned));
                if let Ok(mut guard) = self.users.lock() {
                    guard.push(uid);
                }
            }
            next.run(field).await
        }
    }

    #[tokio::test]
    async fn direct_async_mutation_delays_side_effects_and_preserves_user_id() {
        let queue = AsyncMutationQueue::new();
        let captured_users = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let captured_users_mw = Arc::clone(&captured_users);
        let event_fires = Arc::new(AtomicUsize::new(0));
        let event_fires_clone = Arc::clone(&event_fires);

        let sdl = r#"
            type Query {
                status: String!
            }

            type Mutation {
                rebuildCache(scope: String!): Boolean!
                    @async(queue: "maintenance")
                    @field(resolver: "rebuildCache")
                    @event(dispatch: "CacheRebuilt")
            }
        "#;

        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                let fires = Arc::clone(&event_fires_clone);
                let provider = MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .with_async_mutation_queue(queue.clone())
                    .register_field_middleware(CaptureUserMiddleware {
                        users: Arc::clone(&captured_users_mw),
                    })
                    .register_resolver("rebuildCache", |_args| async { Ok(json!(true)) })
                    .register_event_dispatcher("CacheRebuilt", move |_val, _args| {
                        let fires = Arc::clone(&fires);
                        async move {
                            fires.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        }
                    });
                providers.add(provider);
            })
            .create();

        let service = app.resolve::<meridias_beacon::http::GraphQLService>().await;
        let schema = service.schema().expect("compiled schema");

        let ctx: Arc<dyn GraphQLContext> =
            Arc::new(meridias_beacon::execution::UserGraphQLContext::new().with_user_id("worker-7"));
        let req = meridias_beacon::http::GraphQLRequest {
            query: r#"mutation { rebuildCache(scope: "all") }"#.to_owned(),
            operation_name: None,
            variables: None,
        };
        let resp = service.execute_with_context(req, ctx).await.to_json();
        assert_eq!(resp["data"]["rebuildCache"], json!(true));

        // `@event(dispatch: "CacheRebuilt")` must NOT fire on enqueue
        assert_eq!(event_fires.load(Ordering::SeqCst), 0);
        assert_eq!(captured_users.lock().expect("lock").len(), 0);

        let drained = schema
            .async_mutation_queue()
            .drain()
            .await
            .expect("drain queued job");
        assert_eq!(drained.len(), 1);
        assert_eq!(
            captured_users.lock().expect("lock").as_slice(),
            &[Some("worker-7".to_owned())]
        );
        assert_eq!(event_fires.load(Ordering::SeqCst), 1);
    }
}

#[cfg(feature = "defer")]
mod end_to_end_defer {
    use laravel::Application;
    use meridias_beacon::defer::MULTIPART_CONTENT_TYPE;
    use meridias_beacon::error::MeridiasBeaconError;
    use meridias_beacon::execution::ResolvedValue;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests, MockResolverService};
    use serde_json::{Value as JsonValue, json};

    fn defer_http_app() -> Application {
        let sdl = r#"
            type User {
                id: ID!
                name: String!
                bio: String! @mock(key: "bio")
                email: String! @mock(key: "email")
                score: Int! @mock(key: "score")
                role: String! @mock(key: "role")
                unstable: String @mock(key: "unstable")
            }

            type Query {
                user: User! @mock(key: "user")
            }
        "#;

        let mocks = MockResolverService::new();
        mocks.register("user", |_| async {
            Ok(ResolvedValue::from_json(json!({
                "id": "1",
                "name": "Alice"
            })))
        });
        mocks.register("bio", |_| async { Ok("Rust architect".into()) });
        mocks.register("email", |_| async { Ok("alice@example.com".into()) });
        mocks.register("score", |_| async { Ok(99i64.into()) });
        mocks.register("role", |_| async { Ok("admin".into()) });
        mocks.register("unstable", |_| async {
            Err(MeridiasBeaconError::Execution("deferred failure".to_owned()))
        });

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .with_mocks(mocks.clone()),
                );
            })
            .create()
    }

    fn parse_multipart_chunks(raw: &str) -> Vec<JsonValue> {
        let mut payloads = Vec::new();
        for part in raw.split("\r\n---\r\n") {
            let trimmed = part.trim();
            if trimmed.is_empty() || trimmed.starts_with("--") {
                continue;
            }
            let cleaned = trimmed.trim_end_matches("\r\n-----").trim();
            if let Some((_, body)) = cleaned.split_once("\r\n\r\n") {
                let body = body.trim();
                if !body.is_empty() {
                    let parsed: JsonValue = serde_json::from_str(body)
                        .unwrap_or_else(|e| panic!("invalid JSON chunk `{body}`: {e}"));
                    payloads.push(parsed);
                }
            }
        }
        payloads
    }

    #[laravel::test(app = defer_http_app)]
    async fn http_defer_multipart_streams_field_inline_spread_and_nested_chunks(app: Application) {
        let query = r#"
            query {
                user {
                    id
                    name
                    bio @defer(label: "bioField")
                    ... on User @defer(label: "profileFrag") {
                        email
                        ...StatsFrag @defer(label: "nestedStats")
                    }
                    ...ExtraFrag @defer(label: "spreadFrag")
                }
            }

            fragment StatsFrag on User {
                score
            }

            fragment ExtraFrag on User {
                role
            }
        "#;

        let resp = app.graphql(query).await;
        assert_eq!(resp.status(), http::StatusCode::OK);
        let ct = resp.header("content-type").expect("content-type header");
        assert_eq!(ct, MULTIPART_CONTENT_TYPE);

        let body = resp.text();
        assert!(
            body.ends_with("\r\n-----\r\n"),
            "missing closing boundary: {body}"
        );

        let chunks = parse_multipart_chunks(&body);
        assert_eq!(
            chunks.len(),
            5,
            "expected initial + 4 incremental chunks: {chunks:#?}"
        );

        // Initial payload: eager fields only, hasNext: true
        assert_eq!(chunks[0]["hasNext"], json!(true));
        assert_eq!(
            chunks[0]["data"],
            json!({
                "user": {
                    "id": "1",
                    "name": "Alice"
                }
            })
        );

        // Incremental chunks: bioField, profileFrag, spreadFrag, nestedStats
        assert_eq!(chunks[1]["hasNext"], json!(true));
        assert_eq!(chunks[1]["incremental"][0]["label"], json!("bioField"));
        assert_eq!(chunks[1]["incremental"][0]["path"], json!(["user"]));
        assert_eq!(
            chunks[1]["incremental"][0]["data"],
            json!({ "bio": "Rust architect" })
        );

        assert_eq!(chunks[2]["hasNext"], json!(true));
        assert_eq!(chunks[2]["incremental"][0]["label"], json!("profileFrag"));
        assert_eq!(chunks[2]["incremental"][0]["path"], json!(["user"]));
        assert_eq!(
            chunks[2]["incremental"][0]["data"],
            json!({ "email": "alice@example.com" })
        );

        assert_eq!(chunks[3]["hasNext"], json!(true));
        assert_eq!(chunks[3]["incremental"][0]["label"], json!("spreadFrag"));
        assert_eq!(chunks[3]["incremental"][0]["path"], json!(["user"]));
        assert_eq!(
            chunks[3]["incremental"][0]["data"],
            json!({ "role": "admin" })
        );

        assert_eq!(chunks[4]["hasNext"], json!(false));
        assert_eq!(chunks[4]["incremental"][0]["label"], json!("nestedStats"));
        assert_eq!(chunks[4]["incremental"][0]["path"], json!(["user"]));
        assert_eq!(chunks[4]["incremental"][0]["data"], json!({ "score": 99 }));
    }

    #[laravel::test(app = defer_http_app)]
    async fn http_defer_if_false_falls_back_to_regular_json(app: Application) {
        let query = r#"
            query($deferBio: Boolean!) {
                user {
                    id
                    name
                    bio @defer(if: $deferBio, label: "ignored")
                }
            }
        "#;

        let resp = app
            .graphql_with_variables(query, json!({ "deferBio": false }))
            .await;
        resp.assert_graphql_ok();
        let ct = resp.header("content-type").expect("content-type header");
        assert!(ct.starts_with("application/json"), "got {ct}");

        let body = resp.json();
        assert!(body.get("hasNext").is_none());
        assert_eq!(
            body["data"],
            json!({
                "user": {
                    "id": "1",
                    "name": "Alice",
                    "bio": "Rust architect"
                }
            })
        );
    }

    #[laravel::test(app = defer_http_app)]
    async fn http_defer_isolates_errors_to_incremental_chunk(app: Application) {
        let query = r#"
            query {
                user {
                    id
                    unstable @defer(label: "failing")
                }
            }
        "#;

        let resp = app.graphql(query).await;
        assert_eq!(resp.status(), http::StatusCode::OK);
        assert_eq!(
            resp.header("content-type"),
            Some(MULTIPART_CONTENT_TYPE)
        );

        let chunks = parse_multipart_chunks(&resp.text());
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0]["hasNext"], json!(true));
        assert!(chunks[0].get("errors").is_none());
        assert_eq!(chunks[0]["data"], json!({ "user": { "id": "1" } }));

        assert_eq!(chunks[1]["hasNext"], json!(false));
        assert_eq!(chunks[1]["incremental"][0]["label"], json!("failing"));
        assert_eq!(
            chunks[1]["incremental"][0]["data"],
            json!({ "unstable": null })
        );
        assert!(
            chunks[1]["incremental"][0]["errors"][0]["message"]
                .as_str()
                .is_some_and(|m| m.contains("deferred failure")),
            "expected chunk error in {:?}",
            chunks[1]
        );
    }
}
