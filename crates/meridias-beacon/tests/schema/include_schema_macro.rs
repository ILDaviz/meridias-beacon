//! Fase 1 integration tests for `meridias_beacon::include_schema!`:
//! - Compile-time resolution relative to `CARGO_MANIFEST_DIR`
//! - Multi-file `#import`, glob `#import` (deterministic sorted order), and diamond deduplication
//! - Integration with `MeridiasBeaconServiceProvider::new().schema_sdl(include_schema!(...))`
//! - End-to-end HTTP `POST /graphql` query & mutation execution

use laravel::Application;
use laravel::testing::MakesHttpRequests;
use meridias_beacon::MeridiasBeaconServiceProvider;
use meridias_beacon::execution::ExecutableSchema;
use serde_json::json;

const VALID_STITCHED_SDL: &str =
    meridias_beacon::include_schema!("tests/fixtures/include_schema/valid/schema.graphql");

#[test]
fn include_schema_stitches_multi_file_glob_and_diamond_imports() {
    // Each definition must appear only once despite diamond imports.
    assert_eq!(VALID_STITCHED_SDL.matches("scalar Email").count(), 1);
    assert_eq!(
        VALID_STITCHED_SDL.matches("interface Timestampable").count(),
        1
    );
    assert_eq!(
        VALID_STITCHED_SDL
            .matches("type User implements Timestampable")
            .count(),
        1
    );
    assert_eq!(
        VALID_STITCHED_SDL
            .matches("type Post implements Timestampable")
            .count(),
        1
    );
    assert_eq!(VALID_STITCHED_SDL.matches("type Mutation").count(), 1);
    assert_eq!(VALID_STITCHED_SDL.matches("type Query").count(), 1);

    // Glob `#import ./types/*.graphql` must stitch in deterministic sorted order.
    let user_idx = VALID_STITCHED_SDL
        .find("type User")
        .expect("User type must be present");
    let post_idx = VALID_STITCHED_SDL
        .find("type Post")
        .expect("Post type must be present");
    assert!(
        user_idx < post_idx,
        "01_user.graphql must precede 02_post.graphql in stitched SDL"
    );

    // Compiled schema parses cleanly against Lighthouse's default schema.
    ExecutableSchema::parse(VALID_STITCHED_SDL).expect("stitched SDL should parse cleanly");
}

#[test]
fn include_schema_deduplicates_diamond_imports() {
    let diamond_sdl =
        meridias_beacon::include_schema!("tests/fixtures/include_schema/diamond/root.graphql");
    assert_eq!(diamond_sdl.matches("type SharedItem").count(), 1);
    assert_eq!(diamond_sdl.matches("type LeftNode").count(), 1);
    assert_eq!(diamond_sdl.matches("type RightNode").count(), 1);
    assert_eq!(diamond_sdl.matches("type Query").count(), 1);

    ExecutableSchema::parse(diamond_sdl).expect("diamond SDL should parse cleanly");
}

fn stitched_schema_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(meridias_beacon::include_schema!(
                        "tests/fixtures/include_schema/valid/schema.graphql"
                    ))
                    .register_resolver("Query.posts", |args| async move {
                        let order = args.get("order").and_then(|v| v.as_str()).unwrap_or("ASC");
                        let title = if order == "DESC" {
                            "Second Post"
                        } else {
                            "First Post"
                        };
                        Ok(json!([
                            {
                                "id": "1",
                                "title": title,
                                "created_at": "2026-12-02 10:00:00",
                                "author": {
                                    "id": "10",
                                    "email": "ada@example.com",
                                    "created_at": "2026-12-01 09:00:00"
                                }
                            }
                        ]))
                    })
                    .register_resolver("Query.users", |_args| async move {
                        Ok(json!([
                            {
                                "id": "10",
                                "email": "ada@example.com",
                                "created_at": "2026-12-01 09:00:00"
                            }
                        ]))
                    })
                    .register_resolver("Query.serverTime", |_args| async move {
                        Ok(json!("2026-12-02 10:00:00"))
                    })
                    .register_resolver("Mutation.createPost", |args| async move {
                        let title = args
                            .get("input")
                            .and_then(|v| v.get("title"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("Untitled");
                        Ok(json!({
                            "id": "2",
                            "title": title,
                            "created_at": "2026-12-02 11:00:00",
                            "author": {
                                "id": "10",
                                "email": "ada@example.com",
                                "created_at": "2026-12-01 09:00:00"
                            }
                        }))
                    }),
            );
        })
        .create()
}

#[laravel::test(app = stitched_schema_app)]
async fn include_schema_works_with_lighthouse_service_provider_http(app: Application) {
    let query_resp = app
        .post("/graphql")
        .json(json!({
            "query": r#"
                query {
                    serverTime
                    posts(order: DESC) {
                        id
                        title
                        created_at
                        author {
                            id
                            email
                        }
                    }
                    users {
                        id
                        email
                    }
                }
            "#
        }))
        .await;

    query_resp.assert_ok();
    assert_eq!(
        query_resp.json(),
        json!({
            "data": {
                "serverTime": "2026-12-02 10:00:00",
                "posts": [
                    {
                        "id": "1",
                        "title": "Second Post",
                        "created_at": "2026-12-02 10:00:00",
                        "author": {
                            "id": "10",
                            "email": "ada@example.com"
                        }
                    }
                ],
                "users": [
                    {
                        "id": "10",
                        "email": "ada@example.com"
                    }
                ]
            }
        })
    );

    let mutation_resp = app
        .post("/graphql")
        .json(json!({
            "query": r#"
                mutation {
                    createPost(input: { title: "Compiled at Build Time" }) {
                        id
                        title
                        author {
                            email
                        }
                    }
                }
            "#
        }))
        .await;

    mutation_resp.assert_ok();
    assert_eq!(
        mutation_resp.json(),
        json!({
            "data": {
                "createPost": {
                    "id": "2",
                    "title": "Compiled at Build Time",
                    "author": {
                        "email": "ada@example.com"
                    }
                }
            }
        })
    );
}
