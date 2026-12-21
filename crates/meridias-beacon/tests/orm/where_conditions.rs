//! Fase 8 integration tests for `@whereConditions`, `@whereHasConditions`,
//! `MixedScalar`, `Operator` + all 14 `SQLOperator`s, `columns` / `columnsEnum`
//! security allowlists, AST manipulation, and recursive `AND`/`OR`/`HAS` trees on SQLite.

use std::sync::Arc;

use apollo_compiler::schema::ExtendedType;
use meridias_beacon::ast::{ASTBuilder, DocumentAST};
use meridias_beacon::config::{OrderByConfig, WhereConditionsConfig};
use meridias_beacon::directives::Directive;
use meridias_beacon::error::{ClientSafe, MeridiasBeaconError};
use meridias_beacon::execution::ResolvedValue;
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::scalars::{GraphQLScalar, MixedScalar, ScalarRegistry};
#[cfg(feature = "database")]
use meridias_beacon::where_conditions::SQLOperator;
use meridias_beacon::where_conditions::{
    Operator, WhereConditionNode, WhereConditionsDirective, WhereConditionsDirectiveConfig,
    WhereConditionsHandler, WhereConditionsManipulator, WhereDoesntHaveConditionsDirective,
    WhereDoesntHaveConditionsManipulator, WhereHasConditionsDirective,
    WhereHasConditionsManipulator, infer_doesnt_have_relation,
};
#[cfg(feature = "database")]
use serde_json::Value as JsonValue;
use serde_json::json;

#[derive(Debug)]
struct CustomContainsOperator;

impl Operator for CustomContainsOperator {
    fn enum_definition(&self) -> &str {
        "enum CustomOperator { EQ CONTAINS }"
    }

    fn enum_name(&self) -> &str {
        "CustomOperator"
    }

    fn default_operator(&self) -> &str {
        "EQ"
    }

    fn is_valid_operator(&self, operator: &str) -> bool {
        matches!(operator.trim().to_ascii_uppercase().as_str(), "EQ" | "CONTAINS")
    }

    #[cfg(feature = "database")]
    fn apply_condition(
        &self,
        column: &str,
        operator: &str,
        value: Option<&JsonValue>,
    ) -> meridias_beacon::Result<laravel::db::Condition> {
        match operator.trim().to_ascii_uppercase().as_str() {
            "EQ" => SQLOperator.apply_condition(column, "EQ", value),
            "CONTAINS" => {
                let needle = value
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| MeridiasBeaconError::Execution("CONTAINS requires string".into()))?;
                Ok(laravel::db::col(column).like(format!("%{needle}%")))
            }
            other => Err(MeridiasBeaconError::Execution(format!("Unknown op {other}"))),
        }
    }
}

#[test]
fn default_schema_and_mixed_scalar_builtins() {
    let doc = DocumentAST::from_sdl("type Query { ping: String! }").expect("parse default schema");
    let valid = doc.validate().expect("default schema validates");

    assert!(valid.types.contains_key("Mixed"));
    assert!(valid.types.contains_key("SQLOperator"));
    assert!(valid.types.contains_key("OrderByRelation"));
    assert!(valid.directive_definitions.contains_key("whereConditions"));
    assert!(valid.directive_definitions.contains_key("whereHasConditions"));
    assert!(valid.directive_definitions.contains_key("whereDoesntHaveConditions"));
    assert!(valid.directive_definitions.contains_key("orderBy"));

    let registry = ScalarRegistry::with_builtins();
    let mixed = registry.get("Mixed").expect("Mixed scalar registered");
    assert_eq!(mixed.name(), "Mixed");
    assert_eq!(MixedScalar.parse_value(&json!(42)).unwrap(), json!(42));
    assert_eq!(
        MixedScalar.parse_value(&json!(["a", 1, true, null])).unwrap(),
        json!(["a", 1, true, null])
    );
    assert_eq!(
        MixedScalar
            .serialize(&ResolvedValue::Scalar(json!({"k": "v"})))
            .unwrap(),
        json!({"k": "v"})
    );

    assert_eq!(WhereConditionsDirective.name(), "whereConditions");
    assert_eq!(WhereHasConditionsDirective.name(), "whereHasConditions");
    assert_eq!(
        WhereDoesntHaveConditionsDirective.name(),
        "whereDoesntHaveConditions"
    );
    assert_eq!(infer_doesnt_have_relation("doesntHavePosts"), "posts");
    assert_eq!(
        infer_doesnt_have_relation("doesntHaveUserCompany"),
        "userCompany"
    );
    assert_eq!(infer_doesnt_have_relation("posts"), "posts");
    assert_eq!(infer_doesnt_have_relation("doesntHave"), "doesntHave");
}

