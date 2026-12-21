//! Fase 5 ORM core integration tests against SQLite in-memory:
//! - Enriched `GraphQLModel` metadata & `ModelRegistry`
//! - All 12 filter directives (`@eq`, `@neq`, `@in`, `@notIn`, `@like`, `@where`,
//!   `@whereKey`, `@whereBetween`, `@whereNotBetween`, `@whereNull`, `@whereNotNull`,
//!   `@whereJsonContains`)
//! - `@find` (found, null, `fail: true`, >1 row error), `@first`, `@count`,
//!   `@aggregate` (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`), `@limit`
//! - Scopes (`ScopeFn`, `ArgScopeFn`, `inventory` `ScopeRegistration`), global scopes +
//!   `@withoutGlobalScopes`, and custom `@builder` callbacks
//! - `@bind` (`BindDirective`, `BindDefinition`, `PendingBinding`, `ModelBinding`,
//!   `resolve_bindings`, and `orm::bind::validation`).

use apollo_compiler::ExecutableDocument;
use laravel::Application;
use laravel::db::{DatabaseManager, Json as DbJson, col};
use laravel::model::{create, model};
use meridias_beacon::error::{ClientSafe, MeridiasBeaconError};
use meridias_beacon::execution::{ArgumentSetFactory, GraphQLObject, ResolvedValue, parse_and_validate_sdl};
use meridias_beacon::orm::bind::validation::{validate_bind_directive, validate_field_bindings};
use meridias_beacon::orm::{
    AggregateFunction, BindDefinition, ErasedModel, GraphQLModel, ModelAdapter, ModelFilter,
    ModelRegistry, PendingBinding, QuerySpec, extract_query_spec, parse_integer_key_db_value,
    resolve_bindings,
};
use meridias_beacon::provider::{MeridiasBeaconRegistry, MeridiasBeaconServiceProvider};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

fn field_json(obj: &dyn GraphQLObject, name: &str) -> JsonValue {
    match obj.resolve_field(name).expect("resolve").expect("present") {
        ResolvedValue::Scalar(v) => v,
        ResolvedValue::Null => JsonValue::Null,
        other => panic!("expected scalar for `{name}`, got {other:?}"),
    }
}

/// Test ORM model backing the Fase 5 SQLite integration suite.
#[model(table = "phase5_items")]
#[meridias_beacon::model(name = "Phase5Item")]
pub struct Phase5Item {
    /// Primary key.
    pub id: i64,
    /// Unique slug.
    pub slug: String,
    /// Item title.
    pub title: String,
    /// Lifecycle status.
    pub status: String,
    /// Numeric score for range/aggregate queries.
    pub score: i64,
    /// Optional notes for null/not-null checks.
    pub notes: Option<String>,
    /// JSON tag list for `@whereJsonContains`.
    pub tags: DbJson<Vec<String>>,
    /// Archived flag filtered by global scope.
    pub archived: bool,
}

fn sqlite_orm_app() -> Application {
    let sdl = r#"
        type Query {
            ping: String!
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
                    .register_model_scope::<Phase5Item, _>("published", |q| {
                        q.filter(col("status").eq("published"))
                    })
                    .register_model_arg_scope::<Phase5Item, _>("min_score", |q, val| {
                        let min = val.as_i64().unwrap_or(0);
                        q.filter(col("score").ge(min))
                    })
                    .register_model_global_scope::<Phase5Item, _>("not_archived", |q| {
                        q.filter(col("archived").eq(false))
                    })
                    .register_model_builder::<Phase5Item, _>("order_score_desc", |q, opt_val| {
                        let q = q.order_by(col("score").desc());
                        if let Some(min) = opt_val.and_then(|v| v.as_i64()) {
                            q.filter(col("score").ge(min))
                        } else {
                            q
                        }
                    }),
            );
        })
        .create()
}

