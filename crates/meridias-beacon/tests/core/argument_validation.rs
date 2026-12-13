//! Fase 4 unit and integration tests for query security rules, `@throttle` with
//! `laravel::testing` mock clock / time travel, `RulesGatherer`, `WithReferenceRule`,
//! `@rules`, `@rulesForArray`, `@validate`, `@validator`, `ValidationEngine`,
//! `ValidationErrorHandler`, `AsyncValidationRule`, `LaravelRuleAdapter`, and DB `unique`/`exists`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use apollo_compiler::validation::Valid;
use apollo_compiler::{ExecutableDocument, Schema};
use async_trait::async_trait;
use laravel::Application;
use laravel::validation::{Field as LaravelField, Rule, RuleError, Rules, ValidationRule};
use meridias_beacon::config::SecurityConfig;
use meridias_beacon::directives::{ComplexityResolverDirective, Directive};
use meridias_beacon::error::{ClientSafe, MeridiasBeaconError};
use meridias_beacon::execution::{
    ArgumentSetFactory, ErrorHandler, ErrorPool, ReportingErrorHandler, parse_and_validate_sdl,
};
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::validation::{
    ArgumentSetValidation, ArgumentValidation, AsyncValidationRule,
    CacheableValidationRulesProvider, ComplexityDirective, DisableIntrospectionRule,
    LaravelRuleAdapter, MaxQueryComplexityRule, MaxQueryDepthRule,
    ProvidesCacheableValidationRules, ProvidesValidationRules, QueryValidationContext,
    QueryValidationRule, RateLimitException, RateLimiterConfig, RateLimiterRegistry, RulesGatherer,
    ThrottleContext, ThrottleDirective, ValidationEngine, ValidationErrorHandler,
    ValidationRulesProvider, Validator, ValidatorRegistry, WithReferenceRule,
};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

fn build_schema(sdl: &str) -> Valid<Schema> {
    parse_and_validate_sdl(sdl).expect("valid SDL")
}

fn parse_query(schema: &Valid<Schema>, query: &str) -> ExecutableDocument {
    ExecutableDocument::parse_and_validate(schema, query, "query.graphql")
        .expect("valid executable query")
        .into_inner()
}

#[derive(Debug)]
struct ListMultiplierComplexity;

impl Directive for ListMultiplierComplexity {
    fn name(&self) -> &str {
        "complexity"
    }

    fn definition(&self) -> &str {
        meridias_beacon::validation::COMPLEXITY_DIRECTIVE_SDL
    }
}

impl ComplexityResolverDirective for ListMultiplierComplexity {
    fn complexity(
        &self,
        child_complexity: usize,
        args: &BTreeMap<String, JsonValue>,
    ) -> meridias_beacon::Result<usize> {
        let first = args
            .get("first")
            .and_then(JsonValue::as_u64)
            .unwrap_or(10) as usize;
        Ok(1 + first * child_complexity.max(1))
    }
}

#[test]
fn query_depth_and_fragments_and_introspection_exclusion() {
    let sdl = r#"
        type Author {
            name: String!
            posts: [Post!]!
        }

        type Post {
            title: String!
            author: Author!
        }

        type Query {
            ping: String!
            post: Post!
        }
    "#;
    let schema = build_schema(sdl);

    // Depth 0: root scalar
    let q0 = parse_query(&schema, "{ ping }");
    let ctx0 = QueryValidationContext::new(&schema, &q0);
    assert_eq!(MaxQueryDepthRule::new(1).measure(&ctx0), 0);
    assert!(MaxQueryDepthRule::new(1).validate(&ctx0).is_ok());

    // Depth 2: post -> author -> name
    let q2 = parse_query(&schema, "{ post { title author { name } } }");
    let ctx2 = QueryValidationContext::new(&schema, &q2);
    assert_eq!(MaxQueryDepthRule::new(2).measure(&ctx2), 2);
    assert!(MaxQueryDepthRule::new(2).validate(&ctx2).is_ok());
    let err = MaxQueryDepthRule::new(1).validate(&ctx2).unwrap_err();
    assert!(err.to_string().contains("Max query depth should be 1 but got 2"));

    // Depth 3 via named fragment spread
    let q3 = parse_query(
        &schema,
        r#"
        query Deep {
            post {
                ...PostFields
            }
        }
        fragment PostFields on Post {
            author {
                posts {
                    title
                }
            }
        }
        "#,
    );
    let ctx3 = QueryValidationContext::new(&schema, &q3);
    assert_eq!(MaxQueryDepthRule::new(2).measure(&ctx3), 3);
    assert!(MaxQueryDepthRule::new(2).validate(&ctx3).is_err());
    assert!(MaxQueryDepthRule::new(3).validate(&ctx3).is_ok());

    // Introspection fields are excluded from MaxQueryDepthRule
    let qi = parse_query(&schema, "{ __schema { types { name fields { name } } } }");
    let ctxi = QueryValidationContext::new(&schema, &qi);
    assert_eq!(MaxQueryDepthRule::new(1).measure(&ctxi), 0);
    assert!(MaxQueryDepthRule::new(1).validate(&ctxi).is_ok());
}