#[test]
fn where_conditions_manipulators_generate_valid_ast_types() {
    let sdl = r#"
        enum CustomPostColumn {
            AUTHOR_ID @enum(value: "author_id")
            TITLE @enum(value: "title")
        }

        type Query {
            unrestricted(where: _ @whereConditions): [Post!]!
            restricted(filter: _ @whereConditions(columns: ["id", "title", "created_at"])): [Post!]!
            byEnum(where: _ @whereConditions(columnsEnum: "CustomPostColumn")): [Post!]!
            withPosts(hasPosts: _ @whereHasConditions(relation: "posts", columns: ["status", "views"])): [Author!]!
            withoutPosts(doesntHavePosts: _ @whereDoesntHaveConditions): [Author!]!
            withoutPostsCols(doesntHavePosts: _ @whereDoesntHaveConditions(columns: ["status", "views"])): [Author!]!
            withoutPostsEnum(filter: _ @whereDoesntHaveConditions(relation: "posts", columnsEnum: "CustomPostColumn")): [Author!]!
        }

        type Author {
            id: ID!
            name: String!
        }

        type Post {
            id: ID!
            title: String!
        }
    "#;

    let mut builder = ASTBuilder::new();
    WhereConditionsManipulator::new().register_on_builder(&mut builder);
    WhereHasConditionsManipulator::new().register_on_builder(&mut builder);
    WhereDoesntHaveConditionsManipulator::new().register_on_builder(&mut builder);

    let doc = builder.build(sdl).expect("manipulate Fase 8 schema");
    let valid = doc.validate().expect("manipulated schema validates cleanly");

    // Unrestricted generated types
    assert!(valid.types.contains_key("WhereConditions"));
    assert!(valid.types.contains_key("WhereConditionsRelation"));

    // Column-allowlist generated enum + input type
    assert!(valid.types.contains_key("QueryRestrictedFilterColumn"));
    assert!(valid.types.contains_key("QueryRestrictedFilterWhereConditions"));
    if let Some(ExtendedType::Enum(col_enum)) = valid.types.get("QueryRestrictedFilterColumn") {
        assert!(col_enum.values.contains_key("ID"));
        assert!(col_enum.values.contains_key("TITLE"));
        assert!(col_enum.values.contains_key("CREATED_AT"));
        assert_eq!(col_enum.values.len(), 3);
    } else {
        panic!("expected QueryRestrictedFilterColumn enum");
    }

    // columnsEnum reused on input type
    if let Some(ExtendedType::InputObject(input)) = valid.types.get("QueryByEnumWhereWhereConditions") {
        let col_field = input.fields.get("column").expect("column field");
        assert_eq!(col_field.ty.inner_named_type(), "CustomPostColumn");
    } else {
        panic!("expected QueryByEnumWhereWhereConditions input");
    }

    // @whereHasConditions generated input type with amount & condition + metadata
    if let Some(ExtendedType::InputObject(input)) =
        valid.types.get("QueryWithPostsHasPostsWhereHasConditions")
    {
        assert!(input.fields.contains_key("column"));
        assert!(input.fields.contains_key("operator"));
        assert!(input.fields.contains_key("value"));
        assert!(input.fields.contains_key("amount"));
        assert!(input.fields.contains_key("condition"));
    } else {
        panic!("expected QueryWithPostsHasPostsWhereHasConditions input");
    }

    let meta = doc
        .metadata
        .get("whereHasConditions:Query.withPosts.hasPosts")
        .expect("whereHasConditions metadata");
    assert_eq!(meta["relation"], json!("posts"));
    assert_eq!(meta["columnEnum"], json!("QueryWithPostsHasPostsColumn"));

    // @whereDoesntHaveConditions unrestricted generated input + inferred relation metadata
    if let Some(ExtendedType::InputObject(input)) = valid.types.get("WhereDoesntHaveConditions") {
        assert!(input.fields.contains_key("column"));
        assert!(input.fields.contains_key("operator"));
        assert!(input.fields.contains_key("value"));
        assert!(input.fields.contains_key("AND"));
        assert!(input.fields.contains_key("OR"));
        assert!(input.fields.contains_key("HAS"));
        assert!(!input.fields.contains_key("amount"));
        assert!(!input.fields.contains_key("condition"));
    } else {
        panic!("expected WhereDoesntHaveConditions input");
    }
    let dh_meta = doc
        .metadata
        .get("whereDoesntHaveConditions:Query.withoutPosts.doesntHavePosts")
        .expect("whereDoesntHaveConditions metadata");
    assert_eq!(dh_meta["relation"], json!("posts"));
    assert!(dh_meta["columnEnum"].is_null());

    // @whereDoesntHaveConditions restricted by columns allowlist
    if let Some(ExtendedType::InputObject(input)) =
        valid.types.get("QueryWithoutPostsColsDoesntHavePostsWhereDoesntHaveConditions")
    {
        assert_eq!(
            input.fields.get("column").expect("column").ty.inner_named_type(),
            "QueryWithoutPostsColsDoesntHavePostsColumn"
        );
        assert!(!input.fields.contains_key("amount"));
    } else {
        panic!("expected QueryWithoutPostsColsDoesntHavePostsWhereDoesntHaveConditions input");
    }
    let dh_cols_meta = doc
        .metadata
        .get("whereDoesntHaveConditions:Query.withoutPostsCols.doesntHavePosts")
        .expect("whereDoesntHaveConditions columns metadata");
    assert_eq!(dh_cols_meta["relation"], json!("posts"));
    assert_eq!(
        dh_cols_meta["columnEnum"],
        json!("QueryWithoutPostsColsDoesntHavePostsColumn")
    );

    // @whereDoesntHaveConditions restricted by columnsEnum + explicit relation
    if let Some(ExtendedType::InputObject(input)) =
        valid.types.get("QueryWithoutPostsEnumFilterWhereDoesntHaveConditions")
    {
        assert_eq!(
            input.fields.get("column").expect("column").ty.inner_named_type(),
            "CustomPostColumn"
        );
    } else {
        panic!("expected QueryWithoutPostsEnumFilterWhereDoesntHaveConditions input");
    }
    let dh_enum_meta = doc
        .metadata
        .get("whereDoesntHaveConditions:Query.withoutPostsEnum.filter")
        .expect("whereDoesntHaveConditions columnsEnum metadata");
    assert_eq!(dh_enum_meta["relation"], json!("posts"));
    assert_eq!(dh_enum_meta["columnEnum"], json!("CustomPostColumn"));

    // Invalid: mutually exclusive columns + columnsEnum
    let bad_sdl = r#"
        enum E { A }
        type Query { bad(where: _ @whereConditions(columns: ["a"], columnsEnum: "E")): [String!]! }
    "#;
    assert!(builder.build(bad_sdl).is_err());

    // Invalid: missing columnsEnum
    let missing_enum_sdl = r#"
        type Query { bad(where: _ @whereConditions(columnsEnum: "DoesNotExist")): [String!]! }
    "#;
    assert!(builder.build(missing_enum_sdl).is_err());
}