async fn setup_items_table(app: &Application) {
    let db = app.resolve::<DatabaseManager>().await;
    let conn = db.default_connection().expect("sqlite connection");

    conn.schema()
        .create("phase5_items", |table| {
            table.id();
            table.string("slug");
            table.string("title");
            table.string("status");
            table.integer("score");
            table.text("notes").nullable();
            table.json("tags");
            table.boolean("archived");
        })
        .await
        .expect("create phase5_items");

    create!(Phase5Item {
        slug: "alpha",
        title: "Rust GraphQL Guide",
        status: "published",
        score: 10,
        notes: Some("intro".to_owned()),
        tags: DbJson(vec!["rust".to_owned(), "graphql".to_owned()]),
        archived: false,
    })
    .await
    .expect("seed alpha");

    create!(Phase5Item {
        slug: "beta",
        title: "Laravel ORM Deep Dive",
        status: "published",
        score: 30,
        notes: None,
        tags: DbJson(vec!["rust".to_owned(), "orm".to_owned()]),
        archived: false,
    })
    .await
    .expect("seed beta");

    create!(Phase5Item {
        slug: "gamma",
        title: "Draft Notes",
        status: "draft",
        score: 50,
        notes: Some("wip".to_owned()),
        tags: DbJson(vec!["draft".to_owned()]),
        archived: false,
    })
    .await
    .expect("seed gamma");

    create!(Phase5Item {
        slug: "delta",
        title: "Archived Entry",
        status: "published",
        score: 100,
        notes: Some("old".to_owned()),
        tags: DbJson(vec!["archive".to_owned()]),
        archived: true,
    })
    .await
    .expect("seed delta");
}

#[laravel::test(app = sqlite_orm_app)]
async fn graphql_model_metadata_and_all_twelve_filters_work_on_sqlite(app: Application) {
    setup_items_table(&app).await;

    // 1. Metadata checks
    assert_eq!(Phase5Item::model_name(), "Phase5Item");
    assert_eq!(Phase5Item::table_name(), "phase5_items");
    assert_eq!(Phase5Item::primary_key(), "id");
    assert_eq!(Phase5Item::connection_name(), None);
    let cols = Phase5Item::columns();
    assert!(cols.iter().any(|c| c.name == "id" && c.is_primary_key));
    assert!(cols.iter().any(|c| c.name == "slug" && !c.is_primary_key));
    let writable = Phase5Item::writable_columns();
    assert!(!writable.iter().any(|c| c.is_primary_key));
    assert!(writable.iter().any(|c| c.name == "title"));

    // Plain adapter (no global scopes) to test all 12 filters over all 4 rows.
    let adapter = ModelAdapter::<Phase5Item>::new();

    // @eq
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::Eq {
            column: "status".to_owned(),
            value: json!("draft"),
        }))
        .await
        .expect("eq");
    assert_eq!(rows.len(), 1);
    assert_eq!(field_json(rows[0].as_ref(), "slug"), json!("gamma"));

    // @neq
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::Neq {
            column: "status".to_owned(),
            value: json!("published"),
        }))
        .await
        .expect("neq");
    assert_eq!(rows.len(), 1);

    // @in
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::In {
            column: "slug".to_owned(),
            values: vec![json!("alpha"), json!("gamma")],
        }))
        .await
        .expect("in");
    assert_eq!(rows.len(), 2);

    // @notIn
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::NotIn {
            column: "slug".to_owned(),
            values: vec![json!("alpha"), json!("gamma")],
        }))
        .await
        .expect("notIn");
    assert_eq!(rows.len(), 2);

    // @like (with template)
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::Like {
            column: "title".to_owned(),
            value: "GraphQL".to_owned(),
            template: Some("%{}%".to_owned()),
        }))
        .await
        .expect("like");
    assert_eq!(rows.len(), 1);
    assert_eq!(field_json(rows[0].as_ref(), "slug"), json!("alpha"));

    // @where (operator >= and orWhere)
    let rows = adapter
        .query_all(
            &QuerySpec::new()
                .with_filter(ModelFilter::Where {
                    column: "score".to_owned(),
                    operator: ">=".to_owned(),
                    value: json!(50),
                    clause: None,
                })
                .with_filter(ModelFilter::Where {
                    column: "slug".to_owned(),
                    operator: "=".to_owned(),
                    value: json!("alpha"),
                    clause: Some("orWhere".to_owned()),
                }),
        )
        .await
        .expect("where + orWhere");
    assert_eq!(rows.len(), 3); // alpha(10), gamma(50), delta(100)

    // @whereKey
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::WhereKey { value: json!(2) }))
        .await
        .expect("whereKey");
    assert_eq!(rows.len(), 1);
    assert_eq!(field_json(rows[0].as_ref(), "slug"), json!("beta"));

    // @whereBetween
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::WhereBetween {
            column: "score".to_owned(),
            from: json!(20),
            to: json!(60),
        }))
        .await
        .expect("whereBetween");
    assert_eq!(rows.len(), 2); // beta(30), gamma(50)

    // @whereNotBetween
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::WhereNotBetween {
            column: "score".to_owned(),
            from: json!(20),
            to: json!(60),
        }))
        .await
        .expect("whereNotBetween");
    assert_eq!(rows.len(), 2); // alpha(10), delta(100)

    // @whereNull
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::WhereNull {
            column: "notes".to_owned(),
            is_null: true,
        }))
        .await
        .expect("whereNull");
    assert_eq!(rows.len(), 1);
    assert_eq!(field_json(rows[0].as_ref(), "slug"), json!("beta"));

    // @whereNotNull
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::WhereNotNull {
            column: "notes".to_owned(),
            is_not_null: true,
        }))
        .await
        .expect("whereNotNull");
    assert_eq!(rows.len(), 3);

    // @whereJsonContains
    let rows = adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::WhereJsonContains {
            column: "tags".to_owned(),
            value: json!("rust"),
        }))
        .await
        .expect("whereJsonContains");
    assert_eq!(rows.len(), 2); // alpha, beta
}

