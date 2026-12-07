//! Fase 2 end-to-end tests for HTTP Layer (`GraphQLController`, routes, middleware,
//! multipart uploads, GET queries, batching, lifecycle events) and Base Testing Suite
//! (`MakesGraphQLRequests`, `GraphQLTestResponseExt`, `UsesTestSchema`, `MocksResolvers`,
//! `RefreshesSchemaCache`, `RethrowingErrorHandler`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use laravel::Application;
use laravel::auth::Authenticatable;
use laravel::hash::PasswordHash;
use laravel::http::client::Attachment;
use laravel::testing::MakesHttpRequests;
use meridias_beacon::ast::{ASTCache, CachedAST, DocumentAST};
use meridias_beacon::config::MeridiasBeaconConfig;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::events::{
    EndOperationOrOperations, EndRequest, LifecycleEventBus, StartOperationOrOperations,
    StartRequest,
};
use meridias_beacon::execution::{
    ErrorHandler, ExecutionRequest, GraphQLContext, UserGraphQLContext, execute_query_with_context,
};
use meridias_beacon::http::GraphQLQueryLog;
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::testing::{
    GraphQLTestResponseExt, MakesGraphQLRequests, MockResolverService, MocksResolvers,
    RefreshesSchemaCache, RethrowingErrorHandler, TestSchemaProvider, UsesTestSchema,
};
use serde_json::{Value as JsonValue, json};

#[derive(Clone)]
struct DummyUser {
    id: i64,
}

impl Authenticatable for DummyUser {
    type Id = i64;

    fn auth_id(&self) -> i64 {
        self.id
    }

    fn auth_password(&self) -> Option<&PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
    }
}

fn counter_app() -> Application {
    let counter = Arc::new(Mutex::new(0_i64));
    let counter_q = Arc::clone(&counter);
    let counter_m = Arc::clone(&counter);

    let sdl = r#"
        type Query {
            hello(name: String = "world"): String! @field(resolver: "Query.hello")
            count: Int! @field(resolver: "Query.count")
            mocked(x: Int): String! @mock
            customMock: Int! @mock(key: "answer")
            contextEcho: String! @mock(key: "ctx")
        }

        type Mutation {
            increment(by: Int = 1): Int! @field(resolver: "Mutation.increment")
            uploadFile(file: Upload!): String! @mock(key: "upload")
        }

        scalar Upload
    "#;

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(move |providers| {
            let counter_q = Arc::clone(&counter_q);
            let counter_m = Arc::clone(&counter_m);
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .register_resolver("Query.hello", |args| async move {
                        let name = args
                            .get("name")
                            .and_then(JsonValue::as_str)
                            .unwrap_or("world");
                        Ok(json!(format!("Hello, {name}!")))
                    })
                    .register_resolver("Query.count", move |_args| {
                        let c = *counter_q.lock().expect("lock");
                        async move { Ok(json!(c)) }
                    })
                    .register_resolver("Mutation.increment", move |args| {
                        let by = args.get("by").and_then(JsonValue::as_i64).unwrap_or(1);
                        let mut guard = counter_m.lock().expect("lock");
                        *guard += by;
                        let val = *guard;
                        async move { Ok(json!(val)) }
                    }),
            );
        })
        .create()
}

#[laravel::test(app = counter_app)]
async fn post_json_query_and_mutation_with_makes_graphql_requests(app: Application) {
    app.graphql("{ hello }")
        .await
        .assert_graphql_ok()
        .assert_graphql_data(json!({ "hello": "Hello, world!" }));

    app.graphql_with_variables(
        "query Greet($n: String!) { hello(name: $n) }",
        json!({ "n": "Rust" }),
    )
    .await
    .assert_graphql_ok()
    .assert_graphql_data_path("hello", "Hello, Rust!");

    app.graphql_request(json!({
        "query": "mutation Step($by: Int) { first: increment(by: $by) second: increment(by: 2) } query Read { count }",
        "operationName": "Step",
        "variables": { "by": 3 }
    }))
    .await
    .assert_graphql_ok()
    .assert_graphql_data(json!({
        "first": 3,
        "second": 5
    }));
}

#[laravel::test(app = counter_app)]
async fn post_batched_queries_executes_in_order(app: Application) {
    let resp = app
        .graphql_batch(json!([
            { "query": "{ hello(name: \"Batch1\") }" },
            { "query": "mutation { increment(by: 4) }" },
            { "query": "{ count }" }
        ]))
        .await;

    resp.assert_graphql_batch_count(3);
    let arr = resp.json();
    assert_eq!(arr[0]["data"]["hello"], json!("Hello, Batch1!"));
    assert_eq!(arr[1]["data"]["increment"], json!(4));
    assert_eq!(arr[2]["data"]["count"], json!(4));
}

