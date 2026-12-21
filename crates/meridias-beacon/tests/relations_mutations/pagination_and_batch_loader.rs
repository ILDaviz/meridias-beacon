//! Fase 6 pagination & ORM batch-loader tests (compiling and passing under both
//! `--no-default-features` and `--all-features`).

use std::collections::BTreeMap;

use meridias_beacon::ast::ASTBuilder;
use meridias_beacon::config::PaginationConfig;
use meridias_beacon::execution::ResolvedValue;
use meridias_beacon::pagination::{
    ConnectionField, Cursor, PaginationArgs, PaginationManipulator, PaginationType, PaginatorField,
    SimplePaginatorField, ZeroPerPageLengthAwarePaginator, ZeroPerPagePaginator, paginate_slice,
};
use serde_json::{Value as JsonValue, json};

fn resolved_to_json(val: &ResolvedValue) -> JsonValue {
    match val {
        ResolvedValue::Null => JsonValue::Null,
        ResolvedValue::Scalar(v) => v.clone(),
        ResolvedValue::List(items) => {
            JsonValue::Array(items.iter().map(resolved_to_json).collect())
        }
        ResolvedValue::Map(map) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in map {
                obj.insert(k.clone(), resolved_to_json(v));
            }
            JsonValue::Object(obj)
        }
        ResolvedValue::Object(obj) => json!({ "__typename": obj.type_name() }),
    }
}

#[test]
fn cursor_encodes_and_decodes_rfc4648_base64() {
    assert_eq!(Cursor::encode(0), "MA==");
    assert_eq!(Cursor::encode(42), "NDI=");
    assert_eq!(Cursor::decode("MA==").unwrap(), 0);
    assert_eq!(Cursor::decode("NDI=").unwrap(), 42);

    for offset in [0, 1, 7, 15, 100, 999_999] {
        let encoded = Cursor::encode(offset);
        assert_eq!(Cursor::decode(&encoded).unwrap(), offset);
    }

    assert!(Cursor::decode("").is_err());
    assert!(Cursor::decode("!!!invalid!!!").is_err());
    assert!(Cursor::decode("bm90LW51bQ==").is_err()); // base64("not-num")
}

#[test]
fn pagination_args_validates_limits_defaults_and_windows() {
    let cfg = PaginationConfig {
        default_count: Some(10),
        max_count: Some(25),
        ..Default::default()
    };

    // Uses defaultCount when `first` is omitted
    let args = PaginationArgs::from_args(
        PaginationType::Paginator,
        &BTreeMap::new(),
        None,
        None,
        &cfg,
    )
    .expect("default count");
    assert_eq!(args.first, Some(10));
    assert_eq!(args.page, 1);
    let win = args.resolve_window(Some(50)).unwrap();
    assert_eq!((win.offset, win.limit, win.current_page), (0, 10, 1));

    // Rejects `first` exceeding maxCount
    let too_many = BTreeMap::from([("first".to_owned(), json!(30))]);
    let err = PaginationArgs::from_args(PaginationType::Paginator, &too_many, None, None, &cfg)
        .unwrap_err();
    assert!(err.to_string().contains("Maximum count of 25"));

    // Directive `maxCount` overrides config `max_count`
    let directive_ok = PaginationArgs::from_args(
        PaginationType::Paginator,
        &too_many,
        None,
        Some(50),
        &cfg,
    )
    .expect("directive maxCount allows 30");
    assert_eq!(directive_ok.first, Some(30));

    // Rejects negative `first`
    let neg = BTreeMap::from([("first".to_owned(), json!(-1))]);
    assert!(
        PaginationArgs::from_args(PaginationType::Paginator, &neg, None, None, &cfg).is_err()
    );

    // Rejects `first` + `last` together on Connection
    let both = BTreeMap::from([
        ("first".to_owned(), json!(5)),
        ("last".to_owned(), json!(5)),
    ]);
    assert!(
        PaginationArgs::from_args(PaginationType::Connection, &both, None, None, &cfg).is_err()
    );

    // Forward Connection window (`first: 3, after: cursor(1)`) -> offset 2, limit 3
    let fwd_args = BTreeMap::from([
        ("first".to_owned(), json!(3)),
        ("after".to_owned(), json!(Cursor::encode(1))),
    ]);
    let fwd = PaginationArgs::from_args(PaginationType::Connection, &fwd_args, None, None, &cfg)
        .expect("forward connection");
    let fwd_win = fwd.resolve_window(Some(10)).unwrap();
    assert_eq!((fwd_win.offset, fwd_win.limit), (2, 3));
    assert!(fwd_win.has_previous_page);

    // Backward Connection window (`last: 2, before: cursor(5)`) over total=10 -> indices [3, 4]
    let bwd_args = BTreeMap::from([
        ("last".to_owned(), json!(2)),
        ("before".to_owned(), json!(Cursor::encode(5))),
    ]);
    let bwd = PaginationArgs::from_args(PaginationType::Connection, &bwd_args, None, None, &cfg)
        .expect("backward connection");
    let bwd_win = bwd.resolve_window(Some(10)).unwrap();
    assert_eq!((bwd_win.offset, bwd_win.limit, bwd_win.is_backward), (3, 2, true));

    // `first: 0` triggers zero-per-page flag
    let zero_args = BTreeMap::from([("first".to_owned(), json!(0))]);
    let zero = PaginationArgs::from_args(PaginationType::Paginator, &zero_args, None, None, &cfg)
        .expect("zero first");
    assert!(zero.is_zero_per_page());
}

