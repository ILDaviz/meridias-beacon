//! Integration tests for opt-in `@select(columns: [...])` SQL column projection.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::db::DatabaseManager;
use laravel::model::{BelongsTo, HasMany, model};
use laravel::testing::MakesHttpRequests;
use meridias_beacon::orm::{QueryCounter, RelationKind, RelationSpec};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::schema::{
    DirectiveEntry, DirectiveLocator, InMemorySchemaSourceProvider, SchemaBuilder,
};
use serde_json::{Value, json};

async fn validate_sdl(sdl: &str) -> meridias_beacon::Result<()> {
    SchemaBuilder::new(Arc::new(InMemorySchemaSourceProvider::new(
        "schema.graphql",
        sdl,
    )))
    .build()
    .await
    .map(|_| ())
}

#[tokio::test]
async fn validator_enforces_select_rules_and_exemptions() {
    // 1. Missing @select on a field of an opted-in type fails.
    let err = validate_sdl(
        r#"
        type User {
            id: ID! @select(columns: ["id"])
            name: String!
        }
        type Query {
            users: [User!]! @all
        }
        "#,
    )
    .await
    .expect_err("expected validation failure for User.name");
    assert!(
        err.to_string().contains("User.name"),
        "unexpected error: {err}"
    );

    // 2. Empty columns list `@select(columns: [])` is valid.
    validate_sdl(
        r#"
        type User {
            id: ID! @select(columns: ["id"])
            computed: String! @select(columns: []) @field(resolver: "User.computed")
        }
        type Query {
            users: [User!]! @all
        }
        "#,
    )
    .await
    .expect("empty @select(columns: []) should be valid");

    // 3. Invalid SQL identifier or empty entry fails.
    let bad_empty = validate_sdl(
        r#"
        type User {
            id: ID! @select(columns: [""])
        }
        type Query { users: [User!]! @all }
        "#,
    )
    .await
    .expect_err("empty column name must fail");
    assert!(bad_empty.to_string().contains("empty"), "{bad_empty}");

    let bad_ident = validate_sdl(
        r#"
        type User {
            id: ID! @select(columns: ["id; DROP TABLE users"])
        }
        type Query { users: [User!]! @all }
        "#,
    )
    .await
    .expect_err("unsafe column identifier must fail");
    assert!(
        bad_ident.to_string().contains("invalid SQL column identifier"),
        "{bad_ident}"
    );

    // 4. Relation, @count, and @aggregate fields need no @select.
    validate_sdl(
        r#"
        type Post {
            id: ID!
            title: String!
        }
        type User {
            id: ID! @select(columns: ["id"])
            posts: [Post!]! @hasMany
            postsCount: Int! @count(relation: "posts")
            viewsSum: Float @aggregate(relation: "posts", function: SUM, column: "views")
            globalCount: Int! @count(model: "Post")
        }
        type Query {
            users: [User!]! @all
        }
        "#,
    )
    .await
    .expect("relation/@count/@aggregate fields should be exempt");

    // 5. Eager-load-only directives (`@with`, `@withCount`, `@withRelation`, `@lazyLoad`) still require @select.
    for eager_dir in [
        r#"@with(relation: "posts")"#,
        r#"@withCount(relation: "posts")"#,
        r#"@withRelation(relation: "posts")"#,
        r#"@lazyLoad(relations: ["posts"])"#,
    ] {
        let sdl = format!(
            r#"
            type Post {{ id: ID! }}
            type User {{
                id: ID! @select(columns: ["id"])
                info: String! {eager_dir}
            }}
            type Query {{ users: [User!]! @all }}
            "#
        );
        let err = validate_sdl(&sdl)
            .await
            .expect_err("eager-load directive must still require @select");
        assert!(
            err.to_string().contains("User.info"),
            "expected User.info error for {eager_dir}, got: {err}"
        );
    }

    // 6. `@aggregate` with a custom `builder` arg requires `@select`.
    let custom_agg_err = validate_sdl(
        r#"
        directive @customAgg(relation: String, function: AggregateFunction!, column: String!, builder: String) on FIELD_DEFINITION
        type User {
            id: ID! @select(columns: ["id"])
            score: Int! @aggregate(relation: "posts", function: SUM, column: "views") @select(columns: ["id"])
            missing: String!
        }
        type Query { users: [User!]! @all }
        "#,
    )
    .await
    .expect_err("missing field must still fail");
    assert!(custom_agg_err.to_string().contains("User.missing"));

    // 7. `@canRoot` requires type-level `@select`.
    let can_root_err = validate_sdl(
        r#"
        type User {
            id: ID! @select(columns: ["id"])
            secret: String! @select(columns: ["secret"]) @canRoot(ability: "viewSecret")
        }
        type Query { users: [User!]! @all }
        "#,
    )
    .await
    .expect_err("@canRoot without type-level @select must fail");
    assert!(
        can_root_err.to_string().contains("Add @select to type `User`"),
        "{can_root_err}"
    );

    // 8. `@canResolved` on a `@paginate` field targeting an opted-in type requires type-level `@select`.
    let can_resolved_err = validate_sdl(
        r#"
        type User {
            id: ID! @select(columns: ["id"])
            name: String! @select(columns: ["name"])
        }
        type Query {
            users: [User!]! @paginate @canResolved(ability: "view")
        }
        "#,
    )
    .await
    .expect_err("@canResolved on paginated opted-in type without type-level @select must fail");
    assert!(
        can_resolved_err
            .to_string()
            .contains("Add @select to type `User`"),
        "{can_resolved_err}"
    );

    // 9. Type-level `@select` satisfies `@canRoot` and `@canResolved`.
    validate_sdl(
        r#"
        type User @select(columns: ["role"]) {
            id: ID! @select(columns: ["id"])
            name: String! @select(columns: ["name"])
            secret: String! @select(columns: ["secret"]) @canRoot(ability: "viewSecret")
        }
        type Query {
            users: [User!]! @paginate @canResolved(ability: "view")
        }
        "#,
    )
    .await
    .expect("type-level @select should satisfy @canRoot and @canResolved");

    // 10. Custom user `@select` directive leaves the schema untouched.
    let mut locator = DirectiveLocator::new();
    locator.register_explicit(DirectiveEntry::explicit("select"));
    SchemaBuilder::new(Arc::new(InMemorySchemaSourceProvider::new(
        "schema.graphql",
        r#"
        directive @select(columns: [String!]!) on FIELD_DEFINITION | OBJECT
        type User {
            id: ID! @select(columns: ["id"])
            name: String!
        }
        type Query {
            users: [User!]! @all
        }
        "#,
    )))
    .with_locator(locator)
    .build()
    .await
    .expect("custom @select directive should not trigger built-in validation");
}

