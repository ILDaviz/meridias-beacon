//! Criterion benchmarks for Lighthouse Rust core workloads:
//! 1. SDL parsing (`DocumentAST::from_sdl` and `ExecutableSchema::parse`)
//! 2. `ASTCache` hit (file read + `CachedAST::into_document`)
//! 3. Batched N+1 `@hasMany` relation query execution (SQLite in-memory when
//!    `feature = "database"` is active, plus an in-memory batch resolver fallback
//!    when compiled with `--no-default-features`)
//! 4. GraphQL JSON response serialization (`SingleResponse`)

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};

use criterion::{Criterion, black_box, criterion_main};
use meridias_beacon::ast::{ASTCache, CachedAST, DocumentAST};
use meridias_beacon::execution::{ExecutableSchema, SingleResponse};
use serde_json::{Value as JsonValue, json};

const BENCH_SDL: &str = r#"
    enum PostStatus {
        DRAFT
        PUBLISHED
        ARCHIVED
    }

    input PostFilterInput {
        title: String
        status: PostStatus
        minViews: Int
    }

    type User {
        id: ID!
        name: String!
        email: String!
        active: Boolean!
        posts(filter: PostFilterInput, first: Int = 10): [Post!]!
    }

    type Post {
        id: ID!
        author_id: Int!
        title: String!
        body: String!
        views: Int!
        status: PostStatus!
        author: User!
        comments: [Comment!]!
    }

    type Comment {
        id: ID!
        post_id: Int!
        body: String!
        author: User!
    }

    type Query {
        user(id: ID!): User
        users(first: Int = 20): [User!]!
        posts(status: PostStatus, limit: Int = 20): [Post!]!
    }

    type Mutation {
        createPost(author_id: Int!, title: String!, body: String!): Post!
        updatePost(id: ID!, title: String, status: PostStatus): Post!
        deletePost(id: ID!): Post
    }
"#;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn bench_sdl_parsing(c: &mut Criterion) {
    let mut group = c.benchmark_group("sdl_parsing");

    group.bench_function("document_ast_from_sdl", |b| {
        b.iter(|| {
            let doc = DocumentAST::from_sdl(black_box(BENCH_SDL))
                .expect("benchmark SDL parses into DocumentAST");
            black_box(doc);
        });
    });

    group.bench_function("executable_schema_parse", |b| {
        b.iter(|| {
            let schema = ExecutableSchema::parse(black_box(BENCH_SDL))
                .expect("benchmark SDL parses into ExecutableSchema");
            black_box(schema);
        });
    });

    group.finish();
}

fn bench_ast_cache_hit(c: &mut Criterion) {
    let doc = DocumentAST::from_sdl(BENCH_SDL).expect("benchmark SDL parses into DocumentAST");
    let cached = CachedAST::from_document(&doc, "bench-fingerprint-v1");

    let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let cache_path = std::env::temp_dir().join(format!(
        "lighthouse_bench_ast_cache_{}_{unique}.json",
        std::process::id()
    ));
    let cache = ASTCache::file(&cache_path);
    cache
        .put_sync(&cached)
        .expect("benchmark AST cache file pre-population succeeds");

    let mut group = c.benchmark_group("ast_cache_hit");

    group.bench_function("file_cache_get_sync_and_into_document", |b| {
        b.iter(|| {
            let hit = cache
                .get_sync()
                .expect("ASTCache::get_sync succeeds")
                .expect("ASTCache entry exists");
            let ast = hit
                .into_document()
                .expect("CachedAST::into_document succeeds");
            black_box(ast);
        });
    });

    group.bench_function("cached_ast_into_document", |b| {
        b.iter(|| {
            let ast = black_box(&cached)
                .clone()
                .into_document()
                .expect("CachedAST::into_document succeeds");
            black_box(ast);
        });
    });

    group.finish();
    let _ = std::fs::remove_file(&cache_path);
}

#[cfg(feature = "database")]
mod db_bench {
    use super::*;