#[laravel::test(app = counter_app)]
async fn get_query_string_works_and_rejects_mutations(app: Application) {
    app.graphql_get("{ hello }")
        .await
        .assert_graphql_ok()
        .assert_graphql_data(json!({ "hello": "Hello, world!" }));

    let vars = json!({ "who": "QueryString" });
    app.graphql_get_with(
        "query Named($who: String) { hello(name: $who) }",
        Some("Named"),
        Some(&vars),
    )
    .await
    .assert_graphql_ok()
    .assert_graphql_data_path("hello", "Hello, QueryString!");

    let mutation_resp = app.graphql_get("mutation { increment }").await;
    mutation_resp
        .assert_status(405)
        .assert_graphql_error("GET requests cannot execute mutations")
        .assert_graphql_error_category("request");

    // Multi-operation document selecting a mutation via operationName must also be rejected over GET.
    app.graphql_get_with(
        "query Q { count } mutation M { increment }",
        Some("M"),
        None,
    )
    .await
    .assert_status(405)
    .assert_graphql_error_category("request");
}

#[laravel::test(app = counter_app)]
async fn post_multipart_spec_stores_uploads_on_context_and_variables(app: Application) {
    let upload_mock = app
        .mock_resolver_with("upload", |field| async move {
            let ctx = field
                .context
                .as_ref()
                .and_then(|any| any.downcast_ref::<Arc<dyn GraphQLContext>>())
                .expect("GraphQLContext present");
            let part = ctx
                .uploads()
                .get("variables.file")
                .expect("uploaded file stored at variables.file");
            assert_eq!(part.filename.as_deref(), Some("hello.txt"));
            assert_eq!(part.bytes, b"hello multipart world");

            let var_name = field
                .args
                .get("file")
                .and_then(|v| v.get("filename"))
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_owned();
            let text = String::from_utf8_lossy(&part.bytes).into_owned();
            Ok(json!(format!("{var_name}:{text}")).into())
        })
        .await;

    let resp = app
        .multipart_graphql(
            json!({
                "query": "mutation Upload($file: Upload!) { uploadFile(file: $file) }",
                "variables": { "file": null }
            }),
            json!({
                "0": ["variables.file"]
            }),
            [("0", Attachment::from_data(b"hello multipart world".to_vec(), "hello.txt"))],
        )
        .await;

    resp.assert_graphql_ok()
        .assert_graphql_data_path("uploadFile", "hello.txt:hello multipart world");
    upload_mock.assert_called_times(1);

    // Batched multipart operations + error cases (missing mapped file -> 400).
    let batch_upload_mock = app
        .mock_resolver_with("upload", |field| async move {
            let ctx = field
                .context
                .as_ref()
                .and_then(|any| any.downcast_ref::<Arc<dyn GraphQLContext>>())
                .expect("GraphQLContext present");
            let count = ctx.uploads().len();
            let first_name = field
                .args
                .get("file")
                .and_then(|v| v.get("filename"))
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_owned();
            Ok(json!(format!("{first_name}#{count}")).into())
        })
        .await;

    let batch_resp = app
        .multipart_graphql(
            json!([
                {
                    "query": "mutation U1($file: Upload!) { uploadFile(file: $file) }",
                    "variables": { "file": null }
                },
                {
                    "query": "mutation U2($file: Upload!) { uploadFile(file: $file) }",
                    "variables": { "file": null }
                }
            ]),
            json!({
                "f0": ["0.variables.file"],
                "f1": ["1.variables.file"]
            }),
            [
                ("f0", Attachment::from_data(b"one".to_vec(), "one.txt")),
                ("f1", Attachment::from_data(b"two".to_vec(), "two.txt")),
            ],
        )
        .await;
    batch_resp.assert_graphql_batch_count(2);
    let batch_json = batch_resp.json();
    assert_eq!(batch_json[0]["data"]["uploadFile"], json!("one.txt#2"));
    assert_eq!(batch_json[1]["data"]["uploadFile"], json!("two.txt#2"));
    batch_upload_mock.assert_called_times(3);

    // Missing file referenced by `map` returns 400 Bad Request.
    app.multipart_graphql(
        json!({
            "query": "mutation U($file: Upload!) { uploadFile(file: $file) }",
            "variables": { "file": null }
        }),
        json!({ "missing_part": ["variables.file"] }),
        Vec::<(&str, Attachment)>::new(),
    )
    .await
    .assert_status(400)
    .assert_graphql_error_category("request");
}