#[test]
fn pagination_args_supports_allow_unlimited_and_runtime_max_count_check() {
    let unlimited_cfg = PaginationConfig {
        default_count: None,
        max_count: None,
        allow_unlimited: true,
        ..Default::default()
    };

    // Explicit `first: null` returns single unlimited page without count query
    let null_first = BTreeMap::from([
        ("first".to_owned(), JsonValue::Null),
        ("page".to_owned(), json!(3)),
        ("after".to_owned(), json!(Cursor::encode(2))),
    ]);
    let args = PaginationArgs::from_args_with_options(
        PaginationType::Paginator,
        &null_first,
        None,
        None,
        None,
        &unlimited_cfg,
    )
    .expect("first: null allowed");
    assert!(args.is_unlimited());
    assert_eq!(args.first, None);
    assert_eq!(args.page, 1);
    assert_eq!(args.after, None);
    assert!(!args.needs_total);
    let win = args.resolve_window(None).unwrap();
    assert_eq!((win.offset, win.limit, win.current_page), (0, usize::MAX, 1));

    // Omitted `first` with no defaultCount also becomes unlimited when allowed
    let omitted = PaginationArgs::from_args_with_options(
        PaginationType::Simple,
        &BTreeMap::new(),
        None,
        None,
        None,
        &unlimited_cfg,
    )
    .expect("omitted first allowed");
    assert!(omitted.is_unlimited());

    // Omitted `first` with defaultCount uses default; explicit `first: null` overrides default
    let with_default_cfg = PaginationConfig {
        default_count: Some(10),
        max_count: None,
        allow_unlimited: true,
        ..Default::default()
    };
    let defaulted = PaginationArgs::from_args_with_options(
        PaginationType::Paginator,
        &BTreeMap::new(),
        None,
        None,
        None,
        &with_default_cfg,
    )
    .expect("defaulted");
    assert_eq!(defaulted.first, Some(10));
    assert!(!defaulted.is_unlimited());

    let explicit_override = PaginationArgs::from_args_with_options(
        PaginationType::Paginator,
        &null_first,
        Some(Some(10)),
        None,
        None,
        &with_default_cfg,
    )
    .expect("explicit null overrides defaultCount");
    assert!(explicit_override.is_unlimited());

    // Config max_count set after schema caching rejects `first: null` at runtime
    let cached_cfg_with_max = PaginationConfig {
        default_count: None,
        max_count: Some(50),
        allow_unlimited: true,
        ..Default::default()
    };
    let err = PaginationArgs::from_args_with_options(
        PaginationType::Paginator,
        &null_first,
        None,
        None,
        Some(true),
        &cached_cfg_with_max,
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Maximum count of 50")
            && err.to_string().contains("unlimited"),
        "unexpected error: {err}"
    );

    // Directive `maxCount: null` (Some(None)) overrides default config max_count: Some(100)
    let default_cfg = PaginationConfig::default();
    let dir_override = PaginationArgs::from_args_with_options(
        PaginationType::Paginator,
        &null_first,
        None,
        Some(None),
        Some(true),
        &default_cfg,
    )
    .expect("directive maxCount: null overrides config max_count");
    assert!(dir_override.is_unlimited());

    // Disallowed `first: null` errors when allow_unlimited is false
    let disallowed = PaginationArgs::from_args_with_options(
        PaginationType::Paginator,
        &null_first,
        None,
        Some(None),
        Some(false),
        &unlimited_cfg,
    )
    .unwrap_err();
    assert!(
        disallowed.to_string().contains("not allowed"),
        "unexpected error: {disallowed}"
    );
}

