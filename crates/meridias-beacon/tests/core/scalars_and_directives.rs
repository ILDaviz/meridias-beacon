//! Fase 3 unit & integration tests for `meridias_beacon::scalars` and `meridias_beacon::directives`.

use std::collections::BTreeMap;
use std::sync::Arc;

use apollo_compiler::ast;
use laravel::Application;
use meridias_beacon::ast::DocumentAST;
use meridias_beacon::directives::{
    ArgPipelineContext, ClientDirectiveLocation, ConvertEmptyStringsToNullDirective,
    DeprecatedDirective, DeprecatedKind, DeprecatedUsage, DetectDeprecatedUsage,
    DropArgsDirective, EventDirective, FieldDirective, HashDirective, HideDirective,
    InterfaceDirective, MethodDirective, NamespaceDirective, NamespacedDirective,
    RenameArgsDirective, SanitizeDirective, SanitizeMode, ScalarDirective, ShowDirective,
    TrimDirective, UnionDirective, UploadDirective, apply_arg_directives,
    extract_client_directives, is_schema_visible_in_env, is_visible_in_env,
};
use meridias_beacon::error::{ClientSafe, MeridiasBeaconError, Result};
use meridias_beacon::execution::ResolvedValue;
use meridias_beacon::execution::context::{UploadedPart, UserGraphQLContext};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::scalars::{
    Date, DateFormat, DateScalar, DateTime, DateTimeTz, DateTimeUtc, EnumRegistration,
    EnumRegistry, GraphQLEnum, GraphQLScalar, LaravelEnumType, ScalarRegistry, Upload,
    UploadedFile, box_scalar,
};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

fn fase3_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(MeridiasBeaconServiceProvider::new());
        })
        .create()
}

#[derive(Debug, Default)]
struct UpperEmailScalar;

impl GraphQLScalar for UpperEmailScalar {
    fn name(&self) -> &str {
        "UpperEmail"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        match value {
            ResolvedValue::Scalar(JsonValue::String(s)) => Ok(JsonValue::String(s.to_uppercase())),
            ResolvedValue::Null => Ok(JsonValue::Null),
            _ => Err(MeridiasBeaconError::Execution("expected string".to_owned())),
        }
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        let Some(s) = value.as_str() else {
            return Err(MeridiasBeaconError::Execution("expected string".to_owned()));
        };
        if !s.contains('@') {
            return Err(MeridiasBeaconError::Execution("invalid email".to_owned()));
        }
        Ok(JsonValue::String(s.to_uppercase()))
    }
}

meridias_beacon::__inventory::submit! {
    meridias_beacon::provider::ScalarRegistration {
        name: "UpperEmail",
        metadata: || Some(box_scalar(UpperEmailScalar)),
    }
}

meridias_beacon::__inventory::submit! {
    EnumRegistration {
        name: "AutoRole",
        factory: || Arc::new(
            LaravelEnumType::new("AutoRole")
                .variant("ADMIN", "admin")
                .variant("MEMBER", "member"),
        ),
    }
}

#[laravel::test]
fn date_scalars_parse_serialize_and_reject_invalid_inputs() {
    // Date (YYYY-MM-DD)
    assert_eq!(
        Date.parse_value(&json!("2024-02-29")).unwrap(),
        json!("2024-02-29")
    );
    assert_eq!(
        Date.parse_literal(&ast::Value::String("2025-12-31".to_owned()))
            .unwrap(),
        json!("2025-12-31")
    );
    assert_eq!(
        Date.serialize(&ResolvedValue::from("2025-01-05")).unwrap(),
        json!("2025-01-05")
    );
    let bad_date = Date.parse_value(&json!("2024-02-30")).unwrap_err();
    assert!(bad_date.is_client_safe());

    // DateTime (YYYY-MM-DD HH:MM:SS)
    assert_eq!(
        DateTime
            .parse_value(&json!("2024-05-23 13:43:32"))
            .unwrap(),
        json!("2024-05-23 13:43:32")
    );
    let bad_dt = DateTime
        .parse_value(&json!("2024-05-23T13:43:32"))
        .unwrap_err();
    assert!(bad_dt.is_client_safe());

    // DateTimeTz (ISO-8601 with offset)
    assert_eq!(
        DateTimeTz
            .parse_value(&json!("2020-04-20T13:53:12+02:00"))
            .unwrap(),
        json!("2020-04-20T13:53:12+02:00")
    );
    let bad_tz = DateTimeTz
        .parse_value(&json!("2020-04-20 13:53:12"))
        .unwrap_err();
    assert!(bad_tz.is_client_safe());

    // DateTimeUtc (ISO-8601 UTC Z)
    assert_eq!(
        DateTimeUtc
            .parse_value(&json!("2020-04-20T13:53:12Z"))
            .unwrap(),
        json!("2020-04-20T13:53:12Z")
    );
    let bad_utc = DateTimeUtc
        .parse_value(&json!("2020-04-20T13:53:12+02:00"))
        .unwrap_err();
    assert!(bad_utc.is_client_safe());

    // Custom DateScalar base
    let custom = DateScalar::new("BirthDate", DateFormat::Date);
    assert_eq!(custom.name(), "BirthDate");
    assert_eq!(custom.format(), DateFormat::Date);
    assert_eq!(
        custom.parse_value(&json!("1999-07-15")).unwrap(),
        json!("1999-07-15")
    );
}