#[cfg(feature = "database-sqlite")]
mod sqlite_select_tests {
    use super::*;
    use laravel::db::col;
    use laravel::model::create;

    #[meridias_beacon::model]
    #[model(table = "sel_authors")]
    pub struct SelAuthor {
        pub id: i64,
        pub slug: String,
        pub name: String,
        pub email: String,
        pub bio: String,
        pub role: String,
        pub active: bool,
        pub score: f64,
        pub nick_name: Option<String>,
        #[has_many(foreign_key = "author_id")]
        pub posts: HasMany<SelPost>,
    }

    #[meridias_beacon::model]
    #[model(table = "sel_posts")]
    pub struct SelPost {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub body: String,
        pub views: i64,
        #[belongs_to(foreign_key = "author_id")]
        pub author: BelongsTo<SelAuthor>,
    }

    #[meridias_beacon::model]
    #[model(table = "sel_plain_items")]
    pub struct SelPlainItem {
        pub id: i64,
        pub label: String,
        pub extra: String,
    }

    static TAGLINE_CALLS: AtomicUsize = AtomicUsize::new(0);

    fn select_app() -> Application {
        let sdl = r#"
            type SelAuthor @model(class: "SelAuthor") @select(columns: ["role"]) {
                id: ID! @select(columns: ["id"])
                slug: String! @cacheKey @select(columns: ["slug"])
                name: String! @select(columns: ["name"])
                email: String! @select(columns: ["email"])
                bio: String! @select(columns: ["bio"])
                role: String! @select(columns: ["role"])
                active: Boolean! @select(columns: ["active"])
                score: Float! @select(columns: ["score"])
                nickname: String @select(columns: ["nick_name"]) @rename(attribute: "nick_name")
                greeting: String! @select(columns: []) @field(resolver: "SelAuthor.greeting")
                cachedTagline(prefix: String!): String!
                    @select(columns: ["name"])
                    @cache(maxAge: 60)
                    @field(resolver: "SelAuthor.cachedTagline")
                posts: [SelPost!]! @hasMany(relation: "posts")
                postsCount: Int! @count(relation: "posts")
                totalViews: Int @aggregate(relation: "posts", function: SUM, column: "views")
                allPlainCount: Int! @count(model: "SelPlainItem")
            }

            type SelPost @model(class: "SelPost") {
                id: ID! @select(columns: ["id"])
                title: String! @select(columns: ["title"])
                body: String! @select(columns: ["body"])
                views: Int! @select(columns: ["views"])
                author: SelAuthor! @belongsTo(relation: "author")
            }

            type SelPlainItem @model(class: "SelPlainItem") {
                id: ID!
                label: String!
                extra: String!
            }

            type Query {
                authors(
                    name: String @eq
                    orderBy: _ @orderBy(columns: ["id", "name"])
                ): [SelAuthor!]! @all
                findAuthor(id: ID! @eq): SelAuthor @find
                firstAuthor(orderBy: _ @orderBy(columns: ["id", "name"])): SelAuthor @first
                authorsPage: [SelAuthor!]! @paginate(type: PAGINATOR)
                authorsSimple: [SelAuthor!]! @paginate(type: SIMPLE)
                authorsConn(
                    orderBy: _ @orderBy(columns: ["id", "name"])
                ): [SelAuthor!]! @paginate(type: CONNECTION)
                authorsKeyset(
                    orderBy: _ @orderBy(columns: ["id", "name"])
                ): [SelAuthor!]! @paginate(type: CONNECTION, cursorMode: KEYSET)
                posts: [SelPost!]! @all
                postsJoined: [SelPost!]! @all @builder(method: "joinAuthor")
                plainItems: [SelPlainItem!]! @all
            }
        "#;

        let provider = MeridiasBeaconServiceProvider::new()
            .schema_sdl(sdl)
            .register_relation::<SelAuthor>(
                RelationSpec::new("posts", RelationKind::HasMany, "SelPost")
                    .with_foreign_key("author_id"),
            )
            .register_relation::<SelPost>(
                RelationSpec::new("author", RelationKind::BelongsTo, "SelAuthor")
                    .with_foreign_key("author_id"),
            )
            .register_model_builder::<SelPost, _>("joinAuthor", |q, _| {
                q.join(
                    "sel_authors",
                    col("sel_authors.id").eq(col("sel_posts.author_id")),
                )
                .filter(col("sel_authors.active").eq(true))
            })
            .register_field_resolver("SelAuthor.greeting", |_parent, _info| async move {
                Ok(meridias_beacon::execution::ResolvedValue::from("hi!"))
            })
            .register_field_resolver("SelAuthor.cachedTagline", |parent, info| async move {
                let call_no = TAGLINE_CALLS.fetch_add(1, Ordering::SeqCst) + 1;
                let prefix = info
                    .args
                    .get("prefix")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let name = match parent {
                    meridias_beacon::execution::ResolvedValue::Object(obj) => obj
                        .resolve_field("name")
                        .ok()
                        .flatten()
                        .and_then(|v| v.into_scalar_json().as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                Ok(meridias_beacon::execution::ResolvedValue::from(format!(
                    "{prefix}:{name}#{call_no}"
                )))
            });

        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(provider);
            })
            .create()
    }

