//! Fase 8 tests for `@orderBy`:
//! - `OrderByManipulator` (unrestricted, `columns` allowlist, `columnsEnum`, `relations` + aggregates)
//! - Runtime `OrderByHandler` allowlist, `@enum(value: ...)` resolution, and validation errors
//! - SQLite sorting via `apply_column_orders` and batched `sort_objects_by_relations`
//!   (related columns + `COUNT`, `SUM`, `AVG`, `MIN`, `MAX`, multi-key, soft-delete awareness).

use apollo_compiler::schema::ExtendedType;
use meridias_beacon::ast::{ASTBuilder, DocumentAST};
use meridias_beacon::error::{ClientSafe, MeridiasBeaconError};
use meridias_beacon::execution::{Argument, ArgumentType, NamedType};
use meridias_beacon::order_by::{
    OrderByAggregate, OrderByClause, OrderByDirectiveConfig, OrderByHandler, OrderByManipulator,
    OrderByRelationConfig, SortDirection,
};
use meridias_beacon::scalars::{EnumRegistry, LaravelEnumType};
use serde_json::json;

#[test]
fn order_by_manipulator_unrestricted_generates_generic_clause_and_rewrites_placeholder() {
    let sdl = r#"
        type Post {
            id: ID!
            title: String!
        }

        type Query {
            posts(orderBy: _ @orderBy): [Post!]!
        }
    "#;

    let mut builder = ASTBuilder::new();
    OrderByManipulator::new().register_on_builder(&mut builder);
    let doc = builder.build(sdl).expect("build unrestricted @orderBy");
    let valid = doc.validate().expect("valid schema");

    // Argument type rewritten to `[OrderByClause!]`.
    let query_obj = match valid.types.get("Query").expect("Query") {
        ExtendedType::Object(o) => o,
        other => panic!("expected Query object, got {other:?}"),
    };
    let arg = &query_obj.fields.get("posts").expect("posts").arguments[0];
    assert_eq!(arg.ty.to_string(), "[OrderByClause!]");

    // Generic `OrderByClause` generated with required `column: String!` and `order: SortOrder!`.
    let clause = match valid.types.get("OrderByClause").expect("OrderByClause") {
        ExtendedType::InputObject(i) => i,
        other => panic!("expected InputObject, got {other:?}"),
    };
    assert_eq!(
        clause.fields.get("column").expect("column").ty.to_string(),
        "String!"
    );
    assert_eq!(
        clause.fields.get("order").expect("order").ty.to_string(),
        "SortOrder!"
    );
    assert!(doc.metadata.contains_key("order_by.Query.posts.orderBy"));
}

#[test]
fn order_by_manipulator_columns_allowlist_generates_scoped_enum_and_clause() {
    let sdl = r#"
        type Post {
            id: ID!
            title: String!
            created_at: String!
            secret_score: Int!
        }

        type Query {
            posts(orderBy: _ @orderBy(columns: ["title", "created_at"])): [Post!]!
        }
    "#;

    let mut builder = ASTBuilder::new();
    OrderByManipulator::new().register_on_builder(&mut builder);
    let doc = builder.build(sdl).expect("build columns @orderBy");
    let valid = doc.validate().expect("valid schema");

    let enum_def = match valid
        .types
        .get("QueryPostsOrderByOrderByColumn")
        .expect("generated column enum")
    {
        ExtendedType::Enum(e) => e,
        other => panic!("expected Enum, got {other:?}"),
    };
    assert_eq!(enum_def.values.len(), 2);
    assert!(enum_def.values.contains_key("TITLE"));
    assert!(enum_def.values.contains_key("CREATED_AT"));
    assert!(!enum_def.values.contains_key("SECRET_SCORE"));

    let clause = match valid
        .types
        .get("QueryPostsOrderByOrderByClause")
        .expect("generated clause")
    {
        ExtendedType::InputObject(i) => i,
        other => panic!("expected InputObject, got {other:?}"),
    };
    assert_eq!(
        clause.fields.get("column").expect("column").ty.to_string(),
        "QueryPostsOrderByOrderByColumn!"
    );

    let meta = OrderByHandler::metadata_for_argument(&doc.metadata, "Query", "posts", "orderBy")
        .expect("orderBy metadata");
    assert_eq!(
        meta.enum_value_map.get("CREATED_AT").map(String::as_str),
        Some("created_at")
    );
    assert_eq!(
        meta.allowed_columns.as_deref(),
        Some(&["title".to_owned(), "created_at".to_owned()][..])
    );
}

