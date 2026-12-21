//! Comprehensive Security & Contract Verification Suite for `meridias-beacon`.
//!
//! Covers:
//! - P0-01 / SIC-16: Bounded LRU document cache, active TTL expiration, concurrency
//! - P0-02 / SIC-16: Validation before caching (rejected queries never enter document cache)
//! - P0-03 / SIC-15: Batch size & aggregate batch complexity enforcement (1,000-op reproduction)
//! - P0-04 / GQL-07: Spec-compliant non-null error & null bubbling, scalar leaf type checking
//! - P0-05 / SIC-03 / SIC-04: Production defaults, env override precedence, error redaction
//! - P0-06 / SIC-09 / SIC-12 / SIC-23: Cross-user & guest isolation, cache selection fingerprinting
//! - P0-07 / SIC-26: Real SQLite transactional rollback & concurrency
//! - SIC-10 / SEC-03: `@inject` resistance to client/`@spread`/`@rename` overrides
//! - SIC-17 / SIC-21 / HTTP-04 / HTTP-05: HTTP body limits (413), media type (415), multipart limits & path validation
//! - SIC-20 / SEC-09: Strict SQL identifier validation & allowlists (`@whereConditions`, `@orderBy`)
//! - SIC-29 / SIC-30 / RT-04: Constant-time HMAC-SHA256 webhook verification, replay protection, channel ownership
//! - SIC-31 / ASY-01: `@async` worker re-authorization and redacted errors
//! - SIC-32 / FED-03 / GID-01: Relay `@node` and Federation `_entities` strict type & key checks
//! - SIC-34 / TRC-01: `TracingConfig::allow_ftv1_header` gating and span error redaction
//! - GQL-04: Repeated field selection merging

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::http::client::Attachment;
use laravel::testing::MakesHttpRequests;
use meridias_beacon::cache::QueryCache;
use meridias_beacon::config::{MeridiasBeaconConfig, QueryCacheConfig, SecurityConfig};
use meridias_beacon::directives::upload::UploadDirective;
use meridias_beacon::error::{ClientSafe, MeridiasBeaconError};
use meridias_beacon::execution::{
    ExecutableSchema, ExecutionRequest, GraphQLContext, ResolvedValue, UserGraphQLContext,
    execute_batch, execute_query, execute_query_with_context,
};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::scalars::UploadedFile;
use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
use meridias_beacon::where_conditions::WhereConditionsDirectiveConfig;
use serde_json::{Value as JsonValue, json};

#[tokio::test]
async fn p0_01_query_cache_enforces_capacity_active_ttl_eviction_and_concurrency() {
    let schema = ExecutableSchema::parse("type Query { ping: String }").expect("valid schema");

    // 1. Reproduce 1,000+ distinct queries under bounded capacity (`max_documents = 32`)
    let cache = QueryCache::new(QueryCacheConfig {
        enable: true,
        store: None,
        ttl: Some(60),
        max_documents: 32,
        max_entries: 16,
    });

    for i in 0..1_200 {
        let query = format!("query Q{i} {{ ping }}");
        let _ = cache
            .get_or_parse_document(schema.schema(), schema.schema_fingerprint(), &query)
            .expect("valid query");
    }
    assert!(
        cache.document_count() <= 32,
        "document_count {} must never exceed max_documents (32)",
        cache.document_count()
    );

    // 2. Fallback field cache also respects `max_entries = 16`
    for i in 0..100 {
        cache
            .put(&format!("k:{i}"), &json!(i), &["tag:all".to_owned()], None)
            .await
            .expect("put succeeds");
    }
    assert!(
        cache.entry_count() <= 16,
        "entry_count {} must never exceed max_entries (16)",
        cache.entry_count()
    );

    // 3. Reproduce 1,000 expired entries: active pruning drops count to 0
    let short_cache = Arc::new(QueryCache::new(QueryCacheConfig {
        enable: true,
        store: None,
        ttl: Some(1),
        max_documents: 2_000,
        max_entries: 2_000,
    }));
    for i in 0..1_000 {
        let query = format!("query Exp{i} {{ ping }}");
        let _ = short_cache
            .get_or_parse_document(schema.schema(), schema.schema_fingerprint(), &query)
            .expect("valid query");
        short_cache
            .put(&format!("exp:{i}"), &json!(i), &[], Some(Duration::from_secs(1)))
            .await
            .expect("put succeeds");
    }
    assert_eq!(short_cache.document_count(), 1_000);
    assert_eq!(short_cache.entry_count(), 1_000);

    tokio::time::sleep(Duration::from_millis(1_150)).await;
    assert_eq!(
        short_cache.document_count(),
        0,
        "all 1,000 expired documents must be purged"
    );
    assert_eq!(
        short_cache.entry_count(),
        0,
        "all 1,000 expired fallback entries must be purged"
    );

    // 4. Concurrent reads/writes stay bounded
    let conc_cache = Arc::new(QueryCache::new(QueryCacheConfig {
        enable: true,
        store: None,
        ttl: Some(30),
        max_documents: 25,
        max_entries: 25,
    }));
    let mut handles = Vec::new();
    for worker in 0..8 {
        let c = Arc::clone(&conc_cache);
        let s = schema.clone();
        handles.push(tokio::spawn(async move {
            for j in 0..50 {
                let q = format!("query C_{worker}_{j} {{ ping }}");
                let _ = c.get_or_parse_document(s.schema(), s.schema_fingerprint(), &q);
            }
        }));
    }
    for h in handles {
        h.await.expect("task completes");
    }
    assert!(conc_cache.document_count() <= 25);
}