    async fn seed(app: &Application) -> QueryCounter {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("sel_authors", |table| {
                table.id();
                table.string("slug");
                table.string("name");
                table.string("email");
                table.text("bio");
                table.string("role");
                table.boolean("active");
                table.double("score");
                table.string("nick_name").nullable();
            })
            .await
            .expect("create sel_authors");

        conn.schema()
            .create("sel_posts", |table| {
                table.id();
                table.integer("author_id");
                table.string("title");
                table.text("body");
                table.integer("views");
            })
            .await
            .expect("create sel_posts");

        conn.schema()
            .create("sel_plain_items", |table| {
                table.id();
                table.string("label");
                table.string("extra");
            })
            .await
            .expect("create sel_plain_items");

        create!(SelAuthor {
            slug: "alice",
            name: "Alice",
            email: "alice@example.com",
            bio: "HUGE BIO ALICE",
            role: "admin",
            active: true,
            score: 9.5,
            nick_name: Some("ali".to_owned()),
        })
        .await
        .expect("insert alice");

        create!(SelAuthor {
            slug: "bob",
            name: "Bob",
            email: "bob@example.com",
            bio: "HUGE BIO BOB",
            role: "member",
            active: false,
            score: 4.25,
            nick_name: None,
        })
        .await
        .expect("insert bob");

        create!(SelPost {
            author_id: 1,
            title: "Hello",
            body: "Full post body 1",
            views: 10,
        })
        .await
        .expect("insert post 1");

        create!(SelPost {
            author_id: 1,
            title: "World",
            body: "Full post body 2",
            views: 25,
        })
        .await
        .expect("insert post 2");

        create!(SelPost {
            author_id: 2,
            title: "Bob Note",
            body: "Full post body 3",
            views: 7,
        })
        .await
        .expect("insert post 3");

        create!(SelPlainItem {
            label: "One",
            extra: "Extra 1",
        })
        .await
        .expect("insert plain 1");

        QueryCounter::attach_app(app).await
    }