#[test]
fn pagination_manipulator_handles_allow_unlimited_and_rejects_with_max_count() {
    let sdl = r#"
        type Role { id: ID! name: String! }
        type Post {
            id: ID!
            title: String!
            roles: [Role!]! @belongsToMany(type: PAGINATOR, allowUnlimited: true, maxCount: null)
        }
        type Query {
            posts: [Post!]! @paginate(allowUnlimited: true, maxCount: null)
            simplePosts: [Post!]! @paginate(type: SIMPLE, allowUnlimited: true, maxCount: null, defaultCount: 5)
            boundedPosts: [Post!]! @paginate(allowUnlimited: false, maxCount: 25)
        }
    "#;

    let mut builder = ASTBuilder::new();
    PaginationManipulator::from_config(&PaginationConfig::default())
        .register_on_builder(&mut builder);
    let doc = builder.build(sdl).expect("valid allowUnlimited schema");
    let valid = doc.validate().expect("generated schema must be valid");

    let query_obj = match valid.types.get("Query").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => o,
        _ => unreachable!(),
    };
    let first_ty = |field: &str| {
        query_obj.fields[field]
            .arguments
            .iter()
            .find(|a| a.name == "first")
            .unwrap()
            .ty
            .to_string()
    };
    assert_eq!(first_ty("posts"), "Int");
    assert_eq!(first_ty("simplePosts"), "Int");
    assert_eq!(first_ty("boundedPosts"), "Int!");

    let post_obj = match valid.types.get("Post").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => o,
        _ => unreachable!(),
    };
    let rel_first_ty = post_obj.fields["roles"]
        .arguments
        .iter()
        .find(|a| a.name == "first")
        .unwrap()
        .ty
        .to_string();
    assert_eq!(rel_first_ty, "Int");
    assert_eq!(
        doc.metadata["pagination.Query.posts"]["allowUnlimited"],
        json!(true)
    );
    assert_eq!(
        doc.metadata["pagination.Query.boundedPosts"]["allowUnlimited"],
        json!(false)
    );

    // Rejects `allowUnlimited: true` combined with directive `maxCount`
    let bad_dir_sdl = r#"
        type Post { id: ID! }
        type Query { posts: [Post!]! @paginate(allowUnlimited: true, maxCount: 50) }
    "#;
    let mut builder = ASTBuilder::new();
    PaginationManipulator::new().register_on_builder(&mut builder);
    let err = builder.build(bad_dir_sdl).unwrap_err();
    assert!(err.to_string().contains("Can not allow unlimited results"));

    // Rejects `allowUnlimited: true` when inheriting config `max_count: Some(100)`
    let bad_inherited_sdl = r#"
        type Post { id: ID! }
        type Query { posts: [Post!]! @paginate(allowUnlimited: true) }
    "#;
    let mut builder = ASTBuilder::new();
    PaginationManipulator::from_config(&PaginationConfig::default())
        .register_on_builder(&mut builder);
    let err = builder.build(bad_inherited_sdl).unwrap_err();
    assert!(err.to_string().contains("maximum count is 100"));

    // Global `allow_unlimited: true` with `max_count: None`: field setting `maxCount` must opt out
    let global_cfg = PaginationConfig {
        default_count: None,
        max_count: None,
        allow_unlimited: true,
        ..Default::default()
    };
    let mut builder = ASTBuilder::new();
    PaginationManipulator::from_config(&global_cfg).register_on_builder(&mut builder);
    let err = builder
        .build("type Post { id: ID! } type Query { posts: [Post!]! @paginate(maxCount: 10) }")
        .unwrap_err();
    assert!(err.to_string().contains("maximum count is 10"));

    let mut builder = ASTBuilder::new();
    PaginationManipulator::from_config(&global_cfg).register_on_builder(&mut builder);
    let ok = builder
        .build("type Post { id: ID! } type Query { posts: [Post!]! @paginate(maxCount: 10, allowUnlimited: false) }")
        .expect("opt-out with allowUnlimited: false succeeds");
    let q = match ok.schema().types.get("Query").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => o,
        _ => unreachable!(),
    };
    assert_eq!(
        q.fields["posts"]
            .arguments
            .iter()
            .find(|a| a.name == "first")
            .unwrap()
            .ty
            .to_string(),
        "Int!"
    );
}