#[test]
fn handler_enforces_column_allowlists_and_provider_config() {
    let handler = WhereConditionsHandler::new();

    // columns allowlist
    let mut cfg = WhereConditionsDirectiveConfig {
        columns: Some(vec!["title".to_owned(), "created_at".to_owned()]),
        ..Default::default()
    };
    cfg.enum_value_map
        .insert("TITLE".to_owned(), "title".to_owned());
    cfg.enum_value_map
        .insert("CREATED_AT".to_owned(), "created_at".to_owned());

    let parsed = handler
        .parse_value(
            &json!({ "column": "CREATED_AT", "operator": "GTE", "value": "2026-01-01" }),
            &cfg,
        )
        .expect("allowlisted column passes");
    assert_eq!(parsed.column.as_deref(), Some("created_at"));
    assert_eq!(parsed.operator.as_deref(), Some("GTE"));

    let rejected = handler
        .parse_value(
            &json!({ "column": "password_hash", "operator": "EQ", "value": "secret" }),
            &cfg,
        )
        .expect_err("disallowed column must be rejected");
    assert!(rejected.is_client_safe());
    assert!(matches!(rejected, MeridiasBeaconError::Validation { .. }));

    // @whereDoesntHaveConditions parsing: empty object, leaf condition, invalid inputs
    let dh_empty = handler
        .parse_doesnt_have_value(&json!({}), "doesntHavePosts", &cfg, None)
        .expect("empty object parses");
    assert_eq!(dh_empty.relation, "posts");
    assert_eq!(dh_empty.operator, "LT");
    assert_eq!(dh_empty.amount, 1);
    assert!(dh_empty.condition.is_none());

    let dh_leaf = handler
        .parse_doesnt_have_value(
            &json!({ "column": "TITLE", "operator": "EQ", "value": "Hello" }),
            "doesntHavePosts",
            &cfg,
            None,
        )
        .expect("leaf condition parses");
    assert_eq!(dh_leaf.relation, "posts");
    assert_eq!(dh_leaf.operator, "LT");
    assert_eq!(dh_leaf.amount, 1);
    assert_eq!(
        dh_leaf.condition.as_deref().and_then(|n| n.column.as_deref()),
        Some("title")
    );

    let dh_rejected = handler
        .parse_doesnt_have_value(
            &json!({ "column": "secret", "operator": "EQ", "value": "x" }),
            "doesntHavePosts",
            &cfg,
            None,
        )
        .expect_err("disallowed column must be rejected");
    assert!(dh_rejected.is_client_safe());
    assert!(matches!(dh_rejected, MeridiasBeaconError::Validation { .. }));

    let dh_non_obj = handler
        .parse_doesnt_have_value(&json!("invalid"), "doesntHavePosts", &cfg, None)
        .expect_err("non-object must be rejected");
    assert!(dh_non_obj.is_client_safe());
    assert!(matches!(dh_non_obj, MeridiasBeaconError::Validation { .. }));

    // Custom operator config gate
    let disallowed_cfg = WhereConditionsConfig {
        allow_custom_operators: false,
    };
    assert!(
        WhereConditionsHandler::from_config(&disallowed_cfg, Some(Arc::new(CustomContainsOperator)))
            .is_err()
    );
    let allowed_cfg = WhereConditionsConfig {
        allow_custom_operators: true,
    };
    let custom_handler =
        WhereConditionsHandler::from_config(&allowed_cfg, Some(Arc::new(CustomContainsOperator)))
            .expect("custom operator allowed");
    assert!(custom_handler.operator().is_valid_operator("CONTAINS"));

    // Provider builder hooks
    let provider = MeridiasBeaconServiceProvider::new()
        .where_conditions(allowed_cfg.clone())
        .order_by(OrderByConfig {
            most_recent_column: "published_at".to_owned(),
            ..Default::default()
        })
        .register_where_operator(Arc::new(CustomContainsOperator))
        .register_where_conditions_handler("custom_scope", |node: WhereConditionNode, _cfg| {
            Ok(node)
        });
    let reg = provider.build_registry();
    assert!(reg.where_conditions.allow_custom_operators);
    assert_eq!(reg.order_by.most_recent_column, "published_at");
    assert!(reg.where_operator.is_some());
    assert!(reg.where_conditions_handlers.contains_key("custom_scope"));
}

