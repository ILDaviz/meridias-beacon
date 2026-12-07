//! Milestone 0.5 vertical slice integration tests:
//! - Mini-core SDL + query parsing with `apollo-compiler 1.33.1`
//! - Hybrid `ResolvedValue` (`Arc<dyn GraphQLObject>` + `Value`) with strict exact name matching
//! - Axum `POST /graphql` endpoint mounted via `MeridiasBeaconServiceProvider`
//! - Real `#[model]` + `#[meridias_beacon::model]` + `@all` + `@eq` against SQLite in-memory

use std::any::Any;
use std::sync::Arc;

use laravel::Application;
use laravel::testing::MakesHttpRequests;
use meridias_beacon::execution::{ExecutableSchema, GraphQLObject, ResolvedValue, execute_query};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use serde_json::json;

#[derive(Debug)]
struct Greeting {
    author_name: String,
    created_at: String,
}

impl GraphQLObject for Greeting {
    fn type_name(&self) -> &str {
        "Greeting"
    }

    fn resolve_field(&self, field_name: &str) -> meridias_beacon::Result<Option<ResolvedValue>> {
        match field_name {
            "author_name" => Ok(Some(ResolvedValue::from(self.author_name.clone()))),
            "created_at" => Ok(Some(ResolvedValue::from(self.created_at.clone()))),
            _ => Ok(None),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn non_db_http_app() -> Application {
    let sdl = r#"
        type Greeting {
            author_name: String!
            createdAt: String! @rename(attribute: "created_at")
        }

        type Query {
            hello(name: String = "world"): String!
            greeting: Greeting! @field(resolver: "Query.greeting")
        }
    "#;

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .register_resolver("Query.hello", |args| async move {
                        let who = args
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("world");
                        Ok(json!(format!("Hello, {who}!")))
                    })
                    .register_resolver("Query.greeting", |_args| async move {
                        Ok(json!({
                            "author_name": "Taylor",
                            "created_at": "2026-12-02T00:00:00Z"
                        }))
                    }),
            );
        })
        .create()
}

#[laravel::test(app = non_db_http_app)]
async fn http_graphql_executes_query_with_arguments_variables_and_rename(app: Application) {
    let resp = app
        .post("/graphql")
        .json(json!({
            "query": r#"
                query Greet($who: String) {
                    __typename
                    defaultHello: hello
                    customHello: hello(name: $who)
                    greeting {
                        author_name
                        createdAt
                    }
                }
            "#,
            "operationName": "Greet",
            "variables": { "who": "Lighthouse" }
        }))
        .await;

    resp.assert_ok();
    let body = resp.json();
    assert_eq!(
        body["data"],
        json!({
            "__typename": "Query",
            "defaultHello": "Hello, world!",
            "customHello": "Hello, Lighthouse!",
            "greeting": {
                "author_name": "Taylor",
                "createdAt": "2026-12-02T00:00:00Z"
            }
        })
    );
    assert!(body.get("errors").is_none());
}

#[laravel::test]
async fn strict_exact_name_matching_requires_rename_for_camel_case() {
    let sdl = r#"
        type Greeting {
            author_name: String!
            createdAt: String!
        }

        type Query {
            greeting: Greeting!
        }
    "#;

    let mut schema = ExecutableSchema::parse(sdl).expect("valid SDL");
    schema.register_resolver("Query.greeting", |_root, _info| async {
        Ok(ResolvedValue::Object(Arc::new(Greeting {
            author_name: "Taylor".to_owned(),
            created_at: "2026-12-02".to_owned(),
        })))
    });

    let response = execute_query(
        &schema,
        "{ greeting { author_name createdAt } }",
        None,
        None,
        true,
    )
    .await;

    let data = response.data.expect("partial data present");
    assert_eq!(data["greeting"]["author_name"], json!("Taylor"));
    assert_eq!(data["greeting"]["createdAt"], serde_json::Value::Null);
    assert_eq!(response.errors.len(), 1);
    assert!(
        response.errors[0]
            .message
            .contains("exact match required; use @rename"),
        "unexpected error: {}",
        response.errors[0].message
    );
}

#[cfg(feature = "database")]
mod orm_slice {
    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::{create, model};
    use laravel::testing::MakesHttpRequests;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use serde_json::json;

    #[model]
    #[meridias_beacon::model]
    pub struct Post {
        pub id: i64,
        pub title: String,
        pub body: Option<String>,
        pub published: bool,
        pub votes: i64,
    }

    #[meridias_beacon::model(soft_deletes)]
    #[model]
    pub struct Article {
        pub id: i64,
        pub title: String,
        pub deleted_at: Option<String>,
    }

    fn sqlite_orm_app() -> Application {
        let sdl = r#"
            type Post {
                id: Int!
                title: String!
                postTitle: String! @rename(attribute: "title")
                body: String
                published: Boolean!
                votes: Int!
            }

            type Article {
                id: Int!
                title: String!
            }

            type Query {
                posts(published: Boolean @eq): [Post!]! @all
                articles: [Article!]! @all
            }
        "#;

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(MeridiasBeaconServiceProvider::new().schema_sdl(sdl));
            })
            .create()
    }

    #[laravel::test(app = sqlite_orm_app)]
    async fn post_graphql_all_reads_models_from_sqlite_in_memory(app: Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("posts", |table| {
                table.id();
                table.string("title");
                table.text("body").nullable();
                table.boolean("published");
                table.integer("votes");
            })
            .await
            .expect("create posts table");

        conn.schema()
            .create("articles", |table| {
                table.id();
                table.string("title");
                table.string("deleted_at").nullable();
            })
            .await
            .expect("create articles table");

        create!(Post {
            title: "First Post",
            body: Some("Hello SQLite".to_owned()),
            published: true,
            votes: 42,
        })
        .await
        .expect("insert post 1");

        create!(Post {
            title: "Draft Post",
            body: None,
            published: false,
            votes: 3,
        })
        .await
        .expect("insert post 2");

        create!(Article {
            title: "Active Article",
            deleted_at: None,
        })
        .await
        .expect("insert active article");

        create!(Article {
            title: "Deleted Article",
            deleted_at: Some("2026-12-01T00:00:00Z".to_owned()),
        })
        .await
        .expect("insert soft-deleted article");

        let resp = app
            .post("/graphql")
            .json(json!({
                "query": r#"
                    query VerticalSlice($onlyPublished: Boolean) {
                        allPosts: posts {
                            id
                            title
                            postTitle
                            body
                            published
                            votes
                        }
                        filteredPosts: posts(published: $onlyPublished) {
                            id
                            title
                        }
                        articles {
                            id
                            title
                        }
                    }
                "#,
                "variables": { "onlyPublished": true }
            }))
            .await;

        resp.assert_ok();
        let body = resp.json();
        assert!(body.get("errors").is_none(), "unexpected errors: {body:?}");

        assert_eq!(
            body["data"]["allPosts"],
            json!([
                {
                    "id": 1,
                    "title": "First Post",
                    "postTitle": "First Post",
                    "body": "Hello SQLite",
                    "published": true,
                    "votes": 42
                },
                {
                    "id": 2,
                    "title": "Draft Post",
                    "postTitle": "Draft Post",
                    "body": null,
                    "published": false,
                    "votes": 3
                }
            ])
        );

        assert_eq!(
            body["data"]["filteredPosts"],
            json!([
                {
                    "id": 1,
                    "title": "First Post"
                }
            ])
        );

        assert_eq!(
            body["data"]["articles"],
            json!([
                {
                    "id": 1,
                    "title": "Active Article"
                }
            ])
        );
    }
}
