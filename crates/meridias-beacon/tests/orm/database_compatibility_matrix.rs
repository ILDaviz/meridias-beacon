//! Fase 12 Database Compatibility Matrix Integration Tests
//!
//! - **Default (`cargo test --all-features`)**: Executes real SQLite in-memory GraphQL
//!   queries, batched `@hasMany`/`@belongsTo` relations, `@orderBy`, `@paginate`,
//!   `@create`, `@update`, and `@delete` through `MeridiasBeaconServiceProvider`.
//! - **Opt-in PostgreSQL (`#[ignore]`)**: Controlled via `BEACON_TEST_POSTGRES_URL`
//!   (e.g. `postgres://postgres:postgres@127.0.0.1:5432/lighthouse_test`).
//! - **Opt-in MySQL / MariaDB (`#[ignore]`)**: Controlled via `BEACON_TEST_MYSQL_URL`
//!   (e.g. `mysql://root:root@127.0.0.1:3306/lighthouse_test`).
//! - **`--no-default-features`**: Verifies clean compilation and explicit `database`
//!   feature diagnostics when ORM execution is disabled.

#[cfg(not(feature = "database"))]
mod no_db_matrix_tests {
    use meridias_beacon::execution::{ExecutableSchema, execute_query};

    #[tokio::test]
    async fn database_matrix_reports_clear_error_without_database_feature() {
        let sdl = r#"
            type Author {
                id: Int!
                name: String!
            }
            type Query {
                authors: [Author!]! @all
            }
        "#;

        let schema = ExecutableSchema::parse(sdl).expect("matrix SDL parses cleanly");
        let resp = execute_query(&schema, "{ authors { id name } }", None, None, true).await;
        assert_eq!(resp.errors.len(), 1);
        assert!(
            resp.errors[0].message.contains("database"),
            "expected explicit database feature error, got: {}",
            resp.errors[0].message
        );
    }
}

