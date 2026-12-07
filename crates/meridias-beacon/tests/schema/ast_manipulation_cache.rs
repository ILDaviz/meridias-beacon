//! Fase 1 unit & integration tests for `meridias_beacon::ast`.

use std::sync::{Arc, Mutex};

use apollo_compiler::ast::{self, FieldDefinition, InputValueDefinition, Type};
use apollo_compiler::schema::{Component, ExtendedType, ExtensionId, ScalarType};
use apollo_compiler::{Name, Node, name, ty};
use laravel::Application;
use meridias_beacon::ast::{
    ASTBuilder, ASTCache, ASTHelper, ArgManipulator, CachedAST, DocumentAST,
    ExecutableTypeNodeConverter, FallbackTypeNodeConverter, FieldManipulator,
    InputFieldManipulator, TypeExtensionManipulator, TypeManipulator, TypeNodeConverter,
};
use meridias_beacon::{MeridiasBeaconConfig, MeridiasBeaconServiceProvider, Result};
use serde_json::json;

fn cache_test_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(MeridiasBeaconServiceProvider::new());
        })
        .create()
}

#[derive(Debug)]
struct PhaseTracker {
    log: Arc<Mutex<Vec<String>>>,
}

impl TypeManipulator for PhaseTracker {
    fn manipulate_type(&self, document: &mut DocumentAST, type_name: &str) -> Result<()> {
        self.log.lock().unwrap().push(format!("type:{type_name}"));
        let extra_scalar = ScalarType {
            description: None,
            name: name!("GeneratedByTypeManipulator"),
            directives: Default::default(),
        };
        document.set_type_definition(extra_scalar.into());
        document
            .metadata
            .insert("type_manipulated".to_owned(), json!(type_name));
        Ok(())
    }
}

impl TypeExtensionManipulator for PhaseTracker {
    fn manipulate_type_extension(
        &self,
        document: &mut DocumentAST,
        type_name: &str,
        _extension_id: &ExtensionId,
    ) -> Result<()> {
        self.log.lock().unwrap().push(format!("ext:{type_name}"));
        document.add_field_to_object(
            type_name,
            FieldDefinition {
                description: None,
                name: name!("from_extension_manipulator"),
                arguments: Vec::new(),
                ty: ty!(String),
                directives: ast::DirectiveList::new(),
            },
        )?;
        Ok(())
    }
}

impl FieldManipulator for PhaseTracker {
    fn manipulate_field(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
    ) -> Result<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("field:{parent_type}.{field_name}"));
        document.add_argument_to_field(
            parent_type,
            field_name,
            InputValueDefinition {
                description: None,
                name: name!("first"),
                ty: ty!(Int).into(),
                default_value: None,
                directives: ast::DirectiveList::new(),
            },
        )?;
        Ok(())
    }
}

impl ArgManipulator for PhaseTracker {
    fn manipulate_argument(
        &self,
        document: &mut DocumentAST,
        parent_type: &str,
        field_name: &str,
        arg_name: &str,
    ) -> Result<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("arg:{parent_type}.{field_name}.{arg_name}"));
        document
            .metadata
            .insert("arg_manipulated".to_owned(), json!(arg_name));
        Ok(())
    }
}

impl InputFieldManipulator for PhaseTracker {
    fn manipulate_input_field(
        &self,
        document: &mut DocumentAST,
        input_type: &str,
        field_name: &str,
    ) -> Result<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("input:{input_type}.{field_name}"));
        document.add_input_field(
            input_type,
            InputValueDefinition {
                description: None,
                name: name!("injected_input_meta"),
                ty: ty!(String).into(),
                default_value: None,
                directives: ast::DirectiveList::new(),
            },
        )?;
        Ok(())
    }
}