#[cfg(feature = "database")]
mod database_tests {
    use std::sync::Arc;

    use laravel::Application;
    use laravel::db::{DatabaseManager, col, table};
    use laravel::model::{create, model};
    use meridias_beacon::ast::ASTBuilder;
    use meridias_beacon::orm::{
        ErasedModel, GraphQLModel, ModelAdapter, ModelRegistry, RelationKind, RelationSpec,
    };
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::where_conditions::{
        HasCondition, WhereConditionNode, WhereConditionsDirectiveConfig, WhereConditionsHandler,
        WhereConditionsManipulator,
    };
    use serde_json::json;

    use super::CustomContainsOperator;

    /// Author model for Fase 8 SQLite whereConditions / HAS tests.
    #[model(table = "p8_authors")]
    #[meridias_beacon::model(name = "Phase8Author")]
    pub struct Phase8Author {
        /// Primary key.
        pub id: i64,
        /// Author display name.
        pub name: String,
        /// Country code.
        pub country: String,
    }

    /// Post model with all column types needed to exercise all 14 `SQLOperator`s.
    #[model(table = "p8_posts")]
    #[meridias_beacon::model(name = "Phase8Post")]
    pub struct Phase8Post {
        /// Primary key.
        pub id: i64,
        /// Owning author ID.
        pub author_id: i64,
        /// Post title.
        pub title: String,
        /// Status string.
        pub status: String,
        /// View count.
        pub views: i64,
        /// Nullable subtitle for `IS_NULL` / `IS_NOT_NULL`.
        pub subtitle: Option<String>,
    }

