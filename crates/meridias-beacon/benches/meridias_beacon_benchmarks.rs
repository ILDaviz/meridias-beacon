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
    use laravel::db::DatabaseManager;
    use laravel::model::{HasMany, create, model};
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
        bench_ast_cache_hit, bench_n_plus_one_batch_query, bench_response_serialization,
        bench_sdl_parsing,
    };
    use criterion::criterion_group;

    criterion_group!(
        benches,
        bench_sdl_parsing,
        bench_ast_cache_hit,
        bench_n_plus_one_batch_query,
        bench_response_serialization
    );
}
criterion_main!(bench_group::benches);
