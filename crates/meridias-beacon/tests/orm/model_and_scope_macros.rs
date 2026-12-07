//! Fase 5 tests for `#[meridias_beacon::model]` (enriched metadata + relations, above & below
//! `#[model]`), `#[meridias_beacon::scope]`, and `#[meridias_beacon::scopes]` auto-discovery against SQLite.

#[cfg(feature = "database")]
mod db_tests {
    use laravel::Application;
    use laravel::db::{Builder, DatabaseManager, col};
    use laravel::model::{BelongsTo, HasMany, HasOne, create, model};
    use meridias_beacon::orm::{
        GraphQLModel, ModelRegistry, QuerySpec, RelationDescriptor, RelationKind, ScopeInvocation,
    };
    use meridias_beacon::{scope, scopes};
    use serde_json::{Value as JsonValue, json};

    // `#[meridias_beacon::model]` placed ABOVE `#[model]`, with relations, soft_deletes, timestamps, connection.
    #[meridias_beacon::model(
        name = "AuthorRecord",
        soft_deletes = "archived_at",
        timestamps = false,
        connection = "sqlite"
    )]
    #[model(table = "macro_authors")]
    pub struct MacroAuthor {
        pub id: i64,
        pub name: String,
        pub archived_at: Option<String>,

        #[has_many]
        pub books: HasMany<MacroBook>,

        #[has_one]
        pub profile: HasOne<Option<MacroProfile>>,
    }

    // `#[meridias_beacon::model]` placed BELOW `#[model]`, with `#[belongs_to]`.
    #[model(table = "macro_books")]
    #[meridias_beacon::model(soft_deletes)]
    pub struct MacroBook {
        pub id: i64,
        pub macro_author_id: i64,
        pub title: String,
        pub rating: i64,
        pub published: bool,
        pub deleted_at: Option<String>,

        #[belongs_to]
        pub macro_author: BelongsTo<MacroAuthor>,
    }

    #[model(table = "macro_profiles")]
    #[meridias_beacon::model]
    pub struct MacroProfile {
        pub id: i64,
        pub macro_author_id: i64,
        pub bio: String,

        #[belongs_to]
        pub macro_author: BelongsTo<MacroAuthor>,
    }

    // Idiomatic `#[meridias_beacon::scopes]` block on `impl MacroBook`
    #[scopes]
    impl MacroBook {
        #[scope]
        pub fn published_only(query: Builder<Self>) -> Builder<Self> {
            query.filter(col("published").eq(true))
        }

        #[scope(name = "minRating")]
        pub fn min_rating(query: Builder<Self>, min: JsonValue) -> Builder<Self> {
            let threshold = min.as_i64().unwrap_or(0);
            query.filter(col("rating").ge(threshold))
        }

        #[scope(global, name = "nonNegativeRating")]
        pub fn non_negative(query: Builder<Self>) -> Builder<Self> {
            query.filter(col("rating").ge(0_i64))
        }

        // Plain non-scope helper method inside the same `impl` block should remain untouched.
        pub fn label(&self) -> String {
            format!("{} ({})", self.title, self.rating)
        }
    }

    // Standalone `#[meridias_beacon::scope(model = ...)]` functions (no-arg, typed-arg, global)
    #[scope(model = MacroBook, name = "titleMatches")]
    pub fn title_matches(query: Builder<MacroBook>, pattern: String) -> Builder<MacroBook> {
        query.filter(col("title").like(format!("%{pattern}%")))
    }

    #[scope(model = MacroAuthor, global)]
    pub fn non_empty_author_name(query: Builder<MacroAuthor>) -> Builder<MacroAuthor> {
        query.filter(col("name").ne(""))
    }

    #[scope(model = MacroAuthor)]
    pub fn named(query: Builder<MacroAuthor>, exact_name: JsonValue) -> Builder<MacroAuthor> {
        let target = exact_name.as_str().unwrap_or("");
        query.filter(col("name").eq(target))
    }

    fn sqlite_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create()
    }

    #[test]
    fn model_macro_emits_enriched_metadata_above_and_below_laravel_model() {
        assert_eq!(MacroAuthor::model_name(), "AuthorRecord");
        assert_eq!(MacroAuthor::table_name(), "macro_authors");
        assert_eq!(MacroAuthor::primary_key(), "id");
        assert_eq!(MacroAuthor::connection_name(), Some("sqlite"));
        assert!(!MacroAuthor::has_timestamps());
        assert_eq!(MacroAuthor::soft_delete_column(), Some("archived_at"));

        let author_cols: Vec<&str> = MacroAuthor::columns().iter().map(|c| c.name).collect();
        assert_eq!(author_cols, vec!["id", "name", "archived_at"]);
        let author_writable: Vec<&str> = MacroAuthor::writable_columns()
            .iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(author_writable, vec!["name", "archived_at"]);

        assert_eq!(
            MacroAuthor::relations(),
            vec![
                RelationDescriptor {
                    name: "books",
                    kind: RelationKind::HasMany,
                    target: "MacroBook",
                },
                RelationDescriptor {
                    name: "profile",
                    kind: RelationKind::HasOne,
                    target: "MacroProfile",
                },
            ]
        );

        assert_eq!(MacroBook::model_name(), "MacroBook");
        assert_eq!(MacroBook::table_name(), "macro_books");
        assert_eq!(MacroBook::soft_delete_column(), Some("deleted_at"));
        assert_eq!(
            MacroBook::relations(),
            vec![RelationDescriptor {
                name: "macro_author",
                kind: RelationKind::BelongsTo,
                target: "MacroAuthor",
            }]
        );
    }

    #[laravel::test(app = sqlite_app)]
    async fn scope_and_scopes_macros_auto_discover_and_execute_on_sqlite(app: Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("macro_authors", |table| {
                table.id();
                table.string("name");
                table.string("archived_at").nullable();
            })
            .await
            .expect("create macro_authors");

        conn.schema()
            .create("macro_books", |table| {
                table.id();
                table.integer("macro_author_id");
                table.string("title");
                table.integer("rating");
                table.boolean("published");
                table.string("deleted_at").nullable();
            })
            .await
            .expect("create macro_books");

        let alice = create!(MacroAuthor {
            name: "Alice",
            archived_at: None,
        })
        .await
        .expect("insert Alice");
        let _blank = create!(MacroAuthor {
            name: "",
            archived_at: None,
        })
        .await
        .expect("insert blank author");

        let b1 = create!(MacroBook {
            macro_author_id: alice.id,
            title: "Rust GraphQL Guide",
            rating: 5,
            published: true,
            deleted_at: None,
        })
        .await
        .expect("insert b1");
        assert_eq!(b1.label(), "Rust GraphQL Guide (5)");

        create!(MacroBook {
            macro_author_id: alice.id,
            title: "Draft Rust Notes",
            rating: 4,
            published: false,
            deleted_at: None,
        })
        .await
        .expect("insert b2");

        create!(MacroBook {
            macro_author_id: alice.id,
            title: "Hidden Negative Book",
            rating: -1,
            published: true,
            deleted_at: None,
        })
        .await
        .expect("insert b3");

        create!(MacroBook {
            macro_author_id: alice.id,
            title: "Soft Deleted Book",
            rating: 5,
            published: true,
            deleted_at: Some("2026-12-01T00:00:00Z".to_owned()),
        })
        .await
        .expect("insert b4");

        let registry = ModelRegistry::from_inventory();
        let book_model = registry.get("MacroBook").expect("MacroBook registered");
        let author_model = registry
            .get("AuthorRecord")
            .expect("AuthorRecord registered");

        // 1. Global scope `nonNegativeRating` + soft-delete filter exclude negative & deleted rows
        let base_books = book_model
            .query_all(&QuerySpec::default())
            .await
            .expect("base query");
        assert_eq!(base_books.len(), 2);

        // 2. Excluding global scope via `@withoutGlobalScopes(exclude: ["nonNegativeRating"])`
        let with_negative = book_model
            .query_all(&QuerySpec {
                excluded_global_scopes: vec!["nonNegativeRating".to_owned()],
                ..QuerySpec::default()
            })
            .await
            .expect("excluded global scope");
        assert_eq!(with_negative.len(), 3);

        // 3. Combining `#[scopes]` no-arg + arg scope + standalone typed-arg `#[scope]`
        let scoped_books = book_model
            .query_all(&QuerySpec {
                scopes: vec![
                    ScopeInvocation {
                        name: "published_only".to_owned(),
                        argument: None,
                    },
                    ScopeInvocation {
                        name: "minRating".to_owned(),
                        argument: Some(json!(5)),
                    },
                    ScopeInvocation {
                        name: "titleMatches".to_owned(),
                        argument: Some(json!("Guide")),
                    },
                ],
                ..QuerySpec::default()
            })
            .await
            .expect("scoped query");
        assert_eq!(scoped_books.len(), 1);
        assert_eq!(
            scoped_books[0]
                .resolve_field("title")
                .unwrap()
                .map(|v| v.into_scalar_json()),
            Some(json!("Rust GraphQL Guide"))
        );

        // 4. Standalone global + named arg scope on `AuthorRecord`
        let authors = author_model
            .query_all(&QuerySpec::default())
            .await
            .expect("authors with global scope");
        assert_eq!(authors.len(), 1);

        let named_count = author_model
            .fetch_count(&QuerySpec {
                scopes: vec![ScopeInvocation {
                    name: "named".to_owned(),
                    argument: Some(json!("Alice")),
                }],
                ..QuerySpec::default()
            })
            .await
            .expect("named author count");
        assert_eq!(named_count, 1);
    }
}