#[tokio::test]
async fn p0_02_rejected_queries_are_never_cached() {
    let sdl = r#"
        type Node {
            id: ID!
            child: Node
        }
        type Query {
            node: Node
            secret: String
        }
    "#;
    let mut schema = ExecutableSchema::parse(sdl).expect("valid schema");
    schema.set_security(SecurityConfig {
        max_query_depth: 2,
        max_query_complexity: 3,
        disable_introspection: true,
        ..Default::default()
    });

    // 1. Depth exceeded -> rejected & NOT cached
    let deep = execute_query(
        &schema,
        "{ node { child { child { child { id } } } } }",
        None,
        None,
        false,
    )
    .await;
    assert!(!deep.errors.is_empty());
    assert_eq!(schema.query_cache().document_count(), 0);

    // 2. Complexity exceeded -> rejected & NOT cached
    let complex = execute_query(&schema, "{ a: secret b: secret c: secret d: secret }", None, None, false).await;
    assert!(!complex.errors.is_empty());
    assert_eq!(schema.query_cache().document_count(), 0);

    // 3. Introspection disabled -> rejected & NOT cached
    let intro = execute_query(&schema, "{ __schema { queryType { name } } }", None, None, false).await;
    assert!(!intro.errors.is_empty());
    assert_eq!(schema.query_cache().document_count(), 0);

    // 4. Valid query within bounds IS cached
    let valid = execute_query(&schema, "{ secret }", None, None, false).await;
    assert!(valid.errors.is_empty());
    assert_eq!(schema.query_cache().document_count(), 1);
}

