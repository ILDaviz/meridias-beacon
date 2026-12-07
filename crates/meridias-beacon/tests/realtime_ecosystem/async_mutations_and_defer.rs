//! Fase 10 unit & integration tests for Async Mutations (`@async`, `AsyncDirective`,
//! `AsyncMutation`, `AsyncRoot`, `AsyncMutationQueue`, `laravel::queue`) and Incremental
//! Delivery (`@defer`, `DeferrableDirective`, `Defer`, `CanStreamResponse`, `ResponseStream`,
//! `MemoryStream`, `multipart/mixed` framing).

#[cfg(not(any(feature = "async-mutations", feature = "defer")))]
#[test]
fn phase10_async_defer_compiles_without_optional_features() {
    let schema_sdl = meridias_beacon::DEFAULT_SCHEMA;
    assert!(schema_sdl.contains("directive @async"));
    assert!(schema_sdl.contains("directive @defer"));
}

#[cfg(feature = "async-mutations")]
mod async_mutations_tests {
    use std::collections::BTreeMap;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use apollo_compiler::schema::ExtendedType;
    use http::{HeaderMap, HeaderValue};
    use laravel::Application;
    use meridias_beacon::ast::DocumentAST;
    use meridias_beacon::async_mutations::{
        ASYNC_DIRECTIVE_SDL, AsyncDirective, AsyncDispatchMode, AsyncMutation, AsyncMutationQueue,
        AsyncRoot,
    };
    use meridias_beacon::directives::Directive;
    use meridias_beacon::execution::{
        GraphQLObject, HttpGraphQLContext, ResolvedValue, UserGraphQLContext,
    };
    use serde_json::{Value as JsonValue, json};