#[test]
fn paginate_slice_formats_unlimited_single_page_for_all_types() {
    let items: Vec<ResolvedValue> = (1..=5).map(|i| ResolvedValue::from(format!("item-{i}"))).collect();

    let pag = resolved_to_json(
        &paginate_slice(items.clone(), &PaginationArgs::unlimited(PaginationType::Paginator)).unwrap(),
    );
    assert_eq!(pag["data"].as_array().unwrap().len(), 5);
    assert_eq!(
        pag["paginatorInfo"],
        json!({
            "count": 5,
            "currentPage": 1,
            "firstItem": 1,
            "hasMorePages": false,
            "lastItem": 5,
            "lastPage": 1,
            "perPage": 5,
            "total": 5
        })
    );

    let simple = resolved_to_json(
        &paginate_slice(items.clone(), &PaginationArgs::unlimited(PaginationType::Simple)).unwrap(),
    );
    assert_eq!(simple["data"].as_array().unwrap().len(), 5);
    assert_eq!(simple["paginatorInfo"]["perPage"], json!(5));
    assert_eq!(simple["paginatorInfo"]["hasMorePages"], json!(false));

    let conn = resolved_to_json(
        &paginate_slice(items, &PaginationArgs::unlimited(PaginationType::Connection)).unwrap(),
    );
    assert_eq!(conn["edges"].as_array().unwrap().len(), 5);
    assert_eq!(conn["pageInfo"]["total"], json!(5));
    assert_eq!(conn["pageInfo"]["count"], json!(5));
    assert_eq!(conn["pageInfo"]["lastPage"], json!(1));
    assert_eq!(conn["pageInfo"]["hasNextPage"], json!(false));
    assert_eq!(conn["pageInfo"]["hasPreviousPage"], json!(false));

    // Empty collection keeps perPage >= 1
    let empty_pag = resolved_to_json(
        &paginate_slice(Vec::new(), &PaginationArgs::unlimited(PaginationType::Paginator)).unwrap(),
    );
    assert_eq!(empty_pag["paginatorInfo"]["total"], json!(0));
    assert_eq!(empty_pag["paginatorInfo"]["perPage"], json!(1));
    assert_eq!(empty_pag["paginatorInfo"]["firstItem"], json!(null));
    assert_eq!(empty_pag["paginatorInfo"]["lastItem"], json!(null));
    assert_eq!(empty_pag["paginatorInfo"]["lastPage"], json!(1));
    assert_eq!(empty_pag["paginatorInfo"]["hasMorePages"], json!(false));
}

#[test]
fn pagination_manipulator_generates_types_args_and_preserves_custom_edge_type() {
    let sdl = r#"
        type Role {
            id: ID!
            name: String!
        }

        type CustomRoleEdge {
            cursor: String!
            assignedAt: String
            node: Role!
        }

        type Post {
            id: ID!
            title: String!
            tags: [Role!]! @hasMany
            paginatedRoles: [Role!]! @belongsToMany(type: CONNECTION, edgeType: "CustomRoleEdge", defaultCount: 5)
        }

        type Query {
            posts: [Post!]! @paginate(defaultCount: 10)
            simplePosts: [Post!]! @paginate(type: SIMPLE)
            postConnection: [Post!]! @paginate(type: CONNECTION)
        }
    "#;

    let mut builder = ASTBuilder::new();
    PaginationManipulator::new().register_on_builder(&mut builder);
    let doc = builder.build(sdl).expect("manipulate AST");
    let valid = doc.validate().expect("generated pagination schema must be valid GraphQL");

    // Generated wrapper & info types exist
    assert!(valid.types.contains_key("PaginatorInfo"));
    assert!(valid.types.contains_key("PostPaginator"));
    assert!(valid.types.contains_key("SimplePaginatorInfo"));
    assert!(valid.types.contains_key("PostSimplePaginator"));
    assert!(valid.types.contains_key("PageInfo"));
    assert!(valid.types.contains_key("PostEdge"));
    assert!(valid.types.contains_key("PostConnection"));
    assert!(valid.types.contains_key("RoleConnection"));

    // CustomRoleEdge preserved its `assignedAt` field!
    let custom_edge = match valid.types.get("CustomRoleEdge").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => o,
        _ => unreachable!(),
    };
    assert!(custom_edge.fields.contains_key("assignedAt"));
    assert!(custom_edge.fields.contains_key("cursor"));
    assert!(custom_edge.fields.contains_key("node"));

    // Query return types rewritten + arguments added
    let query_obj = match valid.types.get("Query").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => o,
        _ => unreachable!(),
    };
    let posts_field = &query_obj.fields["posts"];
    assert_eq!(posts_field.ty.to_string(), "PostPaginator!");
    assert!(posts_field.arguments.iter().any(|a| a.name == "first"));
    assert!(posts_field.arguments.iter().any(|a| a.name == "page"));

    let simple_field = &query_obj.fields["simplePosts"];
    assert_eq!(simple_field.ty.to_string(), "PostSimplePaginator!");

    let conn_field = &query_obj.fields["postConnection"];
    assert_eq!(conn_field.ty.to_string(), "PostConnection!");
    for expected in ["first", "after", "last", "before"] {
        assert!(conn_field.arguments.iter().any(|a| a.name == expected));
    }

    // Unpaginated `@hasMany` left untouched; paginated `@belongsToMany(type: CONNECTION)` rewritten!
    let post_obj = match valid.types.get("Post").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => o,
        _ => unreachable!(),
    };
    assert_eq!(post_obj.fields["tags"].ty.to_string(), "[Role!]!");
    assert_eq!(
        post_obj.fields["paginatedRoles"].ty.to_string(),
        "RoleConnection!"
    );

    // Metadata recorded for executor
    assert_eq!(
        doc.metadata["pagination.Query.posts"]["itemType"],
        json!("Post")
    );
    assert_eq!(
        doc.metadata["pagination.Post.paginatedRoles"]["type"],
        json!("CONNECTION")
    );
}