#[laravel::test(app = sqlite_orm_app)]
async fn scopes_global_scopes_builder_find_first_count_and_aggregates(app: Application) {
    setup_items_table(&app).await;

    let lh_reg = app.resolve::<MeridiasBeaconRegistry>().await;
    let models = ModelRegistry::from_meridias_beacon_registry(&lh_reg);
    let item_model = models.get("Phase5Item").expect("Phase5Item registered");

    // Global scope `not_archived` automatically filters out delta (archived = true).
    let visible = item_model.query_all(&QuerySpec::new()).await.expect("visible");
    assert_eq!(visible.len(), 3);

    // @withoutGlobalScopes (all) reveals delta too.
    let all = item_model
        .query_all(&QuerySpec::new().without_all_global_scopes())
        .await
        .expect("all");
    assert_eq!(all.len(), 4);

    // @withoutGlobalScopes(exclude: ["not_archived"]) reveals delta too.
    let excluded = item_model
        .query_all(&QuerySpec::new().without_global_scope("not_archived"))
        .await
        .expect("excluded");
    assert_eq!(excluded.len(), 4);

    // Named scope `published` + arg scope `min_score` + `@limit`
    let scoped = item_model
        .query_all(
            &QuerySpec::new()
                .with_scope("published")
                .with_arg_scope("min_score", json!(20))
                .with_limit(1),
        )
        .await
        .expect("scoped");
    assert_eq!(scoped.len(), 1);
    assert_eq!(field_json(scoped[0].as_ref(), "slug"), json!("beta"));

    // Custom `@builder(method: "order_score_desc", value: 20)`
    let built = item_model
        .query_all(&QuerySpec::new().with_builder("order_score_desc", Some(json!(20))))
        .await
        .expect("builder");
    assert_eq!(built.len(), 2);
    assert_eq!(field_json(built[0].as_ref(), "slug"), json!("gamma"));
    assert_eq!(field_json(built[1].as_ref(), "slug"), json!("beta"));

    // `@first`
    let first = item_model
        .fetch_first(&QuerySpec::new().with_builder("order_score_desc", None))
        .await
        .expect("first")
        .expect("has first");
    assert_eq!(field_json(first.as_ref(), "slug"), json!("gamma"));

    // `@find`: single match, missing with fail=false, missing with fail=true, >1 match error
    let found = item_model
        .fetch_find(
            &QuerySpec::new().with_filter(ModelFilter::Eq {
                column: "slug".to_owned(),
                value: json!("alpha"),
            }),
            true,
        )
        .await
        .expect("find alpha")
        .expect("alpha exists");
    assert_eq!(field_json(found.as_ref(), "score"), json!(10));

    let missing_ok = item_model
        .fetch_find(
            &QuerySpec::new().with_filter(ModelFilter::Eq {
                column: "slug".to_owned(),
                value: json!("missing"),
            }),
            false,
        )
        .await
        .expect("missing with fail=false returns None");
    assert!(missing_ok.is_none());

    let missing_err = item_model
        .fetch_find(
            &QuerySpec::new().with_filter(ModelFilter::Eq {
                column: "slug".to_owned(),
                value: json!("missing"),
            }),
            true,
        )
        .await
        .expect_err("missing with fail=true errors");
    assert!(matches!(
        missing_err,
        MeridiasBeaconError::ClientSafeModelNotFound { .. }
    ));
    assert!(missing_err.is_client_safe());

    let ambiguous_err = item_model
        .fetch_find(&QuerySpec::new(), false)
        .await
        .expect_err(">1 row should error");
    assert!(ambiguous_err.to_string().contains("more than one result"));

    // `@count` and `@aggregate` (`COUNT`, `SUM`, `AVG`, `MIN`, `MAX`) over visible rows (scores: 10, 30, 50)
    assert_eq!(item_model.fetch_count(&QuerySpec::new()).await.unwrap(), 3);
    assert_eq!(
        item_model
            .fetch_aggregate(AggregateFunction::Count, "notes", &QuerySpec::new())
            .await
            .unwrap(),
        json!(2) // alpha & gamma have non-null notes
    );
    assert_eq!(
        item_model
            .fetch_aggregate(AggregateFunction::Sum, "score", &QuerySpec::new())
            .await
            .unwrap(),
        json!(90)
    );
    assert_eq!(
        item_model
            .fetch_aggregate(AggregateFunction::Avg, "score", &QuerySpec::new())
            .await
            .unwrap(),
        json!(30.0)
    );
    assert_eq!(
        item_model
            .fetch_aggregate(AggregateFunction::Min, "score", &QuerySpec::new())
            .await
            .unwrap(),
        json!(10)
    );
    assert_eq!(
        item_model
            .fetch_aggregate(AggregateFunction::Max, "score", &QuerySpec::new())
            .await
            .unwrap(),
        json!(50)
    );
}