#[test]
fn query_complexity_static_and_custom_resolver_with_variables() {
    let sdl = r#"
        type Post {
            id: ID!
            title: String!
        }

        type Query {
            ping: String!
            expensive: String! @complexity(cost: 15)
            posts(first: Int): [Post!]! @complexity(resolver: "listMultiplier")
        }
    "#;
    let schema = build_schema(sdl);

    let mut resolvers: BTreeMap<String, Arc<dyn ComplexityResolverDirective>> = BTreeMap::new();
    resolvers.insert(
        "listMultiplier".to_owned(),
        Arc::new(ListMultiplierComplexity),
    );

    // Static @complexity(cost: 15) + ping(1) = 16
    let q_static = parse_query(&schema, "{ ping expensive }");
    let ctx_static =
        QueryValidationContext::new(&schema, &q_static).with_complexity_resolvers(&resolvers);
    assert_eq!(
        MaxQueryComplexityRule::new(20).calculate(&ctx_static).unwrap(),
        16
    );
    assert!(MaxQueryComplexityRule::new(15).validate(&ctx_static).is_err());
    assert!(MaxQueryComplexityRule::new(16).validate(&ctx_static).is_ok());

    // Dynamic @complexity(resolver: "listMultiplier"): 1 + first(5) * child(2) = 11
    let q_dyn = parse_query(&schema, "query Q($n: Int) { posts(first: $n) { id title } }");
    let mut vars = JsonMap::new();
    vars.insert("n".to_owned(), json!(5));
    let ctx_dyn = QueryValidationContext::new(&schema, &q_dyn)
        .with_variables(&vars)
        .with_complexity_resolvers(&resolvers);
    assert_eq!(
        MaxQueryComplexityRule::new(100).calculate(&ctx_dyn).unwrap(),
        11
    );
    assert!(MaxQueryComplexityRule::new(10).validate(&ctx_dyn).is_err());
    assert!(MaxQueryComplexityRule::new(11).validate(&ctx_dyn).is_ok());
}

#[test]
fn disable_introspection_blocks_schema_and_type_but_allows_typename() {
    let sdl = "type Query { ping: String! }";
    let schema = build_schema(sdl);
    let rule = DisableIntrospectionRule::new(true);

    let q_ok = parse_query(&schema, "{ __typename ping }");
    assert!(rule.validate(&QueryValidationContext::new(&schema, &q_ok)).is_ok());

    let q_schema = parse_query(&schema, "{ __schema { queryType { name } } }");
    let err = rule
        .validate(&QueryValidationContext::new(&schema, &q_schema))
        .unwrap_err();
    assert!(err.is_client_safe());
    assert!(err.to_string().contains("introspection is not allowed"));

    let q_type = parse_query(&schema, "{ __type(name: \"Query\") { name } }");
    assert!(
        rule.validate(&QueryValidationContext::new(&schema, &q_type))
            .is_err()
    );
}