    fn queue_test_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .create()
    }

    #[test]
    fn async_directive_parses_default_and_named_queues() {
        let doc = DocumentAST::from_sdl(
            r#"
            type Query { ping: String! }
            type Mutation {
                fireAndForget: Boolean! @async
                sendEmail(to: String!): Boolean! @async(queue: "emails")
            }
            "#,
        )
        .expect("schema should parse");
        let schema = doc.validate().expect("schema should validate");
        let ExtendedType::Object(mutation) = schema.types.get("Mutation").unwrap() else {
            panic!("Mutation must be object");
        };

        let fire = AsyncDirective::from_field(&mutation.fields["fireAndForget"])
            .expect("valid @async")
            .expect("@async present");
        assert_eq!(fire.queue_name(), None);
        assert_eq!(fire.name(), "async");
        assert_eq!(fire.definition(), ASYNC_DIRECTIVE_SDL);

        let email = AsyncDirective::from_field(&mutation.fields["sendEmail"])
            .expect("valid @async")
            .expect("@async present");
        assert_eq!(email.queue_name(), Some("emails"));
    }

    #[test]
    fn async_directive_rejects_empty_queue_name() {
        let doc = DocumentAST::from_sdl(
            r#"
            type Query { ping: String! }
            type Mutation {
                bad: Boolean! @async(queue: "")
            }
            "#,
        )
        .expect("schema should parse");
        let schema = doc.validate().expect("schema should validate");
        let ExtendedType::Object(mutation) = schema.types.get("Mutation").unwrap() else {
            panic!("Mutation must be object");
        };
        let err = AsyncDirective::from_field(&mutation.fields["bad"])
            .expect_err("empty queue must fail");
        assert!(err.to_string().contains("@async(queue)"));
    }

    #[test]
    fn async_root_implements_graphql_object_and_detection() {
        let root = AsyncRoot::new("sendEmail", Some("emails".to_owned()), "job-1")
            .with_payload(json!({ "attempt": 1 }));
        assert_eq!(root.type_name(), "AsyncRoot");
        assert_eq!(
            root.resolve_field("field_name")
                .unwrap()
                .unwrap()
                .into_scalar_json(),
            json!("sendEmail")
        );
        assert_eq!(
            root.resolve_field("queue")
                .unwrap()
                .unwrap()
                .into_scalar_json(),
            json!("emails")
        );
        assert_eq!(
            root.resolve_field("job_id")
                .unwrap()
                .unwrap()
                .into_scalar_json(),
            json!("job-1")
        );
        assert_eq!(
            root.resolve_field("is_async")
                .unwrap()
                .unwrap()
                .into_scalar_json(),
            json!(true)
        );
        assert!(root.resolve_field("missing").unwrap().is_none());

        let resolved = root.into_resolved();
        assert!(AsyncRoot::is_async_root(&resolved));
        assert!(!AsyncRoot::is_async_root(&ResolvedValue::from(true)));
        let downcast = AsyncRoot::from_resolved(&resolved).expect("must downcast AsyncRoot");
        assert_eq!(downcast.field_name, "sendEmail");
        assert_eq!(downcast.payload, Some(json!({ "attempt": 1 })));
    }

    #[tokio::test]
    async fn async_mutation_serializes_context_and_drains_in_memory_queue() {
        let mut headers = HeaderMap::new();
        headers.insert("x-tenant", HeaderValue::from_static("acme"));
        let mut attributes = BTreeMap::new();
        attributes.insert("trace_id".to_owned(), json!("req-42"));

        let ctx = HttpGraphQLContext {
            headers,
            method: "POST".to_owned(),
            uri: "/graphql".to_owned(),
            user_id: Some("user-7".to_owned()),
            user: None,
            uploads: BTreeMap::new(),
            attributes,
        }
        .with_guard("api");

        let mut args = BTreeMap::new();
        args.insert("to".to_owned(), json!("alice@example.com"));

        let job = AsyncMutation::from_context(
            "Mutation",
            "sendEmail",
            args,
            Some("emails".to_owned()),
            &ctx,
        )
        .expect("context should serialize");

        // Verify serde JSON roundtrip (as persisted on queue backends).
        let encoded = serde_json::to_string(&job).expect("AsyncMutation should serialize");
        let decoded: AsyncMutation =
            serde_json::from_str(&encoded).expect("AsyncMutation should deserialize");
        assert_eq!(decoded.field_name, "sendEmail");
        assert_eq!(decoded.queue.as_deref(), Some("emails"));
        assert_eq!(decoded.args.get("to"), Some(&json!("alice@example.com")));

        let queue = AsyncMutationQueue::new();
        assert!(queue.is_empty());
        queue.enqueue(decoded);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.pending_for_queue("emails").len(), 1);
        assert_eq!(queue.pending_for_queue("other").len(), 0);

        let records = queue
            .drain_with(|job, root, restored_ctx| async move {
                assert_eq!(job.parent_type, "Mutation");
                assert_eq!(job.field_name, "sendEmail");
                assert_eq!(root.queue.as_deref(), Some("emails"));
                assert_eq!(restored_ctx.user_id(), Some("user-7"));
                assert_eq!(restored_ctx.auth_guard(), Some("api"));
                assert_eq!(
                    restored_ctx.attribute("trace_id"),
                    Some(&JsonValue::String("req-42".to_owned()))
                );
                assert_eq!(
                    restored_ctx
                        .request_headers()
                        .and_then(|h| h.get("x-tenant"))
                        .and_then(|v| v.to_str().ok()),
                    Some("acme")
                );
                Ok(ResolvedValue::from("dispatched-ok"))
            })
            .await
            .expect("drain should succeed");

        assert!(queue.is_empty());
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0]
                .result
                .as_ref()
                .expect("record result ok")
                .into_scalar_json(),
            json!("dispatched-ok")
        );
        assert_eq!(queue.processed().len(), 1);
    }

    #[tokio::test]
    async fn async_mutation_integrates_with_laravel_queue_fake_and_sync_worker() {
        let app = queue_test_app();
        let executed = Arc::new(AtomicUsize::new(0));
        let executed_clone = Arc::clone(&executed);

        app.scope(async move || {
            // 1. Verify QueueFake recording + queue routing.
            {
                let fake = laravel::queue::fake();
                let ctx = UserGraphQLContext::new().with_user_id("u-99");
                let mut args = BTreeMap::new();
                args.insert("reportId".to_owned(), json!(123));

                let job = AsyncMutation::from_context(
                    "Mutation",
                    "generateReport",
                    args,
                    Some("reports".to_owned()),
                    &ctx,
                )
                .unwrap();

                let queue = AsyncMutationQueue::with_mode(AsyncDispatchMode::Both);
                queue.dispatch(job).await.expect("Both dispatch should push to fake");

                fake.assert_pushed_times::<AsyncMutation>(1);
                fake.assert_pushed_where::<AsyncMutation>(|pushed| {
                    pushed.field_name == "generateReport"
                        && pushed.queue() == "reports"
                        && pushed.args.get("reportId") == Some(&json!(123))
                });
                assert_eq!(queue.len(), 1);
            }

            // 2. Verify real `sync` driver execution via AsyncMutationQueue::set_executor.
            let sync_queue = AsyncMutationQueue::with_mode(AsyncDispatchMode::LaravelQueue);
            sync_queue.set_executor(move |job, root, ctx| {
                let executed_clone = Arc::clone(&executed_clone);
                async move {
                    assert_eq!(job.field_name, "syncAsyncTest");
                    assert_eq!(root.field_name, "syncAsyncTest");
                    assert_eq!(ctx.user_id(), Some("u-sync"));
                    executed_clone.fetch_add(1, Ordering::SeqCst);
                    Ok(ResolvedValue::from(true))
                }
            });

            let ctx = UserGraphQLContext::new().with_user_id("u-sync");
            let job = AsyncMutation::from_context(
                "Mutation",
                "syncAsyncTest",
                BTreeMap::new(),
                None,
                &ctx,
            )
            .unwrap();
            sync_queue
                .dispatch(job)
                .await
                .expect("sync queue dispatch should execute");

            assert_eq!(executed.load(Ordering::SeqCst), 1);
            assert_eq!(sync_queue.processed().len(), 1);
        })
        .await;
    }
}