#[test]
fn order_by_manipulator_columns_enum_and_validation_errors() {
    let valid_sdl = r#"
        enum PostSortColumn {
            TITLE @enum(value: "title")
            PUBLISHED @enum(value: "published_at")
        }

        type Post {
            id: ID!
            title: String!
        }

        type Query {
            posts(orderBy: _ @orderBy(columnsEnum: "PostSortColumn")): [Post!]!
        }
    "#;

    let mut builder = ASTBuilder::new();
    OrderByManipulator::new().register_on_builder(&mut builder);
    let doc = builder.build(valid_sdl).expect("build columnsEnum");
    let valid = doc.validate().expect("valid schema");

    let clause = match valid
        .types
        .get("QueryPostsOrderByOrderByClause")
        .expect("generated clause")
    {
        ExtendedType::InputObject(i) => i,
        other => panic!("expected InputObject, got {other:?}"),
    };
    assert_eq!(
        clause.fields.get("column").expect("column").ty.to_string(),
        "PostSortColumn!"
    );

    // Missing columnsEnum must fail.
    let missing_enum_sdl = r#"
        type Post { id: ID! }
        type Query {
            posts(orderBy: _ @orderBy(columnsEnum: "MissingEnum")): [Post!]!
        }
    "#;
    let err = builder.build(missing_enum_sdl).unwrap_err();
    assert!(
        matches!(err, MeridiasBeaconError::Definition(_)),
        "expected Definition error, got {err:?}"
    );

    // Mutually exclusive columns + columnsEnum must fail.
    let both_sdl = r#"
        enum PostSortColumn { TITLE }
        type Post { id: ID! }
        type Query {
            posts(orderBy: _ @orderBy(columns: ["id"], columnsEnum: "PostSortColumn")): [Post!]!
        }
    "#;
    let err = builder.build(both_sdl).unwrap_err();
    assert!(
        matches!(err, MeridiasBeaconError::Directive(_)),
        "expected Directive error, got {err:?}"
    );
}