    async fn gql(app: &Application, query: &str, variables: Value) -> Value {
        let resp = app
            .post("/graphql")
            .json(json!({
                "query": query,
                "variables": variables,
            }))
            .await;
        resp.assert_ok();
        let body = resp.json();
        assert!(body.get("errors").is_none(), "unexpected errors: {body:?}");
        body["data"].clone()
    }

    #[laravel::test(app = select_app)]
    async fn projects_only_needed_columns_and_preserves_cache_relations_and_builders(
        app: Application,
    ) {
        let counter = seed(&app).await;
        TAGLINE_CALLS.store(0, Ordering::SeqCst);

        // 1. `@all` selects PK + type-level `role` + `@cacheKey` `slug` (because SelAuthor has a `@cache` field!) + requested `name`.
        //    Does NOT select `email`, `bio`, `active`, `score`, `nick_name`.
        counter.reset();
        let data = gql(&app, "{ authors { name } }", json!({})).await;
        assert_eq!(
            data,
            json!({ "authors": [{ "name": "Alice" }, { "name": "Bob" }] })
        );
        let queries = counter.queries();
        assert_eq!(queries.len(), 1, "expected 1 SQL query, got {queries:?}");
        assert_eq!(
            queries[0],
            "select `sel_authors`.`id`, `sel_authors`.`role`, `sel_authors`.`name`, `sel_authors`.`slug` from `sel_authors`"
        );

        // 2. Types without `@select` still select all model columns (unchanged laravel-rust behavior).
        counter.reset();
        let data = gql(&app, "{ plainItems { label } }", json!({})).await;
        assert_eq!(data, json!({ "plainItems": [{ "label": "One" }] }));
        let queries = counter.queries();
        assert_eq!(queries.len(), 1);
        assert_eq!(
            queries[0],
            "select `sel_plain_items`.`id`, `sel_plain_items`.`label`, `sel_plain_items`.`extra` from `sel_plain_items`"
        );

        // 3. `@find` and `@first` project only needed columns.
        counter.reset();
        let data = gql(
            &app,
            r#"{ findAuthor(id: "1") { active score nickname greeting } }"#,
            json!({}),
        )
        .await;
        assert_eq!(
            data,
            json!({
                "findAuthor": {
                    "active": true,
                    "score": 9.5,
                    "nickname": "ali",
                    "greeting": "hi!"
                }
            })
        );
        let q = counter.queries();
        assert_eq!(q.len(), 1);
        assert!(
            q[0].starts_with(
                "select `sel_authors`.`id`, `sel_authors`.`role`, `sel_authors`.`active`, `sel_authors`.`score`, `sel_authors`.`nick_name`, `sel_authors`.`slug` from `sel_authors`"
            ),
            "unexpected @find SQL: {}",
            q[0]
        );
        assert!(q[0].contains("limit 2"), "expected limit 2: {}", q[0]);

        counter.reset();
        let data = gql(
            &app,
            "{ firstAuthor(orderBy: [{ column: ID, order: DESC }]) { name nickname } }",
            json!({}),
        )
        .await;
        assert_eq!(
            data,
            json!({ "firstAuthor": { "name": "Bob", "nickname": null } })
        );
        let q = counter.queries();
        assert_eq!(q.len(), 1);
        assert!(
            q[0].starts_with(
                "select `sel_authors`.`id`, `sel_authors`.`role`, `sel_authors`.`name`, `sel_authors`.`nick_name`, `sel_authors`.`slug` from `sel_authors`"
            ),
            "unexpected @first SQL: {}",
            q[0]
        );
        assert!(q[0].ends_with("limit 1"), "expected limit 1: {}", q[0]);

        // 4. Fragments + @skip/@include directives control projected columns.
        counter.reset();
        let data = gql(
            &app,
            r#"
            query Frag($withEmail: Boolean!) {
                authors {
                    ...NameFrag
                    ... on SelAuthor {
                        email @include(if: $withEmail)
                        bio @skip(if: true)
                    }
                }
            }
            fragment NameFrag on SelAuthor {
                name
            }
            "#,
            json!({ "withEmail": false }),
        )
        .await;
        assert_eq!(
            data,
            json!({ "authors": [{ "name": "Alice" }, { "name": "Bob" }] })
        );
        assert_eq!(
            counter.queries()[0],
            "select `sel_authors`.`id`, `sel_authors`.`role`, `sel_authors`.`name`, `sel_authors`.`slug` from `sel_authors`"
        );

        // 5. `@paginate` (`PAGINATOR`, `SIMPLE`, `CONNECTION` offset & `KEYSET`).
        counter.reset();
        let data = gql(
            &app,
            "{ authorsPage(first: 1, page: 1) { data { name } paginatorInfo { hasMorePages total } } }",
            json!({}),
        )
        .await;
        assert_eq!(
            data["authorsPage"]["data"],
            json!([{ "name": "Alice" }])
        );
        assert_eq!(data["authorsPage"]["paginatorInfo"]["total"], json!(2));
        let pq = counter.queries();
        assert!(
            pq.iter().any(|s| s.starts_with(
                "select `sel_authors`.`id`, `sel_authors`.`role`, `sel_authors`.`name`, `sel_authors`.`slug` from `sel_authors`"
            )),
            "expected projected PAGINATOR query in {pq:?}"
        );

        counter.reset();
        let data = gql(
            &app,
            "{ authorsSimple(first: 1, page: 2) { data { name } paginatorInfo { hasMorePages } } }",
            json!({}),
        )
        .await;
        assert_eq!(data["authorsSimple"]["data"], json!([{ "name": "Bob" }]));
        assert_eq!(
            counter.queries()[0],
            "select `sel_authors`.`id`, `sel_authors`.`role`, `sel_authors`.`name`, `sel_authors`.`slug` from `sel_authors` limit 2 offset 1"
        );

        counter.reset();
        let data = gql(
            &app,
            "{ authorsConn(first: 1) { edges { node { name } } pageInfo { hasNextPage } } }",
            json!({}),
        )
        .await;
        assert_eq!(
            data["authorsConn"]["edges"],
            json!([{ "node": { "name": "Alice" } }])
        );
        assert!(
            counter.queries()[0].starts_with(
                "select `sel_authors`.`id`, `sel_authors`.`role`, `sel_authors`.`name`, `sel_authors`.`slug` from `sel_authors`"
            ),
            "unexpected CONNECTION SQL: {:?}",
            counter.queries()
        );

        // KEYSET cursor mode: `name` is in orderBy, NOT selected in node -> must still be merged for cursor encoding!
        counter.reset();
        let data = gql(
            &app,
            "{ authorsKeyset(first: 1, orderBy: [{ column: NAME, order: ASC }]) { edges { cursor node { role } } pageInfo { hasNextPage endCursor } } }",
            json!({}),
        )
        .await;
        assert_eq!(
            data["authorsKeyset"]["edges"][0]["node"],
            json!({ "role": "admin" })
        );
        let cursor = data["authorsKeyset"]["pageInfo"]["endCursor"]
            .as_str()
            .expect("keyset cursor")
            .to_owned();
        assert!(
            counter.queries()[0].contains("`sel_authors`.`name`"),
            "keyset sort column must be projected: {:?}",
            counter.queries()
        );
        let page2 = gql(
            &app,
            r#"query Next($after: String) {
                authorsKeyset(first: 1, after: $after, orderBy: [{ column: NAME, order: ASC }]) {
                    edges { node { role } }
                    pageInfo { hasNextPage }
                }
            }"#,
            json!({ "after": cursor }),
        )
        .await;
        assert_eq!(
            page2["authorsKeyset"]["edges"][0]["node"],
            json!({ "role": "member" })
        );
        assert_eq!(page2["authorsKeyset"]["pageInfo"]["hasNextPage"], json!(false));

