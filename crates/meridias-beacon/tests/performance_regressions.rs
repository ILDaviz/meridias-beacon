//! Performance & correctness regression tests:
//! - Per-request auth guard memoization & zero redundant auth calls on scalar fields
//! - `@paginate` `COUNT(*)` elision & metadata exactness across fragments, aliases,
//!   `@skip`/`@include` variables, `first: 0`, and past-end pages
//! - Multi-operation cached document validation safety
//! - Bounded `GraphQLQueryLog` and `DefaultSubscriptionExceptionHandler` ring buffers

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use meridias_beacon::auth::{AuthGuard, AuthenticatedUser};
use meridias_beacon::config::{QueryCacheConfig, SecurityConfig};
use meridias_beacon::error::Result;
use meridias_beacon::execution::{
    ContextRequest, ExecutionRequest, GraphQLContext, GraphQLObject, HttpGraphQLContext,
    ResolvedValue, UserGraphQLContext, execute_query_with_context,
};
use meridias_beacon::http::{GraphQLQueryLog, LoggedGraphQLQuery};
use meridias_beacon::schema::{InMemorySchemaSourceProvider, SchemaBuilder};
use serde_json::json;

#[derive(Debug, Clone)]
struct TestUser {
    id: String,
    name: String,
}

impl GraphQLObject for TestUser {
    fn type_name(&self) -> &'static str {
        "User"
    }

    fn resolve_field(&self, field_name: &str) -> Result<Option<ResolvedValue>> {
        match field_name {
            "id" => Ok(Some(ResolvedValue::from(self.id.clone()))),
            "name" => Ok(Some(ResolvedValue::from(self.name.clone()))),
            _ => Ok(None),
        }
    }

    fn as_any(&self) -> &(dyn std::any::Any + 'static) {
        self
    }
}

fn build_schema(sdl: &str) -> meridias_beacon::execution::ExecutableSchema {
    SchemaBuilder::new(Arc::new(InMemorySchemaSourceProvider::new(
        "schema.graphql",
        sdl,
    )))
    .build_sync()
    .expect("compile schema")
}

#[derive(Debug)]
struct CountingTokenGuard {
    name: &'static str,
    prefix: &'static str,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl AuthGuard for CountingTokenGuard {
    fn name(&self) -> &str {
        self.name
    }

    async fn authenticate(&self, ctx: &dyn GraphQLContext) -> Result<Option<AuthenticatedUser>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let Some(token) = ctx
            .request_headers()
            .and_then(|h| h.get(http::header::AUTHORIZATION))
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
        else {
            return Ok(None);
        };
        let Some(uid) = token.strip_prefix(self.prefix) else {
            return Ok(None);
        };
        Ok(Some(AuthenticatedUser::from_object(
            uid,
            self.name,
            TestUser {
                id: uid.to_owned(),
                name: format!("User {uid}"),
            },
        )))
    }
}

fn ctx_with_bearer(token: Option<&str>) -> Arc<dyn GraphQLContext> {
    let mut headers = http::HeaderMap::new();
    if let Some(tok) = token {
        headers.insert(
            http::header::AUTHORIZATION,
            http::HeaderValue::from_str(&format!("Bearer {tok}")).expect("valid header"),
        );
    }
    Arc::new(HttpGraphQLContext::from_request(ContextRequest {
        headers,
        method: "POST".to_owned(),
        uri: "/graphql".to_owned(),
        ..Default::default()
    }))
}