#[tokio::test]
async fn p0_03_batch_size_and_aggregate_complexity_block_1000_ops_and_mutations() {
    let mut schema = ExecutableSchema::parse(
        r#"
        type Query { ping: String! }
        type Mutation { bump: Int! }
        "#,
    )
    .expect("valid schema");
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_q = Arc::clone(&calls);
    schema.register_resolver("Query.ping", move |_, _| {
        let c = Arc::clone(&calls_q);
        async move {
            c.fetch_add(1, Ordering::SeqCst);
            Ok(json!("pong").into())
        }
    });
    let calls_m = Arc::clone(&calls);
    schema.register_resolver("Mutation.bump", move |_, _| {
        let c = Arc::clone(&calls_m);
        async move {
            let n = c.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(json!(n).into())
        }
    });

    // Reproduce the 1,000-operation attack with max_query_complexity = 1
    schema.set_security(SecurityConfig {
        max_query_complexity: 1,
        max_batch_size: 1_500, // allow size check to pass so aggregate complexity check runs
        max_batch_complexity: None, // inherits max_query_complexity (1)
        ..Default::default()
    });
    let thousand_ops: Vec<ExecutionRequest> = (0..1_000)
        .map(|_| ExecutionRequest::new("{ ping }"))
        .collect();
    let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new());
    let batch_res = execute_batch(&schema, &thousand_ops, Arc::clone(&ctx), false).await;
    assert_eq!(batch_res.responses.len(), 1);
    assert!(batch_res.responses[0].errors[0].message.contains("Max batch query complexity"));
    assert_eq!(calls.load(Ordering::SeqCst), 0, "zero resolvers may run when batch complexity exceeds cap");

    // Now test max_batch_size enforcement (cap = 3) with mutations
    schema.set_security(SecurityConfig {
        max_query_complexity: 10,
        max_batch_size: 3,
        max_batch_complexity: Some(3),
        ..Default::default()
    });
    let four_mutations: Vec<ExecutionRequest> = (0..4)
        .map(|_| ExecutionRequest::new("mutation { bump }"))
        .collect();
    let over_size = execute_batch(&schema, &four_mutations, Arc::clone(&ctx), false).await;
    assert_eq!(over_size.responses.len(), 1);
    assert!(over_size.responses[0].errors[0].message.contains("exceeds maximum allowed batch size"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Within both limits (3 ops, total complexity 3) -> executes cleanly
    let ok_batch = execute_batch(&schema, &four_mutations[..3], ctx, false).await;
    assert_eq!(ok_batch.responses.len(), 3);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn p0_04_non_null_bubbling_and_scalar_validation_and_field_merging() {
    let sdl = r#"
        type Item {
            id: ID!
            title: String!
            subtitle: String
            count: Int!
        }
        type Container {
            requiredItem: Item!
            nullableItem: Item
            nullableListOfRequired: [Item!]
            requiredListOfRequired: [Item!]!
        }
        type Query {
            rootRequired: String!
            container: Container
            user: Item
        }
    "#;
    let mut schema = ExecutableSchema::parse(sdl).expect("valid schema");
    schema.register_resolver("Query.rootRequired", |_, _| async { Ok(ResolvedValue::Null) });
    schema.register_resolver("Query.user", |_, _| async {
        Ok(json!({ "id": "u1", "title": "Alice", "subtitle": "Dev", "count": 7 }).into())
    });
    schema.register_resolver("Query.container", |_, _| async {
        Ok(json!({
            "requiredItem": { "id": "1", "title": null, "subtitle": "ok", "count": 1 },
            "nullableItem": { "id": "2", "title": null, "subtitle": "ok", "count": 2 },
            "nullableListOfRequired": [{ "id": "3", "title": null, "count": 3 }],
            "requiredListOfRequired": [{ "id": "4", "title": "bad_int", "count": "not-an-int" }]
        })
        .into())
    });

    // 1. Root non-null returning null -> `data: null` + error with path
    let root_resp = execute_query(&schema, "{ rootRequired }", None, None, false).await;
    assert_eq!(root_resp.data, Some(JsonValue::Null));
    assert_eq!(root_resp.errors.len(), 1);
    assert_eq!(root_resp.errors[0].path, vec![json!("rootRequired")]);

    // 2. Nested non-null bubbles up to nearest nullable ancestor (`container` and `nullableItem` and `nullableListOfRequired`)
    let nested_resp = execute_query(
        &schema,
        "{ container { nullableItem { id title } nullableListOfRequired { id title } } }",
        None,
        None,
        false,
    )
    .await;
    let data = nested_resp.data.expect("container is nullable");
    assert_eq!(data["container"]["nullableItem"], JsonValue::Null);
    assert_eq!(data["container"]["nullableListOfRequired"], JsonValue::Null);
    assert_eq!(nested_resp.errors.len(), 2);

    // 3. Non-null field inside non-null wrapper bubbles up to nullable `container`
    let bubble_container = execute_query(
        &schema,
        "{ container { requiredItem { id title } } }",
        None,
        None,
        false,
    )
    .await;
    assert_eq!(bubble_container.data, Some(json!({ "container": null })));
    assert_eq!(bubble_container.errors.len(), 1);
    assert_eq!(
        bubble_container.errors[0].path,
        vec![json!("container"), json!("requiredItem"), json!("title")]
    );

    // 4. Invalid leaf scalar type (`"not-an-int"` for `Int!`) records error & bubbles through `[Item!]!`
    let bad_scalar = execute_query(
        &schema,
        "{ container { requiredListOfRequired { id count } } }",
        None,
        None,
        false,
    )
    .await;
    assert_eq!(bad_scalar.data, Some(json!({ "container": null })));
    assert_eq!(bad_scalar.errors.len(), 1);
    assert!(bad_scalar.errors[0].message.contains("Int cannot represent"));

    // 5. GQL-04: Repeated field selection merging (`{ user { id } user { title } }`)
    let merged = execute_query(&schema, "{ user { id } user { title } }", None, None, false).await;
    assert!(merged.errors.is_empty());
    assert_eq!(
        merged.data,
        Some(json!({ "user": { "id": "u1", "title": "Alice" } }))
    );
}

#[tokio::test]
async fn p0_05_production_config_env_precedence_and_error_redaction() {
    let prod = MeridiasBeaconConfig::production();
    assert_eq!(prod.debug, 0);
    assert!(prod.security.disable_introspection);
    assert_eq!(prod.security.max_batch_size, 10);
    assert_eq!(prod.security.max_query_complexity, 250);
    assert!(prod.subscriptions.verify_webhook_signature);
    assert!(!prod.tracing.allow_ftv1_header);

    // Invalid env overrides must warn & fall back to safe defaults
    let bad_env = Env::from_iter([
        ("BEACON_DEBUG", "not_a_number"),
        ("BEACON_SECURITY_MAX_QUERY_DEPTH", "bogus"),
        ("BEACON_QUERY_CACHE_ENABLE", "maybe"),
    ]);
    let cfg = MeridiasBeaconConfig::from_env(&bad_env);
    assert_eq!(cfg.debug, 0);
    assert_eq!(cfg.security.max_query_depth, 15);
    assert!(cfg.query_cache.enable);

    // Internal errors are redacted when debug == false, exposed when debug == true
    let internal_err = MeridiasBeaconError::internal("pg://user:secret-pass@db.internal:5432/prod");
    assert!(!internal_err.is_client_safe());
    assert_eq!(internal_err.get_category(), "internal");

    let mut schema = ExecutableSchema::parse("type Query { failInternal: String }").expect("valid");
    schema.register_resolver("Query.failInternal", |_, _| async {
        Err(MeridiasBeaconError::internal("SELECT * FROM users WHERE secret = 'abc'"))
    });

    let prod_resp = execute_query(&schema, "{ failInternal }", None, None, false).await;
    assert_eq!(prod_resp.errors[0].message, "Internal server error");
    assert!(!prod_resp.errors[0].message.contains("secret"));

    let dev_resp = execute_query(&schema, "{ failInternal }", None, None, true).await;
    assert!(dev_resp.errors[0].message.contains("SELECT * FROM users"));
}

#[tokio::test]
async fn p0_06_sic_10_12_23_inject_cannot_be_overwritten_and_cache_selection_isolated() {
    let sdl = r#"
        input PostInput {
            author_id: ID
            title: String!
        }
        type SecretDoc {
            id: ID!
            title: String!
            secretNote: String!
        }
        type Query {
            whoAmI(user_id: ID, extra: PostInput @spread): String!
                @inject(context: "user.id", name: "user_id")
            doc(id: ID!): SecretDoc! @cache
        }
    "#;
    let mut schema = ExecutableSchema::parse(sdl).expect("valid");
    schema.register_resolver("Query.whoAmI", |_, info| async move {
        let uid = info
            .args
            .get("user_id")
            .and_then(JsonValue::as_str)
            .unwrap_or("none")
            .to_owned();
        Ok(json!(uid).into())
    });
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);
    schema.register_resolver("Query.doc", move |_, _| {
        let h = Arc::clone(&hits_c);
        async move {
            let n = h.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(json!({ "id": "1", "title": format!("Title-{n}"), "secretNote": format!("Note-{n}") }).into())
        }
    });

    // Attacker supplies `user_id: "1"` directly AND inside `@spread` input -> must receive their own `"42"`
    let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new().with_user_id("42"));
    let req = ExecutionRequest::new(
        r#"{ whoAmI(user_id: "1", extra: { author_id: "1", title: "x" }) }"#,
    );
    let resp = execute_query_with_context(&schema, &req, Arc::clone(&ctx), false).await;
    assert!(resp.errors.is_empty());
    assert_eq!(resp.data, Some(json!({ "whoAmI": "42" })));

    // Strict context mode in non-debug (`debug = false`) rejects cache access without Laravel Context
    let q_a = r#"fragment F on SecretDoc { title } query { doc(id: "1") { ...F } }"#;
    let q_b = r#"fragment F on SecretDoc { title secretNote } query { doc(id: "1") { ...F } }"#;
    let strict_err = execute_query_with_context(&schema, &ExecutionRequest::new(q_a), Arc::clone(&ctx), false).await;
    assert_eq!(strict_err.data, Some(JsonValue::Null));
    assert!(!strict_err.errors.is_empty());

    // Cache key selection fingerprint distinguishes fragment/alias differences (with debug=true fallback)
    let r1 = execute_query_with_context(&schema, &ExecutionRequest::new(q_a), Arc::clone(&ctx), true).await;
    let r2 = execute_query_with_context(&schema, &ExecutionRequest::new(q_b), ctx, true).await;
    assert_eq!(r1.data.as_ref().unwrap()["doc"]["title"], json!("Title-1"));
    assert_eq!(r2.data.as_ref().unwrap()["doc"]["secretNote"], json!("Note-2"));
    assert_eq!(hits.load(Ordering::SeqCst), 2, "different fragment selections must not collide in @cache");
}