#[test]
fn order_by_manipulator_relations_makes_top_level_column_optional_and_generates_relation_inputs() {
    let sdl = r#"
        enum TagSortColumn {
            SLUG @enum(value: "slug")
        }

        type Post {
            id: ID!
            title: String!
        }

        type Query {
            posts(
                orderBy: _ @orderBy(
                    columns: ["title"]
                    relations: [
                        { relation: "author", columns: ["name"] }
                        { relation: "comments" }
                        { relation: "tags", columnsEnum: "TagSortColumn" }
                    ]
                )
            ): [Post!]!
        }
    "#;

    let mut builder = ASTBuilder::new();
    OrderByManipulator::new().register_on_builder(&mut builder);
    let doc = builder.build(sdl).expect("build relations @orderBy");
    let valid = doc.validate().expect("valid schema");

    let clause = match valid
        .types
        .get("QueryPostsOrderByOrderByClause")
        .expect("clause")
    {
        ExtendedType::InputObject(i) => i,
        other => panic!("expected InputObject, got {other:?}"),
    };
    // Top-level `column` must be nullable because `relations` are present!
    assert_eq!(
        clause.fields.get("column").expect("column").ty.to_string(),
        "QueryPostsOrderByOrderByColumn"
    );
    assert_eq!(
        clause.fields.get("order").expect("order").ty.to_string(),
        "SortOrder!"
    );
    assert_eq!(
        clause.fields.get("author").expect("author").ty.to_string(),
        "QueryPostsOrderByAuthorOrderByRelation"
    );
    assert_eq!(
        clause
            .fields
            .get("comments")
            .expect("comments")
            .ty
            .to_string(),
        "QueryPostsOrderByCommentsOrderByRelation"
    );
    assert_eq!(
        clause.fields.get("tags").expect("tags").ty.to_string(),
        "QueryPostsOrderByTagsOrderByRelation"
    );

    let author_rel = match valid
        .types
        .get("QueryPostsOrderByAuthorOrderByRelation")
        .expect("author relation input")
    {
        ExtendedType::InputObject(i) => i,
        other => panic!("expected InputObject, got {other:?}"),
    };
    assert_eq!(
        author_rel
            .fields
            .get("aggregate")
            .expect("aggregate")
            .ty
            .to_string(),
        "AggregateFunction"
    );
    assert_eq!(
        author_rel
            .fields
            .get("column")
            .expect("column")
            .ty
            .to_string(),
        "QueryPostsOrderByAuthorOrderByColumn"
    );

    let comments_rel = match valid
        .types
        .get("QueryPostsOrderByCommentsOrderByRelation")
        .expect("comments relation input")
    {
        ExtendedType::InputObject(i) => i,
        other => panic!("expected InputObject, got {other:?}"),
    };
    assert_eq!(
        comments_rel
            .fields
            .get("column")
            .expect("column")
            .ty
            .to_string(),
        "String"
    );

    let tags_rel = match valid
        .types
        .get("QueryPostsOrderByTagsOrderByRelation")
        .expect("tags relation input")
    {
        ExtendedType::InputObject(i) => i,
        other => panic!("expected InputObject, got {other:?}"),
    };
    assert_eq!(
        tags_rel.fields.get("column").expect("column").ty.to_string(),
        "TagSortColumn"
    );
}