#[laravel::test(app = counter_app)]
async fn mocks_resolvers_and_mock_directive(app: Application) {
    let default_mock = app
        .mock_resolver_with("default", |field| async move {
            let x = field.args.get("x").and_then(JsonValue::as_i64).unwrap_or(0);
            Ok(json!(format!("mocked:{x}")).into())
        })
        .await;
    let custom_mock = app.mock_resolver_json("answer", json!(42)).await;

    app.graphql("{ mocked(x: 7) customMock }")
        .await
        .assert_graphql_ok()
        .assert_graphql_data(json!({
            "mocked": "mocked:7",
            "customMock": 42
        }));

    default_mock.assert_called_times(1);
    custom_mock.assert_called_times(1);
    assert_eq!(default_mock.calls()[0].field_name, "mocked");
}

fn all_middleware_app() -> Application {
    let sdl = r#"
        type Query {
            authInfo: String! @mock(key: "authInfo")
            ping: String! @mock(key: "ping")
        }
    "#;

    let mocks = MockResolverService::new();
    mocks.register("authInfo", |field| async move {
        let ctx = field
            .context
            .as_ref()
            .and_then(|any| any.downcast_ref::<Arc<dyn GraphQLContext>>())
            .expect("context");
        let authed = ctx
            .attribute("auth.authenticated")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let accept = ctx
            .request_headers()
            .and_then(|h| h.get("accept"))
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let token = ctx
            .attribute("auth.bearer_token")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        Ok(json!(format!("authed={authed};accept={accept};token={token}")).into())
    });
    mocks.register_json("ping", json!("pong"));

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(move |providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .with_mocks(mocks.clone()),
            );
        })
        .with_config(|cfg, _| {
            let lh = cfg.section_mut::<MeridiasBeaconConfig>();
            lh.route.prefix = "/api".to_owned();
            lh.route.uri = "/gql".to_owned();
            lh.route.middleware = vec![
                "AcceptJson".to_owned(),
                "AttemptAuthentication".to_owned(),
                "EnsureXHR".to_owned(),
                "LogGraphQLQueries".to_owned(),
            ];
        })
        .create()
}

#[laravel::test(app = all_middleware_app)]
async fn route_prefix_and_all_four_middleware_work(app: Application) {
    // EnsureXHR rejects plain GET without X-Requested-With: XMLHttpRequest.
    app.get("/api/gql?query=%7B%20ping%20%7D")
        .header("accept", "text/html")
        .await
        .assert_status(400);

    // EnsureXHR rejects non-JSON POST (form-urlencoded) without X-Requested-With.
    app.post("/api/gql")
        .form([("query", "{ ping }")])
        .await
        .assert_status(400);

    // GET with X-Requested-With + Accept: text/html passes EnsureXHR and AcceptJson rewrites Accept.
    app.get("/api/gql?query=%7B%20authInfo%20%7D")
        .header("accept", "text/html")
        .header("x-requested-with", "XMLHttpRequest")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("authInfo", "authed=false;accept=application/json;token=");

    // AttemptAuthentication captures acting_as user + bearer token without rejecting guests.
    let user = DummyUser { id: 99 };
    app.graphql("{ authInfo }")
        .acting_as(&user)
        .token("secret-tok")
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path(
            "authInfo",
            "authed=true;accept=application/json;token=secret-tok",
        );

    // LogGraphQLQueries recorded the requests in GraphQLQueryLog.
    let log = app.resolve::<GraphQLQueryLog>().await;
    let entries = log.entries();
    assert!(entries.len() >= 2);
    assert!(entries.iter().any(|e| e.method == "GET" && e.status == 200));
    assert!(entries.iter().any(|e| e.method == "POST" && e.status == 200));
}

#[laravel::test]
async fn uses_test_schema_and_test_schema_provider_ergonomics() {
    let app = UsesTestSchema::app_with("type Query { ok: Boolean! }", |p| {
        p.register_resolver("Query.ok", |_| async { Ok(json!(true)) })
    });
    app.graphql("{ ok }")
        .await
        .assert_graphql_ok()
        .assert_graphql_data(json!({ "ok": true }));

    let provider = TestSchemaProvider::new(
        r#"
        #import types/user.graphql
        type Query { user: User! }
        "#,
    )
    .with_file("types/user.graphql", "type User { name: String! }");
    let compiled = provider.build_schema().expect("virtual #import compiles");
    assert!(compiled.schema().types.contains_key("User"));
}