        // 6. Relations: `@belongsTo` adds FK (`author_id`), `@hasMany`/`@count`/`@aggregate` keep PK (`id`).
        counter.reset();
        let data = gql(
            &app,
            "{ posts { title author { name } } }",
            json!({}),
        )
        .await;
        assert_eq!(
            data["posts"],
            json!([
                { "title": "Hello", "author": { "name": "Alice" } },
                { "title": "World", "author": { "name": "Alice" } },
                { "title": "Bob Note", "author": { "name": "Bob" } }
            ])
        );
        let rel_queries = counter.queries();
        assert_eq!(
            rel_queries[0],
            "select `sel_posts`.`id`, `sel_posts`.`title`, `sel_posts`.`author_id` from `sel_posts`"
        );

        counter.reset();
        let data = gql(
            &app,
            "{ authors { name postsCount totalViews allPlainCount posts { title } } }",
            json!({}),
        )
        .await;
        assert_eq!(
            data["authors"],
            json!([
                {
                    "name": "Alice",
                    "postsCount": 2,
                    "totalViews": 35,
                    "allPlainCount": 1,
                    "posts": [{ "title": "Hello" }, { "title": "World" }]
                },
                {
                    "name": "Bob",
                    "postsCount": 1,
                    "totalViews": 7,
                    "allPlainCount": 1,
                    "posts": [{ "title": "Bob Note" }]
                }
            ])
        );
        assert_eq!(
            counter.queries()[0],
            "select `sel_authors`.`id`, `sel_authors`.`role`, `sel_authors`.`name`, `sel_authors`.`slug` from `sel_authors`"
        );

