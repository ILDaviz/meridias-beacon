//! Fase 8 end-to-end integration tests over HTTP `POST /graphql` for:
//! - `@whereConditions`: all 14 `SQLOperator`s, deeply nested boolean trees (`AND`/`OR`/`HAS`
//!   across 3 models), `columns` allowlists, `columnsEnum` `@enum(value: ...)`, custom
//!   `Operator`, and custom `@whereConditions(handler: "...")`
//! - `@whereHasConditions`: `condition`, `operator` (`EQ`, `GTE`, `LT`, `EQ` with `amount: 0`),
//!   and `amount`
//! - `@orderBy`: model columns (`ASC`/`DESC`), `columns` allowlist, `columnsEnum`, related model
//!   columns (`relations`), and relation aggregates (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`),
//!   combined with `@all`, `@first`, `@paginate`, and `@hasMany`
//! - `SchemaBuilder` & `SchemaValidator` Fase 8 rules under `--all-features` and
//!   `--no-default-features`.

use std::sync::Arc;

use meridias_beacon::ast::DocumentAST;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::provider::MeridiasBeaconRegistry;
use meridias_beacon::schema::{
    InMemorySchemaSourceProvider, SchemaBuilder, SchemaPrintOptions, SchemaPrinter, SchemaValidator,
};

#[test]
fn schema_validator_validates_fase8_directives_and_rejects_invalid_usages() {
    let valid_sdl = r#"
        enum UserSortCol {
            ID @enum(value: "id")
            NAME @enum(value: "name")
        }

        enum PostFilterCol {
            TITLE @enum(value: "title")
            VIEWS @enum(value: "views")
        }

        type Post {
            id: ID!
            title: String!
            views: Int!
        }

        type User {
            id: ID!
            name: String!
            posts: [Post!]!
        }

        type Query {
            users(
                where: String @whereConditions(columns: ["id", "name"])
                hasPosts: String @whereHasConditions(relation: "posts", columnsEnum: "PostFilterCol")
                doesntHavePosts: String @whereDoesntHaveConditions(relation: "posts", columnsEnum: "PostFilterCol")
                orderBy: String @orderBy(
                    columnsEnum: "UserSortCol",
                    relations: [
                        { relation: "posts", columns: ["views", "title"] }
                    ]
                )
            ): [User!]!
        }
    "#;

    let doc = DocumentAST::from_sdl(valid_sdl).expect("valid SDL");
    SchemaValidator::new()
        .validate(&doc)
        .expect("valid Fase 8 SDL passes validation");

    let invalid_cases = [
        (
            "both columns and columnsEnum on @whereConditions",
            r#"enum Col { ID } type Query { ping(w: String @whereConditions(columns: ["id"], columnsEnum: "Col")): String! }"#,
        ),
        (
            "empty columns list on @whereConditions",
            "type Query { ping(w: String @whereConditions(columns: [])): String! }",
        ),
        (
            "unknown columnsEnum on @whereConditions",
            r#"type Query { ping(w: String @whereConditions(columnsEnum: "MissingEnum")): String! }"#,
        ),
        (
            "empty handler on @whereConditions",
            r#"type Query { ping(w: String @whereConditions(handler: "")): String! }"#,
        ),
        (
            "both columns and columnsEnum on @whereHasConditions",
            r#"enum Col { TITLE } type Query { ping(h: String @whereHasConditions(columns: ["title"], columnsEnum: "Col")): String! }"#,
        ),
        (
            "empty relation on @whereHasConditions",
            r#"type Query { ping(h: String @whereHasConditions(relation: "")): String! }"#,
        ),
        (
            "both columns and columnsEnum on @whereDoesntHaveConditions",
            r#"enum Col { TITLE } type Query { ping(h: String @whereDoesntHaveConditions(columns: ["title"], columnsEnum: "Col")): String! }"#,
        ),
        (
            "empty relation on @whereDoesntHaveConditions",
            r#"type Query { ping(h: String @whereDoesntHaveConditions(relation: "")): String! }"#,
        ),
        (
            "unknown columnsEnum on @whereDoesntHaveConditions",
            r#"type Query { ping(h: String @whereDoesntHaveConditions(columnsEnum: "MissingEnum")): String! }"#,
        ),
        (
            "empty handler on @whereDoesntHaveConditions",
            r#"type Query { ping(h: String @whereDoesntHaveConditions(handler: "")): String! }"#,
        ),
        (
            "both columns and columnsEnum on @orderBy",
            r#"enum Col { ID } type Query { ping(o: String @orderBy(columns: ["id"], columnsEnum: "Col")): String! }"#,
        ),
        (
            "unknown columnsEnum on @orderBy",
            r#"type Query { ping(o: String @orderBy(columnsEnum: "NoSuchEnum")): String! }"#,
        ),
        (
            "empty relation name inside @orderBy relations",
            r#"type Query { ping(o: String @orderBy(relations: [{ relation: "" }])): String! }"#,
        ),
        (
            "unknown columnsEnum inside @orderBy relation",
            r#"type Query { ping(o: String @orderBy(relations: [{ relation: "posts", columnsEnum: "NoSuchEnum" }])): String! }"#,
        ),
    ];

    for (label, bad_sdl) in invalid_cases {
        let bad_doc = DocumentAST::from_sdl(bad_sdl)
            .unwrap_or_else(|e| panic!("test SDL `{label}` should parse cleanly: {e}"));
        let err = SchemaValidator::new()
            .validate(&bad_doc)
            .expect_err(&format!("expected validation failure for `{label}`"));
        assert!(
            matches!(
                err,
                MeridiasBeaconError::Validation { .. } | MeridiasBeaconError::Directive(_)
            ),
            "expected Validation/Directive error for `{label}`, got: {err:?}"
        );
    }
}