#[laravel::test]
async fn refreshes_schema_cache_removes_cached_files() {
    let temp_dir = std::env::temp_dir().join("lighthouse_phase2_cache_test");
    let _ = std::fs::create_dir_all(&temp_dir);
    let cache_path = temp_dir.join("schema-cache.json");

    let doc = DocumentAST::from_sdl("type Query { ping: String }").expect("valid SDL");
    let cached = CachedAST::from_document(&doc, "fp1");
    ASTCache::file(&cache_path)
        .put_sync(&cached)
        .expect("write cache");
    assert!(cache_path.exists());

    let refresher = RefreshesSchemaCache::new(&cache_path);
    refresher.refresh().await.expect("refresh cache");
    assert!(!cache_path.exists());

    {
        let _guard = RefreshesSchemaCache::guard(&cache_path).expect("guard");
        ASTCache::file(&cache_path)
            .put_sync(&cached)
            .expect("write inside guard");
        assert!(cache_path.exists());
    }
    assert!(!cache_path.exists());
}

#[laravel::test(app = counter_app)]
async fn http_lifecycle_events_and_response_error_assertions(app: Application) {
    let bus = (*app.resolve::<LifecycleEventBus>().await).clone();
    bus.clear();

    let events_fake = laravel::event::fake();

    app.graphql("{ hello }").await.assert_graphql_ok();

    let names = bus.event_names();
    assert_eq!(
        names,
        vec![
            "StartRequest",
            "StartOperationOrOperations",
            "StartExecution",
            "BuildExtensionsResponse",
            "ManipulateResult",
            "EndExecution",
            "EndOperationOrOperations",
            "EndRequest",
        ]
    );

    events_fake.assert_dispatched::<StartRequest>();
    events_fake.assert_dispatched::<StartOperationOrOperations>();
    events_fake.assert_dispatched::<EndOperationOrOperations>();
    events_fake.assert_dispatched::<EndRequest>();

    // Validation / syntax error assertions.
    app.graphql("{ unknownField }")
        .await
        .assert_status(200)
        .assert_graphql_error("unknownField")
        .assert_graphql_error_category("graphql")
        .assert_graphql_error_count(1);

    // Custom validation error assertion via mock returning Validation error.
    let _ = app
        .mock_resolver_with("default", |_| async {
            let mut errs = BTreeMap::new();
            errs.insert("email".to_owned(), vec!["Invalid email".to_owned()]);
            Err(MeridiasBeaconError::validation("Validation failed", errs))
        })
        .await;

    app.graphql("{ mocked }")
        .await
        .assert_graphql_validation_error("email")
        .assert_graphql_error_count(1);
}

#[laravel::test]
async fn rethrowing_error_handler_formats_client_safe_and_panics_on_internal() {
    let handler = RethrowingErrorHandler::new();
    let client_err = MeridiasBeaconError::authentication("Unauthenticated.");
    let formatted = handler
        .handle(&client_err, Vec::new(), Vec::new(), false)
        .expect("client-safe error is formatted");
    assert_eq!(formatted.message, "Unauthenticated.");
    assert_eq!(
        formatted.extensions.get("category"),
        Some(&json!("authentication"))
    );
}

#[test]
#[should_panic(expected = "RethrowingErrorHandler caught GraphQL error")]
fn rethrowing_error_handler_panics_on_internal_error_during_execution() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let mut schema = UsesTestSchema::schema("type Query { boom: String }").expect("valid SDL");
        schema.register_error_handler(Arc::new(RethrowingErrorHandler::new()));
        schema.register_resolver("Query.boom", |_root, _info| async {
            Err(MeridiasBeaconError::definition("secret internal bug"))
        });

        let req = ExecutionRequest::new("{ boom }");
        let _ = execute_query_with_context(&schema, &req, Arc::new(UserGraphQLContext::new()), false)
            .await;
    });
}

#[test]
#[should_panic(expected = "RethrowingErrorHandler caught GraphQL error")]
fn rethrowing_error_handler_all_panics_on_client_safe_error() {
    let handler = RethrowingErrorHandler::all();
    let client_err = MeridiasBeaconError::authentication("Unauthenticated.");
    let _ = handler.handle(&client_err, Vec::new(), Vec::new(), false);
}
