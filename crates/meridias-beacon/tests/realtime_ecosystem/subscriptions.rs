//! Fase 10 integration tests for GraphQL Subscriptions (`subscriptions` feature),
//! `#[meridias_beacon::subscription]`, `NotFoundSubscription`, `SubscriptionStorage`
//! (Cache & Redis), `SubscriberBatchIterator`, all 4 broadcast drivers (`Reverb`,
//! `Pusher`, `Echo`/SSE, `Log`), `BroadcastSubscriptionJob`, `SubscriptionAuthorizer`,
//! `SubscriptionController`/`SubscriptionRouter`, `SubscriptionExceptionHandler`,
//! and `TestsSubscriptions`.

use meridias_beacon::ast::DocumentAST;
use meridias_beacon::config::SubscriptionsConfig;
use meridias_beacon::provider::MeridiasBeaconServiceProvider;

#[test]
fn default_schema_includes_all_phase10_directives() {
    let sdl = r#"
        type Query {
            ping: String!
        }

        type Mutation {
            updatePost(id: ID!, title: String!): Post!
                @broadcast(subscription: "postUpdated", shouldQueue: true)
            rebuildIndex(target: String!): Boolean!
                @async(queue: "search")
        }

        type Subscription {
            postUpdated(authorId: ID): Post @subscription(class: "PostUpdated")
        }

        type Post {
            id: ID!
            title: String!
        }
    "#;

    let doc = DocumentAST::from_sdl(sdl).expect("Fase 10 SDL parses");
    let valid = doc.validate().expect("Fase 10 SDL validates cleanly");

    assert!(valid.directive_definitions.contains_key("subscription"));
    assert!(valid.directive_definitions.contains_key("broadcast"));
    assert!(valid.directive_definitions.contains_key("async"));
    assert!(valid.directive_definitions.contains_key("defer"));

    let provider = MeridiasBeaconServiceProvider::new().subscriptions(SubscriptionsConfig {
        storage: "redis".to_owned(),
        broadcaster: "echo".to_owned(),
        storage_ttl: Some(600),
        exclude_empty: true,
        queue_broadcasts: true,
        broadcasts_queue_name: Some("subscriptions".to_owned()),
        version: 2,
        ..Default::default()
    });
    let reg = provider.build_registry();
    assert_eq!(reg.subscriptions_config.broadcaster, "echo");
    assert_eq!(reg.subscriptions_config.storage, "redis");
    assert!(reg.subscriptions_config.queue_broadcasts);
}

