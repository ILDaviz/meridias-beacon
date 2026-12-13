//! Fase 0 integration and unit tests for `lighthouse`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use apollo_compiler::Schema;
use laravel::Application;
use laravel::config::Env;
use laravel::foundation::ServiceProvider;
use meridias_beacon::config::MeridiasBeaconConfig;
use meridias_beacon::error::{ClientSafe, MeridiasBeaconError};
use meridias_beacon::provider::{
    DirectiveRegistration, MeridiasBeaconRegistry, MeridiasBeaconServiceProvider, ModelRegistration,
    PolicyRegistration, RegisteredDirective, RegisteredModel, RegisteredPolicy, RegisteredScalar,
    ResolverRegistration, ScalarRegistration, SubscriptionRegistration, ValidatorRegistration,
};
use serde_json::json;

struct TestModel;
impl RegisteredModel for TestModel {
    fn model_name() -> &'static str {
        "TestModel"
    }
}

struct TestPolicy;
impl RegisteredPolicy for TestPolicy {
    fn policy_name() -> &'static str {
        "TestPolicy"
    }
}

struct TestDirective;
impl RegisteredDirective for TestDirective {
    fn directive_name() -> &'static str {
        "upper"
    }
}

struct TestScalar;
impl RegisteredScalar for TestScalar {
    fn scalar_name() -> &'static str {
        "Email"
    }
}

inventory::submit! {
    ModelRegistration {
        name: "AutoModel",
        metadata: || None,
    }
}

inventory::submit! {
    PolicyRegistration {
        name: "AutoPolicy",
        metadata: || None,
    }
}

inventory::submit! {
    DirectiveRegistration {
        name: "autoDir",
        metadata: || None,
    }
}

inventory::submit! {
    ScalarRegistration {
        name: "AutoScalar",
        metadata: || None,
    }
}

inventory::submit! {
    ResolverRegistration {
        name: "Query.autoHello",
        factory: || std::sync::Arc::new(|_| Box::pin(async { Ok(json!("from_inventory")) })),
    }
}

inventory::submit! {
    ValidatorRegistration {
        name: "AutoValidator",
        metadata: || None,
    }
}

inventory::submit! {
    SubscriptionRegistration {
        name: "postUpdated",
        metadata: || None,
    }
}

fn empty_provider_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(MeridiasBeaconServiceProvider::new());
        })
        .create()
}

fn sqlite_memory_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .with_providers(|providers| {
            providers.add(MeridiasBeaconServiceProvider::new());
        })
        .create()
}

#[laravel::test(app = empty_provider_app)]
async fn empty_service_provider_registers_and_boots(app: Application) {
    let config = app.config().section::<MeridiasBeaconConfig>();
    assert_eq!(config.route.uri, "/graphql");
    assert_eq!(config.schema_path, PathBuf::from("graphql/schema.graphql"));
    assert!(config.batchload_relations);
    assert!(config.transactional_mutations);
    assert_eq!(config.guards, vec!["web".to_owned()]);
    assert_eq!(config.order_by.most_recent_column, "created_at");
    assert_eq!(config.subscriptions.broadcaster, "reverb");
    assert_eq!(config.tracing.driver, "apollo");
    assert_eq!(config.security.max_query_complexity, 500);
    assert_eq!(config.security.max_query_depth, 15);
    assert!(!config.security.disable_introspection);
    assert_eq!(config.debug, 0);

    let registry = app.resolve::<MeridiasBeaconRegistry>().await;
    assert!(registry.models.contains_key("AutoModel"));
    assert!(registry.policies.contains_key("AutoPolicy"));
    assert!(registry.directives.contains_key("autoDir"));
    assert!(registry.scalars.contains_key("AutoScalar"));
    assert!(registry.resolvers.contains_key("Query.autoHello"));
    assert!(registry.validators.contains_key("AutoValidator"));
    assert!(registry.subscriptions.contains_key("postUpdated"));
}