    use laravel::Application;
    use laravel::db::{AssertSqlSafe, DatabaseManager};
    use laravel::model::{BelongsTo, HasMany, create, model};
    use meridias_beacon::pagination::Cursor;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};

    #[meridias_beacon::model]
    #[model(table = "bench_users")]
    pub(super) struct BenchUser {
        pub id: i64,
        pub name: String,

        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<BenchPost>,
    }

    #[meridias_beacon::model]
    #[model(table = "bench_posts")]
    pub(super) struct BenchPost {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub views: i64,

        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: BelongsTo<BenchUser>,
    }

    const BENCH_ORM_SDL: &str = r#"
        type BenchPostView @model(class: "BenchPost") {
            id: Int!
            author_id: Int!
            title: String!
            views: Int!
        }

        type BenchUserView @model(class: "BenchUser") {
            id: Int!
            name: String!
            posts: [BenchPostView!]! @hasMany
        }

        type Query {
            users: [BenchUserView!]! @all(model: "BenchUser")
        }
    "#;

    fn build_sqlite_bench_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(MeridiasBeaconServiceProvider::new().schema_sdl(BENCH_ORM_SDL));
            })
            .create()
    }

    async fn seed_sqlite_data(app: &Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("bench_users", |t| {
                t.id();
                t.string("name");
            })
            .await
            .expect("create bench_users table");

        conn.schema()
            .create("bench_posts", |t| {
                t.id();
                t.integer("author_id");
                t.string("title");
                t.integer("views");
            })
            .await
            .expect("create bench_posts table");

        for u in 1..=20_i64 {
            let user = create!(BenchUser {
                name: format!("User {u}"),
            })
            .await
            .expect("seed bench user");

            for p in 1..=5_i64 {
                create!(BenchPost {
                    author_id: user.id,
                    title: format!("Post {u}-{p}"),
                    views: p * 10,
                })
                .await
                .expect("seed bench post");
            }
        }
    }

    pub(super) fn run_n_plus_one_bench(c: &mut Criterion) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime builds");

        let app = rt.block_on(async {
            let app = build_sqlite_bench_app();
            app.boot().await.expect("application boots");
            app.scope(|| seed_sqlite_data(&app)).await;
            app
        });

        let query = "{ users { id name posts { id title views } } }";
        let warmup = rt.block_on(async { app.graphql(query).await });
        let warmup_data = warmup.assert_graphql_ok().graphql_data();
        assert_eq!(
            warmup_data["users"]
                .as_array()
                .expect("users array")
                .len(),
            20
        );

        let mut group = c.benchmark_group("n_plus_one_batch_query");
        group.bench_function("sqlite_has_many_batched_20x5", |b| {
            b.to_async(&rt).iter(|| async {
                let resp = app.graphql(black_box(query)).await;
                let data = resp.assert_graphql_ok().graphql_data();
                black_box(data);
            });
        });
        group.finish();
    }

    const PHASE2_SCALING_SDL: &str = r#"
        type BenchPostView @model(class: "BenchPost") {
            id: Int!
            author_id: Int!
            title: String!
            views: Int!
            author: BenchUserView! @belongsTo
        }

        type BenchUserView @model(class: "BenchUser") {
            id: Int!
            name: String!
            posts: [BenchPostView!]! @hasMany
            postsPag(
                orderBy: _ @orderBy(columns: ["id", "views"])
            ): [BenchPostView!]! @hasMany(relation: "posts", type: PAGINATOR, defaultCount: 5, maxCount: 50)
        }

        type Query {
            users: [BenchUserView!]! @all(model: "BenchUser")
            postsOrdered(
                orderBy: _ @orderBy(
                    columns: ["id", "views"],
                    relations: [{ relation: "author", columns: ["name"] }]
                )
            ): [BenchPostView!]! @paginate(model: "BenchPost", type: PAGINATOR, defaultCount: 10, maxCount: 50)
            postsConnOffset(
                orderBy: _ @orderBy(columns: ["id", "views"])
            ): [BenchPostView!]! @paginate(model: "BenchPost", type: CONNECTION, defaultCount: 10, maxCount: 50)
            postsConnKeyset(
                orderBy: _ @orderBy(columns: ["id", "views"])
            ): [BenchPostView!]! @paginate(model: "BenchPost", type: CONNECTION, cursorMode: KEYSET, defaultCount: 10, maxCount: 50)
        }
    "#;

    pub(super) fn run_phase2_scaling_benches(c: &mut Criterion) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime builds");

        // 1. Paginated relation window pushdown (20 users x 100 posts = 2,000 rows)
        //    and large scalar payload (20 users x 100 posts = 2,000 objects, 8,000 scalar fields)
        let (app_rel, db_rel_path) = rt.block_on(async {
            let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "beacon_bench_p2_rel_{}_{unique}.sqlite",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&path);
            let url = format!("sqlite://{}?mode=rwc", path.to_string_lossy().replace('\\', "/"));
            let app = Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_envs([("DB_CONNECTION", "sqlite"), ("DATABASE_URL", url.as_str())])
                .with_providers(|providers| {
                    providers.add(MeridiasBeaconServiceProvider::new().schema_sdl(PHASE2_SCALING_SDL));
                })
                .create();
            app.boot().await.expect("boot rel app");
            let db = app.resolve::<DatabaseManager>().await;
            let conn = db.default_connection().expect("sqlite conn");
            conn.query(AssertSqlSafe(
                "CREATE TABLE bench_users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
            ))
            .statement()
            .await
            .expect("create bench_users");
            conn.query(AssertSqlSafe(
                "CREATE TABLE bench_posts (id INTEGER PRIMARY KEY, author_id INTEGER NOT NULL, title TEXT NOT NULL, views INTEGER NOT NULL)",
            ))
            .statement()
            .await
            .expect("create bench_posts");
            conn.query(AssertSqlSafe(
                "CREATE INDEX idx_bp_author_views ON bench_posts(author_id, views DESC, id DESC)",
            ))
            .statement()
            .await
            .expect("create idx");
            conn.query(AssertSqlSafe("BEGIN")).statement().await.expect("begin");
            for u in 1..=20_i64 {
                conn.query(AssertSqlSafe("INSERT INTO bench_users (id, name) VALUES (?, ?)"))
                    .bind(u)
                    .bind(format!("User {:03}", 100 - u))
                    .statement()
                    .await
                    .expect("insert user");
            }
            let mut pid = 1_i64;
            for u in 1..=20_i64 {
                for p in 1..=100_i64 {
                    conn.query(AssertSqlSafe(
                        "INSERT INTO bench_posts (id, author_id, title, views) VALUES (?, ?, ?, ?)",
                    ))
                    .bind(pid)
                    .bind(u)
                    .bind(format!("Post {u}-{p}"))
                    .bind((pid * 37) % 10_000)
                    .statement()
                    .await
                    .expect("insert post");
                    pid += 1;
                }
            }
            conn.query(AssertSqlSafe("COMMIT")).statement().await.expect("commit");
            (app, path)
        });

        let q_win_no_tot = "{ users { id name postsPag(first: 5, page: 1, orderBy: [{ column: VIEWS, order: DESC }]) { data { id title views } paginatorInfo { count hasMorePages } } } }";
        let q_win_with_tot = "{ users { id name postsPag(first: 5, page: 1, orderBy: [{ column: VIEWS, order: DESC }]) { data { id title views } paginatorInfo { total lastPage count hasMorePages } } } }";
        let q_all_2000 = "{ users { id name posts { id author_id title views } } }";

        // Warmup & correctness check
        rt.block_on(async {
            let r1 = app_rel.graphql(q_win_no_tot).await.assert_graphql_ok().graphql_data();
            assert_eq!(r1["users"][0]["postsPag"]["data"].as_array().unwrap().len(), 5);
            let r2 = app_rel.graphql(q_win_with_tot).await.assert_graphql_ok().graphql_data();
            assert_eq!(r2["users"][0]["postsPag"]["paginatorInfo"]["total"], json!(100));
            let r3 = app_rel.graphql(q_all_2000).await.assert_graphql_ok().graphql_data();
            assert_eq!(r3["users"][0]["posts"].as_array().unwrap().len(), 100);
        });

        // 2. 50,000-row table for OFFSET vs KEYSET deep page (offset=40,000) and @orderBy BelongsTo SQL pushdown
        let (app_50k, db_50k_path, offset_cursor_40k, keyset_cursor_40k) = rt.block_on(async {
            let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "beacon_bench_p2_50k_{}_{unique}.sqlite",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&path);
            let url = format!("sqlite://{}?mode=rwc", path.to_string_lossy().replace('\\', "/"));
            let app = Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .with_envs([("DB_CONNECTION", "sqlite"), ("DATABASE_URL", url.as_str())])
                .with_providers(|providers| {
                    providers.add(MeridiasBeaconServiceProvider::new().schema_sdl(PHASE2_SCALING_SDL));
                })
                .create();
            app.boot().await.expect("boot 50k app");
            let db = app.resolve::<DatabaseManager>().await;
            let conn = db.default_connection().expect("sqlite conn");
            conn.query(AssertSqlSafe(
                "CREATE TABLE bench_users (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
            ))
            .statement()
            .await
            .expect("create bench_users");
            conn.query(AssertSqlSafe(
                "CREATE TABLE bench_posts (id INTEGER PRIMARY KEY, author_id INTEGER NOT NULL, title TEXT NOT NULL, views INTEGER NOT NULL)",
            ))
            .statement()
            .await
            .expect("create bench_posts");
            conn.query(AssertSqlSafe("CREATE INDEX idx_bu_name ON bench_users(name)"))
                .statement()
                .await
                .expect("idx name");
            conn.query(AssertSqlSafe("CREATE INDEX idx_bp_author ON bench_posts(author_id)"))
                .statement()
                .await
                .expect("idx author");
            conn.query(AssertSqlSafe(
                "CREATE INDEX idx_bp_views_id ON bench_posts(views DESC, id DESC)",
            ))
            .statement()
            .await
            .expect("idx views");
            conn.query(AssertSqlSafe("BEGIN")).statement().await.expect("begin");
            for u in 1..=100_i64 {
                conn.query(AssertSqlSafe("INSERT INTO bench_users (id, name) VALUES (?, ?)"))
                    .bind(u)
                    .bind(format!("Author {:04}", 1000 - u))
                    .statement()
                    .await
                    .expect("insert user");
            }
            for pid in 1..=50_000_i64 {
                let author_id = ((pid - 1) % 100) + 1;
                let views = (pid * 97) % 25_000;
                conn.query(AssertSqlSafe(
                    "INSERT INTO bench_posts (id, author_id, title, views) VALUES (?, ?, ?, ?)",
                ))
                .bind(pid)
                .bind(author_id)
                .bind(format!("Post {pid}"))
                .bind(views)
                .statement()
                .await
                .expect("insert post");
            }
            conn.query(AssertSqlSafe("COMMIT")).statement().await.expect("commit");
            conn.query(AssertSqlSafe("ANALYZE")).statement().await.expect("analyze");

            // Exact boundary row #40,000 for KEYSET cursor parity check
            let boundary: Vec<(i64, i64)> = conn
                .query(AssertSqlSafe(
                    "SELECT views, id FROM bench_posts ORDER BY views DESC, id DESC LIMIT 1 OFFSET 39999",
                ))
                .select_as()
                .await
                .expect("boundary row");
            let (views_40k, id_40k) = boundary[0];
            let off_cur = Cursor::encode(39_999);
            let ks_cur = Cursor::encode_keyset(&[json!(views_40k), json!(id_40k)])
                .expect("encode keyset cursor");
            (app, path, off_cur, ks_cur)
        });

        let q_ord_rel = "{ postsOrdered(first: 10, page: 1, orderBy: [{ order: ASC, author: { column: NAME } }]) { data { id title author { name } } } }";
        let q_off_40k = format!(
            r#"{{ postsConnOffset(first: 10, after: "{offset_cursor_40k}", orderBy: [{{ column: VIEWS, order: DESC }}]) {{ edges {{ cursor node {{ id views }} }} pageInfo {{ hasNextPage }} }} }}"#
        );
        let q_ks_40k = format!(
            r#"{{ postsConnKeyset(first: 10, after: "{keyset_cursor_40k}", orderBy: [{{ column: VIEWS, order: DESC }}]) {{ edges {{ cursor node {{ id views }} }} pageInfo {{ hasNextPage }} }} }}"#
        );

        // Assert exact ID parity between OFFSET 40,000 and KEYSET at row 40,000!
        rt.block_on(async {
            let r_off = app_50k.graphql(&q_off_40k).await.assert_graphql_ok().graphql_data();
            let r_ks = app_50k.graphql(&q_ks_40k).await.assert_graphql_ok().graphql_data();
            let off_ids: Vec<i64> = r_off["postsConnOffset"]["edges"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["node"]["id"].as_i64().unwrap())
                .collect();
            let ks_ids: Vec<i64> = r_ks["postsConnKeyset"]["edges"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["node"]["id"].as_i64().unwrap())
                .collect();
            assert_eq!(off_ids.len(), 10);
            assert_eq!(off_ids, ks_ids, "OFFSET and KEYSET must return identical rows at rank 40,000");

            let r_ord = app_50k.graphql(q_ord_rel).await.assert_graphql_ok().graphql_data();
            assert_eq!(r_ord["postsOrdered"]["data"][0]["author"]["name"], json!("Author 0900"));
        });

        let mut group = c.benchmark_group("phase2_scaling");
        group.sample_size(50);

        group.bench_function("paginated_relation_window_20x100_no_total", |b| {
            b.to_async(&rt).iter(|| async {
                let resp = app_rel.graphql(black_box(q_win_no_tot)).await;
                black_box(resp.assert_graphql_ok().graphql_data());
            });
        });

        group.bench_function("paginated_relation_window_20x100_with_total", |b| {
            b.to_async(&rt).iter(|| async {
                let resp = app_rel.graphql(black_box(q_win_with_tot)).await;
                black_box(resp.assert_graphql_ok().graphql_data());
            });
        });

        group.bench_function("large_payload_20x100_scalar_fast_path", |b| {
            b.to_async(&rt).iter(|| async {
                let resp = app_rel.graphql(black_box(q_all_2000)).await;
                black_box(resp.assert_graphql_ok().graphql_data());
            });
        });

        group.bench_function("order_by_belongs_to_sql_pushdown_50k", |b| {
            b.to_async(&rt).iter(|| async {
                let resp = app_50k.graphql(black_box(q_ord_rel)).await;
                black_box(resp.assert_graphql_ok().graphql_data());
            });
        });

        group.bench_function("connection_offset_deep_page_40k_of_50k", |b| {
            b.to_async(&rt).iter(|| async {
                let resp = app_50k.graphql(black_box(&q_off_40k)).await;
                black_box(resp.assert_graphql_ok().graphql_data());
            });
        });

        group.bench_function("connection_keyset_deep_page_40k_of_50k", |b| {
            b.to_async(&rt).iter(|| async {
                let resp = app_50k.graphql(black_box(&q_ks_40k)).await;
                black_box(resp.assert_graphql_ok().graphql_data());
            });
        });

        group.finish();

        drop(app_rel);
        drop(app_50k);
        let _ = std::fs::remove_file(&db_rel_path);
        let _ = std::fs::remove_file(&db_50k_path);
    }
}