#[laravel::test]
fn document_ast_cow_mutation_and_extensions_preserve_clones() {
    let sdl = r#"
        type Post {
            id: ID!
            title: String!
        }

        input PostFilter {
            title: String
        }

        interface Node {
            id: ID!
        }

        enum Status {
            DRAFT
        }

        union SearchResult = Post

        directive @customScalarTag on SCALAR

        scalar CustomDate

        type Query {
            posts: [Post!]!
        }
    "#;

    let original = DocumentAST::from_sdl(sdl).expect("valid SDL");
    let mut mutated = original.clone();

    mutated
        .add_field_to_object(
            "Post",
            FieldDefinition {
                description: None,
                name: name!("body"),
                arguments: Vec::new(),
                ty: ty!(String),
                directives: ast::DirectiveList::new(),
            },
        )
        .expect("add_field_to_object succeeds");

    mutated
        .add_argument_to_field(
            "Query",
            "posts",
            InputValueDefinition {
                description: None,
                name: name!("limit"),
                ty: ty!(Int).into(),
                default_value: None,
                directives: ast::DirectiveList::new(),
            },
        )
        .expect("add_argument_to_field succeeds");

    mutated
        .add_input_field(
            "PostFilter",
            InputValueDefinition {
                description: None,
                name: name!("published"),
                ty: ty!(Boolean).into(),
                default_value: None,
                directives: ast::DirectiveList::new(),
            },
        )
        .expect("add_input_field succeeds");

    mutated
        .apply_extension_sdl(
            r#"
            extend type Post implements Node {
                summary: String
                created_at: CustomDate
            }
            extend input PostFilter {
                author_id: ID
            }
            extend interface Node {
                created_at: CustomDate
            }
            extend enum Status {
                PUBLISHED
            }
            type Comment {
                id: ID!
            }
            extend union SearchResult = Comment
            extend scalar CustomDate @customScalarTag
            type Mutation {
                ping: String
            }
            extend schema {
                mutation: Mutation
            }
            "#,
        )
        .expect("apply_extension_sdl succeeds");

    // Original clone must remain untouched (CoW isolation).
    let orig_post = original.schema().get_object("Post").unwrap();
    assert!(!orig_post.fields.contains_key("body"));
    assert!(!orig_post.fields.contains_key("summary"));

    // Mutated document contains all additions & extensions and validates cleanly.
    let mut_post = mutated.schema().get_object("Post").unwrap();
    assert!(mut_post.fields.contains_key("body"));
    assert!(mut_post.fields.contains_key("summary"));
    assert!(mut_post.implements_interfaces.contains("Node"));
    assert!(
        mutated
            .schema()
            .get_input_object("PostFilter")
            .unwrap()
            .fields
            .contains_key("author_id")
    );
    assert!(
        mutated
            .schema()
            .get_interface("Node")
            .unwrap()
            .fields
            .contains_key("created_at")
    );
    assert!(
        mutated
            .schema()
            .get_enum("Status")
            .unwrap()
            .values
            .contains_key("PUBLISHED")
    );
    assert!(
        mutated
            .schema()
            .get_union("SearchResult")
            .unwrap()
            .members
            .contains("Comment")
    );
    assert!(
        mutated
            .schema()
            .get_scalar("CustomDate")
            .unwrap()
            .directives
            .has("customScalarTag")
    );
    assert!(mutated.schema().schema_definition.mutation.is_some());

    let valid = mutated.validate().expect("mutated schema validates");
    let roundtrip = DocumentAST::from_raw_sdl(&DocumentAST::from_schema(valid.into_inner()).to_sdl())
        .expect("serialized SDL parses back");
    assert!(roundtrip.schema().get_object("Comment").is_some());
}