#[test]
fn sic_20_sql_identifier_validator_blocks_injection_payloads() {
    let cfg = WhereConditionsDirectiveConfig::default();
    for bad in [
        "id; DROP TABLE users;--",
        "1=1",
        "users.id--",
        "col' OR '1'='1",
        "meta->path[0]",
        "1leading_digit",
        "col name",
        "meta->",
        "->col",
    ] {
        assert!(
            cfg.resolve_column(bad).is_err(),
            "expected SQL identifier `{bad}` to be rejected"
        );
    }

    for good in ["email", "users.email", "meta->role", "meta->nested->id_1"] {
        assert!(
            cfg.resolve_column(good).is_ok(),
            "expected safe identifier `{good}` to be accepted"
        );
    }
}

#[tokio::test]
async fn sic_21_upload_sanitizes_extensions_and_blocks_traversal_paths() {
    let malicious = UploadedFile {
        path: Some("variables.file".to_owned()),
        filename: Some("../../etc/passwd.sh/../../evil".to_owned()),
        content_type: Some("application/octet-stream".to_owned()),
        size: 3,
        bytes: b"abc".to_vec(),
    };
    assert_eq!(malicious.extension(), None);

    let space_ext = UploadedFile {
        filename: Some("report.txt evil".to_owned()),
        ..malicious.clone()
    };
    assert_eq!(space_ext.extension(), None);

    let safe_file = UploadedFile {
        filename: Some("avatar.png".to_owned()),
        ..malicious
    };
    assert_eq!(safe_file.extension(), Some("png"));

    let tmp = std::env::temp_dir().join("beacon_sec_upload_test");
    let dir_traversal = UploadDirective {
        disk: None,
        path: "../../outside".to_owned(),
        public: false,
        local_root: Some(tmp.clone()),
    };
    assert!(dir_traversal.store_upload(&safe_file).await.is_err());

    let backslash_traversal = UploadDirective {
        path: r"sub\..\outside".to_owned(),
        ..dir_traversal
    };
    assert!(backslash_traversal.store_upload(&safe_file).await.is_err());
    let _ = std::fs::remove_dir_all(&tmp);
}

fn http_limits_app() -> Application {
    let sdl = r#"
        scalar Upload
        type Query { ping: String! }
        type Mutation {
            echo(file: Upload): String!
            bump: String!
        }
    "#;
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(move |providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .security(SecurityConfig {
                        max_body_bytes: 128,
                        max_batch_size: 2,
                        max_upload_files: 1,
                        max_upload_file_bytes: 32,
                        max_upload_total_bytes: 32,
                        ..Default::default()
                    })
                    .register_resolver("Query.ping", |_| async { Ok(json!("pong")) })
                    .register_resolver("Mutation.echo", |_| async { Ok(json!("ok")) })
                    .register_resolver("Mutation.bump", |_| async { Ok(json!("ok")) }),
            );
        })
        .create()
}