#[cfg(not(feature = "database"))]
mod no_db_bench {
    use super::*;

    use meridias_beacon::execution::{ResolvedValue, execute_query};

    pub(super) fn run_n_plus_one_bench(c: &mut Criterion) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime builds");

        let sdl = r#"
            type Post {
                id: Int!
                title: String!
                views: Int!
            }
            type User {
                id: Int!
                name: String!
                posts: [Post!]!
            }
            type Query {
                users: [User!]!
            }
        "#;

        let mut schema = ExecutableSchema::parse(sdl).expect("no-db fallback SDL parses");
        let payload: Vec<JsonValue> = (1..=20)
            .map(|u| {
                let posts: Vec<JsonValue> = (1..=5)
                    .map(|p| {
                        json!({
                            "id": (u - 1) * 5 + p,
                            "title": format!("Post {u}-{p}"),
                            "views": p * 10
                        })
                    })
                    .collect();
                json!({
                    "id": u,
                    "name": format!("User {u}"),
                    "posts": posts
                })
            })
            .collect();

        schema.register_resolver("Query.users", move |_root, _info| {
            let rows = payload.clone();
            async move { Ok(ResolvedValue::from_json(JsonValue::Array(rows))) }
        });

        let query = "{ users { id name posts { id title views } } }";
        let mut group = c.benchmark_group("n_plus_one_batch_query");
        group.bench_function("in_memory_fallback_20x5", |b| {
            b.to_async(&rt).iter(|| async {
                let resp = execute_query(black_box(&schema), black_box(query), None, None, false).await;
                assert!(resp.errors.is_empty());
                black_box(resp);
            });
        });
        group.finish();
    }
}