#[laravel::test]
fn ast_builder_runs_all_five_manipulators_in_deterministic_order() {
    let sdl = r#"
        directive @markType on OBJECT
        directive @markExt on OBJECT
        directive @markField on FIELD_DEFINITION
        directive @markArg on ARGUMENT_DEFINITION
        directive @markInput on INPUT_FIELD_DEFINITION

        type Post @markType {
            id: ID!
        }

        extend type Post @markExt {
            title: String!
        }

        input PostInput {
            title: String! @markInput
        }

        type Query {
            posts(filter: String @markArg): [Post!]! @markField
        }
    "#;

    let log = Arc::new(Mutex::new(Vec::new()));
    let tracker = Arc::new(PhaseTracker {
        log: Arc::clone(&log),
    });

    let mut builder = ASTBuilder::new();
    builder
        .register_type_manipulator("markType", Arc::clone(&tracker) as _)
        .register_type_extension_manipulator("markExt", Arc::clone(&tracker) as _)
        .register_field_manipulator("markField", Arc::clone(&tracker) as _)
        .register_arg_manipulator("markArg", Arc::clone(&tracker) as _)
        .register_input_field_manipulator("markInput", Arc::clone(&tracker) as _);

    let doc = builder.build(sdl).expect("builder succeeds");

    let recorded = log.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            "type:Post",
            "ext:Post",
            "field:Query.posts",
            "arg:Query.posts.filter",
            "input:PostInput.title",
        ]
    );

    assert!(
        doc.schema()
            .get_scalar("GeneratedByTypeManipulator")
            .is_some()
    );
    let post = doc.schema().get_object("Post").unwrap();
    assert!(post.fields.contains_key("from_extension_manipulator"));
    let posts_field = doc.schema().type_field("Query", "posts").unwrap();
    assert!(posts_field.arguments.iter().any(|a| a.name == "first"));
    let input = doc.schema().get_input_object("PostInput").unwrap();
    assert!(input.fields.contains_key("injected_input_meta"));
    assert_eq!(doc.metadata.get("type_manipulated"), Some(&json!("Post")));
    assert_eq!(doc.metadata.get("arg_manipulated"), Some(&json!("filter")));
}

#[laravel::test]
fn ast_helper_inspects_directives_arguments_and_types() {
    let sdl = r#"
        directive @custom(
            flag: Boolean
            limit: Int
            label: String
            tags: [String!]
        ) repeatable on FIELD_DEFINITION | OBJECT

        type Item @custom(label: "obj") {
            name: [String!]! @custom(flag: true, limit: 42, label: "item", tags: ["a", "b"])
            alias_name: String @rename(attribute: "item_name")
        }

        type Query {
            items: [Item]
        }
    "#;

    let doc = DocumentAST::from_sdl(sdl).expect("valid SDL");
    let item = doc.schema().get_object("Item").unwrap();
    assert!(ASTHelper::has_schema_directive(&item.directives, "custom"));
    let obj_dir = ASTHelper::find_schema_directive(&item.directives, "custom").unwrap();
    assert_eq!(
        ASTHelper::directive_arg_string(obj_dir, "label").as_deref(),
        Some("obj")
    );
    assert_eq!(
        ASTHelper::find_schema_directives(&item.directives, "custom").len(),
        1
    );

    let name_field = item.fields.get("name").unwrap();
    assert!(ASTHelper::has_directive(&name_field.directives, "custom"));
    assert_eq!(
        ASTHelper::find_directives(&name_field.directives, "custom").len(),
        1
    );
    let field_dir = ASTHelper::find_directive(&name_field.directives, "custom").unwrap();
    assert_eq!(ASTHelper::directive_arg_bool(field_dir, "flag"), Some(true));
    assert_eq!(ASTHelper::directive_arg_int(field_dir, "limit"), Some(42));
    assert_eq!(
        ASTHelper::directive_arg_string(field_dir, "label").as_deref(),
        Some("item")
    );
    assert_eq!(
        ASTHelper::directive_arg_string_list(field_dir, "tags"),
        Some(vec!["a".to_owned(), "b".to_owned()])
    );

    // Type inspection helpers
    assert!(ASTHelper::is_non_null(&name_field.ty));
    assert!(ASTHelper::is_list(&name_field.ty));
    assert_eq!(ASTHelper::unwrap_named_type(&name_field.ty), "String");

    let nullable_list: Type = ty!([Item]);
    assert!(!ASTHelper::is_non_null(&nullable_list));
    assert!(ASTHelper::is_list(&nullable_list));
    assert_eq!(ASTHelper::unwrap_named_type(&nullable_list), "Item");

    let nullable_named: Type = Type::Named(Name::new("Item").unwrap());
    assert!(!ASTHelper::is_non_null(&nullable_named));
    assert!(!ASTHelper::is_list(&nullable_named));
    assert_eq!(ASTHelper::unwrap_named_type(&nullable_named), "Item");

    let _comp: &Component<FieldDefinition> = name_field;
    let _dir: &Node<ast::Directive> = ASTHelper::find_directive(&name_field.directives, "custom").unwrap();
}