#[tokio::test]
async fn schema_builder_expands_fase8_placeholders_and_preserves_metadata() {
    let sdl = r#"
        enum UserSortCol {
            DISPLAY_NAME @enum(value: "name")
        }

        type Post {
            id: ID!
            title: String!
            views: Int!
        }

        type User {
            id: ID!
            name: String!
            posts(
                where: _ @whereConditions(columns: ["title", "views"])
                orderBy: _ @orderBy(columns: ["views", "id"])
            ): [Post!]!
        }

        type Query {
            users(
                where: _ @whereConditions
                filteredUsers: _ @whereConditions(columns: ["id", "name"])
                postsFilter: _ @whereHasConditions(relation: "posts", columns: ["views"])
                doesntHavePosts: _ @whereDoesntHaveConditions(columns: ["views"])
                orderBy: _ @orderBy(
                    columnsEnum: "UserSortCol",
                    relations: [{ relation: "posts", columns: ["views"] }]
                )
            ): [User!]!
        }
    "#;

    let source = Arc::new(InMemorySchemaSourceProvider::new("schema.graphql", sdl));
    let built = SchemaBuilder::new(source)
        .with_registry(MeridiasBeaconRegistry::default())
        .build()
        .await
        .expect("SchemaBuilder compiles Fase 8 placeholders cleanly");

    let printed = SchemaPrinter::print(built.schema(), SchemaPrintOptions::clean());
    assert!(printed.contains("input WhereConditions"));
    assert!(printed.contains("input WhereConditionsRelation"));
    assert!(printed.contains("enum SQLOperator"));
    assert!(printed.contains("enum QueryUsersFilteredUsersColumn"));
    assert!(printed.contains("input QueryUsersFilteredUsersWhereConditions"));
    assert!(printed.contains("input QueryUsersPostsFilterWhereHasConditions"));
    assert!(printed.contains("input QueryUsersDoesntHavePostsWhereDoesntHaveConditions"));
    assert!(printed.contains("input QueryUsersOrderByOrderByClause"));
    assert!(printed.contains("input QueryUsersOrderByPostsOrderByRelation"));
    assert!(printed.contains("input UserPostsOrderByOrderByClause"));

    assert!(
        built
            .metadata()
            .contains_key("order_by.Query.users.orderBy"),
        "ExecutableSchema must preserve OrderByManipulator metadata"
    );
    assert!(
        built
            .metadata()
            .contains_key("whereHasConditions:Query.users.postsFilter"),
        "ExecutableSchema must preserve WhereHasConditionsManipulator metadata"
    );
    assert!(
        built
            .metadata()
            .contains_key("whereDoesntHaveConditions:Query.users.doesntHavePosts"),
        "ExecutableSchema must preserve WhereDoesntHaveConditionsManipulator metadata"
    );
}

#[cfg(feature = "database")]
mod db_tests {
    use std::sync::Arc;

    use laravel::Application;
    use laravel::db::{Condition, DatabaseManager, col};
    use laravel::model::{BelongsTo, HasMany, HasOne, create, model};
    use meridias_beacon::Result;
    use meridias_beacon::config::WhereConditionsConfig;
    use meridias_beacon::orm::json_to_db_value;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use meridias_beacon::where_conditions::{Operator, WhereConditionNode};
    use serde_json::{Value as JsonValue, json};

    #[meridias_beacon::model]
    #[model(table = "p8e_users")]
    pub struct P8eUser {
        pub id: i64,
        pub name: String,
        pub role: String,
        pub score: i64,
        pub bio_note: Option<String>,
        pub vip: bool,