        // 7. `@cache` + `@cacheKey` isolation even when client omits `slug` (`@cacheKey`)!
        counter.reset();
        let first_run = gql(
            &app,
            r#"{ authors { cachedTagline(prefix: "hi") } }"#,
            json!({}),
        )
        .await;
        assert_eq!(
            first_run["authors"],
            json!([
                { "cachedTagline": "hi:Alice#1" },
                { "cachedTagline": "hi:Bob#2" }
            ])
        );
        assert!(
            counter.queries()[0].contains("`sel_authors`.`slug`"),
            "@cacheKey column must be projected automatically: {:?}",
            counter.queries()
        );
        // Second call hits the cache for BOTH Alice and Bob without re-invoking the resolver.
        let second_run = gql(
            &app,
            r#"{ authors { cachedTagline(prefix: "hi") } }"#,
            json!({}),
        )
        .await;
        assert_eq!(second_run, first_run);
        assert_eq!(TAGLINE_CALLS.load(Ordering::SeqCst), 2);

        // 8. Custom `@builder` with `JOIN`: qualified columns avoid ambiguity.
        counter.reset();
        let joined = gql(&app, "{ postsJoined { title } }", json!({})).await;
        assert_eq!(
            joined["postsJoined"],
            json!([{ "title": "Hello" }, { "title": "World" }])
        );
        let jq = counter.queries();
        assert_eq!(jq.len(), 1);
        assert!(
            jq[0].starts_with("select `sel_posts`.`id`, `sel_posts`.`title` from `sel_posts` inner join"),
            "unexpected joined SQL: {}",
            jq[0]
        );
    }
}