#[laravel::test(app = sqlite_orm_app)]
async fn extract_query_spec_and_bind_resolution_and_validation(app: Application) {
    setup_items_table(&app).await;

    let sdl = r#"
        input ScoreRange {
            from: Int!
            to: Int!
        }

        type Phase5Item {
            id: ID!
            slug: String!
            title: String!
            score: Int!
        }

        type Query {
            searchItems(
                status: String @eq
                excludeStatus: String @neq(key: "status")
                slugs: [String!] @in(key: "slug")
                search: String @like(key: "title", template: "%{}%")
                scoreRange: ScoreRange @whereBetween(key: "score")
                hasNotes: Boolean @whereNotNull(key: "notes")
                tag: String @whereJsonContains(key: "tags")
                limit: Int @limit
                minScore: Int @scope(name: "min_score")
            ): [Phase5Item!]! @all @withoutGlobalScopes(exclude: ["not_archived"]) @builder(method: "order_score_desc")

            inspectBound(
                item: String! @bind(model: "Phase5Item", column: "slug")
                many: [String!]! @bind(model: "Phase5Item", column: "slug")
                optionalItem: ID @bind(model: "Phase5Item")
            ): String!

            badBindModel(id: ID! @bind(model: "NoSuchModel")): String!
            badBindColumn(id: ID! @bind(model: "Phase5Item", column: "nonexistent_col")): String!
        }
    "#;
    let schema = parse_and_validate_sdl(sdl).expect("valid SDL");

    let lh_reg = app.resolve::<MeridiasBeaconRegistry>().await;
    let models = ModelRegistry::from_meridias_beacon_registry(&lh_reg);

    // 1. Test `extract_query_spec` on `searchItems`
    let doc = ExecutableDocument::parse_and_validate(
        &schema,
        r#"{ searchItems(status: "published", search: "Rust", scoreRange: { from: 5, to: 40 }, hasNotes: true, tag: "rust", limit: 5, minScore: 10) { slug } }"#,
        "q.graphql",
    )
    .expect("valid query");
    let op = doc.operations.anonymous.as_ref().unwrap();
    let field = match &op.selection_set.selections[0] {
        apollo_compiler::executable::Selection::Field(f) => f,
        _ => unreachable!(),
    };
    let query_obj = match schema.types.get("Query").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => o,
        _ => unreachable!(),
    };
    let field_def = &query_obj.fields["searchItems"].node;
    let arg_set = ArgumentSetFactory::from_field(&schema, field, &JsonMap::new()).expect("args");
    let spec = extract_query_spec(&field_def.directives, &arg_set, "id").expect("spec");

    assert_eq!(spec.limit, Some(5));
    assert_eq!(spec.excluded_global_scopes, vec!["not_archived"]);
    assert_eq!(spec.builders.len(), 1);
    assert_eq!(spec.scopes.len(), 1);

    let item_model = models.get("Phase5Item").unwrap();
    let results = item_model.query_all(&spec).await.expect("run extracted spec");
    assert_eq!(results.len(), 1);
    assert_eq!(field_json(results[0].as_ref(), "slug"), json!("alpha"));

    // 2. Test `@bind` resolution via `resolve_bindings`
    let bind_doc = ExecutableDocument::parse_and_validate(
        &schema,
        r#"{ inspectBound(item: "alpha", many: ["beta", "alpha"], optionalItem: null) }"#,
        "bind.graphql",
    )
    .expect("valid bind query");
    let bind_op = bind_doc.operations.anonymous.as_ref().unwrap();
    let bind_field = match &bind_op.selection_set.selections[0] {
        apollo_compiler::executable::Selection::Field(f) => f,
        _ => unreachable!(),
    };
    let bind_field_def = &query_obj.fields["inspectBound"].node;
    let bind_args =
        ArgumentSetFactory::from_field(&schema, bind_field, &JsonMap::new()).expect("bind args");

    let bindings = resolve_bindings(&bind_field_def.directives, &bind_args, &models)
        .await
        .expect("resolve bindings");
    assert_eq!(
        field_json(bindings["item"].as_single().unwrap().as_ref(), "title"),
        json!("Rust GraphQL Guide")
    );
    let many = bindings["many"].as_many();
    assert_eq!(many.len(), 2);
    assert_eq!(field_json(many[0].as_ref(), "slug"), json!("beta"));
    assert_eq!(field_json(many[1].as_ref(), "slug"), json!("alpha"));
    assert!(bindings["optionalItem"].as_single().is_none());

    // Missing binding returns ClientSafeModelNotFound
    let missing_pending = PendingBinding::new(
        BindDefinition {
            argument_name: "item".to_owned(),
            model_name: "Phase5Item".to_owned(),
            column: "slug".to_owned(),
            find: None,
            is_list: false,
            non_null: true,
        },
        json!("does-not-exist"),
    );
    let bind_err = missing_pending
        .resolve(&models)
        .await
        .expect_err("missing bind should error");
    assert!(matches!(
        bind_err,
        MeridiasBeaconError::ClientSafeModelNotFound { .. }
    ));

    // 3. Test `bind::validation` (`Bind/Validation/*`)
    let valid_defs = validate_field_bindings(bind_field_def, Some(&models))
        .expect("valid @bind definitions should pass");
    assert_eq!(valid_defs.len(), 3);

    let bad_model_def = &query_obj.fields["badBindModel"].node;
    let bad_model_err = validate_field_bindings(bad_model_def, Some(&models))
        .expect_err("unregistered model must fail");
    assert!(bad_model_err.to_string().contains("unregistered model"));

    let bad_col_def = &query_obj.fields["badBindColumn"].node;
    let bad_col_arg = &bad_col_def.arguments[0];
    let bad_col_dir = bad_col_arg.directives.get("bind").unwrap();
    let bad_col_err = validate_bind_directive(bad_col_arg, bad_col_dir, None, Some(&models))
        .expect_err("unknown column must fail");
    assert!(bad_col_err.to_string().contains("unknown column"));
}