#[cfg(feature = "defer")]
mod defer_tests {
    use apollo_compiler::ExecutableDocument;
    use apollo_compiler::executable::Selection;
    use meridias_beacon::ast::DocumentAST;
    use meridias_beacon::defer::{
        CanStreamResponse, DEFER_DIRECTIVE_SDL, Defer, DeferrableDirective, DeferredResolution,
        DeferredTask, IncrementalChunk, IncrementalPayload, MULTIPART_BOUNDARY,
        MULTIPART_CONTENT_TYPE, ResponseStream,
    };
    use meridias_beacon::directives::Directive;
    use meridias_beacon::execution::GraphQLErrorItem;
    use meridias_beacon::schema::SchemaValidator;
    use serde_json::{Map as JsonMap, json};

    fn parse_executable(query: &str) -> apollo_compiler::validation::Valid<ExecutableDocument> {
        let doc = DocumentAST::from_sdl(
            r#"
            type Query {
                user: User
            }
            type User {
                id: ID!
                name: String!
                bio: String
                posts: [Post!]!
            }
            type Post {
                id: ID!
                title: String!
            }
            "#,
        )
        .expect("SDL should parse");
        let schema = SchemaValidator::new()
            .validate(&doc)
            .expect("SDL should validate");
        ExecutableDocument::parse_and_validate(&schema, query, "query.graphql")
            .expect("query should validate")
    }