#[tokio::test]
async fn auth_guard_not_called_on_scalars_memoized_per_request_and_isolated_across_requests() {
    let api_calls = Arc::new(AtomicUsize::new(0));
    let admin_calls = Arc::new(AtomicUsize::new(0));

    let sdl = r#"
        type Item {
            id: ID!
            title: String!
            score: Int!
        }
        type User {
            id: ID!
            name: String!
        }
        type Query {
            publicItems: [Item!]!
            me: User @auth(guard: "api")
            guardedItems: [Item!]! @guard(with: ["api"])
            adminSecret: String! @guard(with: ["admin"])
        }
    "#;

    let mut schema = build_schema(sdl);

    schema.register_guard(Arc::new(CountingTokenGuard {
        name: "api",
        prefix: "api-",
        calls: Arc::clone(&api_calls),
    }));
    schema.register_guard(Arc::new(CountingTokenGuard {
        name: "admin",
        prefix: "admin-",
        calls: Arc::clone(&admin_calls),
    }));
    schema.set_default_guards(vec!["api".to_owned()]);

    let make_items = || {
        let items: Vec<ResolvedValue> = (1..=25_i64)
            .map(|i| {
                ResolvedValue::from_json(json!({
                    "id": i,
                    "title": format!("Item {i}"),
                    "score": i * 10
                }))
            })
            .collect();
        ResolvedValue::List(items)
    };

    schema.register_resolver("Query.publicItems", move |_, _| {
        let out = make_items();
        async move { Ok(out) }
    });
    schema.register_resolver("Query.guardedItems", move |_, _| {
        let out = make_items();
        async move { Ok(out) }
    });
    schema.register_resolver("Query.adminSecret", |_, _| async {
        Ok(ResolvedValue::from_json(json!("top-secret")))
    });

    // 1. Unguarded query with 25 objects * 3 scalar fields = 75 scalar fields must invoke 0 guards.
    let resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("{ publicItems { id title score } }"),
        ctx_with_bearer(Some("api-42")),
        true,
    )
    .await;
    assert!(resp.errors.is_empty(), "errors: {:?}", resp.errors);
    assert_eq!(api_calls.load(Ordering::SeqCst), 0);
    assert_eq!(admin_calls.load(Ordering::SeqCst), 0);

    // 2. Guarded query combining `@auth` + `@guard(with: ["api"])` + 75 scalar fields invokes "api" ONCE.
    let resp_u1 = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("{ me { id name } guardedItems { id title score } }"),
        ctx_with_bearer(Some("api-1")),
        true,
    )
    .await;
    assert!(resp_u1.errors.is_empty(), "errors: {:?}", resp_u1.errors);
    assert_eq!(resp_u1.data.as_ref().unwrap()["me"]["id"], json!("1"));
    assert_eq!(
        resp_u1.data.as_ref().unwrap()["guardedItems"]
            .as_array()
            .unwrap()
            .len(),
        25
    );
    assert_eq!(
        api_calls.load(Ordering::SeqCst),
        1,
        "guard must be memoized per request and never re-run on scalar fields"
    );

    // 3. Separate request with different user must NOT leak prior user from RequestAuthCache.
    let resp_u2 = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("{ me { id name } guardedItems { id } }"),
        ctx_with_bearer(Some("api-2")),
        true,
    )
    .await;
    assert!(resp_u2.errors.is_empty(), "errors: {:?}", resp_u2.errors);
    assert_eq!(resp_u2.data.as_ref().unwrap()["me"]["id"], json!("2"));
    assert_eq!(api_calls.load(Ordering::SeqCst), 2);

    // 4. Unauthenticated guest must still be rejected by @guard.
    let resp_guest = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("{ guardedItems { id } }"),
        ctx_with_bearer(None),
        true,
    )
    .await;
    assert!(!resp_guest.errors.is_empty(), "guest must fail @guard");
    assert_eq!(api_calls.load(Ordering::SeqCst), 3);

    // 5. Distinct guards in the same request ("api" vs "admin") must NOT share cache entries.
    api_calls.store(0, Ordering::SeqCst);
    admin_calls.store(0, Ordering::SeqCst);
    let resp_cross = execute_query_with_context(
        &schema,
        &ExecutionRequest::new("{ me { id } adminSecret }"),
        ctx_with_bearer(Some("api-7")),
        true,
    )
    .await;
    assert_eq!(api_calls.load(Ordering::SeqCst), 1);
    assert_eq!(admin_calls.load(Ordering::SeqCst), 1);
    assert!(
        !resp_cross.errors.is_empty(),
        "api token must not satisfy admin guard"
    );
}

#[tokio::test]
async fn multi_operation_cached_document_validates_every_operation() {
    let sdl = r#"
        type Node {
            id: ID!
            child: Node
        }
        type Query {
            ping: String!
            root: Node
        }
    "#;

    let mut schema = build_schema(sdl);
    schema.set_query_cache(meridias_beacon::cache::QueryCache::new(QueryCacheConfig {
        enable: true,
        store: None,
        ttl: Some(60),
        max_documents: 32,
        max_entries: 32,
    }));
    schema.set_security(SecurityConfig {
        max_query_depth: 2,
        max_query_complexity: 50,
        ..Default::default()
    });
    schema.register_resolver("Query.ping", |_, _| async {
        Ok(ResolvedValue::from_json(json!("pong")))
    });

    let multi_doc = r#"
        query SafeOp { ping }
        query TooDeepOp { root { child { child { id } } } }
    "#;

    // First call caches the parsed document after executing SafeOp.
    let ok_resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(multi_doc).with_operation_name("SafeOp"),
        Arc::new(UserGraphQLContext::new()),
        true,
    )
    .await;
    assert!(ok_resp.errors.is_empty(), "SafeOp should succeed");

    // Second call hits the document cache for TooDeepOp and MUST still enforce MaxQueryDepthRule!
    let deep_resp = execute_query_with_context(
        &schema,
        &ExecutionRequest::new(multi_doc).with_operation_name("TooDeepOp"),
        Arc::new(UserGraphQLContext::new()),
        true,
    )
    .await;
    assert!(
        !deep_resp.errors.is_empty(),
        "TooDeepOp on cached multi-op doc must still be rejected by MaxQueryDepthRule"
    );
    assert!(
        deep_resp.errors[0].message.contains("depth"),
        "expected depth error, got: {}",
        deep_resp.errors[0].message
    );
}

#[test]
fn bounded_graphql_query_log_evicts_oldest_entries() {
    let log = GraphQLQueryLog::new();
    for i in 0..2_500_u64 {
        log.push(LoggedGraphQLQuery {
            method: "POST".to_owned(),
            uri: format!("/graphql?i={i}"),
            status: 200,
            duration_ms: i,
        });
    }
    let entries = log.entries();
    assert_eq!(entries.len(), 1024);
    assert_eq!(entries.first().unwrap().duration_ms, 2_500 - 1024);
    assert_eq!(entries.last().unwrap().duration_ms, 2_499);
}

#[cfg(feature = "subscriptions")]
#[test]
fn bounded_subscription_exception_handler_evicts_oldest_errors() {
    use meridias_beacon::error::MeridiasBeaconError;
    use meridias_beacon::subscriptions::{
        DefaultSubscriptionExceptionHandler, SubscriptionExceptionHandler,
    };

    let handler = DefaultSubscriptionExceptionHandler::new();
    for i in 0..2_500_usize {
        handler.handle_auth_error(
            &format!("ch-{i}"),
            &MeridiasBeaconError::authorization(format!("err-{i}")),
        );
    }
    let recorded = handler.recorded_errors();
    assert_eq!(recorded.len(), 1024);
    assert!(recorded.first().unwrap().contains("ch-1476"));
    assert!(recorded.last().unwrap().contains("ch-2499"));
}