#[test]
fn validation_rules_provider_distinguishes_cacheable_and_non_cacheable_rules() {
    let sec = SecurityConfig {
        max_query_complexity: 50,
        max_query_depth: 5,
        disable_introspection: true,
        ..Default::default()
    };

    let all_provider = ValidationRulesProvider::from_security(sec.clone());
    let all_names: Vec<String> = all_provider
        .validation_rules()
        .into_iter()
        .map(|r| r.name().to_owned())
        .collect();
    assert_eq!(
        all_names,
        vec!["DisableIntrospection", "MaxQueryDepth", "MaxQueryComplexity"]
    );

    let cacheable_provider = CacheableValidationRulesProvider::from_security(sec);
    let cacheable_names: Vec<String> = cacheable_provider
        .cacheable_validation_rules()
        .into_iter()
        .map(|r| r.name().to_owned())
        .collect();
    assert_eq!(
        cacheable_names,
        vec!["DisableIntrospection", "MaxQueryDepth"]
    );
}

#[test]
fn with_reference_rule_rewrites_nested_sibling_references_and_root_anchors() {
    assert_eq!(
        WithReferenceRule::qualify_rule("same:password", "input"),
        "same:input.password"
    );
    assert_eq!(
        WithReferenceRule::qualify_rule("required_with:first_name,last_name", "items.0"),
        "required_with:items.0.first_name,items.0.last_name"
    );
    assert_eq!(
        WithReferenceRule::qualify_rule("required_if:kind,company,org", "billing"),
        "required_if:billing.kind,company,org"
    );
    assert_eq!(
        WithReferenceRule::qualify_rule("same:^global_secret", "input.nested"),
        "same:global_secret"
    );
    assert_eq!(
        WithReferenceRule::qualify_rule("email", "input"),
        "email"
    );
}

#[test]
fn rate_limit_exception_and_throttle_directive_parsing() {
    let exc = RateLimitException::for_field("Mutation.login", Some(42)).with_quota(5, 0);
    assert!(exc.is_client_safe());
    assert_eq!(exc.get_category(), "rateLimit");
    let ext = exc.extensions().expect("extensions");
    assert_eq!(ext["retryAfter"], json!(42));
    assert_eq!(ext["maxAttempts"], json!(5));
    assert_eq!(ext["remaining"], json!(0));

    let err: MeridiasBeaconError = exc.into();
    assert!(err.is_client_safe());
    assert_eq!(err.get_category(), "rateLimit");
    assert_eq!(err.extensions().unwrap()["retryAfter"], json!(42));

    let sdl = r#"
        type Query {
            limited: String! @throttle(maxAttempts: 3, decayMinutes: 0.5, prefix: "api.")
            named: String! @throttle(name: "strict")
            invalid: String! @throttle(name: "strict", maxAttempts: 5)
        }
    "#;
    let schema = build_schema(sdl);
    let query_obj = match schema.types.get("Query").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => o,
        _ => unreachable!(),
    };

    let d1 = ThrottleDirective::from_ast(
        query_obj.fields["limited"].directives.get("throttle").unwrap(),
    )
    .expect("valid inline throttle");
    assert_eq!(d1.max_attempts, Some(3));
    assert_eq!(d1.decay_minutes, Some(0.5));
    assert_eq!(d1.prefix.as_deref(), Some("api."));

    let d2 = ThrottleDirective::from_ast(
        query_obj.fields["named"].directives.get("throttle").unwrap(),
    )
    .expect("valid named throttle");
    assert_eq!(d2.name.as_deref(), Some("strict"));

    let d3_err = ThrottleDirective::from_ast(
        query_obj.fields["invalid"].directives.get("throttle").unwrap(),
    )
    .unwrap_err();
    assert!(d3_err.to_string().contains("cannot combine"));

    // Verify ComplexityDirective::from_ast
    let sdl_c = "type Query { a: String! @complexity(cost: 7) }";
    let sc = build_schema(sdl_c);
    let q_obj = match sc.types.get("Query").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => o,
        _ => unreachable!(),
    };
    let cd = ComplexityDirective::from_ast(q_obj.fields["a"].directives.get("complexity").unwrap())
        .expect("complexity dir");
    assert_eq!(cd.cost, Some(7));
}