        #[has_one(foreign_key = "user_id", local_key = "id")]
        pub profile: HasOne<Option<P8eProfile>>,

        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<P8ePost>,
    }

    #[meridias_beacon::model]
    #[model(table = "p8e_profiles")]
    pub struct P8eProfile {
        pub id: i64,
        pub user_id: i64,
        pub city: String,
        pub rating: i64,

        #[belongs_to(foreign_key = "user_id", owner_key = "id")]
        pub user: BelongsTo<P8eUser>,
    }

    #[meridias_beacon::model]
    #[model(table = "p8e_posts")]
    pub struct P8ePost {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub views: i64,
        pub published: bool,

        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: BelongsTo<P8eUser>,

        #[has_many(foreign_key = "post_id", local_key = "id")]
        pub comments: HasMany<P8eComment>,
    }

    #[meridias_beacon::model]
    #[model(table = "p8e_comments")]
    pub struct P8eComment {
        pub id: i64,
        pub post_id: i64,
        pub body: String,
        pub likes: i64,
    }

    /// Custom `Operator` demonstrating `Operator` trait + `WhereConditionsConfig::allow_custom_operators`.
    #[derive(Debug)]
    struct ExtendedSqlOperator;

    impl Operator for ExtendedSqlOperator {
        fn enum_definition(&self) -> &str {
            r#"
enum ExtendedOperator {
    EQ
    GT
    IN_RANGE_ZERO_TO_N
}
"#
        }

        fn enum_name(&self) -> &str {
            "ExtendedOperator"
        }

        fn default_operator(&self) -> &str {
            "EQ"
        }

        fn is_valid_operator(&self, operator: &str) -> bool {
            matches!(operator, "EQ" | "GT" | "IN_RANGE_ZERO_TO_N")
        }

        fn apply_condition(
            &self,
            column: &str,
            operator: &str,
            value: Option<&JsonValue>,
        ) -> Result<Condition> {
            match operator {
                "EQ" => Ok(match value {
                    Some(v) if !v.is_null() => col(column).eq(json_to_db_value(v)),
                    _ => col(column).is_null(),
                }),
                "GT" => {
                    let v = value.ok_or_else(|| {
                        meridias_beacon::error::MeridiasBeaconError::Execution(
                            "GT requires a value".to_owned(),
                        )
                    })?;
                    Ok(col(column).gt(json_to_db_value(v)))
                }
                "IN_RANGE_ZERO_TO_N" => {
                    let max = value.and_then(JsonValue::as_i64).unwrap_or(0);
                    Ok(col(column).between(json_to_db_value(&json!(0)), json_to_db_value(&json!(max))))
                }
                other => Err(meridias_beacon::error::MeridiasBeaconError::Execution(format!(
                    "Unsupported custom operator {other}"
                ))),
            }
        }
    }

    const PHASE8_SDL: &str = r#"
        enum UserAllowedCol {
            ID @enum(value: "id")
            DISPLAY_NAME @enum(value: "name")
            SCORE @enum(value: "score")
        }

        enum PostSortCol {
            ID @enum(value: "id")
            VIEWS @enum(value: "views")
        }

        enum PostAllowedCol {
            TITLE @enum(value: "title")
            VIEWS @enum(value: "views")
            IS_PUBLISHED @enum(value: "published")
        }

        type CommentView @model(class: "P8eComment") {
            id: Int!
            post_id: Int!
            body: String!
            likes: Int!
        }

        type PostView @model(class: "P8ePost") {
            id: Int!
            author_id: Int!
            title: String!
            views: Int!
            published: Boolean!
            author: UserView! @belongsTo
            comments: [CommentView!]! @hasMany
        }

        type ProfileView @model(class: "P8eProfile") {
            id: Int!
            user_id: Int!
            city: String!
            rating: Int!
        }

        type UserView @model(class: "P8eUser") {
            id: Int!
            name: String!
            role: String!
            score: Int!
            bio_note: String
            vip: Boolean!
            profile: ProfileView @hasOne
            posts(orderBy: _ @orderBy(relations: [{ relation: "comments", columns: ["likes"] }])): [PostView!]! @hasMany
        }