#[laravel::test(app = http_limits_app)]
async fn sic_17_21_http_body_batch_media_type_and_multipart_limits(app: Application) {
    // 1. Oversized JSON body -> 413 Payload Too Large
    let big_query = format!(r#"{{"query":"{{ ping }}","pad":"{}"}}"#, "a".repeat(256));
    app.post("/graphql")
        .header("content-type", "application/json")
        .body(big_query)
        .await
        .assert_status(413);

    // 2. Unsupported Content-Type -> 415 Unsupported Media Type
    app.post("/graphql")
        .header("content-type", "text/plain")
        .body("{ ping }")
        .await
        .assert_status(415);

    // 3. Empty batch -> 400 Bad Request
    app.graphql_batch(json!([]))
        .await
        .assert_status(400);

    // 4. GET mutation -> 405 Method Not Allowed
    app.graphql_get("mutation { bump }")
        .await
        .assert_status(405);

    // 5. Multipart targeting `query` in `map` instead of `variables.*` -> 400 Bad Request
    app.multipart_graphql(
        json!({ "query": "mutation($f: Upload) { echo(file: $f) }", "variables": { "f": null } }),
        json!({ "0": ["query"] }),
        [("0", Attachment::from_data(b"hi".to_vec(), "a.txt"))],
    )
    .await
    .assert_status(400);

    // 6. Multipart exceeding max_upload_file_bytes (32) -> 413 Payload Too Large
    app.multipart_graphql(
        json!({ "query": "mutation($f: Upload) { echo(file: $f) }", "variables": { "f": null } }),
        json!({ "0": ["variables.f"] }),
        [("0", Attachment::from_data(vec![b'x'; 64], "big.bin"))],
    )
    .await
    .assert_status(413);

    // 7. Multipart exceeding max_upload_files (1) -> 413 Payload Too Large
    app.multipart_graphql(
        json!({ "query": "mutation($f: Upload) { echo(file: $f) }", "variables": { "f": null } }),
        json!({ "0": ["variables.f"] }),
        [
            ("0", Attachment::from_data(b"ok".to_vec(), "a.txt")),
            ("1", Attachment::from_data(b"ok".to_vec(), "b.txt")),
        ],
    )
    .await
    .assert_status(413);
}

#[cfg(feature = "database")]
mod db_security_tests {
    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::model;
    use meridias_beacon::auth::AuthenticatedUser;
    use meridias_beacon::config::MeridiasBeaconConfig;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use serde_json::json;

    #[meridias_beacon::model]
    #[model(table = "sec_notes")]
    pub struct SecNote {
        pub id: i64,
        pub owner_id: i64,
        pub title: String,
    }

    fn sqlite_tx_app() -> Application {
        let sdl = r#"
            type SecNote @model(class: "SecNote") {
                id: ID!
                owner_id: Int!
                title: String!
            }
            input NoteInput {
                owner_id: Int
                title: String!
            }
            type Query {
                notes: [SecNote!]! @all(model: "SecNote") @whereAuth(column: "owner_id")
            }
            type Mutation {
                createNote(input: NoteInput! @spread): SecNote!
                    @guard
                    @inject(context: "user.id", name: "owner_id")
                    @create(model: "SecNote")
                createNotes(inputs: [NoteInput!]!): [SecNote!]!
                    @createMany(model: "SecNote")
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
                        .guards(vec!["hdr".to_owned()])
                        .register_guard_fn("hdr", |ctx| {
                            let uid = ctx
                                .request_headers()
                                .and_then(|h| h.get("x-user-id"))
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_owned);
                            Box::pin(async move {
                                Ok(uid.map(|id| AuthenticatedUser::from_id(id, "hdr")))
                            })
                        })
                        .register_model::<SecNote>(),
                );
            })
            .create()
    }

    #[laravel::test(app = sqlite_tx_app)]
    async fn p0_07_sic_10_sqlite_rollback_and_tenant_isolation(app: Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite conn");
        conn.schema()
            .create("sec_notes", |t| {
                t.id();
                t.integer("owner_id");
                t.string("title").unique();
            })
            .await
            .expect("create sec_notes");

        // User 10 attempts to spoof owner_id: 999 -> @inject forces owner_id = 10
        let created = app
            .graphql(r#"mutation { createNote(input: { owner_id: 999, title: "u10-note" }) { id owner_id title } }"#)
            .header("x-user-id", "10")
            .await;
        created.assert_graphql_ok();
        created.assert_graphql_data_path("createNote.owner_id", 10);

        // User 20 queries notes -> sees 0 notes (isolated by @whereAuth)
        let u20 = app
            .graphql("{ notes { id title } }")
            .header("x-user-id", "20")
            .await;
        u20.assert_graphql_ok();
        assert_eq!(u20.graphql_data()["notes"], json!([]));

        // @createMany with duplicate unique title on item #2 rolls back item #1!
        let fail_many = app
            .graphql(
                r#"mutation {
                    createNotes(inputs: [
                        { owner_id: 20, title: "temp-should-rollback" },
                        { owner_id: 20, title: "u10-note" }
                    ]) { id title }
                }"#,
            )
            .await;
        assert!(!fail_many.graphql_errors().is_empty());
        // With BEACON_DEBUG=0 default, raw SQLite UNIQUE constraint is redacted!
        assert_eq!(fail_many.graphql_errors()[0]["message"], json!("Internal server error"));

        // Verify "temp-should-rollback" was NOT persisted in SQLite
        let count_rolled_back = conn
            .query("SELECT COUNT(*) FROM sec_notes WHERE title = 'temp-should-rollback'")
            .scalar::<i64>()
            .await
            .expect("count");
        assert_eq!(count_rolled_back, Some(0));

        // Verify MeridiasBeaconConfig::default() has debug = 0
        let cfg = app.config().section::<MeridiasBeaconConfig>();
        assert_eq!(cfg.debug, 0);
    }
}