#[laravel::test]
fn type_node_converters_handle_executable_and_fallback_types() {
    let doc = DocumentAST::from_sdl(
        r#"
        type User {
            id: ID!
        }
        type Query {
            users: [User!]!
        }
        "#,
    )
    .unwrap();

    let strict = ExecutableTypeNodeConverter::new(doc.schema());
    let users_ty = &doc.schema().type_field("Query", "users").unwrap().ty;
    let converted = strict.convert(users_ty).expect("known type converts");
    assert!(converted.is_non_null());
    assert!(converted.is_list());
    assert_eq!(converted.named_type(), "User");
    assert!(matches!(converted.definition(), Some(ExtendedType::Object(_))));
    assert_eq!(converted.to_sdl(), "[User!]!");

    let missing_ty: Type = ty!([UnknownGeneratedPaginator!]);
    let missing_err = strict.convert(&missing_ty).unwrap_err();
    assert!(missing_err.to_string().contains("UnknownGeneratedPaginator"));

    let fallback = FallbackTypeNodeConverter::with_schema(doc.schema());
    let fallback_converted = fallback
        .convert(&missing_ty)
        .expect("fallback converter never fails on unknown type");
    assert_eq!(fallback_converted.named_type(), "UnknownGeneratedPaginator");
    assert!(fallback_converted.definition().is_none());
    assert_eq!(fallback_converted.to_sdl(), "[UnknownGeneratedPaginator!]");

    let standalone_fallback = FallbackTypeNodeConverter::new();
    let user_converted = standalone_fallback.convert(users_ty).unwrap();
    assert_eq!(user_converted.named_type(), "User");
    assert!(user_converted.definition().is_none());
}

#[laravel::test]
async fn ast_cache_file_backend_roundtrips_and_invalidates() {
    let dir = std::env::temp_dir().join(format!(
        "lighthouse_ast_cache_test_{}",
        std::process::id()
    ));
    let cache_path = dir.join("schema-cache.json");

    let mut cfg = MeridiasBeaconConfig::default();
    cfg.schema_cache.path = cache_path.clone();
    let cache = ASTCache::from_config(&cfg);
    cache.clear().await.expect("initial clear ok");
    assert!(cache.get().await.expect("miss ok").is_none());

    let mut doc = DocumentAST::from_sdl("type Query { hello: String! }").unwrap();
    doc.metadata.insert("version".to_owned(), json!(1));
    let snapshot = CachedAST::from_document(&doc, "sha256:abc123");

    cache.put(&snapshot).await.expect("put succeeds");
    let loaded = cache
        .get()
        .await
        .expect("get succeeds")
        .expect("cache hit");
    assert_eq!(loaded.fingerprint, "sha256:abc123");
    assert_eq!(loaded.metadata.get("version"), Some(&json!(1)));

    let restored = loaded.into_document().expect("restores DocumentAST");
    assert_eq!(restored.metadata.get("version"), Some(&json!(1)));
    assert!(restored.schema().type_field("Query", "hello").is_ok());

    cache.invalidate().await.expect("invalidate succeeds");
    assert!(cache.get().await.expect("miss after invalidate").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[laravel::test(app = cache_test_app)]
async fn ast_cache_laravel_store_roundtrips_and_invalidates(_app: Application) {
    let cache = ASTCache::laravel_default();
    assert!(cache.get().await.expect("initial miss").is_none());

    let mut doc = DocumentAST::from_sdl("type Query { ping: String }").unwrap();
    doc.metadata.insert("source".to_owned(), json!("memory_store"));
    let snapshot = CachedAST::from_document(&doc, "fp-1");

    cache.put(&snapshot).await.expect("put to laravel cache");
    let hit = cache
        .get()
        .await
        .expect("get from laravel cache")
        .expect("cached ast present");
    assert_eq!(hit.fingerprint, "fp-1");
    assert_eq!(hit.metadata.get("source"), Some(&json!("memory_store")));
    let restored = hit.into_document().expect("restores DocumentAST");
    assert!(restored.schema().type_field("Query", "ping").is_ok());

    cache.invalidate().await.expect("invalidate laravel cache");
    assert!(cache.get().await.expect("miss after forget").is_none());
}