#[test]
fn paginator_simple_connection_and_zero_per_page_fields_format_correctly() {
    let items: Vec<ResolvedValue> = (1..=5).map(|i| ResolvedValue::from(format!("item-{i}"))).collect();

    // PAGINATOR page 2 of 2 per page -> items 3, 4
    let pag = paginate_slice(items.clone(), &PaginationArgs::offset(PaginationType::Paginator, 2, 2))
        .unwrap();
    let pag_json = resolved_to_json(&pag);
    assert_eq!(pag_json["data"], json!(["item-3", "item-4"]));
    assert_eq!(
        pag_json["paginatorInfo"],
        json!({
            "count": 2,
            "currentPage": 2,
            "firstItem": 3,
            "hasMorePages": true,
            "lastItem": 4,
            "lastPage": 3,
            "perPage": 2,
            "total": 5
        })
    );

    // SIMPLE page 3 of 2 per page -> item 5, hasMorePages=false
    let simple = paginate_slice(items.clone(), &PaginationArgs::offset(PaginationType::Simple, 2, 3))
        .unwrap();
    let simple_json = resolved_to_json(&simple);
    assert_eq!(simple_json["data"], json!(["item-5"]));
    assert_eq!(simple_json["paginatorInfo"]["hasMorePages"], json!(false));
    assert_eq!(simple_json["paginatorInfo"]["firstItem"], json!(5));
    assert_eq!(simple_json["paginatorInfo"]["lastItem"], json!(5));

    // CONNECTION forward `first: 2, after: cursor(0)` -> items 2, 3
    let conn = paginate_slice(
        items.clone(),
        &PaginationArgs::connection(Some(2), Some(Cursor::encode(0)), None, None),
    )
    .unwrap();
    let conn_json = resolved_to_json(&conn);
    assert_eq!(conn_json["edges"].as_array().unwrap().len(), 2);
    assert_eq!(conn_json["edges"][0]["node"], json!("item-2"));
    assert_eq!(conn_json["edges"][0]["cursor"], json!(Cursor::encode(1)));
    assert_eq!(conn_json["edges"][1]["node"], json!("item-3"));
    assert_eq!(conn_json["pageInfo"]["hasPreviousPage"], json!(true));
    assert_eq!(conn_json["pageInfo"]["hasNextPage"], json!(true));
    assert_eq!(conn_json["pageInfo"]["total"], json!(5));

    // ZeroPerPagePaginator & ZeroPerPageLengthAwarePaginator
    let zp_simple = resolved_to_json(&ZeroPerPagePaginator::new(1).to_resolved_value());
    assert_eq!(zp_simple["data"], json!([]));
    assert_eq!(zp_simple["paginatorInfo"]["perPage"], json!(0));
    assert_eq!(zp_simple["paginatorInfo"]["hasMorePages"], json!(false));

    let zp_len = resolved_to_json(&ZeroPerPageLengthAwarePaginator::new(42, 1).to_paginator_value());
    assert_eq!(zp_len["data"], json!([]));
    assert_eq!(zp_len["paginatorInfo"]["total"], json!(42));
    assert_eq!(zp_len["paginatorInfo"]["perPage"], json!(0));

    // Direct field builders sanity check
    let direct_p = PaginatorField::build(vec![], 0, 10, 1);
    assert_eq!(resolved_to_json(&direct_p)["paginatorInfo"]["lastPage"], json!(1));
    let direct_s = SimplePaginatorField::build(vec![], false, 10, 1);
    assert_eq!(resolved_to_json(&direct_s)["paginatorInfo"]["firstItem"], json!(null));
    let direct_c = ConnectionField::build(vec![], 0, 0, 10, 1, false, false);
    assert_eq!(resolved_to_json(&direct_c)["pageInfo"]["startCursor"], json!(null));
}