#[test]
fn order_by_handler_enforces_allowlists_enum_mappings_and_aggregate_rules() {
    let sdl = r#"
        enum PostSortColumn {
            TITLE @enum(value: "title")
            CREATED_AT @enum(value: "created_at")
        }

        type Post {
            id: ID!
            title: String!
        }

        type Query {
            posts(
                orderBy: _ @orderBy(
                    columnsEnum: "PostSortColumn"
                    relations: [
                        { relation: "author", columns: ["name"] }
                        { relation: "comments" }
                    ]
                )
            ): [Post!]!
        }
    "#;

    let mut builder = ASTBuilder::new();
    OrderByManipulator::new().register_on_builder(&mut builder);
    let doc: DocumentAST = builder.build(sdl).expect("build schema");
    let meta = OrderByHandler::metadata_for_argument(&doc.metadata, "Query", "posts", "orderBy")
        .expect("metadata");

    let mut enums = EnumRegistry::new();
    enums.register(std::sync::Arc::new(
        LaravelEnumType::new("PostSortColumn")
            .variant("TITLE", "title")
            .variant("CREATED_AT", "created_at"),
    ));

    let cfg = OrderByDirectiveConfig {
        columns: None,
        columns_enum: Some("PostSortColumn".to_owned()),
        relations: vec![
            OrderByRelationConfig {
                relation: "author".to_owned(),
                columns: Some(vec!["name".to_owned()]),
                columns_enum: None,
            },
            OrderByRelationConfig {
                relation: "comments".to_owned(),
                columns: None,
                columns_enum: None,
            },
        ],
    };

    // Valid mixed clauses: columnsEnum (`CREATED_AT -> created_at`), relation column, COUNT without column, SUM with column.
    let parsed = OrderByHandler::parse_value(
        &json!([
            { "column": "CREATED_AT", "order": "DESC" },
            { "author": { "column": "NAME" }, "order": "ASC" },
            { "comments": { "aggregate": "COUNT" }, "order": "DESC" },
            { "comments": { "aggregate": "SUM", "column": "likes" }, "order": "ASC" }
        ]),
        &cfg,
        Some(&enums),
        Some(&meta),
    )
    .expect("valid clauses");

    assert_eq!(
        parsed,
        vec![
            OrderByClause::Column {
                column: "created_at".to_owned(),
                direction: SortDirection::Desc,
            },
            OrderByClause::RelationColumn {
                relation: "author".to_owned(),
                column: "name".to_owned(),
                direction: SortDirection::Asc,
            },
            OrderByClause::RelationAggregate {
                relation: "comments".to_owned(),
                aggregate: OrderByAggregate::Count,
                column: None,
                direction: SortDirection::Desc,
            },
            OrderByClause::RelationAggregate {
                relation: "comments".to_owned(),
                aggregate: OrderByAggregate::Sum,
                column: Some("likes".to_owned()),
                direction: SortDirection::Asc,
            },
        ]
    );

    // Also accept pre-coerced `columnsEnum` internal values (as produced by HTTP `coerce_input_value` via `EnumRegistry`),
    // both with and without `OrderByMetadata`.
    let pre_coerced_with_meta = OrderByHandler::parse_value(
        &json!([{ "column": "created_at", "order": "ASC" }]),
        &cfg,
        Some(&enums),
        Some(&meta),
    )
    .expect("pre-coerced columnsEnum with metadata");
    assert_eq!(
        pre_coerced_with_meta,
        vec![OrderByClause::Column {
            column: "created_at".to_owned(),
            direction: SortDirection::Asc,
        }]
    );

    let pre_coerced_no_meta = OrderByHandler::parse_value(
        &json!([{ "column": "created_at", "order": "ASC" }]),
        &cfg,
        Some(&enums),
        None,
    )
    .expect("pre-coerced columnsEnum without metadata");
    assert_eq!(pre_coerced_no_meta, pre_coerced_with_meta);

    // Reject disallowed top-level column.
    let err = OrderByHandler::parse_value(
        &json!([{ "column": "secret_token", "order": "ASC" }]),
        &cfg,
        Some(&enums),
        Some(&meta),
    )
    .unwrap_err();
    assert!(err.is_client_safe(), "allowlist error must be client-safe");

    // Reject disallowed relation column.
    let err = OrderByHandler::parse_value(
        &json!([{ "author": { "column": "password_hash" }, "order": "ASC" }]),
        &cfg,
        Some(&enums),
        Some(&meta),
    )
    .unwrap_err();
    assert!(err.is_client_safe());

    // Reject disallowed relation name.
    let err = OrderByHandler::parse_value(
        &json!([{ "secret_relation": { "aggregate": "COUNT" }, "order": "ASC" }]),
        &cfg,
        Some(&enums),
        Some(&meta),
    )
    .unwrap_err();
    assert!(err.is_client_safe());

    // Reject SUM/AVG/MIN/MAX without column.
    for agg in ["SUM", "AVG", "MIN", "MAX"] {
        let err = OrderByHandler::parse_value(
            &json!([{ "comments": { "aggregate": agg }, "order": "DESC" }]),
            &cfg,
            Some(&enums),
            Some(&meta),
        )
        .unwrap_err();
        assert!(err.is_client_safe());
    }

    // Reject specifying both column and relation in one clause.
    let err = OrderByHandler::parse_value(
        &json!([{ "column": "TITLE", "comments": { "aggregate": "COUNT" }, "order": "DESC" }]),
        &cfg,
        Some(&enums),
        Some(&meta),
    )
    .unwrap_err();
    assert!(err.is_client_safe());

    // Reject SQL injection attempts on unrestricted config.
    let arg = Argument::simple(
        "orderBy",
        json!([{ "column": "id; DROP TABLE users;--", "order": "ASC" }]),
        ArgumentType::Named(NamedType {
            name: "OrderByClause".to_owned(),
            non_null: false,
        }),
    );
    let err = OrderByHandler::parse_argument(&arg, None, None).unwrap_err();
    assert!(err.is_client_safe());
}