#[cfg(feature = "database")]
mod db_matrix_tests {
    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::{BelongsTo, HasMany, model};
    use meridias_beacon::orm::QueryCounter;
    use meridias_beacon::provider::MeridiasBeaconServiceProvider;
    use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};

    // -------------------------------------------------------------------------
    // Shared SQLite in-memory matrix models (default `cargo test`)
    // -------------------------------------------------------------------------

    #[meridias_beacon::model]
    #[model(table = "p12_sqlite_authors")]
    pub struct MatrixSqliteAuthor {
        pub id: i64,
        pub name: String,
        pub country: String,

        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<MatrixSqlitePost>,
    }

    #[meridias_beacon::model]
    #[model(table = "p12_sqlite_posts")]
    pub struct MatrixSqlitePost {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub views: i64,

        #[belongs_to(foreign_key = "author_id", owner_key = "id")]
        pub author: BelongsTo<MatrixSqliteAuthor>,
    }

    const SQLITE_MATRIX_SDL: &str = r#"
        type MatrixPostView @model(class: "MatrixSqlitePost") {
            id: Int!
            author_id: Int!
            title: String!
            views: Int!
            author: MatrixAuthorView @belongsTo
        }

        type MatrixAuthorView @model(class: "MatrixSqliteAuthor") {
            id: Int!
            name: String!
            country: String!
            posts: [MatrixPostView!]! @hasMany
        }

        type Query {
            authors(country: String @eq): [MatrixAuthorView!]!
                @all(model: "MatrixSqliteAuthor")
            author(id: Int! @whereKey): MatrixAuthorView
                @find(model: "MatrixSqliteAuthor")
            posts(orderBy: [OrderByClause!] @orderBy): [MatrixPostView!]!
                @paginate(model: "MatrixSqlitePost", defaultCount: 5, maxCount: 20)
        }

        type Mutation {
            createAuthor(name: String!, country: String!): MatrixAuthorView!
                @create(model: "MatrixSqliteAuthor")
            updateAuthor(id: Int!, name: String, country: String): MatrixAuthorView!
                @update(model: "MatrixSqliteAuthor")
            createPost(author_id: Int!, title: String!, views: Int!): MatrixPostView!
                @create(model: "MatrixSqlitePost")
            deletePost(id: Int!): MatrixPostView
                @delete(model: "MatrixSqlitePost")
        }
    "#;

    fn sqlite_matrix_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(MeridiasBeaconServiceProvider::new().schema_sdl(SQLITE_MATRIX_SDL));
            })
            .create()
    }

    #[laravel::test(app = sqlite_matrix_app)]
    async fn sqlite_in_memory_matrix_supports_queries_relations_and_mutations(app: Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite default connection");

        conn.schema()
            .create("p12_sqlite_authors", |t| {
                t.id();
                t.string("name");
                t.string("country");
            })
            .await
            .expect("create p12_sqlite_authors");

        conn.schema()
            .create("p12_sqlite_posts", |t| {
                t.id();
                t.integer("author_id");
                t.string("title");
                t.integer("views");
            })
            .await
            .expect("create p12_sqlite_posts");

        let created_alice = app
            .graphql(r#"mutation { createAuthor(name: "Alice", country: "IT") { id name country } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        let alice_id = created_alice["createAuthor"]["id"].as_i64().unwrap();

        let created_bob = app
            .graphql(r#"mutation { createAuthor(name: "Bob", country: "DE") { id name country } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        let bob_id = created_bob["createAuthor"]["id"].as_i64().unwrap();

        for (aid, title, views) in [
            (alice_id, "Alice Post 1", 100),
            (alice_id, "Alice Post 2", 250),
            (bob_id, "Bob Post 1", 75),
        ] {
            app.graphql(format!(
                r#"mutation {{ createPost(author_id: {aid}, title: "{title}", views: {views}) {{ id }} }}"#
            ))
            .await
            .assert_graphql_ok();
        }

        // Verify batched @hasMany SQL query count stays strictly O(1) per depth level
        let counter = QueryCounter::attach_app(&app).await;
        counter.reset();
        let authors_data = app
            .graphql("{ authors { id name posts { id title views } } }")
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(
            counter.count(),
            2,
            "SQLite batched @all + @hasMany must run in strictly 2 queries"
        );
        let authors = authors_data["authors"].as_array().unwrap();
        assert_eq!(authors.len(), 2);
        assert_eq!(authors[0]["posts"].as_array().unwrap().len(), 2);
        assert_eq!(authors[1]["posts"].as_array().unwrap().len(), 1);

        // Verify @eq + @find + @orderBy + @paginate
        let it_authors = app
            .graphql(r#"{ authors(country: "IT") { id name } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(it_authors["authors"].as_array().unwrap().len(), 1);

        let found = app
            .graphql(format!("{{ author(id: {alice_id}) {{ id name }} }}"))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(found["author"]["name"], "Alice");

        let paged = app
            .graphql(r#"{ posts(orderBy: [{ column: "views", order: DESC }], first: 2) { data { title views author { name } } paginatorInfo { total count } } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(paged["posts"]["paginatorInfo"]["total"], 3);
        assert_eq!(paged["posts"]["paginatorInfo"]["count"], 2);
        assert_eq!(paged["posts"]["data"][0]["title"], "Alice Post 2");
        assert_eq!(paged["posts"]["data"][0]["author"]["name"], "Alice");

        // Verify @update and @delete
        let updated = app
            .graphql(format!(
                r#"mutation {{ updateAuthor(id: {bob_id}, name: "Bobby") {{ id name country }} }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(updated["updateAuthor"]["name"], "Bobby");

        let post_id_to_delete = if let Some(id) = paged["posts"]["data"][0]["id"].as_i64() {
            id
        } else {
            let ids = app
                .graphql("{ posts(first: 1) { data { id } } }")
                .await
                .assert_graphql_ok()
                .graphql_data();
            ids["posts"]["data"][0]["id"].as_i64().unwrap()
        };

        let deleted = app
            .graphql(format!(
                r#"mutation {{ deletePost(id: {post_id_to_delete}) {{ id }} }}"#
            ))
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(deleted["deletePost"]["id"], post_id_to_delete);

        let remaining = app
            .graphql("{ posts(first: 10) { paginatorInfo { total } } }")
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(remaining["posts"]["paginatorInfo"]["total"], 2);
    }

    // -------------------------------------------------------------------------
    // External DB matrix helpers (opt-in PostgreSQL & MySQL/MariaDB #[ignore])
    // -------------------------------------------------------------------------

    #[cfg(any(feature = "database-postgres", feature = "database-mysql"))]
    async fn run_external_db_roundtrip(
        driver_env: &str,
        url: &str,
        authors_table: &str,
        posts_table: &str,
        sdl: &'static str,
    ) {
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([("DB_CONNECTION", driver_env), ("DATABASE_URL", url)])
            .with_providers(|providers| {
                providers.add(MeridiasBeaconServiceProvider::new().schema_sdl(sdl));
            })
            .create();
        app.boot().await.expect("external DB test application boots");

        let db = app.resolve::<DatabaseManager>().await;
        let conn = db
            .default_connection()
            .expect("external database default connection");

        conn.schema().drop_if_exists(posts_table).await.ok();
        conn.schema().drop_if_exists(authors_table).await.ok();

        conn.schema()
            .create(authors_table, |t| {
                t.id();
                t.string("name");
                t.string("country");
            })
            .await
            .expect("create external authors table");

        conn.schema()
            .create(posts_table, |t| {
                t.id();
                t.integer("author_id");
                t.string("title");
                t.integer("views");
            })
            .await
            .expect("create external posts table");

        let created = app
            .graphql(r#"mutation { createAuthor(name: "Ada", country: "UK") { id name } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        let author_id = created["createAuthor"]["id"].as_i64().unwrap();

        app.graphql(format!(
            r#"mutation {{ createPost(author_id: {author_id}, title: "Matrix Post", views: 42) {{ id title }} }}"#
        ))
        .await
        .assert_graphql_ok();

        let queried = app
            .graphql(r#"{ authors(country: "UK") { id name posts { id title views } } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        let authors = queried["authors"].as_array().unwrap();
        assert_eq!(authors.len(), 1);
        assert_eq!(authors[0]["name"], "Ada");
        assert_eq!(authors[0]["posts"].as_array().unwrap().len(), 1);
        assert_eq!(authors[0]["posts"][0]["title"], "Matrix Post");

        let paged = app
            .graphql(r#"{ posts(orderBy: [{ column: "views", order: DESC }], first: 5) { data { id title } paginatorInfo { total } } }"#)
            .await
            .assert_graphql_ok()
            .graphql_data();
        assert_eq!(paged["posts"]["paginatorInfo"]["total"], 1);
        let post_id = paged["posts"]["data"][0]["id"].as_i64().unwrap();

        app.graphql(format!(
            r#"mutation {{ deletePost(id: {post_id}) {{ id }} }}"#
        ))
        .await
        .assert_graphql_ok();

        conn.schema().drop_if_exists(posts_table).await.ok();
        conn.schema().drop_if_exists(authors_table).await.ok();
    }

    #[cfg(feature = "database-postgres")]
    #[meridias_beacon::model]
    #[model(table = "p12_pg_authors")]
    pub struct MatrixPgAuthor {
        pub id: i64,
        pub name: String,
        pub country: String,
        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<MatrixPgPost>,
    }

    #[cfg(feature = "database-postgres")]
    #[meridias_beacon::model]
    #[model(table = "p12_pg_posts")]
    pub struct MatrixPgPost {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub views: i64,
    }

    #[cfg(feature = "database-postgres")]
    const PG_MATRIX_SDL: &str = r#"
        type MatrixPgPostView @model(class: "MatrixPgPost") {
            id: Int!
            author_id: Int!
            title: String!
            views: Int!
        }

        type MatrixPgAuthorView @model(class: "MatrixPgAuthor") {
            id: Int!
            name: String!
            country: String!
            posts: [MatrixPgPostView!]! @hasMany
        }

        type Query {
            authors(country: String @eq): [MatrixPgAuthorView!]!
                @all(model: "MatrixPgAuthor")
            posts(orderBy: [OrderByClause!] @orderBy): [MatrixPgPostView!]!
                @paginate(model: "MatrixPgPost", defaultCount: 5, maxCount: 20)
        }

        type Mutation {
            createAuthor(name: String!, country: String!): MatrixPgAuthorView!
                @create(model: "MatrixPgAuthor")
            createPost(author_id: Int!, title: String!, views: Int!): MatrixPgPostView!
                @create(model: "MatrixPgPost")
            deletePost(id: Int!): MatrixPgPostView
                @delete(model: "MatrixPgPost")
        }
    "#;

    #[tokio::test]
    #[ignore = "Opt-in PostgreSQL matrix test: set BEACON_TEST_POSTGRES_URL and run with --all-features -- --ignored"]
    async fn postgres_matrix_opt_in_roundtrip() {
        let Ok(url) = std::env::var("BEACON_TEST_POSTGRES_URL") else {
            eprintln!("skipping postgres_matrix_opt_in_roundtrip: BEACON_TEST_POSTGRES_URL is not set");
            return;
        };
        assert!(!url.trim().is_empty(), "BEACON_TEST_POSTGRES_URL must not be empty");

        #[cfg(feature = "database-postgres")]
        {
            run_external_db_roundtrip(
                "postgres",
                &url,
                "p12_pg_authors",
                "p12_pg_posts",
                PG_MATRIX_SDL,
            )
            .await;
        }

        #[cfg(not(feature = "database-postgres"))]
        {
            let _ = url;
            panic!("enable `database-postgres` (or `--all-features`) to execute postgres_matrix_opt_in_roundtrip");
        }
    }

    #[cfg(feature = "database-mysql")]
    #[meridias_beacon::model]
    #[model(table = "p12_mysql_authors")]
    pub struct MatrixMysqlAuthor {
        pub id: i64,
        pub name: String,
        pub country: String,
        #[has_many(foreign_key = "author_id", local_key = "id")]
        pub posts: HasMany<MatrixMysqlPost>,
    }

    #[cfg(feature = "database-mysql")]
    #[meridias_beacon::model]
    #[model(table = "p12_mysql_posts")]
    pub struct MatrixMysqlPost {
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub views: i64,
    }

    #[cfg(feature = "database-mysql")]
    const MYSQL_MATRIX_SDL: &str = r#"
        type MatrixMysqlPostView @model(class: "MatrixMysqlPost") {
            id: Int!
            author_id: Int!
            title: String!
            views: Int!
        }

        type MatrixMysqlAuthorView @model(class: "MatrixMysqlAuthor") {
            id: Int!
            name: String!
            country: String!
            posts: [MatrixMysqlPostView!]! @hasMany
        }

        type Query {
            authors(country: String @eq): [MatrixMysqlAuthorView!]!
                @all(model: "MatrixMysqlAuthor")
            posts(orderBy: [OrderByClause!] @orderBy): [MatrixMysqlPostView!]!
                @paginate(model: "MatrixMysqlPost", defaultCount: 5, maxCount: 20)
        }

        type Mutation {
            createAuthor(name: String!, country: String!): MatrixMysqlAuthorView!
                @create(model: "MatrixMysqlAuthor")
            createPost(author_id: Int!, title: String!, views: Int!): MatrixMysqlPostView!
                @create(model: "MatrixMysqlPost")
            deletePost(id: Int!): MatrixMysqlPostView
                @delete(model: "MatrixMysqlPost")
        }
    "#;

    #[tokio::test]
    #[ignore = "Opt-in MySQL/MariaDB matrix test: set BEACON_TEST_MYSQL_URL and run with --all-features -- --ignored"]
    async fn mysql_matrix_opt_in_roundtrip() {
        let Ok(url) = std::env::var("BEACON_TEST_MYSQL_URL") else {
            eprintln!("skipping mysql_matrix_opt_in_roundtrip: BEACON_TEST_MYSQL_URL is not set");
            return;
        };
        assert!(!url.trim().is_empty(), "BEACON_TEST_MYSQL_URL must not be empty");

        #[cfg(feature = "database-mysql")]
        {
            run_external_db_roundtrip(
                "mysql",
                &url,
                "p12_mysql_authors",
                "p12_mysql_posts",
                MYSQL_MATRIX_SDL,
            )
            .await;
        }

        #[cfg(not(feature = "database-mysql"))]
        {
            let _ = url;
            panic!("enable `database-mysql` (or `--all-features`) to execute mysql_matrix_opt_in_roundtrip");
        }
    }
}