#[cfg(feature = "database")]
mod database_perf_regressions {
    use super::*;
    use serde_json::{Map as JsonMap, Value as JsonValue};
    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::model;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};

    #[meridias_beacon::model]
    #[model(table = "perf_articles")]
    pub struct PerfArticle {
        pub id: i64,
        pub title: String,
        pub published: bool,
    }

    async fn setup_app() -> (Application, std::path::PathBuf) {
        let db_path = std::env::temp_dir().join(format!(
            "beacon_perf_reg_{}_{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&db_path);
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            db_path.to_string_lossy().replace('\\', "/")
        );

        let sdl = r#"
            type PerfArticle @model(class: "PerfArticle") {
                id: ID!
                title: String!
                published: Boolean!
            }
            type Query {
                articles(published: Boolean @eq): [PerfArticle!]!
                    @paginate(model: "PerfArticle", type: PAGINATOR, defaultCount: 10, maxCount: 50)
                articlesSimple(published: Boolean @eq): [PerfArticle!]!
                    @paginate(model: "PerfArticle", type: SIMPLE, defaultCount: 10, maxCount: 50)
                articlesConn(published: Boolean @eq): [PerfArticle!]!
                    @paginate(model: "PerfArticle", type: CONNECTION, defaultCount: 10, maxCount: 50)
                cachedCount: Int! @cache(maxAge: 60)
            }
            type Mutation {
                createArticle(title: String!, published: Boolean!): PerfArticle!
                    @create(model: "PerfArticle")
                    @clearCache(type: "Query", field: "cachedCount")
            }
        "#;

        let counter = Arc::new(AtomicUsize::new(0));
        let counter_ref = Arc::clone(&counter);

        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([("DB_CONNECTION", "sqlite"), ("DATABASE_URL", &db_url)])
            .with_providers(move |providers| {
                let c = Arc::clone(&counter_ref);
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .with_query_cache(meridias_beacon::cache::QueryCache::new(
                            QueryCacheConfig {
                                enable: true,
                                store: None,
                                ttl: Some(60),
                                max_documents: 128,
                                max_entries: 128,
                            },
                        ))
                        .register_model::<PerfArticle>()
                        .register_resolver("Query.cachedCount", move |_| {
                            let v = c.fetch_add(1, Ordering::SeqCst) + 1;
                            async move { Ok(json!(v)) }
                        }),
                );
            })
            .create();

        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite conn");
        conn.schema()
            .create("perf_articles", |t| {
                t.id();
                t.string("title");
                t.boolean("published");
            })
            .await
            .expect("create perf_articles");

        for i in 1..=25_i64 {
            app.graphql(format!(
                r#"mutation {{ createArticle(title: "Article {i}", published: true) {{ id }} }}"#
            ))
            .await
            .assert_graphql_ok();
        }

        (app, db_path)
    }

    #[tokio::test]
    async fn pagination_metadata_accuracy_across_no_count_and_count_paths() {
        let (app, db_path) = setup_app().await;

        // 1. PAGINATOR partial metadata (no total / lastPage) on page 1, page 3 (last), and page 99 (past end)
        let p1 = app
            .graphql(
                "{ articles(first: 10, page: 1) { data { id } paginatorInfo { count currentPage firstItem lastItem perPage hasMorePages } } }",
            )
            .await
            .assert_graphql_ok()
            .json();
        let pi1 = &p1["data"]["articles"]["paginatorInfo"];
        assert_eq!(pi1["count"], json!(10));
        assert_eq!(pi1["currentPage"], json!(1));
        assert_eq!(pi1["firstItem"], json!(1));
        assert_eq!(pi1["lastItem"], json!(10));
        assert_eq!(pi1["perPage"], json!(10));
        assert_eq!(pi1["hasMorePages"], json!(true));

        let p3 = app
            .graphql(
                "{ articles(first: 10, page: 3) { data { id } paginatorInfo { count currentPage firstItem lastItem perPage hasMorePages } } }",
            )
            .await
            .assert_graphql_ok()
            .json();
        let pi3 = &p3["data"]["articles"]["paginatorInfo"];
        assert_eq!(pi3["count"], json!(5));
        assert_eq!(pi3["currentPage"], json!(3));
        assert_eq!(pi3["firstItem"], json!(21));
        assert_eq!(pi3["lastItem"], json!(25));
        assert_eq!(pi3["hasMorePages"], json!(false));

        let p99 = app
            .graphql(
                "{ articles(first: 10, page: 99) { data { id } paginatorInfo { count currentPage firstItem lastItem perPage hasMorePages } } }",
            )
            .await
            .assert_graphql_ok()
            .json();
        let pi99 = &p99["data"]["articles"]["paginatorInfo"];
        assert_eq!(pi99["count"], json!(0));
        assert_eq!(pi99["currentPage"], json!(99));
        assert_eq!(pi99["firstItem"], JsonValue::Null);
        assert_eq!(pi99["lastItem"], JsonValue::Null);
        assert_eq!(pi99["hasMorePages"], json!(false));

        // 2. PAGINATOR with explicit total & lastPage via alias and named fragment
        let frag_total = app
            .graphql(
                r#"
                fragment TotalInfo on PaginatorInfo { tot: total lp: lastPage hasMorePages }
                query {
                    articles(first: 10, page: 1) {
                        data { id }
                        info: paginatorInfo { ...TotalInfo }
                    }
                }
                "#,
            )
            .await
            .assert_graphql_ok()
            .json();
        assert_eq!(frag_total["data"]["articles"]["info"]["tot"], json!(25));
        assert_eq!(frag_total["data"]["articles"]["info"]["lp"], json!(3));
        assert_eq!(
            frag_total["data"]["articles"]["info"]["hasMorePages"],
            json!(true)
        );

        // 3. @include / @skip with variables toggling total
        let mut vars_true = JsonMap::new();
        vars_true.insert("wantTotal".to_owned(), json!(true));
        let with_tot = app
            .graphql_with_variables(
                "query($wantTotal: Boolean!) { articles(first: 10, page: 1) { data { id } paginatorInfo @include(if: $wantTotal) { total hasMorePages } } }",
                vars_true,
            )
            .await
            .assert_graphql_ok()
            .json();
        assert_eq!(with_tot["data"]["articles"]["paginatorInfo"]["total"], json!(25));

        let mut vars_false = JsonMap::new();
        vars_false.insert("wantTotal".to_owned(), json!(false));
        let without_tot = app
            .graphql_with_variables(
                "query($wantTotal: Boolean!) { articles(first: 10, page: 1) { data { id } paginatorInfo @include(if: $wantTotal) { total hasMorePages } } }",
                vars_false,
            )
            .await
            .assert_graphql_ok()
            .json();
        assert!(without_tot["data"]["articles"]["paginatorInfo"].is_null());
        assert_eq!(without_tot["data"]["articles"]["data"].as_array().unwrap().len(), 10);

        // 4. first: 0 with and without total
        let f0_no_tot = app
            .graphql("{ articles(first: 0) { data { id } paginatorInfo { count hasMorePages } } }")
            .await
            .assert_graphql_ok()
            .json();
        assert_eq!(f0_no_tot["data"]["articles"]["data"].as_array().unwrap().len(), 0);
        assert_eq!(f0_no_tot["data"]["articles"]["paginatorInfo"]["count"], json!(0));
        assert_eq!(
            f0_no_tot["data"]["articles"]["paginatorInfo"]["hasMorePages"],
            json!(false)
        );

        let f0_tot = app
            .graphql("{ articles(first: 0) { data { id } paginatorInfo { count total } } }")
            .await
            .assert_graphql_ok()
            .json();
        assert_eq!(f0_tot["data"]["articles"]["paginatorInfo"]["total"], json!(25));

        // 5. CONNECTION without total vs with total
        let conn_no_tot = app
            .graphql("{ articlesConn(first: 10) { edges { cursor node { id } } pageInfo { hasNextPage hasPreviousPage count } } }")
            .await
            .assert_graphql_ok()
            .json();
        assert_eq!(conn_no_tot["data"]["articlesConn"]["pageInfo"]["hasNextPage"], json!(true));
        assert_eq!(conn_no_tot["data"]["articlesConn"]["pageInfo"]["hasPreviousPage"], json!(false));
        assert_eq!(conn_no_tot["data"]["articlesConn"]["pageInfo"]["count"], json!(10));

        let conn_tot = app
            .graphql("{ articlesConn(first: 10) { pageInfo { total hasNextPage } } }")
            .await
            .assert_graphql_ok()
            .json();
        assert_eq!(conn_tot["data"]["articlesConn"]["pageInfo"]["total"], json!(25));
        assert_eq!(conn_tot["data"]["articlesConn"]["pageInfo"]["hasNextPage"], json!(true));

        // 6. Cache coherence: query -> cached hit -> mutation with @clearCache -> fresh value
        let c1 = app.graphql("{ cachedCount }").await.assert_graphql_ok().json();
        let c2 = app.graphql("{ cachedCount }").await.assert_graphql_ok().json();
        assert_eq!(c1["data"]["cachedCount"], c2["data"]["cachedCount"]);

        app.graphql(r#"mutation { createArticle(title: "New", published: true) { id } }"#)
            .await
            .assert_graphql_ok();

        let c3 = app.graphql("{ cachedCount }").await.assert_graphql_ok().json();
        assert_ne!(
            c2["data"]["cachedCount"], c3["data"]["cachedCount"],
            "@clearCache on mutation must invalidate cached field"
        );

        drop(app);
        let _ = std::fs::remove_file(&db_path);
    }

    // -------------------------------------------------------------------------
    // Phase 2 regression tests:
    // - Track 1: @orderBy relation/aggregate SQL pushdown + in-memory row cap
    // - Track 2: PaginatedModelsLoader SQL ROW_NUMBER()/COUNT(*) OVER pushdown
    // - Track 3: Opt-in CursorMode::Keyset on Relay CONNECTION
    // -------------------------------------------------------------------------

    #[meridias_beacon::model]
    #[model(table = "p2_authors")]
    pub struct P2Author {
        pub id: i64,
        pub name: String,

        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: laravel::model::HasMany<P2Post>,
    }

    #[meridias_beacon::model]
    #[model(table = "p2_posts")]
    pub struct P2Post {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub views: i64,
        pub published: bool,

        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: laravel::model::BelongsTo<P2Author>,
    }

    async fn setup_phase2_app() -> (Application, std::path::PathBuf) {
        static DB_SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = DB_SEQ.fetch_add(1, Ordering::Relaxed);
        let db_path = std::env::temp_dir().join(format!(
            "beacon_perf_p2_{}_{}_{}.sqlite",
            std::process::id(),
            seq,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&db_path);
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            db_path.to_string_lossy().replace('\\', "/")
        );

        let sdl = r#"
            type P2Author @model(class: "P2Author") {
                id: ID!
                name: String!
                postsPag(
                    published: Boolean @eq
                    orderBy: _ @orderBy(columns: ["id", "views"])
                ): [P2Post!]! @hasMany(relation: "posts", type: PAGINATOR, defaultCount: 2, maxCount: 20)
            }

            type P2Post @model(class: "P2Post") {
                id: ID!
                author_id: Int!
                title: String!
                views: Int!
                published: Boolean!
                author: P2Author! @belongsTo
            }

            type Query {
                authors(
                    orderBy: _ @orderBy(
                        columns: ["id", "name"],
                        relations: [{ relation: "posts", columns: ["views"] }]
                    )
                ): [P2Author!]! @paginate(model: "P2Author", type: PAGINATOR, defaultCount: 10, maxCount: 50)

                allAuthors: [P2Author!]! @all(model: "P2Author")

                posts(
                    orderBy: _ @orderBy(
                        columns: ["id", "views"],
                        relations: [{ relation: "author", columns: ["name"] }]
                    )
                ): [P2Post!]! @paginate(model: "P2Post", type: PAGINATOR, defaultCount: 10, maxCount: 50)

                postsConnOffset(
                    orderBy: _ @orderBy(columns: ["id", "views"])
                ): [P2Post!]! @paginate(model: "P2Post", type: CONNECTION, defaultCount: 2, maxCount: 50)

                postsConnKeyset(
                    published: Boolean @eq
                    orderBy: _ @orderBy(columns: ["id", "views"])
                ): [P2Post!]! @paginate(model: "P2Post", type: CONNECTION, cursorMode: KEYSET, defaultCount: 2, maxCount: 50)
            }
        "#;

        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([("DB_CONNECTION", "sqlite"), ("DATABASE_URL", &db_url)])
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .register_model::<P2Author>()
                        .register_model::<P2Post>(),
                );
            })
            .create();

        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite conn");
        conn.schema()
            .create("p2_authors", |t| {
                t.id();
                t.string("name");
            })
            .await
            .expect("create p2_authors");
        conn.schema()
            .create("p2_posts", |t| {
                t.id();
                t.big_integer("author_id");
                t.string("title");
                t.big_integer("views");
                t.boolean("published");
            })
            .await
            .expect("create p2_posts");

        // Seed 4 authors: Zara (1), Alice (2), Bob (3), EmptyAuthor (4, 0 posts)
        let author_names = ["Zara", "Alice", "Bob", "EmptyAuthor"];
        for (idx, name) in author_names.iter().enumerate() {
            let id = (idx + 1) as i64;
            conn.query(laravel::db::AssertSqlSafe(
                "INSERT INTO p2_authors (id, name) VALUES (?, ?)",
            ))
            .bind(id)
            .bind(*name)
            .statement()
            .await
            .expect("insert author");
        }

        // Seed 12 posts with deliberate ties in `views` (50) and mix of published=true/false
        let posts_seed: &[(i64, i64, &str, i64, bool)] = &[
            (1, 1, "Zara P1", 10, true),
            (2, 1, "Zara P2", 50, true),
            (3, 1, "Zara P3", 30, false),
            (4, 1, "Zara P4", 80, true),
            (5, 2, "Alice P1", 50, true),
            (6, 2, "Alice P2", 20, true),
            (7, 2, "Alice P3", 90, false),
            (8, 2, "Alice P4", 40, true),
            (9, 3, "Bob P1", 50, true),
            (10, 3, "Bob P2", 100, true),
            (11, 3, "Bob P3", 5, false),
            (12, 3, "Bob P4", 70, true),
        ];
        for &(id, author_id, title, views, published) in posts_seed {
            conn.query(laravel::db::AssertSqlSafe(
                "INSERT INTO p2_posts (id, author_id, title, views, published) VALUES (?, ?, ?, ?, ?)",
            ))
            .bind(id)
            .bind(author_id)
            .bind(title)
            .bind(views)
            .bind(published)
            .statement()
            .await
            .expect("insert post");
        }

        (app, db_path)
    }

    #[tokio::test]
    async fn order_by_relation_sql_pushdown_and_in_memory_cap() {
        let (app, db_path) = setup_phase2_app().await;
        let db = app.resolve::<DatabaseManager>().await;
        let counter = meridias_beacon::orm::QueryCounter::attach(&db);

        // 1. BelongsTo column @orderBy pushed down to SQL LEFT JOIN + LIMIT (no full-table scan)
        counter.reset();
        let resp = app
            .graphql(
                r#"{
                    posts(first: 3, page: 1, orderBy: [{ order: ASC, author: { column: NAME } }, { column: ID, order: ASC }]) {
                        data { id title author { name } }
                        paginatorInfo { count hasMorePages }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .json();
        let data = resp["data"]["posts"]["data"].as_array().unwrap();
        assert_eq!(data.len(), 3);
        assert_eq!(data[0]["author"]["name"], json!("Alice"));
        assert_eq!(data[1]["author"]["name"], json!("Alice"));
        assert_eq!(data[2]["author"]["name"], json!("Alice"));
        assert_eq!(data[0]["id"], json!("5"));
        assert_eq!(resp["data"]["posts"]["paginatorInfo"]["hasMorePages"], json!(true));
        let queries = counter.queries();
        assert_eq!(
            queries.len(),
            2,
            "expected 1 pushed-down JOIN+LIMIT query + 1 batched author lookup, got {queries:?}"
        );
        assert!(
            queries[0].to_ascii_lowercase().contains("left join")
                && queries[0].to_ascii_lowercase().contains("limit"),
            "expected SQL LEFT JOIN + LIMIT pushdown, got: {}",
            queries[0]
        );

        // 2. HasMany SUM aggregate @orderBy pushed down to SQL derived subquery + LIMIT
        // Totals: Bob=225, Alice=200, Zara=170, EmptyAuthor=NULL (sorts last in DESC)
        counter.reset();
        let agg_resp = app
            .graphql(
                r#"{
                    authors(first: 4, page: 1, orderBy: [{ order: DESC, posts: { aggregate: SUM, column: VIEWS } }]) {
                        data { id name }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .json();
        let names: Vec<&str> = agg_resp["data"]["authors"]["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["Bob", "Alice", "Zara", "EmptyAuthor"]);
        assert_eq!(
            counter.count(),
            1,
            "expected single pushed-down aggregate subquery, got {:?}",
            counter.queries()
        );

        // 3. Explicit safety cap on unpushable in-memory fallback rejects oversized cohorts
        let dummy_objs: Vec<Arc<dyn GraphQLObject>> = (1..=5_i64)
            .map(|i| {
                Arc::new(TestUser {
                    id: i.to_string(),
                    name: format!("U{i}"),
                }) as Arc<dyn GraphQLObject>
            })
            .collect();
        let mut slice = dummy_objs;
        let err = meridias_beacon::order_by::OrderByHandler::sort_objects_by_relations_with_limit(
            &mut slice,
            "User",
            &[meridias_beacon::order_by::OrderByClause::RelationColumn {
                relation: "posts".to_owned(),
                column: "title".to_owned(),
                direction: meridias_beacon::order_by::SortDirection::Asc,
            }],
            &meridias_beacon::orm::ModelRegistry::new(),
            Some(3),
        )
        .await
        .expect_err("row count > max_rows must be rejected");
        assert!(
            err.to_string().contains("limit: 3"),
            "unexpected cap error: {err}"
        );

        drop(app);
        let _ = std::fs::remove_file(&db_path);
    }

    #[tokio::test]
    async fn paginated_relation_window_sql_pushdown_with_and_without_total() {
        let (app, db_path) = setup_phase2_app().await;
        let db = app.resolve::<DatabaseManager>().await;
        let counter = meridias_beacon::orm::QueryCounter::attach(&db);

        // 1. Page 1 WITHOUT total: 2 SQL queries total (authors + ROW_NUMBER() window without COUNT(*) OVER)
        counter.reset();
        let no_tot = app
            .graphql(
                r#"{
                    allAuthors {
                        id
                        name
                        postsPag(first: 2, page: 1, orderBy: [{ column: VIEWS, order: DESC }]) {
                            data { id views }
                            paginatorInfo { count hasMorePages }
                        }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .json();
        let authors = no_tot["data"]["allAuthors"].as_array().unwrap();
        assert_eq!(authors.len(), 4);
        // Zara (id=1): top 2 views are 80, 50
        let zara_views: Vec<i64> = authors[0]["postsPag"]["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["views"].as_i64().unwrap())
            .collect();
        assert_eq!(zara_views, vec![80, 50]);
        assert_eq!(authors[0]["postsPag"]["paginatorInfo"]["hasMorePages"], json!(true));
        // EmptyAuthor (id=4): 0 posts
        assert_eq!(authors[3]["postsPag"]["data"].as_array().unwrap().len(), 0);
        assert_eq!(authors[3]["postsPag"]["paginatorInfo"]["hasMorePages"], json!(false));

        let q1 = counter.queries();
        assert_eq!(q1.len(), 2, "expected 2 SQL queries, got {q1:?}");
        assert!(
            q1[1].contains("ROW_NUMBER() OVER"),
            "expected SQL window pushdown, got: {}",
            q1[1]
        );
        assert!(
            !q1[1].contains("COUNT(*) OVER"),
            "should not compute COUNT(*) OVER when total is not requested: {}",
            q1[1]
        );

        // 2. Page 1 WITH total: STILL 2 SQL queries total (ROW_NUMBER() + COUNT(*) OVER in 1 query!)
        counter.reset();
        let with_tot = app
            .graphql(
                r#"{
                    allAuthors {
                        id
                        postsPag(first: 2, page: 1, published: true, orderBy: [{ column: VIEWS, order: DESC }]) {
                            data { id views }
                            paginatorInfo { total lastPage count hasMorePages }
                        }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .json();
        let authors2 = with_tot["data"]["allAuthors"].as_array().unwrap();
        // Each of first 3 authors has 3 published posts -> total=3, lastPage=2
        assert_eq!(authors2[0]["postsPag"]["paginatorInfo"]["total"], json!(3));
        assert_eq!(authors2[0]["postsPag"]["paginatorInfo"]["lastPage"], json!(2));
        assert_eq!(authors2[0]["postsPag"]["paginatorInfo"]["count"], json!(2));
        assert_eq!(authors2[0]["postsPag"]["paginatorInfo"]["hasMorePages"], json!(true));
        // EmptyAuthor has 0
        assert_eq!(authors2[3]["postsPag"]["paginatorInfo"]["total"], json!(0));
        let q2 = counter.queries();
        assert_eq!(q2.len(), 2, "expected 2 SQL queries with window COUNT, got {q2:?}");
        assert!(q2[1].contains("COUNT(*) OVER"), "expected COUNT(*) OVER: {}", q2[1]);

        // 3. Past-end page (page: 5, offset > 0) WITH total: totals remain exact via targeted fallback
        let past_end = app
            .graphql(
                r#"{
                    allAuthors {
                        id
                        postsPag(first: 2, page: 5) {
                            data { id }
                            paginatorInfo { total lastPage count hasMorePages }
                        }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .json();
        let authors3 = past_end["data"]["allAuthors"].as_array().unwrap();
        assert_eq!(authors3[0]["postsPag"]["data"].as_array().unwrap().len(), 0);
        assert_eq!(authors3[0]["postsPag"]["paginatorInfo"]["total"], json!(4));
        assert_eq!(authors3[0]["postsPag"]["paginatorInfo"]["lastPage"], json!(2));
        assert_eq!(authors3[0]["postsPag"]["paginatorInfo"]["hasMorePages"], json!(false));
        assert_eq!(authors3[3]["postsPag"]["paginatorInfo"]["total"], json!(0));

        drop(app);
        let _ = std::fs::remove_file(&db_path);
    }

    #[tokio::test]
    async fn connection_keyset_cursor_pagination_forward_backward_ties_and_default_offset() {
        let (app, db_path) = setup_phase2_app().await;
        let db = app.resolve::<DatabaseManager>().await;
        let counter = meridias_beacon::orm::QueryCounter::attach(&db);

        // 1. Default CONNECTION keeps offset cursor semantics (zero breaking change)
        let def_resp = app
            .graphql("{ postsConnOffset(first: 2) { edges { cursor node { id } } pageInfo { hasNextPage } } }")
            .await
            .assert_graphql_ok()
            .json();
        let def_cursor = def_resp["data"]["postsConnOffset"]["edges"][0]["cursor"]
            .as_str()
            .unwrap();
        assert!(
            !meridias_beacon::pagination::Cursor::is_keyset(def_cursor),
            "default CONNECTION must remain offset-based"
        );

        // 2. Opt-in KEYSET forward traversal ordered by `views DESC` (with 3-way tie at views=50!)
        // Expected order for published=true (9 posts):
        // (10,100), (4,80), (12,70), (9,50), (5,50), (2,50), (8,40), (6,20), (1,10)
        // Automatic PK tie-breaker matches the primary sort direction (DESC -> ids 9, 5, 2)
        // so a single B-tree index `(views, id)` satisfies both forward and backward scans!
        let expected_ids = vec![10_i64, 4, 12, 9, 5, 2, 8, 6, 1];
        let mut collected_ids = Vec::new();
        let mut after: Option<String> = None;
        let mut page_count = 0usize;

        loop {
            counter.reset();
            let mut vars = JsonMap::new();
            vars.insert(
                "after".to_owned(),
                after
                    .as_deref()
                    .map_or(JsonValue::Null, |c| JsonValue::String(c.to_owned())),
            );
            let resp = app
                .graphql_with_variables(
                    r#"query($after: String) {
                        postsConnKeyset(
                            published: true
                            first: 2
                            after: $after
                            orderBy: [{ column: VIEWS, order: DESC }]
                        ) {
                            edges { cursor node { id views } }
                            pageInfo { hasNextPage hasPreviousPage startCursor endCursor count }
                        }
                    }"#,
                    vars,
                )
                .await
                .assert_graphql_ok()
                .json();
            // Without `total`, keyset pagination MUST issue strictly 1 SQL query (no COUNT(*))!
            assert_eq!(
                counter.count(),
                1,
                "keyset page without total must run 1 SQL query, got {:?}",
                counter.queries()
            );

            let conn = &resp["data"]["postsConnKeyset"];
            let edges = conn["edges"].as_array().unwrap();
            for edge in edges {
                let c = edge["cursor"].as_str().unwrap();
                assert!(meridias_beacon::pagination::Cursor::is_keyset(c));
                collected_ids.push(edge["node"]["id"].as_str().unwrap().parse::<i64>().unwrap());
            }
            if page_count == 0 {
                assert_eq!(conn["pageInfo"]["hasPreviousPage"], json!(false));
            } else {
                assert_eq!(conn["pageInfo"]["hasPreviousPage"], json!(true));
            }
            page_count += 1;
            if !conn["pageInfo"]["hasNextPage"].as_bool().unwrap() {
                break;
            }
            after = conn["pageInfo"]["endCursor"].as_str().map(str::to_owned);
            assert!(page_count <= 10, "keyset loop must terminate");
        }
        assert_eq!(collected_ids, expected_ids);

        // 3. Backward KEYSET traversal (`last: 2`, `before`) returns edges in forward order
        let mut backward_pages: Vec<Vec<i64>> = Vec::new();
        let mut before: Option<String> = None;
        loop {
            let mut vars = JsonMap::new();
            vars.insert(
                "before".to_owned(),
                before
                    .as_deref()
                    .map_or(JsonValue::Null, |c| JsonValue::String(c.to_owned())),
            );
            let resp = app
                .graphql_with_variables(
                    r#"query($before: String) {
                        postsConnKeyset(
                            published: true
                            last: 3
                            before: $before
                            orderBy: [{ column: VIEWS, order: DESC }]
                        ) {
                            edges { cursor node { id } }
                            pageInfo { hasNextPage hasPreviousPage startCursor endCursor }
                        }
                    }"#,
                    vars,
                )
                .await
                .assert_graphql_ok()
                .json();
            let conn = &resp["data"]["postsConnKeyset"];
            let ids: Vec<i64> = conn["edges"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["node"]["id"].as_str().unwrap().parse::<i64>().unwrap())
                .collect();
            backward_pages.push(ids);
            if !conn["pageInfo"]["hasPreviousPage"].as_bool().unwrap() {
                break;
            }
            before = conn["pageInfo"]["startCursor"].as_str().map(str::to_owned);
            assert!(backward_pages.len() <= 6);
        }
        backward_pages.reverse();
        let rebuilt: Vec<i64> = backward_pages.into_iter().flatten().collect();
        assert_eq!(rebuilt, expected_ids);

        // 4. KEYSET with explicit `total` + `first: 0` + malformed cursor error handling
        let tot_resp = app
            .graphql("{ postsConnKeyset(published: true, first: 2) { pageInfo { total hasNextPage count } } }")
            .await
            .assert_graphql_ok()
            .json();
        assert_eq!(tot_resp["data"]["postsConnKeyset"]["pageInfo"]["total"], json!(9));
        assert_eq!(tot_resp["data"]["postsConnKeyset"]["pageInfo"]["count"], json!(2));

        let f0_resp = app
            .graphql("{ postsConnKeyset(published: true, first: 0) { edges { cursor } pageInfo { total count hasNextPage } } }")
            .await
            .assert_graphql_ok()
            .json();
        assert_eq!(f0_resp["data"]["postsConnKeyset"]["edges"].as_array().unwrap().len(), 0);
        assert_eq!(f0_resp["data"]["postsConnKeyset"]["pageInfo"]["total"], json!(9));
        assert_eq!(f0_resp["data"]["postsConnKeyset"]["pageInfo"]["hasNextPage"], json!(false));

        let bad_resp = app
            .graphql(r#"{ postsConnKeyset(first: 2, after: "not-a-valid-cursor!!!") { edges { cursor } } }"#)
            .await
            .json();
        assert!(
            !bad_resp["errors"].as_array().unwrap().is_empty(),
            "malformed keyset cursor must return a GraphQL error"
        );

        drop(app);
        let _ = std::fs::remove_file(&db_path);
    }
}

#[tokio::test]
async fn cache_and_redis_storage_resilience_strict_vs_fallback_modes() {
    use std::time::Duration;
    use meridias_beacon::cache::QueryCache;

    // 1. QueryCache strict mode fails explicitly when no Laravel context/repository is active,
    //    while fallback mode continues operating cleanly in-memory without panicking.
    let strict_cache = QueryCache::strict(QueryCacheConfig {
        enable: true,
        store: None,
        ttl: Some(60),
        max_documents: 16,
        max_entries: 16,
    });
    let strict_err = strict_cache
        .put(
            "resilience:k1",
            &json!(42),
            &["tag:a".to_owned()],
            Some(Duration::from_secs(60)),
        )
        .await
        .expect_err("strict QueryCache must reject missing context instead of silently masking");
    assert!(
        !strict_err.to_string().is_empty(),
        "strict cache error must be descriptive"
    );

    let fallback_cache = QueryCache::new(QueryCacheConfig {
        enable: true,
        store: None,
        ttl: Some(60),
        max_documents: 16,
        max_entries: 16,
    });
    fallback_cache
        .put(
            "resilience:k1",
            &json!(42),
            &["tag:a".to_owned()],
            Some(Duration::from_secs(60)),
        )
        .await
        .expect("fallback QueryCache succeeds in memory");
    let hit: Option<serde_json::Value> = fallback_cache
        .get("resilience:k1")
        .await
        .expect("fallback get succeeds");
    assert_eq!(hit, Some(json!(42)));

    // 2. RedisSubscriptionStorage strict_production rejects unavailable Redis/context cleanly.
    #[cfg(feature = "subscriptions")]
    {
        use std::collections::BTreeMap;
        use meridias_beacon::subscriptions::{
            RedisSubscriptionStorage, Subscriber, SubscriptionStorage,
        };

        let strict_redis = RedisSubscriptionStorage::new("default", Some(60)).strict_production();
        let sub = Subscriber::new(
            "postUpdated",
            "topic:posts",
            "{ postUpdated { id } }",
            None,
            None,
            "{}".to_owned(),
            BTreeMap::new(),
        );
        let store_err = strict_redis
            .store_subscriber(sub.clone(), "topic:posts")
            .await
            .expect_err("strict_production RedisSubscriptionStorage must fail loudly without Redis context");
        assert!(
            store_err.to_string().contains("strict production mode"),
            "unexpected strict Redis error: {store_err}"
        );
        assert!(
            strict_redis
                .subscribers_by_topic("topic:posts")
                .await
                .is_err()
        );

        let fallback_redis = RedisSubscriptionStorage::new("default", Some(60));
        fallback_redis
            .store_subscriber(sub, "topic:posts")
            .await
            .expect("default RedisSubscriptionStorage falls back cleanly in dev/test");
        let found = fallback_redis
            .subscribers_by_topic("topic:posts")
            .await
            .expect("fallback list succeeds");
        assert_eq!(found.len(), 1);
    }
}