    #[test]
    fn defer_directive_parses_on_inline_fragment_spread_and_field_and_honors_if_false() {
        let doc = parse_executable(
            r#"
            query UserQuery($deferBio: Boolean!) {
                user {
                    id
                    ... @defer(label: "inlineBio") {
                        bio
                    }
                    ...UserPosts @defer(if: $deferBio, label: "postsChunk")
                    name @defer(if: false, label: "eagerName")
                }
            }
            fragment UserPosts on User {
                posts {
                    id
                    title
                }
            }
            "#,
        );

        let mut vars = JsonMap::new();
        vars.insert("deferBio".to_owned(), json!(true));

        let op = doc.operations.get(None).unwrap();
        let Selection::Field(user_field) = &op.selection_set.selections[0] else {
            panic!("expected user field");
        };

        let selections = &user_field.selection_set.selections;
        assert_eq!(selections.len(), 4);

        // id (no @defer)
        assert_eq!(
            DeferrableDirective::from_selection(&selections[0], Some(&vars)).unwrap(),
            None
        );

        // inline fragment @defer(label: "inlineBio")
        let inline_defer = DeferrableDirective::from_selection(&selections[1], Some(&vars))
            .unwrap()
            .expect("inline fragment must have @defer");
        assert!(inline_defer.is_deferred());
        assert_eq!(inline_defer.label(), Some("inlineBio"));
        assert_eq!(inline_defer.name(), "defer");
        assert_eq!(inline_defer.definition(), DEFER_DIRECTIVE_SDL);

        // fragment spread ...UserPosts @defer(if: $deferBio, label: $lbl)
        let spread_defer = DeferrableDirective::from_selection(&selections[2], Some(&vars))
            .unwrap()
            .expect("fragment spread must have @defer");
        assert!(spread_defer.is_deferred());
        assert_eq!(spread_defer.label(), Some("postsChunk"));

        // variable if: false fallback
        vars.insert("deferBio".to_owned(), json!(false));
        let spread_eager = DeferrableDirective::from_selection(&selections[2], Some(&vars))
            .unwrap()
            .expect("spread directive still parses");
        assert!(!spread_eager.is_deferred());

        // field name @defer(if: false)
        let field_eager = DeferrableDirective::from_selection(&selections[3], Some(&vars))
            .unwrap()
            .expect("field directive parses");
        assert!(!field_eager.is_deferred());
        assert_eq!(field_eager.label(), Some("eagerName"));
    }

