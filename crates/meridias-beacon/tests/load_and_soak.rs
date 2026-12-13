//! Isolated Load & Soak Verification Tests (LOAD-01, LOAD-02)
//!
//! Uses only isolated in-memory / SQLite environments and dummy data with explicit
//! concurrency and query-count caps.

#[cfg(feature = "database")]
mod load_and_soak_tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::model;
    use meridias_beacon::cache::QueryCache;
    use meridias_beacon::config::{QueryCacheConfig, SecurityConfig};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use serde_json::json;

    #[meridias_beacon::model]
    #[model(table = "load_items")]
    pub struct LoadItem {
        pub id: i64,
        pub title: String,
        pub score: i64,
    }

    fn load_app(max_documents: usize, cache_ttl: u64, db_url: &str) -> Application {
        let sdl = r#"
            type LoadItem @model(class: "LoadItem") {
                id: ID!
                title: String!
                score: Int!
            }
            type Mutation {
                createLoadItem(title: String!, score: Int!): LoadItem! @create(model: "LoadItem")
            }
            type Query {
                items(first: Int): [LoadItem!]! @paginate(model: "LoadItem", defaultCount: 10, maxCount: 50)
                allItems: [LoadItem!]! @all(model: "LoadItem")
                ping: String!
            }
        "#;

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", db_url),
            ])
            .with_providers(move |providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .with_query_cache(QueryCache::new(QueryCacheConfig {
                            enable: true,
                            store: None,
                            ttl: Some(cache_ttl),
                            max_documents,
                            max_entries: max_documents * 2,
                        }))
                        .security(SecurityConfig {
                            max_batch_size: 10,
                            max_query_complexity: 250,
                            max_query_depth: 10,
                            ..Default::default()
                        })
                        .register_model::<LoadItem>()
                        .register_resolver("Query.ping", |_| async { Ok(json!("pong")) }),
                );
            })
            .create()
    }

    fn percentile_ms(sorted_us: &[u128], pct: usize) -> f64 {
        if sorted_us.is_empty() {
            return 0.0;
        }
        let idx = ((sorted_us.len() - 1) * pct) / 100;
        (sorted_us[idx] as f64) / 1_000.0
    }

    #[tokio::test]
    async fn load_01_http_concurrent_queries_and_batches_over_sqlite() {
        let db_path = std::env::temp_dir().join(format!(
            "beacon_load_{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&db_path);
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            db_path.to_string_lossy().replace('\\', "/")
        );
        let app = Arc::new(load_app(256, 600, &db_url));
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite conn");
        conn.schema()
            .create("load_items", |t| {
                t.id();
                t.string("title");
                t.integer("score");
            })
            .await
            .expect("create load_items");

        for i in 1..=30_i64 {
            app.graphql(format!(
                r#"mutation {{ createLoadItem(title: "Item {i}", score: {}) {{ id }} }}"#,
                i * 10
            ))
            .await
            .assert_graphql_ok();
        }

        const WORKERS: usize = 8;
        const REQUESTS_PER_WORKER: usize = 25;
        let start = Instant::now();
        let mut handles = Vec::with_capacity(WORKERS);

        for w in 0..WORKERS {
            let app_ref = Arc::clone(&app);
            handles.push(tokio::spawn(async move {
                let mut latencies_us = Vec::with_capacity(REQUESTS_PER_WORKER);
                for i in 0..REQUESTS_PER_WORKER {
                    let t0 = Instant::now();
                    if i % 3 == 0 {
                        let resp = app_ref
                            .graphql_batch(json!([
                                { "query": "{ ping }" },
                                { "query": "{ items(first: 5) { data { id title score } } }" }
                            ]))
                            .await;
                        resp.assert_status(200);
                        resp.assert_graphql_batch_count(2);
                    } else if i % 3 == 1 {
                        let resp = app_ref
                            .graphql("{ items(first: 10) { data { id title score } paginatorInfo { total } } }")
                            .await;
                        resp.assert_graphql_ok();
                    } else {
                        let resp = app_ref
                            .graphql(format!("query W{w}_{i} {{ ping }}"))
                            .await;
                        resp.assert_graphql_ok();
                    }
                    latencies_us.push(t0.elapsed().as_micros());
                }
                latencies_us
            }));
        }

        let mut all_us = Vec::with_capacity(WORKERS * REQUESTS_PER_WORKER);
        for h in handles {
            all_us.extend(h.await.expect("worker completes"));
        }
        let elapsed = start.elapsed();
        all_us.sort_unstable();

        let total_reqs = all_us.len();
        let rps = (total_reqs as f64) / elapsed.as_secs_f64().max(0.0001);
        let p50 = percentile_ms(&all_us, 50);
        let p95 = percentile_ms(&all_us, 95);
        let p99 = percentile_ms(&all_us, 99);

        println!(
            "LOAD-01: requests={total_reqs}, elapsed={:.3}s, throughput={rps:.1} req/s, p50={p50:.2}ms, p95={p95:.2}ms, p99={p99:.2}ms, errors=0",
            elapsed.as_secs_f64()
        );
        assert_eq!(total_reqs, WORKERS * REQUESTS_PER_WORKER);
        drop(app);
        let _ = std::fs::remove_file(&db_path);
    }

    #[tokio::test]
    async fn load_02_soak_distinct_queries_ttl_expiry_and_recovery() {
        let app = load_app(64, 1, "sqlite::memory:");
        let service = app.resolve::<meridias_beacon::http::GraphQLService>().await;
        let query_cache = service.schema().expect("schema").query_cache().clone();

        const DISTINCT_QUERIES: usize = 1_500;
        for i in 0..DISTINCT_QUERIES {
            let resp = app
                .graphql(format!("query Soak_{i} {{ ping }}"))
                .await;
            resp.assert_graphql_ok();
            if i % 250 == 0 {
                assert!(
                    query_cache.document_count() <= 64,
                    "cache exceeded bound during soak: {}",
                    query_cache.document_count()
                );
            }
        }
        assert!(query_cache.document_count() <= 64);

        // Wait for 1s TTL expiration and confirm cache drains to 0 and recovers cleanly
        tokio::time::sleep(Duration::from_millis(1_150)).await;
        assert_eq!(query_cache.document_count(), 0);

        app.graphql("{ ping }")
            .await
            .assert_graphql_ok()
            .assert_graphql_data(json!({ "ping": "pong" }));
        assert_eq!(query_cache.document_count(), 1);
        println!(
            "LOAD-02: distinct_queries={DISTINCT_QUERIES}, max_cap=64, post_ttl_docs=0, recovery=ok"
        );
    }
}

#[cfg(not(feature = "database"))]
#[test]
fn load_and_soak_compile_without_database_feature() {}
