//! Fase 1 integration & unit tests for `meridias_beacon::schema`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use apollo_compiler::Name;
use apollo_compiler::ast::{FieldDefinition, Type};
use laravel::Application;
use laravel::testing::MakesHttpRequests;
use meridias_beacon::ast::{ASTCache, DocumentAST, FieldManipulator, ManipulatorSet};
use meridias_beacon::config::MeridiasBeaconConfig;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::execution::execute_query;
use meridias_beacon::provider::{DirectiveRegistration, MeridiasBeaconRegistry, MeridiasBeaconServiceProvider};
use meridias_beacon::schema::{
    DirectiveEntry, DirectiveLocator, DirectiveOrigin, FileSchemaSourceProvider,
    InMemorySchemaSourceProvider, RootType, SchemaBuilder, SchemaPrintOptions, SchemaPrinter,
    SchemaStitcher, SchemaValidator, TypeOrigin, TypeRegistry,
};
use serde_json::json;

inventory::submit! {
    DirectiveRegistration {
        name: "phase1Auto",
        metadata: || None,
    }
}

inventory::submit! {
    DirectiveRegistration {
        name: "phase1Override",
        metadata: || None,
    }
}

#[derive(Debug)]
struct AddAuditFieldManipulator {
    hits: Arc<AtomicUsize>,
}

impl FieldManipulator for AddAuditFieldManipulator {
    fn manipulate_field(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        _field_name: &str,
    ) -> meridias_beacon::Result<()> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let field = FieldDefinition {
            description: None,
            name: Name::new("generated_by_manipulator").expect("valid name"),
            arguments: Vec::new(),
            ty: Type::Named(Name::new("String").expect("valid type")),
            directives: Default::default(),
        };
        document.add_field_to_object(parent_type, field)
    }
}