fn throttle_app() -> Application {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl("type Query { ping: String! }")
                    .register_rate_limiter("tiered", |ctx| {
                        if ctx.user_id == Some("admin") {
                            None // unlimited for admins
                        } else {
                            Some(RateLimiterConfig::per_seconds(2, 60))
                        }
                    }),
            );
        })
        .create()
}

#[laravel::test(app = throttle_app)]
async fn throttle_respects_laravel_testing_mock_clock_time_travel(app: Application) {
    app.freeze_time();

    let registry = app.resolve::<RateLimiterRegistry>().await;
    let empty_args = BTreeMap::new();

    // 1. Inline @throttle(maxAttempts: 2, decayMinutes: 1.0)
    let inline = ThrottleDirective {
        name: None,
        max_attempts: Some(2),
        decay_minutes: Some(1.0),
        prefix: Some("test.".to_owned()),
    };
    let user_ctx = ThrottleContext {
        parent_type: "Mutation",
        field_name: "sendOtp",
        args: &empty_args,
        user_id: Some("user-42"),
        client_ip: None,
        prefix: None,
    };

    let d1 = registry
        .check_and_hit(&inline, &user_ctx)
        .await
        .expect("1st allowed")
        .expect("decision");
    assert_eq!(d1.limit, 2);
    assert_eq!(d1.remaining, 1);

    let d2 = registry
        .check_and_hit(&inline, &user_ctx)
        .await
        .expect("2nd allowed")
        .expect("decision");
    assert_eq!(d2.remaining, 0);

    let err = registry
        .check_and_hit(&inline, &user_ctx)
        .await
        .expect_err("3rd must be rate limited");
    assert!(matches!(err, MeridiasBeaconError::RateLimit { .. }));
    assert!(err.is_client_safe());
    assert_eq!(err.get_category(), "rateLimit");

    // Advance mock clock past the 1-minute decay window!
    app.travel(Duration::from_secs(61));

    let d_after = registry
        .check_and_hit(&inline, &user_ctx)
        .await
        .expect("allowed again after mock-clock time travel")
        .expect("decision");
    assert_eq!(d_after.limit, 2);

    // 2. Named dynamic limiter: admin is unlimited (None), regular user is capped at 2.
    let named = ThrottleDirective {
        name: Some("tiered".to_owned()),
        ..ThrottleDirective::default()
    };
    let admin_ctx = ThrottleContext {
        parent_type: "Query",
        field_name: "export",
        args: &empty_args,
        user_id: Some("admin"),
        client_ip: None,
        prefix: None,
    };
    for _ in 0..5 {
        assert!(
            registry
                .check_and_hit(&named, &admin_ctx)
                .await
                .expect("admin unlimited")
                .is_none()
        );
    }
}

#[derive(Debug, Clone)]
struct NotReservedUsername;

impl ValidationRule for NotReservedUsername {
    async fn validate(&self, field: &LaravelField<'_>) -> Result<(), RuleError> {
        if field.value.and_then(|v| v.as_str()) == Some("root") {
            return Err(RuleError::invalid("The username `root` is reserved."));
        }
        Ok(())
    }
}

#[derive(Debug)]
struct AsyncNoBannedWord;

#[async_trait]
impl AsyncValidationRule for AsyncNoBannedWord {
    fn name(&self) -> &str {
        "no_banned"
    }

    async fn validate(
        &self,
        attribute: &str,
        value: &JsonValue,
        _all_args: &JsonMap<String, JsonValue>,
    ) -> meridias_beacon::Result<Option<String>> {
        if value.as_str().is_some_and(|s| s.contains("spam")) {
            return Ok(Some(format!("The {attribute} field contains banned content.")));
        }
        Ok(None)
    }
}

#[derive(Debug, Default)]
struct CreateUserValidator;