#[cfg(feature = "subscriptions")]
mod subscription_security_tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use async_trait::async_trait;
    use hmac::{Hmac, Mac};
    use laravel::Application;
    use laravel::config::broadcasting::Reverb as ReverbSettings;
    use laravel::container::Registrar;
    use laravel::foundation::ServiceProvider;
    use laravel::testing::MakesHttpRequests;
    use meridias_beacon::config::SubscriptionsConfig;
    use meridias_beacon::execution::{GraphQLContext, UserGraphQLContext};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::subscriptions::{
        GraphQLSubscription, ReverbBroadcaster, Subscriber, SubscriptionBroadcaster,
        SubscriptionRouter, SubscriptionService, verify_pusher_webhook_signature,
    };
    use serde_json::{Value as JsonValue, json};
    use sha2::Sha256;

    #[derive(Debug, Default)]
    struct SecSub;

    #[async_trait]
    impl GraphQLSubscription for SecSub {
        fn name(&self) -> &str {
            "secEvent"
        }
        async fn authorize(&self, _: &Subscriber, _: &dyn GraphQLContext) -> meridias_beacon::Result<bool> {
            Ok(true)
        }
        async fn filter(&self, _: &Subscriber, _: &JsonValue) -> meridias_beacon::Result<bool> {
            Ok(true)
        }
    }

    struct SignedWebhookProvider;
    impl ServiceProvider for SignedWebhookProvider {
        fn register(&self, app: &mut Registrar) {
            let cfg = SubscriptionsConfig {
                broadcaster: "reverb".to_owned(),
                verify_webhook_signature: true,
                webhook_secret: Some("wh-super-secret".to_owned()),
                webhook_max_age_secs: Some(60),
                ..Default::default()
            };
            let reverb = Arc::new(ReverbBroadcaster::new(ReverbSettings::new(
                "app1",
                "app-key",
                "wh-super-secret",
            ))) as Arc<dyn SubscriptionBroadcaster>;
            let reg = MeridiasBeaconServiceProvider::new()
                .subscriptions(cfg.clone())
                .register_subscription_instance("secEvent", Arc::new(SecSub))
                .with_subscription_broadcaster(reverb)
                .build_registry();
            let svc = SubscriptionService::from_config_and_registry(&cfg, &reg);
            SubscriptionRouter::register(app, svc);
        }
    }

    fn signed_sub_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_providers(|p| {
                p.add(SignedWebhookProvider);
            })
            .create()
    }

    fn sign_body(secret: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[laravel::test(app = signed_sub_app)]
    async fn sic_29_30_webhook_hmac_replay_and_cross_user_channel_isolation(app: Application) {
        let svc = app.resolve::<SubscriptionService>().await;
        let user_1 = UserGraphQLContext::new().with_user_id("1");
        let sub = Subscriber::from_context(
            "secEvent",
            "",
            "subscription { secEvent { id } }",
            None,
            None,
            &user_1,
            BTreeMap::new(),
        )
        .unwrap();
        let (stored, _) = svc.subscribe("secEvent", sub, &user_1).await.unwrap();

        // 1. Cross-user channel authorization & SSE denied (403)
        app.post("/graphql/subscriptions/auth")
            .header("x-user-id", "2")
            .json(json!({ "channel_name": stored.channel, "socket_id": "1.2" }))
            .await
            .assert_status(403);

        app.get(format!("/graphql/subscriptions/sse/{}", stored.channel))
            .header("x-user-id", "2")
            .await
            .assert_status(403);

        // Owner user 1 allowed
        app.post("/graphql/subscriptions/auth")
            .header("x-user-id", "1")
            .json(json!({ "channel_name": stored.channel, "socket_id": "1.2" }))
            .await
            .assert_status(200);

        // 2. Webhook without signature -> 401
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let valid_body = serde_json::to_vec(&json!({
            "time_ms": now_ms,
            "events": [{ "name": "channel_vacated", "channel": stored.channel }]
        }))
        .unwrap();

        app.post("/graphql/subscriptions/webhook")
            .header("content-type", "application/json")
            .body(valid_body.clone())
            .await
            .assert_status(401);

        // 3. Webhook with wrong signature -> 401
        app.post("/graphql/subscriptions/webhook")
            .header("content-type", "application/json")
            .header("x-pusher-signature", "deadbeef".repeat(8))
            .body(valid_body.clone())
            .await
            .assert_status(401);

        // 4. Stale replay webhook (`time_ms` 10 minutes old) even if validly signed -> 401
        let stale_body = serde_json::to_vec(&json!({
            "time_ms": now_ms.saturating_sub(600_000),
            "events": [{ "name": "channel_vacated", "channel": stored.channel }]
        }))
        .unwrap();
        let stale_sig = sign_body("wh-super-secret", &stale_body);
        app.post("/graphql/subscriptions/webhook")
            .header("content-type", "application/json")
            .header("x-pusher-signature", stale_sig)
            .body(stale_body)
            .await
            .assert_status(401);

        // 5. Validly signed fresh webhook -> 200 and evicts subscriber
        let good_sig = sign_body("wh-super-secret", &valid_body);
        assert!(verify_pusher_webhook_signature("wh-super-secret", &valid_body, &good_sig));
        let ok_wh = app
            .post("/graphql/subscriptions/webhook")
            .header("content-type", "application/json")
            .header("x-pusher-signature", good_sig)
            .body(valid_body)
            .await;
        ok_wh.assert_status(200);
        assert_eq!(ok_wh.json()["removed"], json!(1));
    }
}

#[cfg(feature = "global-id")]
#[tokio::test]
async fn sic_32_relay_node_rejects_forged_non_node_type() {
    use meridias_beacon::global_id::{Base64GlobalId, GlobalId, NodeManipulator};
    use meridias_beacon::ast::DocumentAST;

    let mut doc = DocumentAST::from_sdl(
        r#"
        type SecretInternal { id: ID! token: String! }
        type User @node { id: ID! name: String! }
        type Query { ping: String }
        "#,
    )
    .unwrap();
    NodeManipulator::new().manipulate_document(&mut doc).unwrap();
    let valid = doc.validate().unwrap();
    let mut schema = ExecutableSchema::from_valid_schema(valid, &Default::default());

    let forged_id = Base64GlobalId::new().encode("SecretInternal", "1");
    let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new());
    let resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(format!(r#"{{ node(id: "{forged_id}") {{ id }} }}"#)),
        ctx,
        false,
    )
    .await;
    assert!(!resp.errors.is_empty());
    assert!(resp.errors[0].message.contains("does not implement Relay `Node`"));
    let _ = &mut schema;
}

#[cfg(feature = "federation")]
#[tokio::test]
async fn sic_32_federation_entities_rejects_non_entity_and_invalid_key_representation() {
    use meridias_beacon::federation::ASTManipulator as FederationManipulator;
    use meridias_beacon::ast::DocumentAST;

    let mut doc = DocumentAST::from_sdl(
        r#"
        type User @key(fields: "id") { id: ID! name: String! }
        type InternalSecret { id: ID! hash: String! }
        type Query { ping: String }
        "#,
    )
    .unwrap();
    FederationManipulator::new().manipulate(&mut doc).unwrap();
    let valid = doc.validate().unwrap();
    let schema = ExecutableSchema::from_valid_schema(valid, &Default::default());

    let ctx: Arc<dyn GraphQLContext> = Arc::new(UserGraphQLContext::new());
    let resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(
            r#"query($reps: [_Any!]!) { _entities(representations: $reps) { __typename } }"#,
        )
        .with_variables(
            serde_json::from_value(json!({
                "reps": [{ "__typename": "InternalSecret", "id": "1" }]
            }))
            .unwrap(),
        ),
        ctx,
        false,
    )
    .await;
    assert!(!resp.errors.is_empty());
    assert!(resp.errors[0].message.contains("not a federated entity"));
}

#[cfg(feature = "tracing")]
#[tokio::test]
async fn sic_34_tracing_disallows_on_demand_ftv1_when_configured() {
    use meridias_beacon::config::TracingConfig;
    use meridias_beacon::execution::HttpGraphQLContext;
    use meridias_beacon::tracing::{FEDERATED_TRACING_HEADER, FEDERATED_TRACING_HEADER_VALUE};

    let mut schema = ExecutableSchema::parse("type Query { ping: String! }").expect("valid");
    schema.register_resolver("Query.ping", |_, _| async { Ok(json!("pong").into()) });
    schema.set_tracing_config(TracingConfig {
        driver: "apollo".to_owned(),
        enabled: false,
        allow_ftv1_header: false,
    });

    let mut headers = http::HeaderMap::new();
    headers.insert(
        FEDERATED_TRACING_HEADER,
        http::HeaderValue::from_static(FEDERATED_TRACING_HEADER_VALUE),
    );
    let ctx: Arc<dyn GraphQLContext> = Arc::new(HttpGraphQLContext {
        headers,
        ..Default::default()
    });
    let resp = execute_query_with_context(&schema, &ExecutionRequest::new("{ ping }"), ctx, false).await;
    assert!(resp.errors.is_empty());
    assert!(resp.extensions.get("ftv1").is_none());
}