fn bench_n_plus_one_batch_query(c: &mut Criterion) {
    #[cfg(feature = "database")]
    db_bench::run_n_plus_one_bench(c);

    #[cfg(not(feature = "database"))]
    no_db_bench::run_n_plus_one_bench(c);
}

fn bench_phase2_scaling(c: &mut Criterion) {
    #[cfg(feature = "database")]
    db_bench::run_phase2_scaling_benches(c);

    #[cfg(not(feature = "database"))]
    let _ = c;
}

fn bench_response_serialization(c: &mut Criterion) {
    let users: Vec<JsonValue> = (1..=50)
        .map(|u| {
            let posts: Vec<JsonValue> = (1..=4)
                .map(|p| {
                    json!({
                        "id": (u - 1) * 4 + p,
                        "title": format!("Benchmark Post {u}-{p}"),
                        "views": p * 25,
                        "published": p % 2 == 1
                    })
                })
                .collect();
            json!({
                "id": u,
                "name": format!("Author {u}"),
                "email": format!("author{u}@example.com"),
                "posts": posts
            })
        })
        .collect();

    let mut response = SingleResponse::with_data(json!({ "users": users }));
    response.insert_extension(
        "cacheControl",
        json!({
            "version": 1,
            "hints": [
                { "path": ["users"], "maxAge": 60, "scope": "PUBLIC" }
            ]
        }),
    );

    let mut group = c.benchmark_group("response_serialization");

    group.bench_function("serde_json_to_vec_single_response", |b| {
        b.iter(|| {
            let bytes =
                serde_json::to_vec(black_box(&response)).expect("JSON byte serialization succeeds");
            black_box(bytes);
        });
    });

    group.bench_function("serde_json_to_string_single_response", |b| {
        b.iter(|| {
            let text = serde_json::to_string(black_box(&response))
                .expect("JSON string serialization succeeds");
            black_box(text);
        });
    });

    group.finish();
}

#[allow(missing_docs)]
mod bench_group {
    use super::{
        bench_ast_cache_hit, bench_n_plus_one_batch_query, bench_phase2_scaling,
        bench_response_serialization, bench_sdl_parsing,
    };
    use criterion::criterion_group;

    criterion_group!(
        benches,
        bench_sdl_parsing,
        bench_ast_cache_hit,
        bench_n_plus_one_batch_query,
        bench_phase2_scaling,
        bench_response_serialization
    );
}
criterion_main!(bench_group::benches);