#[laravel::test(app = sqlite_memory_app)]
async fn sqlite_in_memory_harness_boots_with_provider(app: Application) {
    use laravel::db::DatabaseManager;

    let db = app.resolve::<DatabaseManager>().await;
    let conn = db.default_connection().expect("default sqlite connection");
    let one = conn
        .query("SELECT 1")
        .scalar::<i64>()
        .await
        .expect("select 1 succeeds");
    assert_eq!(one, Some(1));
}

#[laravel::test]
fn config_supports_env_and_with_config_overrides() {
    let env = Env::from_iter([
        ("BEACON_ROUTE_URI", "/api/gql"),
        ("BEACON_SCHEMA_PATH", "app/schema.graphql"),
        ("BEACON_SCHEMA_CACHE_ENABLE", "true"),
        ("BEACON_QUERY_CACHE_ENABLE", "false"),
        ("BEACON_QUERY_CACHE_TTL", "60"),
        ("BEACON_GUARDS", "api, sanctum"),
        ("BEACON_PAGINATION_DEFAULT_COUNT", "25"),
        ("BEACON_PAGINATION_MAX_COUNT", "100"),
        ("BEACON_ORDER_BY_MOST_RECENT_COLUMN", "published_at"),
        ("BEACON_WHERE_CONDITIONS_ALLOW_CUSTOM_OPERATORS", "true"),
        ("BEACON_BATCHLOAD_RELATIONS", "false"),
        ("BEACON_TRANSACTIONAL_MUTATIONS", "false"),
        ("BEACON_BROADCASTER", "log"),
        ("BEACON_FEDERATION_ENTITIES_NAMESPACE", "crate::entities"),
        ("BEACON_TRACING_ENABLED", "true"),
        ("BEACON_SECURITY_MAX_QUERY_COMPLEXITY", "250"),
        ("BEACON_SECURITY_MAX_QUERY_DEPTH", "12"),
        ("BEACON_SECURITY_DISABLE_INTROSPECTION", "true"),
        ("BEACON_DEBUG", "3"),
    ]);

    let app = Application::configure()
        .replace_env(env)
        .with_providers(|providers| {
            providers.add(MeridiasBeaconServiceProvider::new());
        })
        .with_config(|config, _| {
            config.section_mut::<MeridiasBeaconConfig>().route.name = "custom_graphql".to_owned();
        })
        .create();

    let cfg = app.config().section::<MeridiasBeaconConfig>();
    assert_eq!(cfg.route.uri, "/api/gql");
    assert_eq!(cfg.route.name, "custom_graphql");
    assert_eq!(cfg.schema_path, PathBuf::from("app/schema.graphql"));
    assert!(cfg.schema_cache.enable);
    assert!(!cfg.query_cache.enable);
    assert_eq!(cfg.query_cache.ttl, Some(60));
    assert_eq!(cfg.guards, vec!["api".to_owned(), "sanctum".to_owned()]);
    assert_eq!(cfg.pagination.default_count, Some(25));
    assert_eq!(cfg.pagination.max_count, Some(100));
    assert_eq!(cfg.order_by.most_recent_column, "published_at");
    assert!(cfg.where_conditions.allow_custom_operators);
    assert!(!cfg.batchload_relations);
    assert!(!cfg.transactional_mutations);
    assert_eq!(cfg.subscriptions.broadcaster, "log");
    assert_eq!(
        cfg.federation.entities_resolver_namespace,
        "crate::entities"
    );
    assert!(cfg.tracing.enabled);
    assert_eq!(cfg.security.max_query_complexity, 250);
    assert_eq!(cfg.security.max_query_depth, 12);
    assert!(cfg.security.disable_introspection);
    assert_eq!(cfg.debug, 3);
}

