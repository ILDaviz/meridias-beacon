//! Fase 12 integration tests covering all 16 `lighthouse:*` Artisan console commands,
//! generator base abstractions, and `.stub` templates under both `--all-features` and
//! `--no-default-features`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use laravel::Application;
use laravel::testing::MakesConsoleRequests;
use lighthouse::ast::ASTCache;
use lighthouse::console::{
    FieldGenerator, FieldGeneratorCommand, GeneratorOptions, LIGHTHOUSE_CONSOLE_COMMANDS,
    LighthouseGeneratorCommand, QueryGenerator, all_console_commands, namespace_to_dir,
    to_camel_case, to_pascal_case, to_snake_case,
};
use lighthouse::provider::{LighthouseRegistry, LighthouseServiceProvider, RegisteredDirective};
use serde_json::json;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("lighthouse_phase12_{prefix}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct SampleCustomDirective;

impl RegisteredDirective for SampleCustomDirective {
    fn directive_name() -> &'static str {
        "customAudit"
    }
}

fn console_app() -> Application {
    let provider = LighthouseServiceProvider::new()
        .schema_sdl(
            r#"
            type Query {
                health: String!
                user(id: ID!): User
            }

            type User @key(fields: "id") {
                id: ID!
                name: String!
            }
            "#,
        )
        .register_directive::<SampleCustomDirective>()
        .register_resolver("Query.health", |_| async { Ok(json!("ok")) });

    Application::configure()
        .with_providers(|providers| {
            providers.add(provider);
        })
        .create()
}

fn path_arg(path: &std::path::Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    if raw.contains(' ') {
        format!("\"{raw}\"")
    } else {
        raw
    }
}

#[laravel::test(app = console_app)]
async fn all_16_commands_are_registered_by_service_provider(_app: Application) {
    assert_eq!(LIGHTHOUSE_CONSOLE_COMMANDS.len(), 16);
    assert_eq!(all_console_commands().len(), 16);

    let root = laravel::console::commands();
    for name in LIGHTHOUSE_CONSOLE_COMMANDS {
        assert!(
            root.find_subcommand(name).is_some(),
            "LighthouseServiceProvider did not register console command `{name}`"
        );
    }
}

#[laravel::test(app = console_app)]
async fn validate_schema_command_validates_good_and_rejects_bad_schemas(app: Application) {
    app.command("lighthouse:validate-schema")
        .await
        .assert_successful()
        .assert_error_output_contains("The GraphQL schema is valid");

    let tmp = TempDirGuard::new("validate_bad");
    let bad_path = tmp.path.join("broken.graphql");
    fs::write(&bad_path, "type Query { broken: MissingUnknownType! }").unwrap();

    app.command(&format!(
        "lighthouse:validate-schema --schema {}",
        path_arg(&bad_path)
    ))
    .await
    .assert_failed();
}

#[laravel::test(app = console_app)]
async fn print_schema_command_supports_stdout_write_and_federation(app: Application) {
    // 1. Print to stdout
    let stdout_res = app.command("lighthouse:print-schema").await;
    stdout_res
        .assert_successful()
        .assert_output_contains("type Query")
        .assert_output_contains("type User");

    // 2. Write to disk via --write --output
    let tmp = TempDirGuard::new("print_write");
    let out_file = tmp.path.join("printed.graphql");
    app.command(&format!(
        "lighthouse:print-schema --write --output {}",
        path_arg(&out_file)
    ))
    .await
    .assert_successful();
    let written = fs::read_to_string(&out_file).expect("printed schema written");
    assert!(written.contains("type Query"));
    assert!(written.contains("type User"));

    // 3. --federation flag behavior depends on `federation` Cargo feature
    let fed_res = app.command("lighthouse:print-schema --federation").await;
    #[cfg(feature = "federation")]
    {
        fed_res
            .assert_successful()
            .assert_output_contains("@key(fields: \"id\")");
        assert!(
            !fed_res.output().contains("type _Service"),
            "FederationPrinter output must strip _Service boilerplate"
        );
    }
    #[cfg(not(feature = "federation"))]
    {
        fed_res.assert_failed();
    }
}