impl Validator for CreateUserValidator {
    fn rules(&self, _args: &JsonMap<String, JsonValue>) -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([
            (
                "username".to_owned(),
                vec!["required".to_owned(), "min:3".to_owned()],
            ),
            (
                "password".to_owned(),
                vec!["required".to_owned(), "confirmed".to_owned()],
            ),
        ])
    }

    fn messages(&self) -> BTreeMap<String, String> {
        BTreeMap::from([(
            "username.min".to_owned(),
            "Custom: :attribute needs at least :min chars.".to_owned(),
        )])
    }

    fn attributes(&self) -> BTreeMap<String, String> {
        BTreeMap::from([("username".to_owned(), "handle".to_owned())])
    }

    fn async_rules(&self) -> BTreeMap<String, Vec<Arc<dyn AsyncValidationRule>>> {
        BTreeMap::from([(
            "username".to_owned(),
            vec![Arc::new(LaravelRuleAdapter::new(
                "not_reserved",
                NotReservedUsername,
            )) as Arc<dyn AsyncValidationRule>],
        )])
    }

    fn laravel_rules(&self, _args: &JsonMap<String, JsonValue>) -> Option<Rules> {
        Some(Rules::new().field("bio", [Rule::max_length(20)]))
    }
}

#[tokio::test]
async fn rules_gatherer_and_validation_engine_end_to_end() {
    let sdl = r#"
        input RegisterInput @validate {
            email: String @rules(
                apply: ["required", "email"]
                messages: [{ rule: "email", message: "Please provide a valid :attribute." }]
                attribute: "email address"
            )
            password: String! @rules(apply: ["min:6"])
            password_confirm: String! @rules(apply: ["same:password"])
            tags: [String!]!
                @rulesForArray(apply: ["min:1", "max:3", "distinct"])
                @rules(apply: ["alpha_num", "min:2"])
        }

        type Mutation {
            register(input: RegisterInput!): Boolean! @validate
            createUser(
                username: String!
                password: String!
                password_confirmation: String!
                bio: String
            ): Boolean! @validator(class: "CreateUserValidator")
        }

        type Query {
            ping: String!
        }
    "#;
    let schema = build_schema(sdl);

    // 1. Test @rules, @rulesForArray, custom message/attribute, nested WithReferenceRule, and omitted field!
    let doc = parse_query(
        &schema,
        r#"
        mutation {
            register(input: {
                email: "not-an-email"
                password: "secret"
                password_confirm: "different"
                tags: ["ok", "ok", "x"]
            })
        }
        "#,
    );
    let op = doc.operations.anonymous.as_ref().unwrap();
    let field = match &op.selection_set.selections[0] {
        apollo_compiler::executable::Selection::Field(f) => f,
        _ => unreachable!(),
    };
    let field_def = match schema.types.get("Mutation").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => &o.fields["register"].node,
        _ => unreachable!(),
    };
    let arg_set =
        ArgumentSetFactory::from_field(&schema, field, &JsonMap::new()).expect("arg set");

    let engine = ValidationEngine::new();
    let err = engine
        .validate_field("Mutation", "register", &field_def.directives, &arg_set, Some(&schema))
        .await
        .expect_err("should fail validation");

    let MeridiasBeaconError::Validation { message, errors } = &err else {
        panic!("expected Validation error, got {err:?}");
    };
    assert_eq!(message, "Validation failed for the field [Mutation.register].");
    assert_eq!(
        errors["input.email"],
        vec!["Please provide a valid email address."]
    );
    assert!(
        errors["input.password_confirm"][0].contains("must match input.password"),
        "expected WithReferenceRule-qualified same check, got {:?}",
        errors["input.password_confirm"]
    );
    assert!(
        errors["input.tags"][0].contains("duplicate value"),
        "expected @rulesForArray distinct failure, got {:?}",
        errors["input.tags"]
    );
    assert!(
        errors["input.tags.2"][0].contains("at least 2"),
        "expected @rules element failure on tags.2, got {:?}",
        errors["input.tags.2"]
    );

    // 2. Test ValidationErrorHandler formatting & pipeline chaining
    let pool = ErrorPool::new();
    let handlers: Vec<Arc<dyn ErrorHandler>> = vec![
        Arc::new(ValidationErrorHandler::new()),
        Arc::new(ReportingErrorHandler::new()),
    ];
    pool.record(&err, vec![json!("register")], Vec::new(), &handlers, false);
    let items = pool.take_all();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].extensions["category"], json!("validation"));
    assert_eq!(
        items[0].extensions["validation"]["input.email"],
        json!(["Please provide a valid email address."])
    );

    // Non-validation errors fall through ValidationErrorHandler -> ReportingErrorHandler
    pool.record(
        &MeridiasBeaconError::authorization("Forbidden"),
        vec![json!("secret")],
        Vec::new(),
        &handlers,
        false,
    );
    let auth_items = pool.take_all();
    assert_eq!(auth_items.len(), 1);
    assert_eq!(auth_items[0].extensions["category"], json!("authorization"));

    // 3. Test @validator with custom messages, attributes, LaravelRuleAdapter, and native laravel_rules
    let doc2 = parse_query(
        &schema,
        r#"
        mutation {
            createUser(
                username: "root"
                password: "abc"
                password_confirmation: "xyz"
                bio: "this bio is definitely longer than twenty characters"
            )
        }
        "#,
    );
    let op2 = doc2.operations.anonymous.as_ref().unwrap();
    let field2 = match &op2.selection_set.selections[0] {
        apollo_compiler::executable::Selection::Field(f) => f,
        _ => unreachable!(),
    };
    let field_def2 = match schema.types.get("Mutation").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => &o.fields["createUser"].node,
        _ => unreachable!(),
    };
    let arg_set2 =
        ArgumentSetFactory::from_field(&schema, field2, &JsonMap::new()).expect("arg set 2");

    let mut validator_registry = ValidatorRegistry::new();
    validator_registry.register("CreateUserValidator", Arc::new(CreateUserValidator));
    let mut engine2 = ValidationEngine::with_validators(validator_registry);
    engine2.register_async_rule(Arc::new(AsyncNoBannedWord));

    let err2 = engine2
        .validate_field(
            "Mutation",
            "createUser",
            &field_def2.directives,
            &arg_set2,
            Some(&schema),
        )
        .await
        .expect_err("validator should fail");

    let MeridiasBeaconError::Validation { errors: errors2, .. } = err2 else {
        panic!("expected Validation error");
    };
    assert!(
        errors2["username"]
            .iter()
            .any(|m| m.contains("reserved")),
        "expected LaravelRuleAdapter error, got {:?}",
        errors2["username"]
    );
    assert!(
        errors2["password"]
            .iter()
            .any(|m| m.contains("confirmation does not match")),
        "expected confirmed error, got {:?}",
        errors2["password"]
    );
    assert!(
        errors2.contains_key("bio"),
        "expected native laravel::validation::Rules error on bio, got {errors2:?}"
    );

    // 4. Test custom registered named AsyncValidationRule directly via RulesGatherer/ArgumentSetValidation
    let mut manual = ArgumentSetValidation::new();
    manual.add_argument(ArgumentValidation {
        path: "comment".to_owned(),
        rules: vec!["required".to_owned(), "no_banned".to_owned()],
        messages: BTreeMap::new(),
        attribute: None,
    });
    let mut args_map = JsonMap::new();
    args_map.insert("comment".to_owned(), json!("buy spam now"));
    let err3 = engine2
        .validate(&manual, &args_map)
        .await
        .expect_err("async rule should reject spam");
    let MeridiasBeaconError::Validation { errors: errors3, .. } = err3 else {
        panic!("expected Validation error");
    };
    assert!(errors3["comment"][0].contains("banned content"));
}