/// Test ORM model with a string primary key verifying non-numeric IDs remain untouched.
#[model(table = "phase5_code_items")]
#[meridias_beacon::model(name = "Phase5CodeItem")]
pub struct Phase5CodeItem {
    /// String primary key.
    pub id: String,
    /// Display label.
    pub label: String,
}

#[laravel::test(app = sqlite_orm_app)]
async fn integer_primary_key_handles_non_numeric_ids_safely(app: Application) {
    setup_items_table(&app).await;
    let db = app.resolve::<DatabaseManager>().await;
    let conn = db.default_connection().expect("sqlite connection");
    conn.schema()
        .create("phase5_code_items", |table| {
            table.string("id").primary();
            table.string("label");
        })
        .await
        .expect("create string key table");

    let item = create!(Phase5Item {
        slug: "int-pk-test",
        title: "Int PK Test",
        status: "published",
        score: 10,
        notes: None,
        tags: DbJson(vec![]),
        archived: false,
    })
    .await
    .expect("insert int item");

    create!(Phase5CodeItem {
        id: "non-numeric-id",
        label: "Code Item",
    })
    .await
    .expect("insert string key item");

    assert!(Phase5Item::has_integer_key());
    assert!(!Phase5CodeItem::has_integer_key());

    assert!(parse_integer_key_db_value(&json!(42)).is_some());
    assert!(parse_integer_key_db_value(&json!("42")).is_some());
    assert!(parse_integer_key_db_value(&json!("-7")).is_some());
    assert!(parse_integer_key_db_value(&json!("non-existing")).is_none());
    assert!(parse_integer_key_db_value(&json!("01")).is_none());
    assert!(parse_integer_key_db_value(&json!("1.5")).is_none());
    assert!(parse_integer_key_db_value(&json!(1.5)).is_none());
    assert!(parse_integer_key_db_value(&json!(true)).is_none());

    let int_adapter = ModelAdapter::<Phase5Item>::new();
    let str_adapter = ModelAdapter::<Phase5CodeItem>::new();

    // @whereKey / find_by_pk_with_trashed with non-numeric ID returns None cleanly
    assert!(
        int_adapter
            .find_by_pk_with_trashed(&json!("non-existing"), meridias_beacon::directives::TrashedMode::Without)
            .await
            .expect("query must succeed")
            .is_none()
    );
    // Canonical numeric string still matches integer primary key
    let found = int_adapter
        .find_by_pk_with_trashed(
            &json!(item.id.to_string()),
            meridias_beacon::directives::TrashedMode::Without,
        )
        .await
        .expect("numeric string lookup")
        .expect("row found");
    assert_eq!(field_json(found.as_ref(), "id"), json!(item.id));

    // @eq, @in, @neq, @notIn, and @where on integer PK handle non-numeric IDs cleanly
    for empty_filter in [
        ModelFilter::Eq {
            column: "id".to_owned(),
            value: json!("non-existing"),
        },
        ModelFilter::WhereKey {
            value: json!(["non-existing", "01"]),
        },
        ModelFilter::In {
            column: "id".to_owned(),
            values: vec![json!("abc")],
        },
        ModelFilter::Where {
            column: "id".to_owned(),
            operator: "=".to_owned(),
            value: json!("non-existing"),
            clause: None,
        },
    ] {
        let rows = int_adapter
            .query_all(&QuerySpec::new().with_filter(empty_filter))
            .await
            .expect("empty filter query succeeds");
        assert!(rows.is_empty());
    }

    // Mixed @in keeps only valid numeric IDs
    let mixed = int_adapter
        .query_all(&QuerySpec::new().with_filter(ModelFilter::In {
            column: "id".to_owned(),
            values: vec![json!("non-existing"), json!(item.id.to_string())],
        }))
        .await
        .expect("mixed IN query succeeds");
    assert_eq!(mixed.len(), 1);

    // @neq / @notIn with non-numeric ID returns all visible rows (no rows excluded)
    let baseline_count = int_adapter
        .query_all(&QuerySpec::new())
        .await
        .expect("baseline query succeeds")
        .len();
    assert!(baseline_count >= 1);
    for all_filter in [
        ModelFilter::Neq {
            column: "id".to_owned(),
            value: json!("non-existing"),
        },
        ModelFilter::NotIn {
            column: "id".to_owned(),
            values: vec![json!("non-existing")],
        },
    ] {
        let rows = int_adapter
            .query_all(&QuerySpec::new().with_filter(all_filter))
            .await
            .expect("neq/notIn query succeeds");
        assert_eq!(rows.len(), baseline_count);
    }

    // update_record / delete_record with non-numeric ID return Ok(None)
    assert!(
        int_adapter
            .update_record(&json!("non-existing"), &JsonMap::new())
            .await
            .expect("update non-numeric ID")
            .is_none()
    );
    assert!(
        int_adapter
            .delete_record(&json!("non-existing"), false)
            .await
            .expect("delete non-numeric ID")
            .is_none()
    );

    // String primary key models still find non-numeric IDs normally
    let str_found = str_adapter
        .find_by_pk_with_trashed(
            &json!("non-numeric-id"),
            meridias_beacon::directives::TrashedMode::Without,
        )
        .await
        .expect("string key lookup")
        .expect("string key row found");
    assert_eq!(field_json(str_found.as_ref(), "label"), json!("Code Item"));
}