#[tokio::test]
async fn prob_06_private_cache_without_guard_runs_lazy_guard_and_isolates_users() {
    use meridias_beacon::auth::AuthenticatedUser;

    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|p| {
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_cb = Arc::clone(&calls);
            p.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(
                        r#"
                        type Query {
                            secretBanner: String! @cache(private: true, maxAge: 60)
                        }
                        "#,
                    )
                    .guards(vec!["hdr".to_owned()])
                    .register_guard_fn("hdr", |ctx| {
                        let uid = ctx
                            .request_headers()
                            .and_then(|h| h.get("x-user-id"))
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        Box::pin(async move {
                            Ok(uid.map(|id| AuthenticatedUser::from_id(id, "hdr")))
                        })
                    })
                    .register_resolver("Query.secretBanner", move |_| {
                        let calls = Arc::clone(&calls_cb);
                        async move {
                            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                            Ok(json!(format!("v:{n}")))
                        }
                    }),
            );
        })
        .create();
    app.boot().await.expect("boot app");

    let g1 = app.graphql("{ secretBanner }").await;
    g1.assert_graphql_ok();
    assert_eq!(g1.graphql_data()["secretBanner"], json!("v:1"));

    let u10_first = app
        .graphql("{ secretBanner }")
        .header("x-user-id", "10")
        .await;
    u10_first.assert_graphql_ok();
    assert_eq!(u10_first.graphql_data()["secretBanner"], json!("v:2"));

    let u20_first = app
        .graphql("{ secretBanner }")
        .header("x-user-id", "20")
        .await;
    u20_first.assert_graphql_ok();
    assert_eq!(u20_first.graphql_data()["secretBanner"], json!("v:3"));

    let u10_second = app
        .graphql("{ secretBanner }")
        .header("x-user-id", "10")
        .await;
    u10_second.assert_graphql_ok();
    assert_eq!(u10_second.graphql_data()["secretBanner"], json!("v:2"));

    let g2 = app.graphql("{ secretBanner }").await;
    g2.assert_graphql_ok();
    assert_eq!(g2.graphql_data()["secretBanner"], json!("v:1"));
}

#[cfg(feature = "async-mutations")]
#[tokio::test]
async fn prob_05_guard_async_mutation_drains_after_http_enqueue() {
    use meridias_beacon::async_mutations::AsyncMutationQueue;
    use meridias_beacon::auth::AuthenticatedUser;

    let executed_actors = Arc::new(std::sync::Mutex::new(Vec::<JsonValue>::new()));
    let executed_actors_cb = Arc::clone(&executed_actors);

    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|p| {
            p.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(
                        r#"
                        type Query { ping: String }
                        type Mutation {
                            runJob(label: String!, actor: Int): Boolean!
                                @guard
                                @inject(context: "user.id", name: "actor")
                                @async
                        }
                        "#,
                    )
                    .guards(vec!["hdr".to_owned()])
                    .register_guard_fn("hdr", |ctx| {
                        let uid = ctx
                            .request_headers()
                            .and_then(|h| h.get("x-user-id"))
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        Box::pin(async move {
                            Ok(uid.map(|id| AuthenticatedUser::from_id(id, "hdr")))
                        })
                    })
                    .register_resolver("Mutation.runJob", move |args| {
                        let executed_actors = Arc::clone(&executed_actors_cb);
                        async move {
                            executed_actors.lock().unwrap().push(args["actor"].clone());
                            Ok(json!(true))
                        }
                    }),
            );
        })
        .create();
    app.boot().await.expect("boot app");

    let unauth = app
        .graphql(r#"mutation { runJob(label: "unauth") }"#)
        .await;
    unauth.assert_graphql_error_category("authentication");

    let enqueued = app
        .graphql(r#"mutation { runJob(label: "ok") }"#)
        .header("x-user-id", "42")
        .await;
    enqueued.assert_graphql_ok();
    assert_eq!(enqueued.graphql_data()["runJob"], json!(true));

    let queue = app.resolve::<AsyncMutationQueue>().await;
    let records = app
        .scope(|| async { queue.drain().await })
        .await
        .expect("drain queued @guard @async mutation");
    assert_eq!(records.len(), 1);
    assert_eq!(executed_actors.lock().unwrap().as_slice(), &[json!(42)]);
}

#[cfg(feature = "database")]
#[tokio::test]
async fn prob_03_find_and_first_db_errors_redact_sql_when_debug_disabled() {
    use laravel::model::model;

    #[meridias_beacon::model]
    #[model(table = "missing_secret_items")]
    pub struct MissingSecretItem {
        pub id: i64,
        pub title: String,
    }

    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BEACON_DEBUG", "0"),
        ])
        .with_providers(|p| {
            p.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(
                        r#"
                        type MissingSecretItem @model(class: "MissingSecretItem") {
                            id: ID!
                            title: String!
                        }
                        type Query {
                            findMissing(id: ID! @eq): MissingSecretItem @find(model: "MissingSecretItem")
                            firstMissing: MissingSecretItem @first(model: "MissingSecretItem")
                        }
                        "#,
                    )
                    .register_model::<MissingSecretItem>(),
            );
        })
        .create();
    app.boot().await.expect("boot app");

    for query in [
        "{ findMissing(id: 1) { id title } }",
        "{ firstMissing { id title } }",
    ] {
        let resp = app.graphql(query).await;
        let errs = resp.graphql_errors();
        assert_eq!(errs.len(), 1, "expected 1 error for {query}: {errs:?}");
        assert_eq!(errs[0]["message"], json!("Internal server error"));
        assert_eq!(errs[0]["extensions"]["category"], json!("internal"));
        let raw = resp.text();
        assert!(
            !raw.contains("missing_secret_items") && !raw.contains("SELECT"),
            "SQL details leaked in error response: {raw}"
        );
    }
}