    #[tokio::test]
    async fn defer_coordinator_streams_initial_and_incremental_chunks_to_memory_and_multipart() {
        let mut defer = Defer::new();
        defer.schedule_value(
            vec![json!("user")],
            Some("bio".to_owned()),
            json!({ "bio": "Rustacean" }),
        );
        defer.schedule(
            vec![json!("user"), json!("posts"), json!(0)],
            Some("postTitle".to_owned()),
            async {
                DeferredResolution::with_data(json!({ "title": "Hello Defer" })).with_nested(vec![
                    DeferredTask::new(
                        vec![json!("user"), json!("posts"), json!(0), json!("meta")],
                        Some("nestedMeta".to_owned()),
                        async {
                            DeferredResolution::with_data_and_errors(
                                Some(json!({ "views": null })),
                                vec![GraphQLErrorItem {
                                    message: "meta unavailable".to_owned(),
                                    locations: Vec::new(),
                                    path: vec![
                                        json!("user"),
                                        json!("posts"),
                                        json!(0),
                                        json!("meta"),
                                        json!("views"),
                                    ],
                                    extensions: JsonMap::new(),
                                }],
                            )
                        },
                    ),
                ])
            },
        );

        let memory = defer
            .execute_to_memory(
                Some(json!({ "user": { "id": "1", "name": "Alice" } })),
                Vec::new(),
                JsonMap::new(),
            )
            .await
            .expect("execute_to_memory should succeed");

        assert!(memory.is_finished());
        let payloads = memory.payloads();
        assert_eq!(payloads.len(), 4);

        // Initial payload: hasNext = true
        assert_eq!(
            payloads[0].data,
            Some(json!({ "user": { "id": "1", "name": "Alice" } }))
        );
        assert!(payloads[0].has_next);
        assert!(payloads[0].incremental.is_empty());

        // Chunk 1: bio
        assert!(payloads[1].has_next);
        assert_eq!(payloads[1].incremental.len(), 1);
        assert_eq!(payloads[1].incremental[0].path, vec![json!("user")]);
        assert_eq!(payloads[1].incremental[0].label.as_deref(), Some("bio"));
        assert_eq!(
            payloads[1].incremental[0].data,
            Some(json!({ "bio": "Rustacean" }))
        );

        // Chunk 2: postTitle (has_next = true because nested task was pushed)
        assert!(payloads[2].has_next);
        assert_eq!(
            payloads[2].incremental[0].path,
            vec![json!("user"), json!("posts"), json!(0)]
        );
        assert_eq!(
            payloads[2].incremental[0].label.as_deref(),
            Some("postTitle")
        );

        // Chunk 3 (final nested chunk): hasNext = false
        assert!(!payloads[3].has_next);
        assert_eq!(
            payloads[3].incremental[0].label.as_deref(),
            Some("nestedMeta")
        );
        assert_eq!(payloads[3].incremental[0].errors.len(), 1);

        // Verify multipart/mixed RFC framing
        assert_eq!(MULTIPART_BOUNDARY, "-");
        assert_eq!(MULTIPART_CONTENT_TYPE, "multipart/mixed; boundary=\"-\"");
        let multipart = memory
            .to_multipart_string()
            .expect("multipart rendering should succeed");
        assert!(multipart.starts_with("\r\n---\r\nContent-Type: application/json; charset=utf-8\r\n\r\n"));
        assert!(multipart.ends_with("\r\n-----\r\n"));
        assert!(multipart.contains("\"hasNext\":true"));
        assert!(multipart.contains("\"hasNext\":false"));
        assert!(multipart.contains("\"label\":\"bio\""));

        let json_list = memory.to_json_list();
        assert_eq!(json_list.len(), 4);
        assert_eq!(json_list[0]["hasNext"], json!(true));
        assert_eq!(json_list[3]["hasNext"], json!(false));
    }

    #[tokio::test]
    async fn response_stream_channel_emits_valid_multipart_bytes_and_handles_empty_defer() {
        // Empty Defer emits a single initial payload with hasNext: false.
        let empty = Defer::new();
        let receiver = empty
            .execute_to_response_stream(
                Some(json!({ "hello": "world" })),
                Vec::new(),
                JsonMap::new(),
            )
            .await
            .expect("empty defer should succeed");
        let raw = String::from_utf8(receiver.collect_all().await).unwrap();
        let expected_json = serde_json::to_string(&IncrementalPayload::initial(
            Some(json!({ "hello": "world" })),
            Vec::new(),
            JsonMap::new(),
            false,
        ))
        .unwrap();
        let expected = format!(
            "\r\n---\r\nContent-Type: application/json; charset=utf-8\r\n\r\n{expected_json}\r\n\r\n-----\r\n"
        );
        assert_eq!(raw, expected);

        // Direct CanStreamResponse usage on ResponseStream.
        let (stream, rx) = ResponseStream::channel();
        stream
            .stream_chunk(IncrementalPayload::incremental(
                vec![IncrementalChunk::new(
                    Some(json!({ "field": 1 })),
                    vec![json!("root")],
                    Some("c1".to_owned()),
                )],
                false,
            ))
            .await
            .unwrap();
        stream.finish().await.unwrap();
        let body = String::from_utf8(rx.collect_all().await).unwrap();
        assert!(body.contains("Content-Type: application/json; charset=utf-8"));
        assert!(body.contains("\"label\":\"c1\""));
        assert!(body.ends_with("\r\n-----\r\n"));
    }
}