#[cfg(feature = "database")]
mod database_batch_and_pagination_tests {
    use std::sync::Arc;

    use laravel::Application;
    use laravel::db::DatabaseManager;
    use laravel::model::{create, model};
    use meridias_beacon::orm::{
        AggregateFunction, AggregateModelsLoader, BatchKey, BatchLoaderRegistry, CountModelsLoader,
        LoadedRelation, ModelRegistry, PaginatedModelsLoader, QueryCounter, QuerySpec,
        RelationKind, RelationSpec, SimpleModelsLoader,
    };
    use meridias_beacon::provider::{MeridiasBeaconRegistry, MeridiasBeaconServiceProvider};

    use super::*;

    /// Parent user model for Fase 6 batch-loading tests.
    #[model(table = "p6_authors")]
    #[meridias_beacon::model(name = "P6Author")]
    pub struct P6Author {
        /// Primary key.
        pub id: i64,
        /// Author name.
        pub name: String,
    }

    /// Child book model for Fase 6 batch-loading & pagination tests.
    #[model(table = "p6_books")]
    #[meridias_beacon::model(name = "P6Book")]
    pub struct P6Book {
        /// Primary key.
        pub id: i64,
        /// Foreign key to `p6_authors.id`.
        pub p6_author_id: i64,
        /// Book title.
        pub title: String,
        /// Page count for aggregates.
        pub pages: i64,
    }