#[cfg(feature = "subscriptions")]
mod subscription_tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use laravel::Application;
    use laravel::config::broadcasting::Reverb as ReverbSettings;
    use laravel::container::Registrar;
    use laravel::foundation::ServiceProvider;
    use laravel::testing::MakesHttpRequests;
    use meridias_beacon::config::SubscriptionsConfig;
    use meridias_beacon::error::MeridiasBeaconError;
    use meridias_beacon::execution::{GraphQLContext, UserGraphQLContext};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::subscriptions::{
        BroadcastDirective, BroadcastDriverManager, BroadcastSubscriptionJob,
        CacheSubscriptionStorage, DefaultSubscriptionExceptionHandler, EchoBroadcaster,
        GraphQLSubscription, LogBroadcaster, NotFoundSubscription, PusherBroadcaster,
        RedisSubscriptionStorage, ReverbBroadcaster, Subscriber, SubscriberBatchIterator,
        SubscriptionAuthorizer, SubscriptionBroadcaster, SubscriptionDirective,
        SubscriptionExceptionHandler, SubscriptionGuard, SubscriptionRegistry,
        SubscriptionResolverProvider, SubscriptionRouter, SubscriptionService, SubscriptionStorage,
        broadcasters::sign_pusher_channel_grant, build_subscription_extensions,
    };
    use meridias_beacon::testing::{SubscriptionTestHelper, TestsSubscriptions};
    use serde_json::{Value as JsonValue, json};

    /// Real-time subscription registered via `#[meridias_beacon::subscription]`.
    #[derive(Debug, Clone, Default)]
    #[meridias_beacon::subscription(name = "postUpdated")]
    struct PostUpdatedSubscription;

    #[async_trait]
    impl GraphQLSubscription for PostUpdatedSubscription {
        fn name(&self) -> &str {
            "postUpdated"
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
            if let Some(expected_author) = subscriber.args.get("authorId").and_then(JsonValue::as_str)
            {
                return Ok(root.get("authorId").and_then(JsonValue::as_str) == Some(expected_author));
            }
            Ok(true)
        }

        fn encode_topic(&self, subscriber: &Subscriber) -> String {
            if let Some(author) = subscriber.args.get("authorId").and_then(JsonValue::as_str) {
                format!("POST_UPDATED:{author}")
            } else {
                "POST_UPDATED".to_owned()
            }
        }

        fn decode_topic(&self, _field_name: &str, root: &JsonValue) -> String {
            if let Some(author) = root.get("authorId").and_then(JsonValue::as_str) {
                format!("POST_UPDATED:{author}")
            } else {
                "POST_UPDATED".to_owned()
            }
        }
    }

    #[derive(Debug, Default)]
    struct FailingFilterSubscription;

    #[async_trait]
    impl GraphQLSubscription for FailingFilterSubscription {
        fn name(&self) -> &str {
            "failingSub"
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
            Err(MeridiasBeaconError::Execution("filter boom".to_owned()))
        }
    }

    #[tokio::test]
    async fn macro_discovery_not_found_and_directive_parsing() {
        let registry = SubscriptionRegistry::from_inventory();
        assert!(registry.get("postUpdated").is_some());

        // Fallback to NotFoundSubscription denies authorization & filtering
        let missing = registry.get_or_not_found("unknownSub");
        assert_eq!(missing.name(), NotFoundSubscription.name());
        let ctx = UserGraphQLContext::new().with_user_id("1");
        let sub = Subscriber::from_context(
            "unknownSub",
            "UNKNOWN",
            "subscription { unknownSub }",
            None,
            None,
            &ctx,
            BTreeMap::new(),
        )
        .unwrap();
        assert!(!missing.authorize(&sub, &ctx).await.unwrap());
        assert!(!missing.filter(&sub, &json!({})).await.unwrap());

        // SubscriptionResolverProvider resolves `@subscription(class: ...)`
        let sdl = r#"
            type Query { ping: String! }
            type Mutation {
                savePost: String @broadcast(subscription: "postUpdated", shouldQueue: true)
            }
            type Subscription {
                onPost: String @subscription(class: "postUpdated")
            }
        "#;
        let doc = meridias_beacon::ast::DocumentAST::from_sdl(sdl).unwrap();
        let valid = doc.validate().unwrap();
        let sub_type = match valid.types.get("Subscription").unwrap() {
            apollo_compiler::schema::ExtendedType::Object(o) => o,
            other => panic!("expected Subscription object, got {other:?}"),
        };
        let on_post_field = &sub_type.fields.get("onPost").unwrap().node;
        let parsed_sub_dir =
            SubscriptionDirective::from_directive(on_post_field.directives.get("subscription").unwrap())
                .unwrap();
        assert_eq!(parsed_sub_dir.class.as_deref(), Some("postUpdated"));

        let provider = SubscriptionResolverProvider::new(Arc::new(registry));
        let resolved = provider.resolve_for_field(on_post_field).unwrap();
        assert_eq!(resolved.name(), "postUpdated");

        let mut_type = match valid.types.get("Mutation").unwrap() {
            apollo_compiler::schema::ExtendedType::Object(o) => o,
            other => panic!("expected Mutation object, got {other:?}"),
        };
        let save_field = &mut_type.fields.get("savePost").unwrap().node;
        let broadcasts = BroadcastDirective::from_directives(&save_field.directives).unwrap();
        assert_eq!(broadcasts.len(), 1);
        assert_eq!(broadcasts[0].subscription, "postUpdated");
        assert_eq!(broadcasts[0].should_queue, Some(true));
    }

    #[tokio::test]
    async fn cache_and_redis_storage_and_batch_iterator() {
        let ctx = UserGraphQLContext::new().with_user_id("10");

        for storage in [
            Arc::new(CacheSubscriptionStorage::new(Some(300))) as Arc<dyn SubscriptionStorage>,
            Arc::new(RedisSubscriptionStorage::new("default", Some(300)))
                as Arc<dyn SubscriptionStorage>,
        ] {
            let mut channels = Vec::new();
            for i in 0..5 {
                let mut args = BTreeMap::new();
                args.insert("idx".to_owned(), json!(i));
                let sub = Subscriber::from_context(
                    "postUpdated",
                    "POST_UPDATED",
                    "subscription { postUpdated { id } }",
                    None,
                    None,
                    &ctx,
                    args,
                )
                .unwrap();
                channels.push(sub.channel.clone());
                storage.store_subscriber(sub, "POST_UPDATED").await.unwrap();
            }

            let found = storage
                .subscriber_by_channel(&channels[0])
                .await
                .unwrap()
                .expect("stored subscriber found");
            assert_eq!(found.channel, channels[0]);
            assert_eq!(found.restore_context().unwrap().user_id(), Some("10"));

            let batches: Vec<Vec<Subscriber>> = storage
                .batched_subscribers_by_topic("POST_UPDATED", 2)
                .await
                .unwrap()
                .collect();
            assert_eq!(batches.len(), 3);
            assert_eq!(batches[0].len(), 2);
            assert_eq!(batches[1].len(), 2);
            assert_eq!(batches[2].len(), 1);

            let deleted = storage.delete_subscriber(&channels[0]).await.unwrap();
            assert!(deleted.is_some());
            assert!(
                storage
                    .subscriber_by_channel(&channels[0])
                    .await
                    .unwrap()
                    .is_none()
            );

            storage.clear().await.unwrap();
            assert!(
                storage
                    .subscribers_by_topic("POST_UPDATED")
                    .await
                    .unwrap()
                    .is_empty()
            );
        }

        // Direct SubscriberBatchIterator edge case: chunk_size 0 clamped to 1
        let iter = SubscriberBatchIterator::new(vec![], 0);
        assert_eq!(iter.remaining(), 0);
        assert_eq!(iter.count(), 0);
    }

    #[tokio::test]
    async fn all_four_broadcast_drivers_and_manager_invalid_driver() {
        // Verify official Pusher/Reverb HMAC-SHA256 channel grant signature vector
        let grant = sign_pusher_channel_grant(
            "278d425bdf160c739803",
            "7ad3773142a6692b25b8",
            "1234.1234",
            "private-foobar",
            None,
        );
        assert_eq!(
            grant,
            json!({"auth": "278d425bdf160c739803:58df8b0c36d6982b82c3ecf6b4662e34fe8c25bba48f5369f135bf843651c3a4"})
        );

        let manager = BroadcastDriverManager::new("reverb");
        assert!(matches!(
            manager.driver(Some("nonexistent")),
            Err(MeridiasBeaconError::InvalidDriver(_))
        ));

        let ctx = UserGraphQLContext::new().with_user_id("1");
        let sub = Subscriber::from_context(
            "postUpdated",
            "POST_UPDATED",
            "subscription { postUpdated { id } }",
            None,
            None,
            &ctx,
            BTreeMap::new(),
        )
        .unwrap();

        // 1. Reverb driver
        let reverb = ReverbBroadcaster::new(ReverbSettings::new("3", "key1", "secret1"));
        reverb
            .broadcast(&sub, json!({"data": {"postUpdated": {"id": 1}}}))
            .await
            .unwrap();
        assert_eq!(reverb.recorded().len(), 1);
        assert_eq!(reverb.recorded()[0].driver, "reverb");
        let reverb_auth = reverb
            .authorize_channel(&sub.channel, Some("12.34"), None)
            .await
            .unwrap();
        assert!(reverb_auth["auth"].as_str().unwrap().starts_with("key1:"));

        // 2. Pusher driver with custom transport capture
        type PusherCall = (String, Vec<(&'static str, String)>, Vec<u8>);
        let sent_paths: Arc<Mutex<Vec<PusherCall>>> = Arc::new(Mutex::new(Vec::new()));
        let capture = Arc::clone(&sent_paths);
        let pusher = PusherBroadcaster::new("99", "pkey", "psec", "eu").with_transport(Arc::new(
            move |path, query, body| {
                let capture = Arc::clone(&capture);
                Box::pin(async move {
                    capture.lock().unwrap().push((path, query, body));
                    Ok(())
                })
            },
        ));
        pusher
            .broadcast(&sub, json!({"data": {"postUpdated": {"id": 2}}}))
            .await
            .unwrap();
        assert_eq!(pusher.recorded().len(), 1);
        assert_eq!(pusher.cluster(), "eu");
        {
            let calls = sent_paths.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, "/apps/99/events");
            assert!(calls[0].1.iter().any(|(k, _)| *k == "auth_signature"));
        }

        // 3. Echo / SSE driver (live broadcast channel + buffered wire frames)
        let echo = EchoBroadcaster::new(16);
        let mut rx = echo.subscribe_channel(&sub.channel);
        echo.broadcast(&sub, json!({"data": {"postUpdated": {"id": 3}}}))
            .await
            .unwrap();
        let live_ev = rx.recv().await.expect("live SSE event received");
        assert!(live_ev.to_wire_frame().starts_with("event: lighthouse-subscription\ndata: "));
        assert_eq!(echo.buffered_events(&sub.channel).len(), 1);

        // 4. Log driver
        let log_driver = LogBroadcaster::new();
        log_driver
            .broadcast(&sub, json!({"data": {"postUpdated": {"id": 4}}}))
            .await
            .unwrap();
        assert_eq!(log_driver.recorded().len(), 1);
        assert_eq!(log_driver.recorded()[0].driver, "log");
    }

    #[tokio::test]
    async fn service_queued_job_exception_handler_and_tests_subscriptions_helper() {
        let cfg = SubscriptionsConfig {
            broadcaster: "reverb".to_owned(),
            queue_broadcasts: true,
            broadcasts_queue_name: Some("subs".to_owned()),
            version: 2,
            ..Default::default()
        };
        let provider = MeridiasBeaconServiceProvider::new()
            .subscriptions(cfg.clone())
            .register_subscription_instance("failingSub", Arc::new(FailingFilterSubscription));
        let lh_reg = provider.build_registry();
        let service = SubscriptionService::from_config_and_registry(&cfg, &lh_reg);

        // Guest denied by PostUpdatedSubscription::authorize
        let guest_ctx = UserGraphQLContext::new();
        let guest_sub = Subscriber::from_context(
            "postUpdated",
            "",
            "subscription { postUpdated { id } }",
            None,
            None,
            &guest_ctx,
            BTreeMap::new(),
        )
        .unwrap();
        assert!(service.subscribe("postUpdated", guest_sub, &guest_ctx).await.is_err());

        // Authorized user subscribes for authorId = "42"
        let user_ctx = UserGraphQLContext::new().with_user_id("42");
        let mut args = BTreeMap::new();
        args.insert("authorId".to_owned(), json!("42"));
        let sub = Subscriber::from_context(
            "postUpdated",
            "",
            "subscription { postUpdated(authorId: \"42\") { id title } }",
            None,
            None,
            &user_ctx,
            args,
        )
        .unwrap();

        let (stored_sub, ext) = service
            .subscribe("postUpdated", sub, &user_ctx)
            .await
            .expect("authorized subscribe");
        assert_eq!(stored_sub.topic, "POST_UPDATED:42");
        assert_eq!(
            SubscriptionTestHelper::extract_channel(&json!({ "extensions": ext }), None),
            Some(stored_sub.channel.clone())
        );

        // Verify v1 extensions format as well
        let v1_ext = build_subscription_extensions(1, "postUpdated", &stored_sub.channel);
        assert_eq!(
            SubscriptionTestHelper::extract_channel(
                &json!({ "extensions": v1_ext }),
                Some("postUpdated")
            ),
            Some(stored_sub.channel.clone())
        );

        // Queued broadcast pushes to BroadcastJobQueue, then drain executes it
        let queued_delivered = service
            .broadcast(
                "postUpdated",
                json!({ "id": 10, "authorId": "42", "title": "Hello" }),
                None,
            )
            .await
            .unwrap();
        assert_eq!(queued_delivered, 0);
        assert_eq!(service.job_queue().len(), 1);
        assert_eq!(
            service.job_queue().pending()[0].queue.as_deref(),
            Some("subs")
        );

        let helper = service.subscriptions_helper();
        helper.assert_not_broadcasted(&stored_sub.channel);

        let drained = service.drain_queued_broadcasts().await.unwrap();
        assert_eq!(drained, 1);
        helper.assert_broadcasted(&stored_sub.channel);
        helper.assert_broadcasted_count(&stored_sub.channel, 1);

        // Non-matching topic does NOT broadcast to author 42
        let _ = helper
            .broadcast(
                "postUpdated",
                json!({ "id": 11, "authorId": "99", "title": "Other" }),
            )
            .await
            .unwrap();
        helper.assert_broadcasted_count(&stored_sub.channel, 1);

        // Exception handler catches subscriber filter errors without aborting job
        let fail_sub = Subscriber::from_context(
            "failingSub",
            "FAILINGSUB",
            "subscription { failingSub }",
            None,
            None,
            &user_ctx,
            BTreeMap::new(),
        )
        .unwrap();
        service
            .storage()
            .store_subscriber(fail_sub, "FAILINGSUB")
            .await
            .unwrap();
        let ex_handler = DefaultSubscriptionExceptionHandler::new();
        let job = BroadcastSubscriptionJob::new("failingSub", "FAILINGSUB", json!({}), None);
        let delivered = job
            .execute(
                service.storage().as_ref(),
                service.registry().as_ref(),
                service.drivers().driver(None).unwrap().as_ref(),
                None,
                &ex_handler,
                false,
            )
            .await
            .unwrap();
        assert_eq!(delivered, 0);
        assert_eq!(ex_handler.recorded_errors().len(), 1);

        // Guard enforcing authentication
        let strict_guard = SubscriptionGuard::new().require_authenticated(true);
        let s = Subscriber::from_context("failingSub", "F", "s", None, None, &guest_ctx, BTreeMap::new()).unwrap();
        assert!(!strict_guard.authorize_subscribe(&FailingFilterSubscription, &s, &guest_ctx).await.unwrap());

        // SubscriptionAuthorizer denies unknown channel & logs error
        let authz = SubscriptionAuthorizer::new(
            Arc::clone(service.storage()),
            Arc::clone(service.drivers()),
            Arc::new(ex_handler.clone()) as Arc<dyn SubscriptionExceptionHandler>,
        );
        assert!(authz.authorize_channel("private-unknown", Some("1.2")).await.is_err());
        assert_eq!(ex_handler.recorded_errors().len(), 2);

        helper.reset().await.unwrap();
        assert!(helper.recorded_broadcasts().is_empty());
    }

    struct SubscriptionHttpTestProvider;

    impl ServiceProvider for SubscriptionHttpTestProvider {
        fn register(&self, app: &mut Registrar) {
            let cfg = SubscriptionsConfig {
                broadcaster: "echo".to_owned(),
                ..Default::default()
            };
            let lh_reg = MeridiasBeaconServiceProvider::new()
                .subscriptions(cfg.clone())
                .build_registry();
            let service = SubscriptionService::from_config_and_registry(&cfg, &lh_reg);
            SubscriptionRouter::register(app, service);
        }
    }

    fn subscription_http_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(|providers| {
                providers.add(SubscriptionHttpTestProvider);
            })
            .create()
    }

    #[laravel::test(app = subscription_http_app)]
    async fn subscription_controller_auth_sse_and_webhook_endpoints(app: Application) {
        let helper = SubscriptionTestHelper::from_app(&app).await;
        let user_ctx = UserGraphQLContext::new().with_user_id("7");
        let sub = Subscriber::from_context(
            "postUpdated",
            "",
            "subscription { postUpdated { id } }",
            None,
            None,
            &user_ctx,
            BTreeMap::new(),
        )
        .unwrap();
        let (stored, _) = helper
            .service()
            .subscribe("postUpdated", sub, &user_ctx)
            .await
            .unwrap();

        // 1. POST /graphql/subscriptions/auth -> 200 for active channel, 403 for unknown
        let ok_auth = app
            .post("/graphql/subscriptions/auth")
            .json(json!({
                "channel_name": stored.channel,
                "socket_id": "123.456"
            }))
            .await;
        assert_eq!(ok_auth.status(), http::StatusCode::OK);
        let auth_json: JsonValue = ok_auth.json();
        assert_eq!(auth_json["authorized"], json!(true));

        let denied_auth = app
            .post("/graphql/subscriptions/auth")
            .json(json!({
                "channel_name": "private-does-not-exist",
                "socket_id": "123.456"
            }))
            .await;
        assert_eq!(denied_auth.status(), http::StatusCode::FORBIDDEN);

        // 2. Broadcast via Echo/SSE and fetch GET /graphql/subscriptions/sse/{channel}
        let delivered = helper
            .broadcast("postUpdated", json!({ "id": 55, "title": "SSE Works" }))
            .await
            .unwrap();
        assert_eq!(delivered, 1);

        let sse_resp = app
            .get(format!("/graphql/subscriptions/sse/{}", stored.channel))
            .await;
        assert_eq!(sse_resp.status(), http::StatusCode::OK);
        let ct = sse_resp
            .header("content-type")
            .expect("content-type header");
        assert!(ct.starts_with("text/event-stream"), "got {ct}");
        let body = sse_resp.text();
        assert!(body.contains("event: lighthouse-subscription"));
        assert!(body.contains("SSE Works"));

        // 3. POST /graphql/subscriptions/webhook with channel_vacated removes subscriber
        let webhook_resp = app
            .post("/graphql/subscriptions/webhook")
            .json(json!({
                "events": [
                    { "name": "channel_vacated", "channel": stored.channel }
                ]
            }))
            .await;
        assert_eq!(webhook_resp.status(), http::StatusCode::OK);
        let wh_json: JsonValue = webhook_resp.json();
        assert_eq!(wh_json["removed"], json!(1));

        // After eviction, SSE endpoint returns 404
        let gone_resp = app
            .get(format!("/graphql/subscriptions/sse/{}", stored.channel))
            .await;
        assert_eq!(gone_resp.status(), http::StatusCode::NOT_FOUND);
    }
}