#[laravel::test]
fn scalar_registry_includes_builtins_inventory_and_explicit_overrides() {
    let provider = MeridiasBeaconServiceProvider::new()
        .register_scalar_instance("CustomEmail", UpperEmailScalar);
    let lh_registry = provider.build_registry();
    let scalars = ScalarRegistry::from_meridias_beacon_registry(&lh_registry);

    for builtin in ["Date", "DateTime", "DateTimeTz", "DateTimeUtc", "Upload"] {
        assert!(scalars.get(builtin).is_some(), "missing builtin {builtin}");
    }
    assert!(scalars.get("UpperEmail").is_some());
    assert!(scalars.get("CustomEmail").is_some());

    let parsed = scalars
        .get("CustomEmail")
        .unwrap()
        .parse_value(&json!("alice@example.com"))
        .unwrap();
    assert_eq!(parsed, json!("ALICE@EXAMPLE.COM"));

    // Upload scalar is input-only
    assert!(
        Upload
            .serialize(&ResolvedValue::from("file.txt"))
            .unwrap_err()
            .is_client_safe()
    );
    let descriptor = json!({
        "__upload__": true,
        "path": "variables.avatar",
        "filename": "avatar.png",
        "content_type": "image/png",
        "size": 4
    });
    assert_eq!(Upload.parse_value(&descriptor).unwrap(), descriptor);
}