        type Query {
            users(
                where: _ @whereConditions
                postsFilter: _ @whereHasConditions(relation: "posts")
                doesntHavePosts: _ @whereDoesntHaveConditions
                doesntHavePostComment: _ @whereDoesntHaveConditions(relation: "posts.comments")
                doesntHavePostsCols: _ @whereDoesntHaveConditions(relation: "posts", columns: ["views", "published"])
                doesntHavePostsEnum: _ @whereDoesntHaveConditions(relation: "posts", columnsEnum: "PostAllowedCol")
                orderBy: _ @orderBy(
                    relations: [
                        { relation: "profile", columns: ["city", "rating"] },
                        { relation: "posts", columns: ["views", "title"] }
                    ]
                )
            ): [UserView!]! @all(model: "P8eUser")

            usersPaginated(
                where: _ @whereConditions
                orderBy: _ @orderBy(
                    relations: [
                        { relation: "posts", columns: ["views"] }
                    ]
                )
            ): [UserView!]! @paginate(model: "P8eUser", defaultCount: 2, maxCount: 10)

            usersConn(
                where: _ @whereConditions
                orderBy: _ @orderBy(
                    relations: [
                        { relation: "posts", columns: ["views"] }
                    ]
                )
            ): [UserView!]! @paginate(model: "P8eUser", type: CONNECTION, defaultCount: 3, maxCount: 10)

            topUser(
                orderBy: _ @orderBy(
                    relations: [{ relation: "posts", columns: ["views"] }]
                )
            ): UserView @first(model: "P8eUser")

            restrictedUsers(
                where: _ @whereConditions(columns: ["name", "score"])
                whereEnum: _ @whereConditions(columnsEnum: "UserAllowedCol")
                orderByCols: _ @orderBy(columns: ["id", "name"])
                orderByEnum: _ @orderBy(columnsEnum: "UserAllowedCol")
            ): [UserView!]! @all(model: "P8eUser")

            customHandledUsers(
                where: _ @whereConditions(handler: "vip_only_wrapper")
            ): [UserView!]! @all(model: "P8eUser")

            customHandledDoesntHaveUsers(
                doesntHavePosts: _ @whereDoesntHaveConditions(handler: "assert_lt_one_wrapper")
            ): [UserView!]! @all(model: "P8eUser")
        }
    "#;