#[cfg(feature = "database")]
mod database_tests {
    use std::sync::Arc;

    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::{BelongsTo, HasMany, HasOne, create, model};
    use meridias_beacon::execution::{GraphQLObject, ResolvedValue};
    use meridias_beacon::order_by::{
        OrderByAggregate, OrderByClause, OrderByHandler, SortDirection,
    };
    use meridias_beacon::orm::{ErasedModel, ModelAdapter, ModelRegistry};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;

    #[meridias_beacon::model(name = "P8Author")]
    #[model(table = "p8_authors")]
    pub struct P8Author {
        pub id: i64,
        pub name: String,
        #[has_one(foreign_key = "author_id", local_key = "id")]
        pub profile: HasOne<Option<P8Profile>>,
        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<P8Post>,
    }

    #[meridias_beacon::model(name = "P8Profile")]
    #[model(table = "p8_profiles")]
    pub struct P8Profile {
        pub id: i64,
        pub author_id: i64,
        pub rating: i64,
        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: BelongsTo<P8Author>,
    }

    #[meridias_beacon::model(name = "P8Post", soft_deletes)]
    #[model(table = "p8_posts")]
    pub struct P8Post {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub views: i64,
        pub deleted_at: Option<String>,
        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: BelongsTo<P8Author>,
    }

    fn field_i64(obj: &dyn GraphQLObject, name: &str) -> i64 {
        match obj.resolve_field(name).unwrap().unwrap() {
            ResolvedValue::Scalar(v) => v.as_i64().unwrap(),
            other => panic!("expected scalar int for `{name}`, got {other:?}"),
        }
    }

    fn field_str(obj: &dyn GraphQLObject, name: &str) -> String {
        match obj.resolve_field(name).unwrap().unwrap() {
            ResolvedValue::Scalar(v) => v.as_str().unwrap().to_owned(),
            other => panic!("expected scalar string for `{name}`, got {other:?}"),
        }
    }