#[laravel::test]
async fn upload_directive_saves_to_local_temp_storage() {
    let temp_root = std::env::temp_dir().join(format!(
        "lighthouse_phase3_upload_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_root);

    let mut uploads = BTreeMap::new();
    uploads.insert(
        "variables.avatar".to_owned(),
        UploadedPart {
            filename: Some("photo.png".to_owned()),
            content_type: Some("image/png".to_owned()),
            bytes: b"png-binary-payload".to_vec(),
        },
    );

    let descriptor = json!({
        "__upload__": true,
        "path": "variables.avatar",
        "filename": "photo.png",
        "content_type": "image/png",
        "size": 18
    });
    let file = UploadedFile::from_json_and_uploads(&descriptor, &uploads).unwrap();
    assert_eq!(file.extension(), Some("png"));

    let directive = UploadDirective {
        disk: None,
        path: "avatars".to_owned(),
        public: true,
        local_root: Some(temp_root.clone()),
    };
    let stored = directive.store_upload(&file).await.unwrap();
    assert!(stored.starts_with("avatars/"));
    assert!(stored.ends_with(".png"));

    let saved_bytes = std::fs::read(temp_root.join(&stored)).unwrap();
    assert_eq!(saved_bytes, b"png-binary-payload");

    let _ = std::fs::remove_dir_all(&temp_root);
}

#[laravel::test(app = fase3_app)]
async fn upload_directive_saves_to_laravel_storage_fake_disk(_app: Application) {
    let fake_disk = laravel::storage::fake("public").expect("fake public disk");

    let file = UploadedFile {
        path: Some("variables.doc".to_owned()),
        filename: Some("report.txt".to_owned()),
        content_type: Some("text/plain".to_owned()),
        size: 11,
        bytes: b"hello world".to_vec(),
    };

    let directive = UploadDirective {
        disk: Some("public".to_owned()),
        path: "reports".to_owned(),
        public: true,
        local_root: None,
    };

    let stored_path = directive.store_upload(&file).await.unwrap();
    assert!(stored_path.starts_with("reports/"));
    assert!(stored_path.ends_with(".txt"));
    assert!(fake_disk.exists(&stored_path).await.unwrap());
    let contents = fake_disk.get(&stored_path).await.unwrap();
    assert_eq!(&contents[..], b"hello world");
}

#[laravel::test]
fn laravel_enum_type_and_registry_map_values() {
    let doc = DocumentAST::from_sdl(
        r#"
        enum PostStatus {
            DRAFT @enum(value: "draft_v1")
            PUBLISHED @enum(value: "published_v1")
            ARCHIVED
        }
        type Query {
            status: PostStatus
        }
        "#,
    )
    .unwrap();

    let schema_enum = doc.schema().get_enum("PostStatus").unwrap();
    let mapped = LaravelEnumType::from_schema_enum(schema_enum);
    assert_eq!(
        mapped.resolve_graphql_name("DRAFT"),
        Some(json!("draft_v1"))
    );
    assert_eq!(
        mapped.resolve_graphql_name("ARCHIVED"),
        Some(json!("ARCHIVED"))
    );
    assert_eq!(mapped.to_graphql_name(&json!("published_v1")), Some("PUBLISHED"));

    let provider = MeridiasBeaconServiceProvider::new().register_enum(mapped);
    let lh_reg = provider.build_registry();
    let enum_reg = EnumRegistry::from_meridias_beacon_registry(&lh_reg);

    assert!(enum_reg.get("AutoRole").is_some());
    assert_eq!(
        enum_reg
            .get("AutoRole")
            .unwrap()
            .resolve_graphql_name("ADMIN"),
        Some(json!("admin"))
    );
    assert!(enum_reg.get("PostStatus").is_some());
}

#[laravel::test]
fn type_visibility_deprecation_and_client_directives_work() {
    let doc = DocumentAST::from_sdl(
        r#"
        scalar CustomEmail @scalar(class: "UpperEmail")

        interface Searchable @interface(resolveType: "resolve_searchable") {
            id: ID!
        }

        union FeedItem @union(resolveType: "resolve_feed") = Post

        type Post implements Searchable @namespace(field: "app::graphql") {
            id: ID!
            summary: String @method(name: "excerpt")
            old_title: String @deprecated(reason: "Use title instead")
            secret: String @hide(env: ["production"])
            debug_info: String @show(env: ["local", "testing"])
        }

        type Query @namespaced {
            post: Post @field(resolver: "get_post") @event(dispatch: "PostViewed")
        }
        "#,
    )
    .unwrap();

    let scalar = doc.schema().get_scalar("CustomEmail").unwrap();
    assert_eq!(
        ScalarDirective::from_directive(scalar.directives.get("scalar").unwrap())
            .unwrap()
            .class,
        "UpperEmail"
    );

    let iface = doc.schema().get_interface("Searchable").unwrap();
    assert_eq!(
        InterfaceDirective::from_directive(iface.directives.get("interface").unwrap())
            .unwrap()
            .resolve_type,
        "resolve_searchable"
    );

    let union_ty = doc.schema().get_union("FeedItem").unwrap();
    assert_eq!(
        UnionDirective::from_directive(union_ty.directives.get("union").unwrap())
            .unwrap()
            .resolve_type,
        "resolve_feed"
    );

    let post = doc.schema().get_object("Post").unwrap();
    let ns = NamespaceDirective::from_directive(post.directives.get("namespace").unwrap());
    assert_eq!(
        ns.qualify_field_resolver("latest"),
        "app::graphql::latest"
    );
    assert_eq!(
        NamespacedDirective::qualify("crate::graphql::queries", "posts"),
        "crate::graphql::queries::posts"
    );
    assert!(is_schema_visible_in_env(&post.directives, "production"));

    let summary = post.fields.get("summary").unwrap();
    assert_eq!(
        MethodDirective::from_directive(summary.directives.get("method").unwrap())
            .unwrap()
            .method_name,
        "excerpt"
    );

    let secret = post.fields.get("secret").unwrap();
    assert!(!is_visible_in_env(&secret.directives, "production"));
    assert!(is_visible_in_env(&secret.directives, "local"));
    assert!(HideDirective::from_directive(secret.directives.get("hide").unwrap()).hides_in("production"));

    let debug_info = post.fields.get("debug_info").unwrap();
    assert!(is_visible_in_env(&debug_info.directives, "testing"));
    assert!(!is_visible_in_env(&debug_info.directives, "production"));
    assert!(ShowDirective::from_directive(debug_info.directives.get("show").unwrap()).shows_in("local"));

    let old_title = post.fields.get("old_title").unwrap();
    let dep = DeprecatedDirective::from_directive(old_title.directives.get("deprecated").unwrap());
    assert_eq!(dep.reason.as_deref(), Some("Use title instead"));

    let detector = DetectDeprecatedUsage::new();
    detector.record(DeprecatedUsage {
        coordinate: "Post.old_title".to_owned(),
        kind: DeprecatedKind::Field,
        reason: dep.reason,
    });
    detector.record(DeprecatedUsage {
        coordinate: "Post.old_title".to_owned(),
        kind: DeprecatedKind::Field,
        reason: Some("duplicate ignored".to_owned()),
    });
    assert_eq!(detector.len(), 1);

    let query_post = doc.schema().type_field("Query", "post").unwrap();
    assert_eq!(
        FieldDirective::from_directive(query_post.directives.get("field").unwrap())
            .unwrap()
            .resolver,
        "get_post"
    );
    assert_eq!(
        EventDirective::from_directive(query_post.directives.get("event").unwrap())
            .unwrap()
            .dispatch,
        "PostViewed"
    );

    // ClientDirective extraction from executable document
    let exec_ast = ast::Document::parse(
        r#"query Q @customOp(flag: true) { post { id @client(tag: "v1") @include(if: true) } }"#,
        "query.graphql",
    )
    .unwrap();
    let ast::Definition::OperationDefinition(op) = &exec_ast.definitions[0] else {
        panic!("expected operation");
    };
    let op_dirs = extract_client_directives(&op.directives, ClientDirectiveLocation::Operation);
    assert_eq!(op_dirs.len(), 1);
    assert_eq!(op_dirs[0].name, "customOp");
    assert_eq!(op_dirs[0].arguments.get("flag"), Some(&json!(true)));
    assert!(!op_dirs[0].is_spec_directive());
}

#[laravel::test(app = fase3_app)]
async fn arg_directives_pipeline_runs_all_eleven_directives_recursively(_app: Application) {
    let temp_root = std::env::temp_dir().join(format!(
        "lighthouse_phase3_arg_pipeline_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_root);

    let doc = DocumentAST::from_sdl(
        r#"
        input ProfileInput {
            bio: String @convertEmptyStringsToNull
            nickname: String @sanitize(mode: "strip_tags")
            secret_token: String @drop
            avatar: Upload @upload(path: "profiles")
        }

        input ExtraInput {
            city: String @trim
            country: String @rename(attribute: "country_code")
        }

        type Mutation {
            register(
                email: String! @sanitize(mode: "lowercase")
                password: String! @hash
                displayName: String @trim @rename(attribute: "display_name")
                empty_note: String @convertEmptyStringsToNull
                profile: ProfileInput
                extra: ExtraInput @spread
                tag: String @nest(into: "meta")
                ignored: String @drop
                dropMe: String
            ): Boolean
                @inject(context: "user.id", name: "actor_id")
                @inject(context: "tenant.slug", name: "tenant_slug")
                @dropArgs(names: ["dropMe"])
        }

        type Query {
            ok: Boolean
        }
        "#,
    )
    .unwrap();

    let field_def = doc.schema().type_field("Mutation", "register").unwrap();

    let mut uploads = BTreeMap::new();
    uploads.insert(
        "variables.profile.avatar".to_owned(),
        UploadedPart {
            filename: Some("face.jpg".to_owned()),
            content_type: Some("image/jpeg".to_owned()),
            bytes: b"jpeg-bytes".to_vec(),
        },
    );

    let gql_ctx = UserGraphQLContext::new()
        .with_user_id("user-42")
        .with_attribute("tenant", json!({ "slug": "acme" }));

    let pipeline_ctx = ArgPipelineContext::new(doc.schema(), &uploads)
        .with_context(&gql_ctx)
        .with_upload_local_root(&temp_root);

    let raw_args: JsonMap<String, JsonValue> = serde_json::from_value(json!({
        "email": "  Alice@Example.COM ",
        "password": "super-secret-password",
        "displayName": "  Alice  ",
        "empty_note": "",
        "profile": {
            "bio": "",
            "nickname": " <b>Ali</b> ",
            "secret_token": "hidden",
            "avatar": {
                "__upload__": true,
                "path": "variables.profile.avatar",
                "filename": "face.jpg",
                "content_type": "image/jpeg",
                "size": 10
            }
        },
        "extra": {
            "city": "  Rome  ",
            "country": "IT"
        },
        "tag": "vip",
        "ignored": "remove-me",
        "dropMe": "also-removed"
    }))
    .unwrap();

    let out = apply_arg_directives(
        raw_args,
        &field_def.arguments,
        &field_def.directives,
        &pipeline_ctx,
    )
    .await
    .expect("arg directive pipeline succeeds");

    // @inject
    assert_eq!(out.get("actor_id"), Some(&json!("user-42")));
    assert_eq!(out.get("tenant_slug"), Some(&json!("acme")));

    // @sanitize(mode: "lowercase")
    assert_eq!(out.get("email"), Some(&json!("alice@example.com")));

    // @hash via laravel::hash
    let hashed = out.get("password").and_then(JsonValue::as_str).unwrap();
    assert!(hashed.starts_with("$2y$"));
    assert!(laravel::hash::check("super-secret-password", hashed).await);

    // @trim + @rename
    assert!(!out.contains_key("displayName"));
    assert_eq!(out.get("display_name"), Some(&json!("Alice")));

    // @convertEmptyStringsToNull
    assert_eq!(out.get("empty_note"), Some(&JsonValue::Null));

    // Nested InputObject: @convertEmptyStringsToNull, @sanitize(strip_tags), @drop, @upload
    let profile = out.get("profile").unwrap().as_object().unwrap();
    assert_eq!(profile.get("bio"), Some(&JsonValue::Null));
    assert_eq!(profile.get("nickname"), Some(&json!("Ali")));
    assert!(!profile.contains_key("secret_token"));
    let avatar_path = profile.get("avatar").and_then(JsonValue::as_str).unwrap();
    assert!(avatar_path.starts_with("profiles/"));
    assert_eq!(std::fs::read(temp_root.join(avatar_path)).unwrap(), b"jpeg-bytes");

    // @spread + nested @trim + @rename
    assert!(!out.contains_key("extra"));
    assert_eq!(out.get("city"), Some(&json!("Rome")));
    assert_eq!(out.get("country_code"), Some(&json!("IT")));

    // @nest
    assert!(!out.contains_key("tag"));
    assert_eq!(out.get("meta"), Some(&json!({ "tag": "vip" })));

    // @drop + @dropArgs
    assert!(!out.contains_key("ignored"));
    assert!(!out.contains_key("dropMe"));

    // Direct standalone checks for RenameArgsDirective, DropArgsDirective, SanitizeDirective, TrimDirective, HashDirective, ConvertEmptyStringsToNullDirective
    let rename_args = RenameArgsDirective {
        case: Some("snake_case".to_owned()),
        map: BTreeMap::from([("customKey".to_owned(), "mapped_key".to_owned())]),
    };
    let renamed = rename_args
        .apply_map(
            serde_json::from_value(json!({ "firstName": "A", "customKey": "B" })).unwrap(),
        )
        .unwrap();
    assert_eq!(renamed.get("first_name"), Some(&json!("A")));
    assert_eq!(renamed.get("mapped_key"), Some(&json!("B")));

    let drop_all = DropArgsDirective { names: None };
    assert!(drop_all.apply_map(renamed).is_empty());

    assert_eq!(TrimDirective::apply(json!("  hi  ")), json!("hi"));
    assert_eq!(
        ConvertEmptyStringsToNullDirective::apply(json!("")),
        JsonValue::Null
    );
    let collapse = SanitizeDirective {
        mode: SanitizeMode::CollapseWhitespace,
    };
    assert_eq!(collapse.apply(json!("a   b\tc")).unwrap(), json!("a b c"));
    assert_eq!(HashDirective::apply(JsonValue::Null).await.unwrap(), JsonValue::Null);

    let _ = std::fs::remove_dir_all(&temp_root);
}