    fn sqlite_phase8_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(PHASE8_SDL)
                        .register_where_conditions_handler(
                            "vip_only_wrapper",
                            |node: WhereConditionNode, _cfg| {
                                let vip_guard = WhereConditionNode::leaf("vip", "EQ", Some(json!(true)));
                                if node.is_empty() {
                                    Ok(vip_guard)
                                } else {
                                    Ok(WhereConditionNode::and(vec![node, vip_guard]))
                                }
                            },
                        )
                        .register_where_conditions_handler(
                            "assert_lt_one_wrapper",
                            |node: WhereConditionNode, _cfg| {
                                let has = node.has.as_deref().expect("HAS node");
                                assert_eq!(has.operator, "LT");
                                assert_eq!(has.amount, 1);
                                Ok(node)
                            },
                        ),
                );
            })
            .create()
    }

    fn sqlite_custom_operator_app() -> Application {
        let custom_sdl = r#"
            type UserView @model(class: "P8eUser") {
                id: Int!
                name: String!
                score: Int!
            }

            type Query {
                users(where: _ @whereConditions): [UserView!]! @all(model: "P8eUser")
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
                        .schema_sdl(custom_sdl)
                        .where_conditions(WhereConditionsConfig {
                            allow_custom_operators: true,
                        })
                        .register_where_operator(Arc::new(ExtendedSqlOperator)),
                );
            })
            .create()
    }

    async fn seed_phase8_data(app: &Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("p8e_users", |t| {
                t.id();
                t.string("name");
                t.string("role");
                t.integer("score");
                t.string("bio_note").nullable();
                t.boolean("vip");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p8e_profiles", |t| {
                t.id();
                t.integer("user_id");
                t.string("city");
                t.integer("rating");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p8e_posts", |t| {
                t.id();
                t.integer("author_id");
                t.string("title");
                t.integer("views");
                t.boolean("published");
            })
            .await
            .unwrap();
        conn.schema()
            .create("p8e_comments", |t| {
                t.id();
                t.integer("post_id");
                t.string("body");
                t.integer("likes");
            })
            .await
            .unwrap();

        // User 1: Alice — 2 posts (views: 100, 20 -> SUM=120, AVG=60, MIN=20, MAX=100, COUNT=2)
        let u1 = create!(P8eUser {
            name: "Alice".to_owned(),
            role: "admin".to_owned(),
            score: 10,
            bio_note: Some("Lead".to_owned()),
            vip: true,
        })
        .await
        .unwrap();
        create!(P8eProfile {
            user_id: u1.id,
            city: "Zurich".to_owned(),
            rating: 5,
        })
        .await
        .unwrap();
        let p1 = create!(P8ePost {
            author_id: u1.id,
            title: "Rust Async".to_owned(),
            views: 100,
            published: true,
        })
        .await
        .unwrap();
        let p2 = create!(P8ePost {
            author_id: u1.id,
            title: "GraphQL Tips".to_owned(),
            views: 20,
            published: false,
        })
        .await
        .unwrap();
        create!(P8eComment {
            post_id: p1.id,
            body: "great post!".to_owned(),
            likes: 10,
        })
        .await
        .unwrap();
        create!(P8eComment {
            post_id: p1.id,
            body: "nice".to_owned(),
            likes: 5,
        })
        .await
        .unwrap();
        create!(P8eComment {
            post_id: p2.id,
            body: "helpful".to_owned(),
            likes: 1,
        })
        .await
        .unwrap();

        // User 2: Bob — 3 posts (views: 30, 40, 200 -> SUM=270, AVG=90, MIN=30, MAX=200, COUNT=3)
        let u2 = create!(P8eUser {
            name: "Bob".to_owned(),
            role: "editor".to_owned(),
            score: 50,
            bio_note: None,
            vip: false,
        })
        .await
        .unwrap();
        create!(P8eProfile {
            user_id: u2.id,
            city: "Amsterdam".to_owned(),
            rating: 3,
        })
        .await
        .unwrap();
        let p3 = create!(P8ePost {
            author_id: u2.id,
            title: "SQLite Scaling".to_owned(),
            views: 30,
            published: true,
        })
        .await
        .unwrap();
        create!(P8ePost {
            author_id: u2.id,
            title: "Schema Design".to_owned(),
            views: 40,
            published: true,
        })
        .await
        .unwrap();
        create!(P8ePost {
            author_id: u2.id,
            title: "Batch Loading".to_owned(),
            views: 200,
            published: true,
        })
        .await
        .unwrap();
        create!(P8eComment {
            post_id: p3.id,
            body: "ok".to_owned(),
            likes: 2,
        })
        .await
        .unwrap();

        // User 3: Carol — 1 post (views: 5 -> SUM=5, AVG=5, MIN=5, MAX=5, COUNT=1)
        let u3 = create!(P8eUser {
            name: "Carol".to_owned(),
            role: "member".to_owned(),
            score: 80,
            bio_note: Some("Writer".to_owned()),
            vip: false,
        })
        .await
        .unwrap();
        create!(P8eProfile {
            user_id: u3.id,
            city: "Berlin".to_owned(),
            rating: 9,
        })
        .await
        .unwrap();
        create!(P8ePost {
            author_id: u3.id,
            title: "Short Note".to_owned(),
            views: 5,
            published: false,
        })
        .await
        .unwrap();

        // User 4: Dave — 0 posts, vip=true
        let u4 = create!(P8eUser {
            name: "Dave".to_owned(),
            role: "guest".to_owned(),
            score: 120,
            bio_note: None,
            vip: true,
        })
        .await
        .unwrap();
        create!(P8eProfile {
            user_id: u4.id,
            city: "Milan".to_owned(),
            rating: 1,
        })
        .await
        .unwrap();
    }

    fn extract_names(data: &JsonValue, field: &str) -> Vec<String> {
        data[field]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[laravel::test(app = sqlite_phase8_app)]
    async fn http_where_conditions_all_14_operators_and_deep_boolean_trees(app: Application) {
        seed_phase8_data(&app).await;

        // 1. All 14 SQLOperators over HTTP POST /graphql
        let ops_cases = [
            (r#"{ column: "name", operator: EQ, value: "Alice" }"#, vec!["Alice"]),
            (r#"{ column: "role", operator: NEQ, value: "admin" }"#, vec!["Bob", "Carol", "Dave"]),
            (r#"{ column: "score", operator: GT, value: 50 }"#, vec!["Carol", "Dave"]),
            (r#"{ column: "score", operator: GTE, value: 50 }"#, vec!["Bob", "Carol", "Dave"]),
            (r#"{ column: "score", operator: LT, value: 50 }"#, vec!["Alice"]),
            (r#"{ column: "score", operator: LTE, value: 50 }"#, vec!["Alice", "Bob"]),
            (r#"{ column: "name", operator: LIKE, value: "%o%" }"#, vec!["Bob", "Carol"]),
            (r#"{ column: "name", operator: NOT_LIKE, value: "%o%" }"#, vec!["Alice", "Dave"]),
            (r#"{ column: "role", operator: IN, value: ["admin", "guest"] }"#, vec!["Alice", "Dave"]),
            (r#"{ column: "role", operator: NOT_IN, value: ["admin", "guest"] }"#, vec!["Bob", "Carol"]),
            (r#"{ column: "score", operator: BETWEEN, value: [20, 90] }"#, vec!["Bob", "Carol"]),
            (r#"{ column: "score", operator: NOT_BETWEEN, value: [20, 90] }"#, vec!["Alice", "Dave"]),
            (r#"{ column: "bio_note", operator: IS_NULL }"#, vec!["Bob", "Dave"]),
            (r#"{ column: "bio_note", operator: IS_NOT_NULL }"#, vec!["Alice", "Carol"]),
        ];

        for (where_expr, expected) in ops_cases {
            let query = format!(
                r#"{{ users(where: {where_expr}, orderBy: [{{ column: "id", order: ASC }}]) {{ name }} }}"#
            );
            let data = app.graphql(query).await.assert_graphql_ok().graphql_data();
            let got = extract_names(&data, "users");
            assert_eq!(got, expected, "mismatch for operator query: {where_expr}");
        }

        // 2. Deeply nested boolean tree: AND inside OR inside AND + HAS inside OR + 3-level HAS inside HAS (`User -> posts -> comments`)
        let tree_query = r#"{
            users(
                where: {
                    AND: [
                        {
                            OR: [
                                {
                                    AND: [
                                        { column: "score", operator: GTE, value: 80 },
                                        { column: "vip", operator: EQ, value: true }
                                    ]
                                },
                                {
                                    HAS: {
                                        relation: "posts",
                                        condition: {
                                            HAS: {
                                                relation: "comments",
                                                condition: { column: "body", operator: LIKE, value: "%great%" }
                                            }
                                        }
                                    }
                                }
                            ]
                        },
                        { column: "role", operator: NEQ, value: "nobody" }
                    ]
                },
                orderBy: [{ column: "id", order: ASC }]
            ) { name }
        }"#;
        let tree_data = app.graphql(tree_query).await.assert_graphql_ok().graphql_data();
        // Matches Alice (3-level HAS comment "%great%") and Dave (score >= 80 AND vip == true)
        assert_eq!(extract_names(&tree_data, "users"), vec!["Alice", "Dave"]);

        // 3. `@whereHasConditions` with condition, operator (`EQ`, `GTE`, `LT`, `EQ` amount: 0)
        let exact_zero = app
            .graphql(r#"{ users(postsFilter: { operator: EQ, amount: 0 }) { name } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(extract_names(&exact_zero, "users"), vec!["Dave"]);

        let published_gte2 = app
            .graphql(
                r#"{
                    users(
                        postsFilter: {
                            operator: GTE,
                            amount: 2,
                            condition: { column: "published", operator: EQ, value: true }
                        }
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(extract_names(&published_gte2, "users"), vec!["Bob"]);

        let lt_two = app
            .graphql(
                r#"{
                    users(
                        postsFilter: { operator: LT, amount: 2 },
                        orderBy: [{ column: "id", order: ASC }]
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(extract_names(&lt_two, "users"), vec!["Carol", "Dave"]);
    }

    #[laravel::test(app = sqlite_phase8_app)]
    async fn http_security_allowlists_columns_enum_and_custom_handler(app: Application) {
        seed_phase8_data(&app).await;

        // 1. Valid `columns` & `columnsEnum` queries on `@whereConditions` and `@orderBy`
        let ok_data = app
            .graphql(
                r#"{
                    restrictedUsers(
                        where: { column: NAME, operator: EQ, value: "Alice" },
                        whereEnum: { column: DISPLAY_NAME, operator: EQ, value: "Alice" },
                        orderByCols: [{ column: ID, order: ASC }],
                        orderByEnum: [{ column: DISPLAY_NAME, order: ASC }]
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(extract_names(&ok_data, "restrictedUsers"), vec!["Alice"]);

        // 2. Unauthorized column in `@whereConditions(columns: ...)` via dynamic JSON variable fails cleanly
        let bad_where = app
            .graphql_with_variables(
                "query ($w: QueryRestrictedUsersWhereWhereConditions) { restrictedUsers(where: $w) { name } }",
                json!({ "w": { "column": "role", "operator": "EQ", "value": "admin" } }),
            )
            .await;
        assert!(
            !bad_where.graphql_errors().is_empty(),
            "unauthorized column `role` must be rejected"
        );

        // Unauthorized column in `@orderBy(columns: ...)` via variable fails cleanly
        let bad_order = app
            .graphql_with_variables(
                "query ($o: [QueryRestrictedUsersOrderByColsOrderByClause!]) { restrictedUsers(orderByCols: $o) { name } }",
                json!({ "o": [{ "column": "score", "order": "DESC" }] }),
            )
            .await;
        assert!(
            !bad_order.graphql_errors().is_empty(),
            "unauthorized orderBy column `score` must be rejected"
        );

        // 3. Named `@whereConditions(handler: "vip_only_wrapper")` injects `vip = true`
        let handled = app
            .graphql(
                r#"{
                    customHandledUsers(where: { column: "score", operator: GTE, value: 0 }) {
                        name vip
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            extract_names(&handled, "customHandledUsers"),
            vec!["Alice", "Dave"]
        );
    }

    #[laravel::test(app = sqlite_custom_operator_app)]
    async fn http_custom_where_operator_executes_end_to_end(app: Application) {
        seed_phase8_data(&app).await;

        let data = app
            .graphql(
                r#"{
                    users(where: { column: "score", operator: IN_RANGE_ZERO_TO_N, value: 60 }) {
                        name score
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(extract_names(&data, "users"), vec!["Alice", "Bob"]);
    }

    #[laravel::test(app = sqlite_phase8_app)]
    async fn http_order_by_columns_relations_aggregates_with_paginate_and_has_many(
        app: Application,
    ) {
        seed_phase8_data(&app).await;

        // 1. Order by related model column (`profile.city` ASC)
        let by_city = app
            .graphql(
                r#"{
                    users(orderBy: [{ profile: { column: CITY }, order: ASC }]) {
                        name
                        profile { city }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            extract_names(&by_city, "users"),
            vec!["Bob", "Carol", "Dave", "Alice"] // Amsterdam, Berlin, Milan, Zurich
        );

        // 2. All 5 relation aggregates on `posts`: COUNT, SUM, AVG, MIN, MAX
        //    Values across users:
        //    - Alice: COUNT=2, SUM=120, AVG=60, MIN=20, MAX=100
        //    - Bob:   COUNT=3, SUM=270, AVG=90, MIN=30, MAX=200
        //    - Carol: COUNT=1, SUM=5,   AVG=5,  MIN=5,  MAX=5
        //    - Dave:  COUNT=0, SUM/AVG/MIN/MAX=null (nulls sort last/first cleanly)
        let by_count = app
            .graphql(r#"{ users(orderBy: [{ posts: { aggregate: COUNT }, order: DESC }]) { name } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            extract_names(&by_count, "users"),
            vec!["Bob", "Alice", "Carol", "Dave"]
        );

        for agg in ["SUM", "AVG", "MIN", "MAX"] {
            let q = format!(
                r#"{{ users(orderBy: [{{ posts: {{ aggregate: {agg}, column: VIEWS }}, order: DESC }}]) {{ name }} }}"#
            );
            let res = app.graphql(q).await.assert_graphql_ok().graphql_data();
            let names = extract_names(&res, "users");
            assert_eq!(
                &names[0..3],
                &["Bob", "Alice", "Carol"],
                "failed {agg} descending order: {names:?}"
            );
        }

        // 3. Relation aggregate ordering combined with `@first`, `@paginate(PAGINATOR)`, and `@paginate(CONNECTION)`
        let top = app
            .graphql(r#"{ topUser(orderBy: [{ posts: { aggregate: SUM, column: VIEWS }, order: DESC }]) { name } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(top["topUser"]["name"], json!("Bob"));

        let pag = app
            .graphql(
                r#"{
                    usersPaginated(
                        first: 2,
                        page: 1,
                        orderBy: [{ posts: { aggregate: COUNT }, order: DESC }]
                    ) {
                        paginatorInfo { total count hasMorePages }
                        data { name }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(pag["usersPaginated"]["paginatorInfo"]["total"], json!(4));
        assert_eq!(
            extract_names(&pag["usersPaginated"], "data"),
            vec!["Bob", "Alice"]
        );

        let conn = app
            .graphql(
                r#"{
                    usersConn(
                        first: 2,
                        orderBy: [{ posts: { aggregate: MAX, column: VIEWS }, order: DESC }]
                    ) {
                        pageInfo { total count hasNextPage }
                        edges { node { name } }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(conn["usersConn"]["pageInfo"]["total"], json!(4));
        assert_eq!(conn["usersConn"]["edges"][0]["node"]["name"], json!("Bob"));
        assert_eq!(conn["usersConn"]["edges"][1]["node"]["name"], json!("Alice"));

        // 4. `@orderBy` inside nested `@hasMany` (`user.posts` ordered by comment `COUNT` ASC)
        let nested_rel_order = app
            .graphql(
                r#"{
                    users(where: { column: "name", operator: EQ, value: "Alice" }) {
                        posts(orderBy: [{ comments: { aggregate: COUNT }, order: ASC }]) {
                            title
                        }
                    }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        let alice_posts: Vec<String> = nested_rel_order["users"][0]["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["title"].as_str().unwrap().to_owned())
            .collect();
        // "GraphQL Tips" has 1 comment; "Rust Async" has 2 comments
        assert_eq!(alice_posts, vec!["GraphQL Tips", "Rust Async"]);
    }

    #[laravel::test(app = sqlite_phase8_app)]
    async fn http_where_doesnt_have_conditions_e2e(app: Application) {
        seed_phase8_data(&app).await;

        // 1. Empty object `{}` returns only users without any posts
        let no_posts = app
            .graphql(r#"{ users(doesntHavePosts: {}, orderBy: [{ column: "id", order: ASC }]) { name } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(extract_names(&no_posts, "users"), vec!["Dave"]);

        // 2. `null` leaves the query unchanged
        let null_filter = app
            .graphql(r#"{ users(doesntHavePosts: null, orderBy: [{ column: "id", order: ASC }]) { name } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            extract_names(&null_filter, "users"),
            vec!["Alice", "Bob", "Carol", "Dave"]
        );

        // 3. Inferred relation (`doesntHavePosts` -> `posts`) with direct leaf condition
        // Alice and Bob have published posts; Carol only has an unpublished post; Dave has none.
        let no_published = app
            .graphql(
                r#"{
                    users(
                        doesntHavePosts: { column: "published", operator: EQ, value: true },
                        orderBy: [{ column: "id", order: ASC }]
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(extract_names(&no_published, "users"), vec!["Carol", "Dave"]);

        // 4. Nested AND/OR condition tree on related model
        let no_big_published = app
            .graphql(
                r#"{
                    users(
                        doesntHavePosts: {
                            AND: [
                                { column: "published", operator: EQ, value: true },
                                { column: "views", operator: GTE, value: 100 }
                            ]
                        },
                        orderBy: [{ column: "id", order: ASC }]
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            extract_names(&no_big_published, "users"),
            vec!["Carol", "Dave"]
        );

        // 5. Nested HAS inside `@whereDoesntHaveConditions`
        // Only Alice has a post with a comment having likes >= 10.
        let no_viral_comment = app
            .graphql(
                r#"{
                    users(
                        doesntHavePosts: {
                            HAS: {
                                relation: "comments",
                                condition: { column: "likes", operator: GTE, value: 10 }
                            }
                        },
                        orderBy: [{ column: "id", order: ASC }]
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            extract_names(&no_viral_comment, "users"),
            vec!["Bob", "Carol", "Dave"]
        );

        // 6. Dot notation `relation: "posts.comments"`
        let no_great_comment = app
            .graphql(
                r#"{
                    users(
                        doesntHavePostComment: { column: "body", operator: LIKE, value: "%great%" },
                        orderBy: [{ column: "id", order: ASC }]
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            extract_names(&no_great_comment, "users"),
            vec!["Bob", "Carol", "Dave"]
        );

        // 7. `columns` allowlist: valid enum member works, disallowed column rejected
        let cols_ok = app
            .graphql(
                r#"{
                    users(
                        doesntHavePostsCols: { column: PUBLISHED, operator: EQ, value: true },
                        orderBy: [{ column: "id", order: ASC }]
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(extract_names(&cols_ok, "users"), vec!["Carol", "Dave"]);

        let cols_bad = app
            .graphql_with_variables(
                "query ($d: QueryUsersDoesntHavePostsColsWhereDoesntHaveConditions) { users(doesntHavePostsCols: $d) { name } }",
                json!({ "d": { "column": "title", "operator": "EQ", "value": "Rust Async" } }),
            )
            .await;
        assert!(
            !cols_bad.graphql_errors().is_empty(),
            "disallowed column `title` must be rejected"
        );

        // 8. `columnsEnum` with `@enum(value: ...)`: valid enum member works, disallowed column rejected
        let enum_ok = app
            .graphql(
                r#"{
                    users(
                        doesntHavePostsEnum: { column: IS_PUBLISHED, operator: EQ, value: true },
                        orderBy: [{ column: "id", order: ASC }]
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(extract_names(&enum_ok, "users"), vec!["Carol", "Dave"]);

        let enum_bad = app
            .graphql_with_variables(
                "query ($d: QueryUsersDoesntHavePostsEnumWhereDoesntHaveConditions) { users(doesntHavePostsEnum: $d) { name } }",
                json!({ "d": { "column": "secret", "operator": "EQ", "value": "x" } }),
            )
            .await;
        assert!(
            !enum_bad.graphql_errors().is_empty(),
            "disallowed column `secret` must be rejected"
        );

        // 9. Custom handler receives `HAS` node with `operator: "LT"` and `amount: 1`
        let custom_handled = app
            .graphql(
                r#"{
                    customHandledDoesntHaveUsers(
                        doesntHavePosts: { column: "published", operator: EQ, value: true }
                    ) { name }
                }"#,
            )
            .await
            .assert_graphql_ok()
            .graphql_data();
        let mut names = extract_names(&custom_handled, "customHandledDoesntHaveUsers");
        names.sort();
        assert_eq!(names, vec!["Carol", "Dave"]);
    }
}