    /// Comment model with soft deletes to verify soft-delete exclusion inside `HAS`.
    #[model(table = "p8_comments")]
    #[meridias_beacon::model(name = "Phase8Comment", soft_deletes)]
    pub struct Phase8Comment {
        /// Primary key.
        pub id: i64,
        /// Owning post ID.
        pub post_id: i64,
        /// Comment body.
        pub body: String,
        /// Approval flag.
        pub approved: bool,
        /// Soft-delete timestamp.
        pub deleted_at: Option<String>,
    }

    /// Tag model joined via `BelongsToMany` pivot `p8_post_tag`.
    #[model(table = "p8_tags")]
    #[meridias_beacon::model(name = "Phase8Tag")]
    pub struct Phase8Tag {
        /// Primary key.
        pub id: i64,
        /// Tag label.
        pub label: String,
    }

    fn phase8_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new().schema_sdl("type Query { ping: String! }"),
                );
            })
            .create()
    }

    async fn setup_schema_and_seed(app: &Application) -> ModelRegistry {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("p8_authors", |t| {
                t.id();
                t.string("name");
                t.string("country");
            })
            .await
            .unwrap();

        conn.schema()
            .create("p8_posts", |t| {
                t.id();
                t.integer("author_id");
                t.string("title");
                t.string("status");
                t.integer("views");
                t.string("subtitle").nullable();
            })
            .await
            .unwrap();

        conn.schema()
            .create("p8_comments", |t| {
                t.id();
                t.integer("post_id");
                t.string("body");
                t.boolean("approved");
                t.string("deleted_at").nullable();
            })
            .await
            .unwrap();

        conn.schema()
            .create("p8_tags", |t| {
                t.id();
                t.string("label");
            })
            .await
            .unwrap();

        conn.schema()
            .create("p8_post_tag", |t| {
                t.integer("post_id");
                t.integer("tag_id");
            })
            .await
            .unwrap();

        // Authors: 1=Alice(IT), 2=Bob(US), 3=Carol(IT, 0 posts)
        let a1 = create!(Phase8Author { name: "Alice", country: "IT" })
            .await
            .unwrap();
        let a2 = create!(Phase8Author { name: "Bob", country: "US" })
            .await
            .unwrap();
        let _a3 = create!(Phase8Author { name: "Carol", country: "IT" })
            .await
            .unwrap();

        // Posts
        let p1 = create!(Phase8Post {
            author_id: a1.id,
            title: "Rust GraphQL",
            status: "published",
            views: 100,
            subtitle: Some("Intro"),
        })
        .await
        .unwrap();
        let p2 = create!(Phase8Post {
            author_id: a1.id,
            title: "Rust Async",
            status: "draft",
            views: 250,
            subtitle: None::<String>,
        })
        .await
        .unwrap();
        let p3 = create!(Phase8Post {
            author_id: a2.id,
            title: "Laravel Guide",
            status: "published",
            views: 500,
            subtitle: Some("Deep Dive"),
        })
        .await
        .unwrap();
        let _p4 = create!(Phase8Post {
            author_id: a2.id,
            title: "Archived Note",
            status: "archived",
            views: 10,
            subtitle: None::<String>,
        })
        .await
        .unwrap();

        // Comments: p1 has 1 active approved comment; p3 has only a soft-deleted approved comment
        let _c1 = create!(Phase8Comment {
            post_id: p1.id,
            body: "Great post!",
            approved: true,
            deleted_at: None::<String>,
        })
        .await
        .unwrap();
        let _c2 = create!(Phase8Comment {
            post_id: p3.id,
            body: "Deleted comment",
            approved: true,
            deleted_at: Some("2026-01-01 00:00:00"),
        })
        .await
        .unwrap();

        // Tags + pivot
        let t_rust = create!(Phase8Tag { label: "rust" })
            .await
            .unwrap();
        let t_php = create!(Phase8Tag { label: "php" })
            .await
            .unwrap();

        table("p8_post_tag")
            .insert(laravel::db::values! { post_id: p1.id, tag_id: t_rust.id })
            .await
            .unwrap();
        table("p8_post_tag")
            .insert(laravel::db::values! { post_id: p2.id, tag_id: t_rust.id })
            .await
            .unwrap();
        table("p8_post_tag")
            .insert(laravel::db::values! { post_id: p3.id, tag_id: t_php.id })
            .await
            .unwrap();

        let mut models = ModelRegistry::new();

        let mut author_rels = std::collections::BTreeMap::new();
        author_rels.insert(
            "posts".to_owned(),
            RelationSpec::new("posts", RelationKind::HasMany, "Phase8Post")
                .with_foreign_key("author_id"),
        );
        models.register_adapter(ModelAdapter::<Phase8Author>::new().with_relations(author_rels));

        let mut post_rels = std::collections::BTreeMap::new();
        post_rels.insert(
            "author".to_owned(),
            RelationSpec::new("author", RelationKind::BelongsTo, "Phase8Author")
                .with_foreign_key("author_id"),
        );
        post_rels.insert(
            "comments".to_owned(),
            RelationSpec::new("comments", RelationKind::HasMany, "Phase8Comment")
                .with_foreign_key("post_id"),
        );
        post_rels.insert(
            "tags".to_owned(),
            RelationSpec::new("tags", RelationKind::BelongsToMany, "Phase8Tag")
                .with_pivot_table("p8_post_tag")
                .with_foreign_pivot_key("post_id")
                .with_related_pivot_key("tag_id"),
        );
        models.register_adapter(ModelAdapter::<Phase8Post>::new().with_relations(post_rels));
        models.register::<Phase8Comment>();
        models.register::<Phase8Tag>();

        models
    }

    async fn query_post_titles(
        handler: &WhereConditionsHandler,
        node: &WhereConditionNode,
        models: &ModelRegistry,
    ) -> Vec<String> {
        let post_model = models.get("Phase8Post").expect("Phase8Post");
        let base = table(Phase8Post::table_name()).order_by(col("id").asc());
        let filtered = handler
            .apply_to_builder(base, node, post_model.as_ref(), models)
            .expect("apply_to_builder");
        let rows: Vec<Phase8Post> = filtered.get().await.expect("execute post query");
        rows.into_iter().map(|p| p.title).collect()
    }

    async fn query_author_names(
        handler: &WhereConditionsHandler,
        node: &WhereConditionNode,
        models: &ModelRegistry,
    ) -> Vec<String> {
        let author_model = models.get("Phase8Author").expect("Phase8Author");
        let base = table(Phase8Author::table_name()).order_by(col("id").asc());
        let filtered = handler
            .apply_to_builder(base, node, author_model.as_ref(), models)
            .expect("apply_to_builder");
        let rows: Vec<Phase8Author> = filtered.get().await.expect("execute author query");
        rows.into_iter().map(|a| a.name).collect()
    }

    #[laravel::test(app = phase8_app)]
    async fn all_fourteen_sql_operators_and_custom_operator_on_sqlite(app: Application) {
        let models = setup_schema_and_seed(&app).await;
        let handler = WhereConditionsHandler::new();

        // 1. EQ & EQ null
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("status", "EQ", Some(json!("draft"))),
                &models
            )
            .await,
            vec!["Rust Async"]
        );
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("subtitle", "EQ", Some(json!(null))),
                &models
            )
            .await,
            vec!["Rust Async", "Archived Note"]
        );

        // 2. NEQ
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("status", "NEQ", Some(json!("published"))),
                &models
            )
            .await,
            vec!["Rust Async", "Archived Note"]
        );

        // 3. GT / 4. GTE / 5. LT / 6. LTE
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("views", "GT", Some(json!(250))),
                &models
            )
            .await,
            vec!["Laravel Guide"]
        );
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("views", "GTE", Some(json!(250))),
                &models
            )
            .await,
            vec!["Rust Async", "Laravel Guide"]
        );
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("views", "LT", Some(json!(100))),
                &models
            )
            .await,
            vec!["Archived Note"]
        );
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("views", "LTE", Some(json!(100))),
                &models
            )
            .await,
            vec!["Rust GraphQL", "Archived Note"]
        );

        // 7. LIKE / 8. NOT_LIKE
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("title", "LIKE", Some(json!("Rust%"))),
                &models
            )
            .await,
            vec!["Rust GraphQL", "Rust Async"]
        );
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("title", "NOT_LIKE", Some(json!("Rust%"))),
                &models
            )
            .await,
            vec!["Laravel Guide", "Archived Note"]
        );

        // 9. IN (+ empty IN) / 10. NOT_IN (+ empty NOT_IN)
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("status", "IN", Some(json!(["draft", "archived"]))),
                &models
            )
            .await,
            vec!["Rust Async", "Archived Note"]
        );
        assert!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("status", "IN", Some(json!([]))),
                &models
            )
            .await
            .is_empty()
        );
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("status", "NOT_IN", Some(json!(["published", "draft"]))),
                &models
            )
            .await,
            vec!["Archived Note"]
        );
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("status", "NOT_IN", Some(json!([]))),
                &models
            )
            .await
            .len(),
            4
        );

        // 11. BETWEEN / 12. NOT_BETWEEN
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("views", "BETWEEN", Some(json!([100, 300]))),
                &models
            )
            .await,
            vec!["Rust GraphQL", "Rust Async"]
        );
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("views", "NOT_BETWEEN", Some(json!([100, 300]))),
                &models
            )
            .await,
            vec!["Laravel Guide", "Archived Note"]
        );

        // 13. IS_NULL / 14. IS_NOT_NULL
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("subtitle", "IS_NULL", None),
                &models
            )
            .await,
            vec!["Rust Async", "Archived Note"]
        );
        assert_eq!(
            query_post_titles(
                &handler,
                &WhereConditionNode::leaf("subtitle", "IS_NOT_NULL", None),
                &models
            )
            .await,
            vec!["Rust GraphQL", "Laravel Guide"]
        );

        // Custom Operator end-to-end (AST + SQLite execution)
        let custom_op = Arc::new(CustomContainsOperator);
        let mut ast_builder = ASTBuilder::new();
        WhereConditionsManipulator::with_operator(Arc::clone(&custom_op) as _)
            .register_on_builder(&mut ast_builder);
        let doc = ast_builder
            .build("type Query { posts(where: _ @whereConditions): [String!]! }")
            .expect("build with custom operator");
        let valid = doc.validate().expect("custom operator schema valid");
        assert!(valid.types.contains_key("CustomOperator"));

        let custom_handler = WhereConditionsHandler::with_operator(custom_op);
        assert_eq!(
            query_post_titles(
                &custom_handler,
                &WhereConditionNode::leaf("title", "CONTAINS", Some(json!("GraphQL"))),
                &models
            )
            .await,
            vec!["Rust GraphQL"]
        );
    }

    #[laravel::test(app = phase8_app)]
    async fn recursive_and_or_has_and_where_has_conditions_on_sqlite(app: Application) {
        let models = setup_schema_and_seed(&app).await;
        let handler = WhereConditionsHandler::new();
        let cfg = WhereConditionsDirectiveConfig::default();

        // Deeply nested: (status = 'published' AND views >= 200) OR (status = 'draft' AND title LIKE 'Rust%')
        let tree = handler
            .parse_value(
                &json!({
                    "OR": [
                        {
                            "AND": [
                                { "column": "status", "operator": "EQ", "value": "published" },
                                { "column": "views", "operator": "GTE", "value": 200 }
                            ]
                        },
                        {
                            "AND": [
                                { "column": "status", "operator": "EQ", "value": "draft" },
                                { "column": "title", "operator": "LIKE", "value": "Rust%" }
                            ]
                        }
                    ]
                }),
                &cfg,
            )
            .expect("parse nested AND/OR");
        assert_eq!(
            query_post_titles(&handler, &tree, &models).await,
            vec!["Rust Async", "Laravel Guide"]
        );

        // 3-level recursive HAS inside HAS: Author -> posts (published) -> comments (approved = true)
        // Bob's published post only has a soft-deleted comment, so ONLY Alice matches!
        let deep_has = handler
            .parse_value(
                &json!({
                    "HAS": {
                        "relation": "posts",
                        "condition": {
                            "AND": [
                                { "column": "status", "operator": "EQ", "value": "published" },
                                {
                                    "HAS": {
                                        "relation": "comments",
                                        "condition": {
                                            "column": "approved",
                                            "operator": "EQ",
                                            "value": true
                                        }
                                    }
                                }
                            ]
                        }
                    }
                }),
                &cfg,
            )
            .expect("parse 3-level HAS");
        assert_eq!(
            query_author_names(&handler, &deep_has, &models).await,
            vec!["Alice"]
        );

        // @whereHasConditions with amount == 0 (authors with ZERO posts -> Carol!)
        let zero_posts = handler
            .parse_has_value(&json!({ "operator": "EQ", "amount": 0 }), "posts", &cfg, None)
            .expect("parse zero posts");
        assert_eq!(
            query_author_names(&handler, &WhereConditionNode::has(zero_posts), &models).await,
            vec!["Carol"]
        );

        // @whereHasConditions with amount >= 2 (Alice & Bob both have 2 posts)
        let two_plus_posts = handler
            .parse_has_value(&json!({ "operator": "GTE", "amount": 2 }), "posts", &cfg, None)
            .expect("parse >= 2 posts");
        assert_eq!(
            query_author_names(&handler, &WhereConditionNode::has(two_plus_posts), &models).await,
            vec!["Alice", "Bob"]
        );

        // BelongsToMany HAS: posts that have tag 'rust'
        let has_rust_tag = HasCondition::new("tags").with_condition(WhereConditionNode::leaf(
            "label",
            "EQ",
            Some(json!("rust")),
        ));
        assert_eq!(
            query_post_titles(&handler, &WhereConditionNode::has(has_rust_tag), &models).await,
            vec!["Rust GraphQL", "Rust Async"]
        );

        // HAS inside OR: authors who live in US OR have a post with views == 100
        let has_in_or = handler
            .parse_value(
                &json!({
                    "OR": [
                        { "column": "country", "operator": "EQ", "value": "US" },
                        {
                            "HAS": {
                                "relation": "posts",
                                "condition": { "column": "views", "operator": "EQ", "value": 100 }
                            }
                        }
                    ]
                }),
                &cfg,
            )
            .expect("parse HAS inside OR");
        assert_eq!(
            query_author_names(&handler, &has_in_or, &models).await,
            vec!["Alice", "Bob"]
        );

        // @whereDoesntHaveConditions empty object `{}` -> only authors with zero posts (Carol)
        let dh_none = handler
            .parse_doesnt_have_value(&json!({}), "doesntHavePosts", &cfg, None)
            .expect("parse empty doesntHave");
        assert_eq!(
            query_author_names(&handler, &WhereConditionNode::has(dh_none), &models).await,
            vec!["Carol"]
        );

        // @whereDoesntHaveConditions with leaf condition: authors without any published post -> Carol (no posts)
        // Wait: Alice & Bob both have published posts; let's check views == 100 -> Bob & Carol!
        let dh_views_100 = handler
            .parse_doesnt_have_value(
                &json!({ "column": "views", "operator": "EQ", "value": 100 }),
                "doesntHavePosts",
                &cfg,
                None,
            )
            .expect("parse doesntHave views == 100");
        assert_eq!(
            query_author_names(&handler, &WhereConditionNode::has(dh_views_100), &models).await,
            vec!["Bob", "Carol"]
        );

        // @whereDoesntHaveConditions with dot notation `posts.comments` (approved = true)
        let dot_cfg = WhereConditionsDirectiveConfig {
            relation: Some("posts.comments".to_owned()),
            ..Default::default()
        };
        let dh_dot = handler
            .parse_doesnt_have_value(
                &json!({ "column": "approved", "operator": "EQ", "value": true }),
                "doesntHaveApprovedComments",
                &dot_cfg,
                None,
            )
            .expect("parse dot notation doesntHave");
        assert_eq!(
            query_author_names(&handler, &WhereConditionNode::has(dh_dot), &models).await,
            vec!["Bob", "Carol"]
        );

        // @whereDoesntHaveConditions with nested HAS condition tree
        let dh_nested = handler
            .parse_doesnt_have_value(
                &json!({
                    "AND": [
                        { "column": "status", "operator": "EQ", "value": "published" },
                        {
                            "HAS": {
                                "relation": "comments",
                                "condition": { "column": "approved", "operator": "EQ", "value": true }
                            }
                        }
                    ]
                }),
                "doesntHavePosts",
                &cfg,
                None,
            )
            .expect("parse nested doesntHave");
        assert_eq!(
            query_author_names(&handler, &WhereConditionNode::has(dh_nested), &models).await,
            vec!["Bob", "Carol"]
        );
    }
}