#[test]
fn rules_gatherer_catches_omitted_required_arguments() {
    let sdl = r#"
        type Mutation {
            subscribe(email: String @rules(apply: ["required", "email"])): Boolean!
        }
        type Query { ping: String! }
    "#;
    let schema = build_schema(sdl);
    let doc = parse_query(&schema, "mutation { subscribe }");
    let op = doc.operations.anonymous.as_ref().unwrap();
    let field = match &op.selection_set.selections[0] {
        apollo_compiler::executable::Selection::Field(f) => f,
        _ => unreachable!(),
    };
    let field_def = match schema.types.get("Mutation").unwrap() {
        apollo_compiler::schema::ExtendedType::Object(o) => &o.fields["subscribe"].node,
        _ => unreachable!(),
    };
    let arg_set =
        ArgumentSetFactory::from_field(&schema, field, &JsonMap::new()).expect("arg set");

    let gathered = RulesGatherer::gather(
        "Mutation",
        "subscribe",
        &field_def.directives,
        &arg_set,
        Some(&schema),
        None,
    )
    .expect("gather");
    assert_eq!(
        gathered.rules.get("email"),
        Some(&vec!["required".to_owned(), "email".to_owned()])
    );
}

#[cfg(feature = "database")]
mod database_validation_tests {
    use super::*;
    use laravel::db::DatabaseManager;