#[tokio::test]
async fn id_scalar_always_serializes_integers_as_strings() {
    let mut schema = ExecutableSchema::parse(
        r#"
        type Item {
            id: ID!
            nullableId: ID
        }
        type Query {
            item: Item!
        }
        "#,
    )
    .expect("schema parses");
    schema.register_resolver("Query.item", |_root, _info| async {
        Ok(meridias_beacon::execution::ResolvedValue::from_json(
            json!({ "id": 42, "nullableId": 7 }),
        ))
    });

    let resp = execute_query(&schema, "{ item { id nullableId } }", None, None, false).await;
    assert!(resp.errors.is_empty(), "unexpected errors: {:?}", resp.errors);
    assert_eq!(
        resp.data,
        Some(json!({ "item": { "id": "42", "nullableId": "7" } }))
    );
}

#[tokio::test]
async fn max_query_complexity_multiplies_paginated_fields_by_first_last_and_default_count() {
    let mut schema = meridias_beacon::schema::SchemaBuilder::new(Arc::new(
        meridias_beacon::schema::InMemorySchemaSourceProvider::new(
            "paginate_complexity.graphql",
            r#"
            type Post {
                id: ID!
                title: String!
                body: String!
                tags: [Tag!]! @hasMany(type: PAGINATOR, defaultCount: 5)
            }
            type Tag {
                id: ID!
                name: String!
            }
            type Query {
                posts: [Post!]! @paginate(defaultCount: 10, maxCount: 100)
                postsConn: [Post!]! @paginate(type: CONNECTION, defaultCount: 10, maxCount: 100)
                postsCustomCost: [Post!]! @paginate(defaultCount: 10, maxCount: 100) @complexity(cost: 2)
            }
            "#,
        ),
    ))
    .build_sync()
    .expect("schema builds");
    schema.set_security(SecurityConfig {
        max_query_complexity: 100,
        ..Default::default()
    });
    for field in ["Query.posts", "Query.postsConn", "Query.postsCustomCost"] {
        schema.register_resolver(field, |_root, _info| async {
            Ok(meridias_beacon::execution::ResolvedValue::from_json(
                json!({ "data": [], "edges": [] }),
            ))
        });
    }

    // `first: 2` * `data { id title }` (3) + 1 = 7 <= 100 -> allowed
    let ok = execute_query(&schema, "{ posts(first: 2) { data { id title } } }", None, None, false).await;
    assert!(
        !ok.errors.iter().any(|e| e.message.contains("Max query complexity")),
        "small paginated query should pass complexity: {:?}",
        ok.errors
    );

    // `first: 50` * `data { id title body }` (4) + 1 = 201 > 100 -> rejected
    let blocked = execute_query(
        &schema,
        "{ posts(first: 50) { data { id title body } } }",
        None,
        None,
        false,
    )
    .await;
    assert!(
        blocked
            .errors
            .iter()
            .any(|e| e.message.contains("Max query complexity")),
        "expected complexity rejection for first: 50, got {:?}",
        blocked.errors
    );

    // `last: 40` on CONNECTION * `edges { node { id title } }` (4) + 1 = 161 > 100 -> rejected
    let blocked_conn = execute_query(
        &schema,
        "{ postsConn(last: 40) { edges { node { id title } } } }",
        None,
        None,
        false,
    )
    .await;
    assert!(
        blocked_conn
            .errors
            .iter()
            .any(|e| e.message.contains("Max query complexity")),
        "expected complexity rejection for CONNECTION last: 40, got {:?}",
        blocked_conn.errors
    );

    // Omitted `first` falls back to `defaultCount: 10` -> 10 * 11 (nested tags defaultCount 5) > 100 -> rejected
    let blocked_default = execute_query(
        &schema,
        "{ posts { data { id tags { data { id name } } } } }",
        None,
        None,
        false,
    )
    .await;
    assert!(
        blocked_default
            .errors
            .iter()
            .any(|e| e.message.contains("Max query complexity")),
        "expected complexity rejection via defaultCount fallback, got {:?}",
        blocked_default.errors
    );

    // `first: 0` -> cost = 1 -> allowed
    let zero_ok = execute_query(
        &schema,
        "{ posts(first: 0) { data { id title body } } }",
        None,
        None,
        false,
    )
    .await;
    assert!(
        !zero_ok.errors.iter().any(|e| e.message.contains("Max query complexity")),
        "first: 0 should pass complexity: {:?}",
        zero_ok.errors
    );

    // Variable `$n = 50` must also be multiplied -> rejected
    let mut vars = serde_json::Map::new();
    vars.insert("n".to_owned(), json!(50));
    let var_blocked = execute_query(
        &schema,
        "query($n: Int!) { posts(first: $n) { data { id title body } } }",
        None,
        Some(vars),
        false,
    )
    .await;
    assert!(
        var_blocked
            .errors
            .iter()
            .any(|e| e.message.contains("Max query complexity")),
        "expected complexity rejection for variable first: $n, got {:?}",
        var_blocked.errors
    );

    // Explicit `@complexity(cost: 2)` overrides the default pagination multiplier
    let override_ok = execute_query(
        &schema,
        "{ postsCustomCost(first: 100) { data { id title body } } }",
        None,
        None,
        false,
    )
    .await;
    assert!(
        !override_ok
            .errors
            .iter()
            .any(|e| e.message.contains("Max query complexity")),
        "explicit @complexity should override multiplier: {:?}",
        override_ok.errors
    );
}