#[laravel::test]
async fn fluent_builder_registers_and_overrides_inventory() {
    let provider = MeridiasBeaconServiceProvider::new()
        .schema("custom/schema.graphql")
        .schema_sdl("type Query { ping: String! }")
        .register_model::<TestModel>()
        .register_policy::<TestPolicy>()
        .register_directive::<TestDirective>()
        .register_scalar::<TestScalar>()
        .register_resolver("Query.autoHello", |_| async { Ok(json!("explicit_override")) });

    let mut cfg = laravel::config::Config::default();
    let env = Env::default();
    ServiceProvider::config(&provider, &mut cfg, &env);
    assert_eq!(
        cfg.section::<MeridiasBeaconConfig>().schema_path,
        PathBuf::from("custom/schema.graphql")
    );

    let registry = provider.build_registry();
    assert_eq!(
        registry.inline_schema.as_deref(),
        Some("type Query { ping: String! }")
    );
    assert!(registry.models.contains_key("TestModel"));
    assert!(registry.policies.contains_key("TestPolicy"));
    assert!(registry.directives.contains_key("upper"));
    assert!(registry.scalars.contains_key("Email"));

    let resolver = registry
        .resolvers
        .get("Query.autoHello")
        .expect("resolver registered");
    let result = resolver(json!({})).await.expect("resolver executes");
    assert_eq!(result, json!("explicit_override"));
}

#[laravel::test]
fn error_hierarchy_maps_all_nine_php_lighthouse_types() {
    let mut val_errors = BTreeMap::new();
    val_errors.insert("email".to_owned(), vec!["must be valid".to_owned()]);

    let cases: Vec<(MeridiasBeaconError, bool, &str)> = vec![
        (MeridiasBeaconError::definition("bad def"), false, "definition"),
        (MeridiasBeaconError::directive("bad dir"), false, "directive"),
        (
            MeridiasBeaconError::schema_syntax("unexpected token", Some(3), Some(7)),
            false,
            "schema",
        ),
        (
            MeridiasBeaconError::authentication("Unauthenticated."),
            true,
            "authentication",
        ),
        (
            MeridiasBeaconError::authorization("This action is unauthorized."),
            true,
            "authorization",
        ),
        (
            MeridiasBeaconError::validation("Validation failed.", val_errors),
            true,
            "validation",
        ),
        (
            MeridiasBeaconError::rate_limit("Too many attempts.", Some(42)),
            true,
            "rateLimit",
        ),
        (
            MeridiasBeaconError::model_not_found("Post", "No query results for model [Post]."),
            true,
            "modelNotFound",
        ),
        (
            MeridiasBeaconError::invalid_driver("bogus"),
            false,
            "invalidDriver",
        ),
    ];

    for (err, expected_safe, expected_cat) in cases {
        assert_eq!(err.is_client_safe(), expected_safe, "error: {err}");
        assert_eq!(err.get_category(), expected_cat, "error: {err}");
    }

    let val = MeridiasBeaconError::validation(
        "Validation failed.",
        BTreeMap::from([("name".to_owned(), vec!["required".to_owned()])]),
    );
    let val_ext = val.extensions().expect("validation extensions");
    assert_eq!(val_ext["validation"]["name"], json!(["required"]));

    let rate = MeridiasBeaconError::rate_limit("Slow down", Some(30));
    assert_eq!(rate.extensions().unwrap()["retryAfter"], json!(30));

    let not_found = MeridiasBeaconError::model_not_found("User", "Missing");
    assert_eq!(not_found.extensions().unwrap()["model"], json!("User"));
}

#[laravel::test]
fn default_schema_parses_and_validates_with_apollo_compiler() {
    let sdl = format!(
        "{}\ntype Query {{ health: String! }}\n",
        meridias_beacon::DEFAULT_SCHEMA
    );
    let parsed = Schema::parse_and_validate(&sdl, "default-schema.graphql");
    assert!(parsed.is_ok(), "schema failed validation: {parsed:?}");
}