    fn sqlite_validation_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .with_providers(|providers| {
                providers.add(
                    MeridiasBeaconServiceProvider::new().schema_sdl("type Query { ping: String! }"),
                );
            })
            .create()
    }

    #[laravel::test(app = sqlite_validation_app)]
    async fn unique_and_exists_rules_validate_against_sqlite_database(app: Application) {
        let db = app.resolve::<DatabaseManager>().await;
        let conn = db.default_connection().expect("sqlite connection");

        conn.schema()
            .create("categories", |table| {
                table.id();
                table.string("name");
            })
            .await
            .expect("create categories");

        conn.schema()
            .create("users", |table| {
                table.id();
                table.string("email");
            })
            .await
            .expect("create users");

        laravel::db::table("categories")
            .insert(laravel::db::values! { name: "Rust" })
            .await
            .expect("seed category");

        laravel::db::table("users")
            .insert(laravel::db::values! { email: "taken@example.com" })
            .await
            .expect("seed user");

        let engine = ValidationEngine::new();

        // Duplicate email fails `unique:users,email`, nonexistent category fails `exists:categories,id`
        let mut plan = ArgumentSetValidation::new();
        plan.add_argument(ArgumentValidation {
            path: "email".to_owned(),
            rules: vec!["required".to_owned(), "unique:users,email".to_owned()],
            messages: BTreeMap::new(),
            attribute: None,
        });
        plan.add_argument(ArgumentValidation {
            path: "category_id".to_owned(),
            rules: vec!["required".to_owned(), "exists:categories,id".to_owned()],
            messages: BTreeMap::new(),
            attribute: None,
        });

        let mut bad_args = JsonMap::new();
        bad_args.insert("email".to_owned(), json!("taken@example.com"));
        bad_args.insert("category_id".to_owned(), json!(999));

        let err = engine
            .validate(&plan, &bad_args)
            .await
            .expect_err("should fail unique and exists");
        let MeridiasBeaconError::Validation { errors, .. } = err else {
            panic!("expected Validation error");
        };
        assert!(errors["email"][0].contains("already been taken"));
        assert!(errors["category_id"][0].contains("invalid"));

        // Valid new email + existing category_id = 1 passes
        let mut good_args = JsonMap::new();
        good_args.insert("email".to_owned(), json!("fresh@example.com"));
        good_args.insert("category_id".to_owned(), json!(1));
        engine
            .validate(&plan, &good_args)
            .await
            .expect("fresh email and existing category should pass");

        // `unique:users,email,1,id` ignores row id=1 so updating own email passes!
        let mut ignore_plan = ArgumentSetValidation::new();
        ignore_plan.add_argument(ArgumentValidation {
            path: "email".to_owned(),
            rules: vec!["unique:users,email,1,id".to_owned()],
            messages: BTreeMap::new(),
            attribute: None,
        });
        let mut self_args = JsonMap::new();
        self_args.insert("email".to_owned(), json!("taken@example.com"));
        engine
            .validate(&ignore_plan, &self_args)
            .await
            .expect("ignoring own id should pass unique check");
    }
}
