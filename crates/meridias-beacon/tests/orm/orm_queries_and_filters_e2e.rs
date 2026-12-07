//! Fase 5 end-to-end integration tests for `@model`, `@all`, `@find`, `@first`,
//! `@count`, `@aggregate`, `@limit`, `@scope` (incl. `#[meridias_beacon::scope]`/`#[scopes]`),
//! `@builder`, `@withoutGlobalScopes`, `@bind` (`ResolveInfo::bound_model` / `bound_many`),
//! all 12 filter directives (`@eq`, `@neq`, `@in`, `@notIn`, `@like`, `@where`, `@whereKey`,
//! `@whereBetween`, `@whereNotBetween`, `@whereNull`, `@whereNotNull`, `@whereJsonContains`),
//! and `SchemaValidator` Fase 5 rules.

use meridias_beacon::ast::DocumentAST;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::schema::SchemaValidator;

#[test]
fn schema_validator_validates_fase5_directives() {
    let valid_sdl = r#"
        input RangeInput {
            from: Int!
            to: Int!
        }

        type Article @model(class: "P5Article") {
            id: ID!
            title: String!
            views: Int!
        }

        type Query {
            articles(
                idEq: Int @eq(key: "id")
                statusNeq: String @neq(key: "status")
                statuses: [String!] @in(key: "status")
                excluded: [String!] @notIn(key: "status")
                search: String @like(key: "title", template: "%{}%")
                minViews: Int @where(operator: ">=", key: "views")
                ids: [ID!] @whereKey
                viewsRange: RangeInput @whereBetween(key: "views")
                skipRange: RangeInput @whereNotBetween(key: "views")
                noNotes: Boolean @whereNull(key: "notes")
                hasNotes: Boolean @whereNotNull(key: "notes")
                tag: String @whereJsonContains(key: "tags")
                limit: Int @limit
                activeOnly: Boolean @scope(name: "published")
            ): [Article!]! @all(model: "P5Article", scopes: ["published"]) @withoutGlobalScopes(exclude: ["visible_only"])
            article(id: Int @eq): Article @find(fail: true)
            firstArticle: Article @first @scope(name: "published") @where(key: "archived", operator: "=", value: "false")
            totalCount: Int! @count(model: "P5Article") @withoutGlobalScopes
            totalViews: Int! @aggregate(model: "P5Article", column: "views", function: SUM)
        }

        type Mutation {
            publishArticle(id: ID! @bind(model: "P5Article", column: "id")): Article!
        }
    "#;
    let doc = DocumentAST::from_sdl(valid_sdl).expect("valid AST");
    SchemaValidator::new()
        .validate(&doc)
        .expect("valid Fase 5 schema");

    let invalid_cases = [
        ("empty @model class", r#"type Post @model(class: "") { id: ID! } type Query { ping: String! }"#),
        ("non-list @all", "type Post { id: ID! } type Query { post: Post @all }"),
        ("list @find", "type Post { id: ID! } type Query { posts: [Post!]! @find }"),
        ("list @first", "type Post { id: ID! } type Query { posts: [Post!]! @first }"),
        ("missing target @count", "type Query { count: Int! @count }"),
        ("empty @count model", r#"type Query { count: Int! @count(model: "") }"#),
        ("list @count", "type Query { count: [Int!]! @count(model: \"Post\") }"),
        (
            "empty @aggregate column",
            r#"type Query { agg: Int! @aggregate(model: "Post", column: "", function: SUM) }"#,
        ),
        (
            "missing target @aggregate",
            r#"type Query { agg: Int! @aggregate(column: "views", function: SUM) }"#,
        ),
        ("field @scope missing name", "type Query { ping: String! @scope }"),
        ("field @builder empty method", r#"type Query { ping: String! @builder(method: "") }"#),
        ("non-int @limit", "type Query { ping(n: String @limit): String! }"),
        ("non-list @in", "type Query { ping(id: Int @in): String! }"),
        ("non-list @notIn", "type Query { ping(id: Int @notIn): String! }"),
        ("non-bool @whereNull", "type Query { ping(x: String @whereNull): String! }"),
        ("non-bool @whereNotNull", "type Query { ping(x: String @whereNotNull): String! }"),
        (
            "invalid @where operator",
            r#"type Query { ping(x: Int @where(operator: "DROP")): String! }"#,
        ),
        (
            "field @where missing key",
            r#"type Query { ping: String! @where(operator: "=", value: "1") }"#,
        ),
        (
            "invalid @where clause",
            r#"type Query { ping(x: Int @where(clause: "badClause")): String! }"#,
        ),
        (
            "@bind invalid column ident",
            r#"type Query { ping(id: ID! @bind(model: "Post", column: "id; DROP TABLE")): String! }"#,
        ),
        (
            "@withoutGlobalScopes empty entry",
            r#"type Query { ping: String! @withoutGlobalScopes(exclude: [""]) }"#,
        ),
    ];

    for (label, sdl) in invalid_cases {
        let doc = DocumentAST::from_sdl(sdl).expect("syntax valid AST");
        let err = SchemaValidator::new()
            .validate(&doc)
            .expect_err(&format!("case `{label}` must fail SchemaValidator"));
        assert!(
            matches!(err, MeridiasBeaconError::Directive(_) | MeridiasBeaconError::Definition(_)),
            "case `{label}` expected Directive/Definition error, got {err:?}"
        );
    }
}

#[cfg(not(feature = "database"))]
mod non_db_tests {
    use meridias_beacon::execution::{ExecutableSchema, execute_query};

    #[tokio::test]
    async fn database_directives_report_clean_feature_error_when_database_disabled() {
        let sdl = r#"
            type Post { id: ID! title: String! }
            type Query {
                allPosts: [Post!]! @all
                onePost(id: ID @eq): Post @find
                firstPost: Post @first
                postCount: Int! @count(model: "Post")
                sumViews: Int! @aggregate(model: "Post", column: "views", function: SUM)
                boundPost(id: ID! @bind(model: "Post")): Post
            }
        "#;
        let schema = ExecutableSchema::parse(sdl).expect("valid SDL");

        for (query, directive_name) in [
            ("{ allPosts { id } }", "@all"),
            ("{ onePost(id: 1) { id } }", "@find"),
            ("{ firstPost { id } }", "@first"),
            ("{ postCount }", "@count"),
            ("{ sumViews }", "@aggregate"),
            ("{ boundPost(id: 1) { id } }", "@bind"),
        ] {
            let resp = execute_query(&schema, query, None, None, true).await;
            assert_eq!(resp.errors.len(), 1, "expected 1 error for {directive_name}");
            assert!(
                resp.errors[0].message.contains("requires the `database` feature"),
                "expected clear database feature error for {directive_name}, got: {}",
                resp.errors[0].message
            );
        }
    }
}

#[cfg(feature = "database")]
mod db_tests {
    use laravel::Application;
    use laravel::db::{Builder, DatabaseManager, Json as DbJson, col};
    use laravel::model::{create, model};
    use meridias_beacon::execution::{ExecutableSchema, ResolvedValue, execute_query};
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
    use meridias_beacon::{scope, scopes};
    use serde_json::{Value as JsonValue, json};

    #[model(table = "p5_articles")]
    #[meridias_beacon::model(name = "P5Article")]
    pub struct P5Article {
        pub id: i64,
        pub slug: String,
        pub title: String,
        pub status: String,
        pub views: i64,
        pub notes: Option<String>,
        pub tags: DbJson<Vec<String>>,
        pub archived: bool,
    }

    #[scopes]
    impl P5Article {
        #[scope]
        pub fn published(query: Builder<P5Article>) -> Builder<P5Article> {
            query.filter(col("status").eq("published"))
        }

        #[scope(global, name = "visible_only")]
        pub fn visible_only(query: Builder<P5Article>) -> Builder<P5Article> {
            query.filter(col("archived").eq(false))
        }
    }

    #[scope(model = P5Article, name = "min_views")]
    pub fn min_views(query: Builder<P5Article>, threshold: JsonValue) -> Builder<P5Article> {
        let min = threshold.as_i64().unwrap_or(0);
        query.filter(col("views").ge(min))
    }

    fn sqlite_phase5_app() -> Application {
        let sdl = r#"
            input IntRangeInput {
                from: Int!
                to: Int!
            }

            type ArticleView @model(class: "P5Article") {
                id: Int!
                slug: String!
                title: String!
                status: String!
                views: Int!
                notes: String
                tags: [String!]!
                archived: Boolean!
            }

            type Query {
                # @model resolution via ArticleView @model(class: "P5Article") + all 12 filters + @limit + @builder
                articles(
                    slugEq: String @eq(key: "slug")
                    authorStatus: String @rename(attribute: "status") @eq
                    statusNeq: String @neq(key: "status")
                    statusIn: [String!] @in(key: "status")
                    statusNotIn: [String!] @notIn(key: "status")
                    titleLike: String @like(key: "title")
                    titleSearch: String @like(key: "title", template: "%{}%")
                    whereStatus: String @where(key: "status", operator: "=")
                    minViewsWhere: Int @where(key: "views", operator: ">=")
                    maxViewsWhere: Int @where(key: "views", operator: "<=")
                    gtViewsWhere: Int @where(key: "views", operator: ">")
                    ltViewsWhere: Int @where(key: "views", operator: "<")
                    neqStatusWhere: String @where(key: "status", operator: "!=")
                    likeTitleWhere: String @where(key: "title", operator: "like")
                    zOrStatusWhere: String @where(key: "status", operator: "=", clause: "orWhere")
                    keyFilter: Int @whereKey
                    keysFilter: [Int!] @whereKey
                    viewsBetween: IntRangeInput @whereBetween(key: "views")
                    viewsNotBetween: IntRangeInput @whereNotBetween(key: "views")
                    notesNull: Boolean @whereNull(key: "notes")
                    notesNotNull: Boolean @whereNotNull(key: "notes")
                    withTag: String @whereJsonContains(key: "tags")
                    limit: Int @limit
                    minViewsArg: Int @scope(name: "min_views")
                ): [ArticleView!]! @all

                # @all with scopes + @builder + @withoutGlobalScopes
                publishedTop: [ArticleView!]! @all(scopes: ["published"]) @builder(method: "order_views_desc")
                allIncludingArchived: [ArticleView!]! @all @withoutGlobalScopes
                allExceptVisibleGlobal: [ArticleView!]! @all @withoutGlobalScopes(exclude: ["visible_only"])
                fieldWhereDrafts: [ArticleView!]! @all @where(key: "status", operator: "=", value: "draft")
                fieldScopedPublished: [ArticleView!]! @all @scope(name: "published")

                # @find + @first
                findArticle(id: Int @eq, status: String @eq): ArticleView @find
                findArticleStrict(id: Int @eq): ArticleView @find(fail: true)
                firstArticle(status: String @eq): ArticleView @first @builder(method: "order_views_desc")

                # @count + @aggregate
                articleCount(status: String @eq): Int! @count(model: "P5Article")
                articleCountAll: Int! @count(model: "P5Article") @withoutGlobalScopes
                countViews: Int! @aggregate(model: "P5Article", column: "views", function: COUNT)
                sumViews(status: String @eq): Int! @aggregate(model: "P5Article", column: "views", function: SUM)
                avgViews: Float! @aggregate(model: "P5Article", column: "views", function: AVG)
                minViews: Int! @aggregate(model: "P5Article", column: "views", function: MIN)
                maxViews: Int! @aggregate(model: "P5Article", column: "views", function: MAX)
            }

            type Mutation {
                touchArticle(id: Int! @bind(model: "P5Article")): ArticleView
                touchBySlug(slug: String! @bind(model: "P5Article", column: "slug")): ArticleView
            }
        "#;

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new()
                        .schema_sdl(sdl)
                        .register_model_builder::<P5Article, _>("order_views_desc", |q, _opt| {
                            q.order_by(col("views").desc())
                        })
                        .register_resolver("Mutation.touchArticle", |args| async move {
                            let id = args.get("id").and_then(JsonValue::as_i64).unwrap_or(0);
                            Ok(json!({
                                "id": id,
                                "slug": "touched",
                                "title": "Touched",
                                "status": "published",
                                "views": 0,
                                "notes": null,
                                "tags": [],
                                "archived": false
                            }))
                        })
                        .register_resolver("Mutation.touchBySlug", |args| async move {
                            let slug = args.get("slug").and_then(JsonValue::as_str).unwrap_or("");
                            Ok(json!({
                                "id": 99,
                                "slug": slug,
                                "title": "BySlug",
                                "status": "published",
                                "views": 0,
                                "notes": null,
                                "tags": [],
                                "archived": false
                            }))
                        }),
                );
            })
            .create()
    }

    async fn seed_articles(app: &Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("p5_articles", |table| {
                table.id();
                table.string("slug");
                table.string("title");
                table.string("status");
                table.integer("views");
                table.text("notes").nullable();
                table.json("tags");
                table.boolean("archived");
            })
            .await
            .expect("create p5_articles table");

        create!(P5Article {
            slug: "rust-orm",
            title: "Rust ORM Internals",
            status: "published",
            views: 100,
            notes: Some("Featured".to_owned()),
            tags: DbJson(vec!["rust".to_owned(), "orm".to_owned()]),
            archived: false,
        })
        .await
        .expect("insert 1");

        create!(P5Article {
            slug: "graphql-security",
            title: "GraphQL Security",
            status: "published",
            views: 250,
            notes: None,
            tags: DbJson(vec!["graphql".to_owned(), "security".to_owned()]),
            archived: false,
        })
        .await
        .expect("insert 2");

        create!(P5Article {
            slug: "draft-notes",
            title: "Draft Architecture",
            status: "draft",
            views: 20,
            notes: None,
            tags: DbJson(vec!["draft".to_owned()]),
            archived: false,
        })
        .await
        .expect("insert 3");

        create!(P5Article {
            slug: "old-archived",
            title: "Old Archived Post",
            status: "archived",
            views: 500,
            notes: Some("Legacy".to_owned()),
            tags: DbJson(vec!["rust".to_owned()]),
            archived: true,
        })
        .await
        .expect("insert 4 (archived)");
    }

    #[laravel::test(app = sqlite_phase5_app)]
    async fn query_directives_and_all_12_filters_work_end_to_end_http(app: Application) {
        seed_articles(&app).await;

        // 1. Global scope excludes archived row (id=4); @withoutGlobalScopes includes all 4 rows.
        app.graphql(
            r#"
            query GlobalScopesAndModelClass {
                visible: articles { id slug }
                withArchived: allIncludingArchived { id slug archived }
                withoutVisible: allExceptVisibleGlobal { id }
                publishedTop { id views }
                fieldScoped: fieldScopedPublished { id }
                fieldDrafts: fieldWhereDrafts { id slug }
            }
            "#,
        )
        .await
        .assert_graphql_ok()
        .assert_graphql_data(json!({
            "visible": [
                { "id": 1, "slug": "rust-orm" },
                { "id": 2, "slug": "graphql-security" },
                { "id": 3, "slug": "draft-notes" }
            ],
            "withArchived": [
                { "id": 1, "slug": "rust-orm", "archived": false },
                { "id": 2, "slug": "graphql-security", "archived": false },
                { "id": 3, "slug": "draft-notes", "archived": false },
                { "id": 4, "slug": "old-archived", "archived": true }
            ],
            "withoutVisible": [
                { "id": 1 }, { "id": 2 }, { "id": 3 }, { "id": 4 }
            ],
            "publishedTop": [
                { "id": 2, "views": 250 },
                { "id": 1, "views": 100 }
            ],
            "fieldScoped": [
                { "id": 1 }, { "id": 2 }
            ],
            "fieldDrafts": [
                { "id": 3, "slug": "draft-notes" }
            ]
        }));

        // 2. All 12 filters + @rename/@eq + @limit + arg @scope
        app.graphql(
            r#"
            query All12Filters {
                eqTest: articles(slugEq: "rust-orm") { id }
                renameEqTest: articles(authorStatus: "draft") { id }
                neqTest: articles(statusNeq: "published") { id }
                inTest: articles(statusIn: ["draft"]) { id }
                notInTest: articles(statusNotIn: ["published"]) { id }
                likeRawTest: articles(titleLike: "GraphQL%") { id }
                likeTplTest: articles(titleSearch: "Internals") { id }
                whereGteTest: articles(minViewsWhere: 100, maxViewsWhere: 250) { id }
                whereGtLtTest: articles(gtViewsWhere: 50, ltViewsWhere: 200, neqStatusWhere: "draft") { id }
                whereLikeTest: articles(likeTitleWhere: "%Architecture%") { id }
                whereOrTest: articles(whereStatus: "draft", zOrStatusWhere: "published") { id }
                whereKeySingle: articles(keyFilter: 2) { id }
                whereKeyList: articles(keysFilter: [1, 3]) { id }
                betweenTest: articles(viewsBetween: { from: 90, to: 150 }) { id }
                notBetweenTest: articles(viewsNotBetween: { from: 90, to: 300 }) { id }
                nullTrueTest: articles(notesNull: true) { id }
                nullFalseTest: articles(notesNull: false) { id }
                notNullTrueTest: articles(notesNotNull: true) { id }
                notNullFalseTest: articles(notesNotNull: false) { id }
                jsonContainsTest: articles(withTag: "security") { id }
                limitAndArgScope: articles(minViewsArg: 50, limit: 1) { id }
            }
            "#,
        )
        .await
        .assert_graphql_ok()
        .assert_graphql_data(json!({
            "eqTest": [{ "id": 1 }],
            "renameEqTest": [{ "id": 3 }],
            "neqTest": [{ "id": 3 }],
            "inTest": [{ "id": 3 }],
            "notInTest": [{ "id": 3 }],
            "likeRawTest": [{ "id": 2 }],
            "likeTplTest": [{ "id": 1 }],
            "whereGteTest": [{ "id": 1 }, { "id": 2 }],
            "whereGtLtTest": [{ "id": 1 }],
            "whereLikeTest": [{ "id": 3 }],
            "whereOrTest": [{ "id": 1 }, { "id": 2 }, { "id": 3 }],
            "whereKeySingle": [{ "id": 2 }],
            "whereKeyList": [{ "id": 1 }, { "id": 3 }],
            "betweenTest": [{ "id": 1 }],
            "notBetweenTest": [{ "id": 3 }],
            "nullTrueTest": [{ "id": 2 }, { "id": 3 }],
            "nullFalseTest": [{ "id": 1 }],
            "notNullTrueTest": [{ "id": 1 }],
            "notNullFalseTest": [{ "id": 2 }, { "id": 3 }],
            "jsonContainsTest": [{ "id": 2 }],
            "limitAndArgScope": [{ "id": 1 }]
        }));

        // 3. @find (found + null + fail: true not-found + >1 ambiguous), @first, @count, @aggregate
        app.graphql(
            r#"
            query FindFirstCountAggregate {
                found: findArticle(id: 2) { id slug }
                missing: findArticle(id: 999) { id }
                firstPublished: firstArticle(status: "published") { id views }
                firstMissing: firstArticle(status: "none") { id }
                publishedCount: articleCount(status: "published")
                allCount: articleCountAll
                cntViews: countViews
                totalViews: sumViews(status: "published")
                avgViews
                minViews
                maxViews
            }
            "#,
        )
        .await
        .assert_graphql_ok()
        .assert_graphql_data_path("found.slug", "graphql-security")
        .assert_graphql_data_path("missing", JsonValue::Null)
        .assert_graphql_data_path("firstPublished.views", 250)
        .assert_graphql_data_path("firstMissing", JsonValue::Null)
        .assert_graphql_data_path("publishedCount", 2)
        .assert_graphql_data_path("allCount", 4)
        .assert_graphql_data_path("cntViews", 3)
        .assert_graphql_data_path("totalViews", 350)
        .assert_graphql_data_path("minViews", 20)
        .assert_graphql_data_path("maxViews", 250);

        let avg_val = app
            .graphql("{ avgViews }")
            .await
            .graphql_data()["avgViews"]
            .as_f64()
            .expect("avgViews float");
        assert!((avg_val - (370.0 / 3.0)).abs() < 0.01, "avg={avg_val}");

        // @find(fail: true) returns client-safe ModelNotFound error
        app.graphql("{ findArticleStrict(id: 999) { id } }")
            .await
            .assert_graphql_error_category("modelNotFound")
            .assert_graphql_error("No query results for model [P5Article]");

        // @find matching > 1 row returns execution error
        app.graphql(r#"{ findArticle(status: "published") { id } }"#)
            .await
            .assert_graphql_error("returned more than one result");

        // 4. @bind over HTTP: valid lookup + custom column + missing ID client-safe error
        app.graphql("mutation { touchArticle(id: 1) { id slug } }")
            .await
            .assert_graphql_data_path("touchArticle.id", 1);

        app.graphql(r#"mutation { touchBySlug(slug: "graphql-security") { slug } }"#)
            .await
            .assert_graphql_data_path("touchBySlug.slug", "graphql-security");

        app.graphql("mutation { touchArticle(id: 9999) { id } }")
            .await
            .assert_graphql_error_category("modelNotFound");
    }

    #[laravel::test(app = sqlite_phase5_app)]
    async fn bind_attaches_resolved_models_onto_resolve_info(app: Application) {
        seed_articles(&app).await;

        let sdl = r#"
            type P5Article {
                id: Int!
                slug: String!
                title: String!
                views: Int!
            }

            type Query {
                ping: String!
            }

            type Mutation {
                inspectBound(
                    article: Int! @bind(model: "P5Article")
                    bySlug: String @bind(model: "P5Article", column: "slug")
                    batch: [Int!]! @bind(model: "P5Article")
                ): String!
            }
        "#;

        // Parse via ExecutableSchema::parse (which auto-loads inventory models & scopes)
        let mut schema = ExecutableSchema::parse(sdl).expect("valid SDL");
        schema.register_resolver("Mutation.inspectBound", |_root, info| async move {
            let single = info.bound_model("article").expect("single bound article");
            let single_slug = match single.resolve_field("slug")?.expect("slug") {
                ResolvedValue::Scalar(JsonValue::String(s)) => s,
                other => panic!("unexpected slug: {other:?}"),
            };

            let by_slug = info.bound_model("bySlug").expect("bound bySlug");
            let by_slug_views = match by_slug.resolve_field("views")?.expect("views") {
                ResolvedValue::Scalar(JsonValue::Number(n)) => n.as_i64().unwrap_or(0),
                other => panic!("unexpected views: {other:?}"),
            };

            let many = info.bound_many("batch");
            assert_eq!(many.len(), 2);
            let mut titles = Vec::new();
            for obj in many {
                if let Some(ResolvedValue::Scalar(JsonValue::String(t))) = obj.resolve_field("title")? {
                    titles.push(t);
                }
            }

            Ok(ResolvedValue::from(format!(
                "{single_slug}|{by_slug_views}|{}",
                titles.join(",")
            )))
        });

        let resp = execute_query(
            &schema,
            r#"mutation { inspectBound(article: 1, bySlug: "graphql-security", batch: [2, 1]) }"#,
            None,
            None,
            true,
        )
        .await;
        assert!(resp.errors.is_empty(), "unexpected errors: {:?}", resp.errors);
        assert_eq!(
            resp.data,
            Some(json!({
                "inspectBound": "rust-orm|250|GraphQL Security,Rust ORM Internals"
            }))
        );

        // Missing ID in @bind list returns ClientSafeModelNotFound
        let err_resp = execute_query(
            &schema,
            r#"mutation { inspectBound(article: 1, batch: [1, 404]) }"#,
            None,
            None,
            true,
        )
        .await;
        assert_eq!(err_resp.errors.len(), 1);
        assert_eq!(
            err_resp.errors[0].extensions.get("category"),
            Some(&json!("modelNotFound"))
        );
    }
}