#[laravel::test(app = console_app)]
async fn cache_and_clear_cache_commands_roundtrip(app: Application) {
    let tmp = TempDirGuard::new("cache_roundtrip");
    let cache_path = tmp.path.join("schema-ast.json");
    let cache_arg = path_arg(&cache_path);

    // 1. Warm AST cache
    app.command(&format!("lighthouse:cache --cache-path {cache_arg}"))
        .await
        .assert_successful()
        .assert_error_output_contains("cached successfully");
    assert!(cache_path.exists());
    let cached = ASTCache::file(&cache_path)
        .get()
        .await
        .unwrap()
        .expect("cached AST should exist");
    assert!(cached.sdl.contains("type Query"));

    // 2. Clear schema cache only
    app.command(&format!(
        "lighthouse:clear-schema-cache --cache-path {cache_arg}"
    ))
    .await
    .assert_successful();
    assert!(!cache_path.exists());

    // 3. Populate query cache and clear via lighthouse:clear-query-cache
    let registry = laravel::resolve::<LighthouseRegistry>()
        .await
        .expect("registry resolved");
    registry
        .query_cache
        .put("phase12:k1", &json!({"ok": true}), &["User".to_owned()], None)
        .await
        .unwrap();
    assert!(registry.query_cache.has("phase12:k1").await.unwrap());

    app.command("lighthouse:clear-query-cache")
        .await
        .assert_successful();
    assert!(!registry.query_cache.has("phase12:k1").await.unwrap());

    // 4. Populate both caches and clear together via lighthouse:clear-cache
    app.command(&format!("lighthouse:cache --cache-path {cache_arg}"))
        .await
        .assert_successful();
    registry
        .query_cache
        .put("phase12:k2", &json!({"ok": true}), &[], None)
        .await
        .unwrap();
    assert!(cache_path.exists());
    assert!(registry.query_cache.has("phase12:k2").await.unwrap());

    app.command(&format!("lighthouse:clear-cache --cache-path {cache_arg}"))
        .await
        .assert_successful();
    assert!(!cache_path.exists());
    assert!(!registry.query_cache.has("phase12:k2").await.unwrap());
}

#[laravel::test(app = console_app)]
async fn ide_helper_generates_schema_directives_and_rust_helper(app: Application) {
    let tmp = TempDirGuard::new("ide_helper");
    let dir_arg = path_arg(&tmp.path);

    app.command(&format!("lighthouse:ide-helper --dir {dir_arg}"))
        .await
        .assert_successful()
        .assert_error_output_contains("schema-directives.graphql");

    let directives_path = tmp.path.join("schema-directives.graphql");
    let helper_path = tmp.path.join("_ide_helper.rs");
    assert!(directives_path.exists());
    assert!(helper_path.exists());

    let directives_sdl = fs::read_to_string(&directives_path).unwrap();
    let parsed = apollo_compiler::ast::Document::parse(&directives_sdl, "schema-directives.graphql")
        .expect("generated schema-directives.graphql must parse cleanly");
    let directive_names: std::collections::BTreeSet<String> = parsed
        .definitions
        .iter()
        .filter_map(|def| match def {
            apollo_compiler::ast::Definition::DirectiveDefinition(d) => {
                Some(d.name.as_str().to_owned())
            }
            _ => None,
        })
        .collect();
    // 119 built-in directives + custom registered `@customAudit`
    assert!(
        directive_names.len() >= 120,
        "expected >= 120 directive definitions (119 built-in + customAudit), got {}",
        directive_names.len()
    );
    assert!(directive_names.contains("all"));
    assert!(directive_names.contains("paginate"));
    assert!(directive_names.contains("globalId"));
    assert!(directive_names.contains("tracing"));
    assert!(directive_names.contains("customAudit"));

    let helper_rs = fs::read_to_string(&helper_path).unwrap();
    assert!(helper_rs.contains("pub const REGISTERED_RESOLVERS"));
    assert!(helper_rs.contains("Query.health"));
}