fn temp_test_dir(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("lighthouse_{label}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[laravel::test]
fn stitcher_handles_nested_imports_globs_and_diamond_deduplication() {
    let provider = InMemorySchemaSourceProvider::new(
        "graphql/schema.graphql",
        r#"
            #import types/*.graphql
            #import ./sub/queries.graphql

            type Query {
                ping: String!
            }
        "#,
    )
    .with_file(
        "graphql/types/shared.graphql",
        r#"
            type SharedMeta {
                version: Int!
            }
        "#,
    )
    .with_file(
        "graphql/types/b_post.graphql",
        r#"
            #import ./shared.graphql
            type Post {
                id: ID!
                meta: SharedMeta!
            }
        "#,
    )
    .with_file(
        "graphql/types/a_user.graphql",
        r#"
            #import ./shared.graphql
            type User {
                id: ID!
                meta: SharedMeta!
            }
        "#,
    )
    .with_file(
        "graphql/sub/queries.graphql",
        r#"
            #import ../types/shared.graphql
            extend type Query {
                user: User
                post: Post
            }
        "#,
    );

    let stitched = SchemaStitcher::new()
        .stitch(&provider)
        .expect("stitch succeeds");

    // Deterministic sorted glob order: a_user.graphql before b_post.graphql,
    // and diamond-imported shared.graphql included exactly once.
    assert_eq!(stitched.sdl.matches("type SharedMeta").count(), 1);
    let user_pos = stitched.sdl.find("type User").expect("User included");
    let post_pos = stitched.sdl.find("type Post").expect("Post included");
    assert!(user_pos < post_pos);
    assert_eq!(stitched.files.len(), 5);
}

#[laravel::test]
fn stitcher_detects_import_cycles_with_clear_error() {
    let provider = InMemorySchemaSourceProvider::new(
        "a.graphql",
        "#import b.graphql\ntype Query { a: String }",
    )
    .with_file("b.graphql", "#import c.graphql\ntype B { id: ID! }")
    .with_file("c.graphql", "#import a.graphql\ntype C { id: ID! }");

    let err = SchemaStitcher::new()
        .stitch(&provider)
        .expect_err("cycle must fail");

    match err {
        MeridiasBeaconError::Definition(msg) => {
            assert!(msg.contains("Circular schema #import detected"), "{msg}");
            assert!(msg.contains("a.graphql -> b.graphql -> c.graphql -> a.graphql"), "{msg}");
        }
        other => panic!("expected Definition error, got {other:?}"),
    }
}

#[laravel::test]
fn root_type_and_type_registry_track_origins_and_dynamic_types() {
    assert_eq!(RootType::Query.default_type_name(), "Query");
    assert_eq!(RootType::Mutation.operation_keyword(), "mutation");
    assert_eq!(RootType::from_type_name("Subscription"), Some(RootType::Subscription));

    let doc = DocumentAST::from_sdl(
        r#"
        type Post {
            id: ID!
            created_at: DateTime
        }
        type Query {
            posts: [Post!]!
        }
    "#,
    )
    .expect("valid SDL");

    let mut registry = TypeRegistry::from_schema(doc.schema());
    assert_eq!(registry.get("String").expect("String").origin, TypeOrigin::BuiltIn);
    assert_eq!(
        registry.get("DateTime").expect("DateTime").origin,
        TypeOrigin::LighthouseDefault
    );
    assert_eq!(registry.get("Post").expect("Post").origin, TypeOrigin::Sdl);

    let added = registry
        .register_dynamic_sdl("type PostPaginator { total: Int! }")
        .expect("dynamic SDL parses");
    assert_eq!(added, vec!["PostPaginator".to_owned()]);
    assert_eq!(
        registry.get("PostPaginator").expect("dynamic type").origin,
        TypeOrigin::Dynamic
    );
}

#[laravel::test]
fn directive_locator_supports_inventory_explicit_priority_and_multi_instance() {
    let mut locator = DirectiveLocator::from_inventory();
    assert!(locator.contains("phase1Auto"));
    assert_eq!(
        locator.get("phase1Auto").expect("auto entry").origin,
        DirectiveOrigin::AutoDiscovered
    );
    assert_eq!(
        locator.get("phase1Override").expect("auto entry").origin,
        DirectiveOrigin::AutoDiscovered
    );

    // Explicit registration overrides inventory auto-discovered entry.
    locator.register_explicit(
        DirectiveEntry::explicit("phase1Override")
            .with_metadata(Arc::new("explicit_payload".to_owned())),
    );
    let overridden = locator.get("phase1Override").expect("overridden");
    assert_eq!(overridden.origin, DirectiveOrigin::Explicit);
    assert_eq!(locator.get_all("phase1Override").len(), 1);

    // Multi-instance explicit directives accumulate on the same name.
    locator.register_instance(DirectiveEntry::explicit("multi"));
    locator.register_instance(DirectiveEntry::explicit("multi"));
    assert_eq!(locator.get_all("multi").len(), 2);
}

#[laravel::test]
fn schema_validator_accepts_valid_and_rejects_invalid_schemas() {
    let validator = SchemaValidator::new();

    let valid = DocumentAST::from_sdl(
        r#"
        type Post {
            id: Int!
            title: String!
        }
        type Query {
            posts(published: Boolean @eq): [Post!]! @all
            ping: String!
        }
    "#,
    )
    .expect("parses");
    assert!(validator.validate(&valid).is_ok());

    let missing_query = DocumentAST::from_sdl("type Post { id: ID! }").expect("parses");
    assert!(validator.validate(&missing_query).is_err());

    let bad_all_return = DocumentAST::from_sdl(
        r#"
        type Post { id: ID! }
        type Query { post: Post @all }
    "#,
    )
    .expect("parses");
    let err = validator
        .validate(&bad_all_return)
        .expect_err("@all on non-list must fail");
    assert!(matches!(err, MeridiasBeaconError::Directive(_)));

    let empty_rename = DocumentAST::from_sdl(
        r#"
        type Post { id: ID! @rename(attribute: "  ") }
        type Query { posts: [Post!]! }
    "#,
    )
    .expect("parses");
    let err = validator
        .validate(&empty_rename)
        .expect_err("empty @rename must fail");
    assert!(matches!(err, MeridiasBeaconError::Directive(_)));
}

#[laravel::test]
fn schema_printer_filters_defaults_and_keeps_referenced_types() {
    let doc = DocumentAST::from_sdl(
        r#"
        type Post {
            id: ID!
            published_at: DateTime
        }
        type Query {
            posts: [Post!]! @all
        }
    "#,
    )
    .expect("valid SDL");

    let clean = SchemaPrinter::print(doc.schema(), SchemaPrintOptions::clean());
    assert!(clean.contains("type Post"));
    assert!(clean.contains("scalar DateTime"));
    assert!(!clean.contains("directive @all"));
    assert!(!clean.contains("enum SortOrder"));

    let no_dirs = SchemaPrinter::print(
        doc.schema(),
        SchemaPrintOptions {
            include_builtins: false,
            include_lighthouse_defaults: false,
            include_directives: false,
        },
    );
    assert!(!no_dirs.contains("@all"));

    let full = SchemaPrinter::print(doc.schema(), SchemaPrintOptions::full());
    assert!(full.contains("directive @all"));
    assert!(full.contains("enum SortOrder"));
}

#[laravel::test]
async fn schema_builder_runs_manipulators_caches_in_ast_cache_and_serves_queries() {
    let dir = temp_test_dir("schema_builder");
    let cache_path = dir.join("ast_cache.json");
    let hits = Arc::new(AtomicUsize::new(0));

    let source = Arc::new(InMemorySchemaSourceProvider::new(
        "schema.graphql",
        r#"
        directive @audit on FIELD_DEFINITION

        type Query {
            hello: String! @audit
        }
    "#,
    ));

    let mut set = ManipulatorSet::default();
    set.field_manipulators
        .push(Arc::new(AddAuditFieldManipulator {
            hits: Arc::clone(&hits),
        }));

    let mut registry = MeridiasBeaconRegistry::default();
    registry.resolvers.insert(
        "Query.generated_by_manipulator".to_owned(),
        Arc::new(|_| Box::pin(async { Ok(json!("manipulated_ok")) })),
    );

    let mut locator = DirectiveLocator::from_registry(&registry);
    locator.register_manipulator_set("audit", set);

    let cache = ASTCache::file(&cache_path);
    let builder = SchemaBuilder::new(source)
        .with_registry(registry)
        .with_locator(locator)
        .with_cache(cache.clone());

    let first_build = builder.build_document().await.expect("first build");
    assert!(!first_build.from_cache);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let second_build = builder.build_document().await.expect("second build");
    assert!(second_build.from_cache);
    // Manipulator did NOT re-run on cache hit.
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let executable = builder.build().await.expect("executable schema");
    let resp = execute_query(&executable, "{ generated_by_manipulator }", None, None, true).await;
    assert!(resp.errors.is_empty(), "{:?}", resp.errors);
    assert_eq!(
        resp.data,
        Some(json!({ "generated_by_manipulator": "manipulated_ok" }))
    );

    cache.invalidate().await.expect("invalidate cache");
    let third_build = builder.build_document().await.expect("third build after invalidate");
    assert!(!third_build.from_cache);
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[laravel::test]
async fn file_schema_with_imports_and_cache_works_through_service_provider() {
    let dir = temp_test_dir("provider_file_imports");
    let types_dir = dir.join("types");
    std::fs::create_dir_all(&types_dir).expect("create types dir");

    std::fs::write(
        types_dir.join("greeting.graphql"),
        "type Greeting { message: String! }\n",
    )
    .expect("write greeting.graphql");
    let root_schema = dir.join("schema.graphql");
    std::fs::write(
        &root_schema,
        "#import types/*.graphql\ntype Query { greet: Greeting! }\n",
    )
    .expect("write schema.graphql");

    let cache_file = dir.join("schema-cache.json");
    let mut cfg = MeridiasBeaconConfig {
        schema_path: root_schema.clone(),
        ..MeridiasBeaconConfig::default()
    };
    cfg.schema_cache.enable = true;
    cfg.schema_cache.path = cache_file.clone();

    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .with_config(cfg)
                    .register_resolver("Query.greet", |_| async {
                        Ok(json!({ "message": "Hello from stitched file schema!" }))
                    }),
            );
        })
        .create();

    assert!(cache_file.exists(), "ASTCache file should be written on boot");

    let resp = app
        .post("/graphql")
        .json(json!({ "query": "{ greet { message } }" }))
        .await;
    resp.assert_ok();
    assert_eq!(
        resp.json()["data"],
        json!({ "greet": { "message": "Hello from stitched file schema!" } })
    );

    // Also verify FileSchemaSourceProvider standalone read + glob.
    let fs_provider = FileSchemaSourceProvider::new(&root_schema);
    let stitched = SchemaStitcher::new()
        .stitch(&fs_provider)
        .expect("file stitch");
    assert!(stitched.sdl.contains("type Greeting"));

    let _ = std::fs::remove_dir_all(&dir);
}