    fn sqlite_p6_app() -> Application {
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
                        .register_relation::<P6Author>(
                            RelationSpec::new("books", RelationKind::HasMany, "P6Book")
                                .with_foreign_key("p6_author_id"),
                        ),
                );
            })
            .create()
    }

    #[laravel::test(app = sqlite_p6_app)]
    async fn batch_loaders_and_fetch_paginated_enforce_anti_n_plus_one_and_zero_per_page(
        app: Application,
    ) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("p6_authors", |t| {
                t.id();
                t.string("name");
            })
            .await
            .expect("create p6_authors");

        conn.schema()
            .create("p6_books", |t| {
                t.id();
                t.integer("p6_author_id");
                t.string("title");
                t.integer("pages");
            })
            .await
            .expect("create p6_books");

        // Seed 5 authors with 3 books each (15 books total)
        for a in 1..=5_i64 {
            create!(P6Author {
                name: format!("Author {a}"),
            })
            .await
            .expect("seed author");
            for b in 1..=3_i64 {
                create!(P6Book {
                    p6_author_id: a,
                    title: format!("Book {a}-{b}"),
                    pages: a * 100 + b * 10,
                })
                .await
                .expect("seed book");
            }
        }

        let lh_reg = app.resolve::<MeridiasBeaconRegistry>().await;
        let models = ModelRegistry::from_meridias_beacon_registry(&lh_reg);
        let author_model = models.get("P6Author").unwrap();
        let book_model = models.get("P6Book").unwrap();

        let counter = QueryCounter::attach(&db);

        // 1. Load 5 authors + batch-load their books -> STRICTLY 2 SQL queries (1 authors + 1 books)!
        let authors = author_model.query_all(&QuerySpec::new()).await.unwrap();
        assert_eq!(authors.len(), 5);

        let books_rel = author_model.relation_spec("books").expect("books relation");
        let batch_reg = BatchLoaderRegistry::new();
        let key = BatchKey::new("P6Author", "books", "books", "{}", "simple");
        let loader = batch_reg
            .prime_cohort(
                key,
                Arc::new(SimpleModelsLoader::new(
                    "P6Author",
                    books_rel.clone(),
                    QuerySpec::new(),
                )),
                &authors,
                "id",
                &models,
            )
            .await
            .expect("prime books cohort");

        assert_eq!(
            counter.count(),
            2,
            "expected strictly 2 SQL queries (1 authors + 1 batched books), got: {:?}",
            counter.queries()
        );

        for author in &authors {
            let loaded = loader.get(author.as_ref(), "id").expect("cached");
            match loaded {
                LoadedRelation::Many(books) => assert_eq!(books.len(), 3),
                other => panic!("expected Many, got {other:?}"),
            }
        }

        // 2. CountModelsLoader & AggregateModelsLoader in 1 SQL query each!
        counter.reset();
        let count_key = BatchKey::new("P6Author", "booksCount", "books", "{}", "count");
        let count_loader = batch_reg
            .prime_cohort(
                count_key,
                Arc::new(CountModelsLoader::new(
                    "P6Author",
                    books_rel.clone(),
                    QuerySpec::new(),
                )),
                &authors,
                "id",
                &models,
            )
            .await
            .unwrap();
        assert_eq!(counter.count(), 1);
        match count_loader.get(authors[0].as_ref(), "id").unwrap() {
            LoadedRelation::Count(n) => assert_eq!(n, 3),
            other => panic!("expected Count, got {other:?}"),
        }

        counter.reset();
        let agg_key = BatchKey::new("P6Author", "totalPages", "books", "{}", "agg:SUM:pages");
        let agg_loader = batch_reg
            .prime_cohort(
                agg_key,
                Arc::new(AggregateModelsLoader::new(
                    "P6Author",
                    books_rel.clone(),
                    AggregateFunction::Sum,
                    "pages",
                    QuerySpec::new(),
                )),
                &authors,
                "id",
                &models,
            )
            .await
            .unwrap();
        assert_eq!(counter.count(), 1);
        // Author 1 has books with pages 110, 120, 130 -> sum 360
        match agg_loader.get(authors[0].as_ref(), "id").unwrap() {
            LoadedRelation::Aggregate(v) => assert_eq!(v, json!(360)),
            other => panic!("expected Aggregate, got {other:?}"),
        }

        // 3. PaginatedModelsLoader for relation pagination (`first: 2, page: 1`)
        counter.reset();
        let pag_key = BatchKey::new("P6Author", "booksPag", "books", "{\"first\":2}", "pag");
        let pag_loader = batch_reg
            .prime_cohort(
                pag_key,
                Arc::new(PaginatedModelsLoader::new(
                    "P6Author",
                    books_rel,
                    QuerySpec::new(),
                    PaginationArgs::offset(PaginationType::Paginator, 2, 1),
                )),
                &authors,
                "id",
                &models,
            )
            .await
            .unwrap();
        assert_eq!(counter.count(), 1);
        let first_author_pag =
            resolved_to_json(&pag_loader.get(authors[0].as_ref(), "id").unwrap().into_resolved_value());
        assert_eq!(first_author_pag["paginatorInfo"]["total"], json!(3));
        assert_eq!(first_author_pag["paginatorInfo"]["count"], json!(2));
        assert_eq!(first_author_pag["paginatorInfo"]["hasMorePages"], json!(true));

        // 4. Root `fetch_paginated` with `first: 0` fast paths:
        //    - SIMPLE + first: 0 -> 0 SQL queries!
        counter.reset();
        let zero_simple = book_model
            .fetch_paginated(
                &QuerySpec::new(),
                &PaginationArgs::offset(PaginationType::Simple, 0, 1),
            )
            .await
            .unwrap();
        assert_eq!(counter.count(), 0);
        assert_eq!(resolved_to_json(&zero_simple)["data"], json!([]));

        //    - PAGINATOR + first: 0 -> 1 SQL COUNT query (no row fetch)!
        counter.reset();
        let zero_pag = book_model
            .fetch_paginated(
                &QuerySpec::new(),
                &PaginationArgs::offset(PaginationType::Paginator, 0, 1),
            )
            .await
            .unwrap();
        assert_eq!(counter.count(), 1);
        assert_eq!(resolved_to_json(&zero_pag)["paginatorInfo"]["total"], json!(15));
        assert_eq!(resolved_to_json(&zero_pag)["data"], json!([]));

        //    - CONNECTION `last: 3` over 15 books -> 2 SQL queries (COUNT + slice)
        counter.reset();
        let conn = book_model
            .fetch_paginated(
                &QuerySpec::new(),
                &PaginationArgs::connection(None, None, Some(3), None),
            )
            .await
            .unwrap();
        assert_eq!(counter.count(), 2);
        let conn_json = resolved_to_json(&conn);
        assert_eq!(conn_json["pageInfo"]["total"], json!(15));
        assert_eq!(conn_json["pageInfo"]["count"], json!(3));
        assert_eq!(conn_json["pageInfo"]["hasPreviousPage"], json!(true));
        assert_eq!(conn_json["pageInfo"]["hasNextPage"], json!(false));
        assert_eq!(
            conn_json["pageInfo"]["startCursor"],
            json!(Cursor::encode(12))
        );

        // 5. Unlimited PaginatedModelsLoader: 1 batched SQL query with NO window function and NO count query!
        counter.reset();
        let books_rel_unlimited = author_model.relation_spec("books").expect("books relation");
        let unlim_key = BatchKey::new("P6Author", "booksUnlim", "books", "{\"first\":null}", "pag");
        let unlim_loader = batch_reg
            .prime_cohort(
                unlim_key,
                Arc::new(PaginatedModelsLoader::new(
                    "P6Author",
                    books_rel_unlimited,
                    QuerySpec::new(),
                    PaginationArgs::unlimited(PaginationType::Paginator),
                )),
                &authors,
                "id",
                &models,
            )
            .await
            .unwrap();
        assert_eq!(
            counter.count(),
            1,
            "expected 1 unwindowed batched query, got: {:?}",
            counter.queries()
        );
        let q = counter.queries()[0].to_ascii_uppercase();
        assert!(!q.contains("ROW_NUMBER"), "unexpected window query: {q}");
        assert!(!q.contains("COUNT("), "unexpected count query: {q}");
        let first_author_unlim = resolved_to_json(
            &unlim_loader
                .get(authors[0].as_ref(), "id")
                .unwrap()
                .into_resolved_value(),
        );
        assert_eq!(first_author_unlim["paginatorInfo"]["total"], json!(3));
        assert_eq!(first_author_unlim["paginatorInfo"]["count"], json!(3));
        assert_eq!(first_author_unlim["paginatorInfo"]["perPage"], json!(3));
        assert_eq!(first_author_unlim["paginatorInfo"]["lastPage"], json!(1));
        assert_eq!(first_author_unlim["paginatorInfo"]["hasMorePages"], json!(false));

        // 6. Root `fetch_paginated` unlimited mode: strictly 1 SQL query per call, no COUNT(*) / LIMIT!
        for pag_type in [
            PaginationType::Paginator,
            PaginationType::Simple,
            PaginationType::Connection,
        ] {
            counter.reset();
            let res = book_model
                .fetch_paginated(&QuerySpec::new(), &PaginationArgs::unlimited(pag_type))
                .await
                .unwrap();
            assert_eq!(
                counter.count(),
                1,
                "expected 1 SQL query for unlimited {pag_type:?}, got: {:?}",
                counter.queries()
            );
            let sql = counter.queries()[0].to_ascii_uppercase();
            assert!(!sql.contains("COUNT("), "unexpected count query: {sql}");
            assert!(!sql.contains("LIMIT"), "unexpected limit query: {sql}");
            let res_json = resolved_to_json(&res);
            match pag_type {
                PaginationType::Paginator => {
                    assert_eq!(res_json["data"].as_array().unwrap().len(), 15);
                    assert_eq!(res_json["paginatorInfo"]["total"], json!(15));
                    assert_eq!(res_json["paginatorInfo"]["perPage"], json!(15));
                    assert_eq!(res_json["paginatorInfo"]["hasMorePages"], json!(false));
                }
                PaginationType::Simple => {
                    assert_eq!(res_json["data"].as_array().unwrap().len(), 15);
                    assert_eq!(res_json["paginatorInfo"]["perPage"], json!(15));
                    assert_eq!(res_json["paginatorInfo"]["hasMorePages"], json!(false));
                }
                PaginationType::Connection => {
                    assert_eq!(res_json["edges"].as_array().unwrap().len(), 15);
                    assert_eq!(res_json["pageInfo"]["total"], json!(15));
                    assert_eq!(res_json["pageInfo"]["hasNextPage"], json!(false));
                    assert_eq!(res_json["pageInfo"]["hasPreviousPage"], json!(false));
                }
            }
        }
    }
}