#[laravel::test(app = console_app)]
async fn all_9_generator_commands_scaffold_files_and_enforce_force_flag(app: Application) {
    let tmp = TempDirGuard::new("generators");
    let dir_arg = path_arg(&tmp.path);

    let cases: [(&str, &str, &[&str]); 9] = [
        (
            "lighthouse:query recentPosts",
            "recent_posts.rs",
            &[
                "#[lighthouse::resolver(name = \"Query.recentPosts\")]",
                "pub async fn recent_posts",
            ],
        ),
        (
            "lighthouse:mutation createPost",
            "create_post.rs",
            &[
                "#[lighthouse::resolver(name = \"Mutation.createPost\")]",
                "pub async fn create_post",
            ],
        ),
        (
            "lighthouse:subscription postUpdated",
            "post_updated.rs",
            &[
                "#[lighthouse::subscription(name = \"postUpdated\")]",
                "impl GraphQLSubscription for PostUpdated",
            ],
        ),
        (
            "lighthouse:field User.fullName",
            "user_full_name.rs",
            &[
                "#[lighthouse::resolver(name = \"User.fullName\")]",
                "pub async fn full_name",
            ],
        ),
        (
            "lighthouse:directive UpperCase",
            "upper_case.rs",
            &[
                "#[lighthouse::directive(name = \"upperCase\")]",
                "pub struct UpperCaseDirective;",
            ],
        ),
        (
            "lighthouse:scalar Email",
            "email.rs",
            &[
                "#[lighthouse::scalar(name = \"Email\")]",
                "impl GraphQLScalar for Email",
            ],
        ),
        (
            "lighthouse:interface SearchResult",
            "search_result.rs",
            &[
                "pub struct SearchResult;",
                "impl TypeResolver for SearchResult",
            ],
        ),
        (
            "lighthouse:union FeedItem",
            "feed_item.rs",
            &["pub struct FeedItem;", "impl TypeResolver for FeedItem"],
        ),
        (
            "lighthouse:validator CreatePost",
            "create_post.rs",
            &[
                "#[lighthouse::validator(name = \"CreatePostValidator\")]",
                "impl Validator for CreatePostValidator",
            ],
        ),
    ];

    for (idx, (cmd, expected_file, expected_snippets)) in cases.iter().enumerate() {
        let sub_dir = tmp.path.join(format!("case_{idx}"));
        let sub_arg = path_arg(&sub_dir);
        app.command(&format!("{cmd} --dir {sub_arg}"))
            .await
            .assert_successful();

        let generated_path = sub_dir.join(expected_file);
        assert!(
            generated_path.exists(),
            "command `{cmd}` should have created `{}`",
            generated_path.display()
        );
        let content = fs::read_to_string(&generated_path).unwrap();
        for snippet in *expected_snippets {
            assert!(
                content.contains(snippet),
                "generated `{expected_file}` missing `{snippet}`:\n{content}"
            );
        }
    }

    // Verify `--force` protection on duplicate generation
    app.command(&format!("lighthouse:query duplicateCheck --dir {dir_arg}"))
        .await
        .assert_successful();
    app.command(&format!("lighthouse:query duplicateCheck --dir {dir_arg}"))
        .await
        .assert_failed();
    app.command(&format!(
        "lighthouse:query duplicateCheck --dir {dir_arg} --force"
    ))
    .await
    .assert_successful()
    .assert_error_output_contains("Overwrote Query");
}

#[test]
fn generator_helpers_and_traits_work_standalone() {
    assert_eq!(to_snake_case("CreatePost"), "create_post");
    assert_eq!(to_pascal_case("create_post"), "CreatePost");
    assert_eq!(to_camel_case("UpperCase"), "upperCase");
    assert_eq!(
        namespace_to_dir("crate::graphql::queries"),
        PathBuf::from("src").join("graphql").join("queries")
    );

    let cfg = lighthouse::config::LighthouseConfig::default();
    let rendered = QueryGenerator
        .render(&cfg, &GeneratorOptions::new("activeUsers"))
        .unwrap();
    assert!(rendered.contains("Query.activeUsers"));

    let (ty, field) = FieldGenerator
        .split_coordinate(&GeneratorOptions::new("authorName").for_type("Post"))
        .unwrap();
    assert_eq!(ty, "Post");
    assert_eq!(field, "authorName");
}