    fn sqlite_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl("type Query { ping: String! }")
                        .register_model::<P8Author>()
                        .register_model::<P8Profile>()
                        .register_model::<P8Post>(),
                );
            })
            .create()
    }

    async fn setup_db(app: &Application) -> ModelRegistry {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("p8_authors", |t| {
                t.id();
                t.string("name");
            })
            .await
            .expect("create p8_authors");

        conn.schema()
            .create("p8_profiles", |t| {
                t.id();
                t.integer("author_id");
                t.integer("rating");
            })
            .await
            .expect("create p8_profiles");

        conn.schema()
            .create("p8_posts", |t| {
                t.id();
                t.integer("author_id");
                t.string("title");
                t.integer("views");
                t.string("deleted_at").nullable();
            })
            .await
            .expect("create p8_posts");

        let alice = create!(P8Author { name: "Alice" }).await.expect("alice");
        let bob = create!(P8Author { name: "Bob" }).await.expect("bob");
        let _carol = create!(P8Author { name: "Carol" }).await.expect("carol");

        create!(P8Profile {
            author_id: alice.id,
            rating: 50
        })
        .await
        .expect("alice profile");
        create!(P8Profile {
            author_id: bob.id,
            rating: 90
        })
        .await
        .expect("bob profile");
        // Carol has no profile (NULL rating).

        // Alice: views [10, 30] -> count=2, sum=40, avg=20, min=10, max=30
        // plus one soft-deleted post with views=999 that MUST be ignored!
        create!(P8Post {
            author_id: alice.id,
            title: "Alpha",
            views: 10,
            deleted_at: None,
        })
        .await
        .expect("p1");
        create!(P8Post {
            author_id: alice.id,
            title: "Beta",
            views: 30,
            deleted_at: None,
        })
        .await
        .expect("p2");
        create!(P8Post {
            author_id: alice.id,
            title: "Deleted",
            views: 999,
            deleted_at: Some("2026-01-01 00:00:00".to_owned()),
        })
        .await
        .expect("p_del");

        // Bob: views [25] -> count=1, sum=25, avg=25, min=25, max=25
        create!(P8Post {
            author_id: bob.id,
            title: "Gamma",
            views: 25,
            deleted_at: None,
        })
        .await
        .expect("p3");

        // Carol: 0 posts -> count=0, sum/avg/min/max = NULL

        let mut models = ModelRegistry::new();
        models.register::<P8Author>();
        models.register::<P8Profile>();
        models.register::<P8Post>();
        models
    }

    #[laravel::test(app = sqlite_app)]
    async fn sqlite_apply_column_orders_multi_column_and_relation_column_sort(
        app: Application,
    ) {
        let models = setup_db(&app).await;

        // 1. Direct SQL ORDER BY via `apply_column_orders`.
        let query = laravel::model::__query::<P8Post>()
            .filter(laravel::db::col("deleted_at").is_null());
        let clauses = vec![OrderByClause::Column {
            column: "views".to_owned(),
            direction: SortDirection::Desc,
        }];
        let posts: Vec<P8Post> = OrderByHandler::apply_column_orders(&clauses, query)
            .get()
            .await
            .expect("ordered posts");
        let titles: Vec<&str> = posts.iter().map(|p| p.title.as_str()).collect();
        assert_eq!(titles, vec!["Beta", "Gamma", "Alpha"]);

        // 2. BelongsTo relation column sorting: sort posts by `author.name` ASC, then `views` DESC.
        let mut post_objs: Vec<Arc<dyn GraphQLObject>> = posts
            .into_iter()
            .map(|p| Arc::new(p) as Arc<dyn GraphQLObject>)
            .collect();
        let rel_clauses = vec![
            OrderByClause::RelationColumn {
                relation: "author".to_owned(),
                column: "name".to_owned(),
                direction: SortDirection::Asc,
            },
            OrderByClause::Column {
                column: "views".to_owned(),
                direction: SortDirection::Desc,
            },
        ];
        OrderByHandler::sort_objects_by_relations(&mut post_objs, "P8Post", &rel_clauses, &models)
            .await
            .expect("sort posts by author.name");
        let sorted_titles: Vec<String> = post_objs
            .iter()
            .map(|o| field_str(o.as_ref(), "title"))
            .collect();
        assert_eq!(sorted_titles, vec!["Beta", "Alpha", "Gamma"]);

        // 3. HasOne relation column sorting: sort authors by `profile.rating` DESC (Carol has NULL -> last in DESC).
        let author_adapter = ModelAdapter::<P8Author>::new();
        let mut authors = author_adapter
            .fetch_all(&[], &[])
            .await
            .expect("fetch authors");
        OrderByHandler::sort_objects_by_relations(
            &mut authors,
            "P8Author",
            &[OrderByClause::RelationColumn {
                relation: "profile".to_owned(),
                column: "rating".to_owned(),
                direction: SortDirection::Desc,
            }],
            &models,
        )
        .await
        .expect("sort authors by profile.rating DESC");
        let author_names: Vec<String> = authors
            .iter()
            .map(|o| field_str(o.as_ref(), "name"))
            .collect();
        assert_eq!(author_names, vec!["Bob", "Alice", "Carol"]);
    }

    #[laravel::test(app = sqlite_app)]
    async fn sqlite_relation_aggregate_sorting_all_5_functions_respecting_soft_deletes(
        app: Application,
    ) {
        let models = setup_db(&app).await;
        let author_adapter = ModelAdapter::<P8Author>::new();
        let base_authors = author_adapter
            .fetch_all(&[], &[])
            .await
            .expect("fetch authors");

        // COUNT DESC: Alice (2), Bob (1), Carol (0) -> soft-deleted post ignored!
        let mut by_count = base_authors.clone();
        OrderByHandler::sort_objects_by_relations(
            &mut by_count,
            "P8Author",
            &[OrderByClause::RelationAggregate {
                relation: "posts".to_owned(),
                aggregate: OrderByAggregate::Count,
                column: None,
                direction: SortDirection::Desc,
            }],
            &models,
        )
        .await
        .expect("COUNT DESC");
        assert_eq!(
            by_count
                .iter()
                .map(|o| field_str(o.as_ref(), "name"))
                .collect::<Vec<_>>(),
            vec!["Alice", "Bob", "Carol"]
        );

        // SUM(views) DESC: Alice (40), Bob (25), Carol (NULL -> last)
        let mut by_sum = base_authors.clone();
        OrderByHandler::sort_objects_by_relations(
            &mut by_sum,
            "P8Author",
            &[OrderByClause::RelationAggregate {
                relation: "posts".to_owned(),
                aggregate: OrderByAggregate::Sum,
                column: Some("views".to_owned()),
                direction: SortDirection::Desc,
            }],
            &models,
        )
        .await
        .expect("SUM DESC");
        assert_eq!(
            by_sum
                .iter()
                .map(|o| field_str(o.as_ref(), "name"))
                .collect::<Vec<_>>(),
            vec!["Alice", "Bob", "Carol"]
        );

        // AVG(views) DESC: Bob (25.0), Alice (20.0), Carol (NULL -> last)
        let mut by_avg = base_authors.clone();
        OrderByHandler::sort_objects_by_relations(
            &mut by_avg,
            "P8Author",
            &[OrderByClause::RelationAggregate {
                relation: "posts".to_owned(),
                aggregate: OrderByAggregate::Avg,
                column: Some("views".to_owned()),
                direction: SortDirection::Desc,
            }],
            &models,
        )
        .await
        .expect("AVG DESC");
        assert_eq!(
            by_avg
                .iter()
                .map(|o| field_str(o.as_ref(), "name"))
                .collect::<Vec<_>>(),
            vec!["Bob", "Alice", "Carol"]
        );

        // MIN(views) DESC: Bob (25), Alice (10), Carol (NULL -> last)
        let mut by_min = base_authors.clone();
        OrderByHandler::sort_objects_by_relations(
            &mut by_min,
            "P8Author",
            &[OrderByClause::RelationAggregate {
                relation: "posts".to_owned(),
                aggregate: OrderByAggregate::Min,
                column: Some("views".to_owned()),
                direction: SortDirection::Desc,
            }],
            &models,
        )
        .await
        .expect("MIN DESC");
        assert_eq!(
            by_min
                .iter()
                .map(|o| field_str(o.as_ref(), "name"))
                .collect::<Vec<_>>(),
            vec!["Bob", "Alice", "Carol"]
        );

        // MAX(views) ASC: Carol (NULL -> first in ASC), Bob (25), Alice (30)
        let mut by_max = base_authors;
        OrderByHandler::sort_objects_by_relations(
            &mut by_max,
            "P8Author",
            &[OrderByClause::RelationAggregate {
                relation: "posts".to_owned(),
                aggregate: OrderByAggregate::Max,
                column: Some("views".to_owned()),
                direction: SortDirection::Asc,
            }],
            &models,
        )
        .await
        .expect("MAX ASC");
        assert_eq!(
            by_max
                .iter()
                .map(|o| field_str(o.as_ref(), "name"))
                .collect::<Vec<_>>(),
            vec!["Carol", "Bob", "Alice"]
        );

        // Sanity check P8Author id access.
        assert!(field_i64(by_max[0].as_ref(), "id") > 0);
    }
}
