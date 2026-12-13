//! Fase 4 end-to-end integration tests for query security (`max_query_depth`,
//! `max_query_complexity` + `@complexity`, `disable_introspection`), `@throttle`
//! with `laravel::testing` mock clock, argument validation (`@rules`, `@rulesForArray`,
//! `@validate`, `@validator`, `ValidationErrorHandler`), and `SchemaValidator`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use meridias_beacon::ast::DocumentAST;
use meridias_beacon::config::{MeridiasBeaconConfig, SecurityConfig};
use meridias_beacon::directives::{ComplexityResolverDirective, Directive};
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::http::GraphQLService;
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::schema::SchemaValidator;
use meridias_beacon::testing::{GraphQLTestResponseExt, MakesGraphQLRequests};
use meridias_beacon::validation::{
    AsyncValidationRule, COMPLEXITY_DIRECTIVE_SDL, ProvidesCacheableValidationRules,
    ProvidesValidationRules, RateLimiterConfig, Validator,
};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

#[derive(Debug)]
struct MultiplierComplexity;

impl Directive for MultiplierComplexity {
    fn name(&self) -> &str {
        "complexity"
    }

    fn definition(&self) -> &str {
        COMPLEXITY_DIRECTIVE_SDL
    }
}

impl ComplexityResolverDirective for MultiplierComplexity {
    fn complexity(
        &self,
        child_complexity: usize,
        args: &BTreeMap<String, JsonValue>,
    ) -> meridias_beacon::Result<usize> {
        let first = args.get("first").and_then(JsonValue::as_u64).unwrap_or(5) as usize;
        Ok(1 + first * child_complexity.max(1))
    }
}

static SECURITY_RESOLVER_CALLS: AtomicUsize = AtomicUsize::new(0);

fn security_app() -> laravel::Application {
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
            heavy: String! @complexity(cost: 15)
            feed(first: Int): [Post!]! @complexity(resolver: "multiplier")
        }
    "#;

    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .security(SecurityConfig {
                        max_query_depth: 2,
                        max_query_complexity: 12,
                        disable_introspection: true,
                        ..Default::default()
                    })
                    .register_complexity_resolver("multiplier", MultiplierComplexity)
                    .register_resolver("Query.ping", |_args| async {
                        SECURITY_RESOLVER_CALLS.fetch_add(1, Ordering::SeqCst);
                        Ok(json!("pong"))
                    })
                    .register_resolver("Query.post", |_args| async {
                        SECURITY_RESOLVER_CALLS.fetch_add(1, Ordering::SeqCst);
                        Ok(json!({
                            "title": "Hello",
                            "author": {
                                "name": "Alice",
                                "posts": [{ "title": "Nested" }]
                            }
                        }))
                    })
                    .register_resolver("Query.heavy", |_args| async {
                        SECURITY_RESOLVER_CALLS.fetch_add(1, Ordering::SeqCst);
                        Ok(json!("done"))
                    })
                    .register_resolver("Query.feed", |args| async move {
                        SECURITY_RESOLVER_CALLS.fetch_add(1, Ordering::SeqCst);
                        let n = args.get("first").and_then(JsonValue::as_u64).unwrap_or(1);
                        let items: Vec<JsonValue> = (0..n)
                            .map(|i| {
                                json!({
                                    "title": format!("Item {i}"),
                                    "author": { "name": "Bob", "posts": [] }
                                })
                            })
                            .collect();
                        Ok(JsonValue::Array(items))
                    }),
            );
        })
        .create()
}

#[laravel::test(app = security_app)]
async fn security_rules_enforce_max_depth_complexity_and_disable_introspection(
    app: laravel::Application,
) {
    let service = app.resolve::<GraphQLService>().await;
    assert_eq!(
        service
            .validation_rules_provider()
            .expect("provider")
            .validation_rules()
            .len(),
        3
    );
    assert_eq!(
        service
            .cacheable_validation_rules_provider()
            .expect("cacheable provider")
            .cacheable_validation_rules()
            .len(),
        2
    );

    // 1. Depth 2 succeeds; depth 3 (via fragment spread) is blocked before resolver execution.
    let ok_depth = app
        .graphql("{ post { title author { name } } }")
        .await;
    ok_depth.assert_graphql_data_path("post.author.name", "Alice");

    let calls_before = SECURITY_RESOLVER_CALLS.load(Ordering::SeqCst);
    let deep_fragment = app
        .graphql(
            r#"
            query TooDeep {
                post { ...DeepFields }
            }
            fragment DeepFields on Post {
                author { posts { title } }
            }
            "#,
        )
        .await;
    deep_fragment.assert_graphql_error("Max query depth should be 2 but got 3.");
    assert_eq!(
        SECURITY_RESOLVER_CALLS.load(Ordering::SeqCst),
        calls_before,
        "resolver must not run when MaxQueryDepth fails"
    );

    // 2. Complexity: static @complexity(cost: 15) exceeds max 12; dynamic resolver uses $first.
    let heavy_resp = app.graphql("{ heavy }").await;
    heavy_resp.assert_graphql_error("Max query complexity should be 12 but got 15.");

    let feed_ok = app
        .graphql_with_variables(
            "query Feed($first: Int) { feed(first: $first) { title } }",
            json!({ "first": 3 }),
        )
        .await;
    feed_ok.assert_graphql_data_path("feed.0.title", "Item 0");

    let feed_too_complex = app
        .graphql_with_variables(
            "query Feed($first: Int) { feed(first: $first) { title } }",
            json!({ "first": 20 }),
        )
        .await;
    feed_too_complex.assert_graphql_error("Max query complexity should be 12 but got 21.");

    // 3. disable_introspection blocks __schema and __type, but allows __typename.
    let schema_intro = app
        .graphql("{ __schema { queryType { name } } }")
        .await;
    schema_intro.assert_graphql_error("GraphQL introspection is not allowed");

    let type_intro = app
        .graphql(r#"{ __type(name: "Post") { name } }"#)
        .await;
    type_intro.assert_graphql_error("GraphQL introspection is not allowed");

    let typename_ok = app.graphql("{ __typename ping }").await;
    typename_ok
        .assert_graphql_ok()
        .assert_graphql_data(json!({
            "__typename": "Query",
            "ping": "pong"
        }));
}

fn config_security_app() -> laravel::Application {
    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_config(|cfg, _| {
            cfg.section_mut::<MeridiasBeaconConfig>().security = SecurityConfig {
                max_query_depth: 1,
                max_query_complexity: 5,
                disable_introspection: true,
                ..Default::default()
            };
        })
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(
                        r#"
                        type Boxed { value: String! nested: Boxed }
                        type Query {
                            ping: String!
                            boxed: Boxed!
                        }
                        "#,
                    )
                    .register_resolver("Query.ping", |_args| async { Ok(json!("ok")) }),
            );
        })
        .create()
}

#[laravel::test(app = config_security_app)]
async fn config_security_settings_wire_into_graphql_service(app: laravel::Application) {
    let intro = app.graphql("{ __schema { queryType { name } } }").await;
    intro.assert_graphql_error("GraphQL introspection is not allowed");

    let too_deep = app
        .graphql("{ boxed { nested { value } } }")
        .await;
    too_deep.assert_graphql_error("Max query depth should be 1 but got 2.");

    let ping = app.graphql("{ ping }").await;
    ping.assert_graphql_data(json!({ "ping": "ok" }));
}

fn throttle_http_app() -> laravel::Application {
    let sdl = r#"
        type Query {
            status: String!
            planCheck(tier: String!): String! @throttle(name: "plan")
        }

        type Mutation {
            sendOtp(phone: String!): String! @throttle(maxAttempts: 2, decayMinutes: 1.0, prefix: "otp.")
        }
    "#;

    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .register_rate_limiter("plan", |ctx| {
                        let tier = ctx.args.get("tier").and_then(JsonValue::as_str);
                        if tier == Some("vip") {
                            None
                        } else {
                            Some(RateLimiterConfig::per_seconds(1, 30))
                        }
                    })
                    .register_resolver("Query.status", |_args| async { Ok(json!("up")) })
                    .register_resolver("Query.planCheck", |args| async move {
                        let tier = args.get("tier").and_then(JsonValue::as_str).unwrap_or("");
                        Ok(json!(format!("allowed:{tier}")))
                    })
                    .register_resolver("Mutation.sendOtp", |args| async move {
                        let phone = args.get("phone").and_then(JsonValue::as_str).unwrap_or("");
                        Ok(json!(format!("sent:{phone}")))
                    }),
            );
        })
        .create()
}

#[laravel::test(app = throttle_http_app)]
async fn throttle_enforces_inline_and_named_limiters_and_resets_after_time_travel(
    app: laravel::Application,
) {
    app.freeze_time();

    // 1. Inline @throttle(maxAttempts: 2, decayMinutes: 1.0, prefix: "otp.")
    let r1 = app
        .graphql(r#"mutation { sendOtp(phone: "+39001") }"#)
        .await;
    r1.assert_graphql_data(json!({ "sendOtp": "sent:+39001" }));

    let r2 = app
        .graphql(r#"mutation { sendOtp(phone: "+39001") }"#)
        .await;
    r2.assert_graphql_data(json!({ "sendOtp": "sent:+39001" }));

    let r3 = app
        .graphql(r#"mutation { sendOtp(phone: "+39001") }"#)
        .await;
    r3.assert_graphql_error_category("rateLimit")
        .assert_graphql_error("Rate limit for Mutation.sendOtp exceeded");
    let errs = r3.graphql_errors();
    let retry_after = errs[0]["extensions"]["retryAfter"]
        .as_u64()
        .expect("retryAfter extension present");
    assert!(retry_after >= 1);

    // Travel past the 1-minute decay window -> counter resets cleanly.
    app.travel(Duration::from_secs(61));
    let r4 = app
        .graphql(r#"mutation { sendOtp(phone: "+39001") }"#)
        .await;
    r4.assert_graphql_data(json!({ "sendOtp": "sent:+39001" }));

    // 2. Named @throttle(name: "plan") with argument-aware tier bypass.
    app.graphql(r#"{ planCheck(tier: "free") }"#)
        .await
        .assert_graphql_data(json!({ "planCheck": "allowed:free" }));

    let free_blocked = app.graphql(r#"{ planCheck(tier: "free") }"#).await;
    free_blocked.assert_graphql_error_category("rateLimit");

    for _ in 0..3 {
        app.graphql(r#"{ planCheck(tier: "vip") }"#)
            .await
            .assert_graphql_data(json!({ "planCheck": "allowed:vip" }));
    }

    app.travel(Duration::from_secs(31));
    app.graphql(r#"{ planCheck(tier: "free") }"#)
        .await
        .assert_graphql_data(json!({ "planCheck": "allowed:free" }));
}

#[derive(Debug)]
struct ReservedHandleRule;

#[async_trait]
impl AsyncValidationRule for ReservedHandleRule {
    fn name(&self) -> &str {
        "reserved_handle"
    }

    async fn validate(
        &self,
        _attribute: &str,
        value: &JsonValue,
        _all_args: &JsonMap<String, JsonValue>,
    ) -> meridias_beacon::Result<Option<String>> {
        if value.as_str() == Some("root") {
            return Ok(Some("The handle `root` is reserved.".to_owned()));
        }
        Ok(None)
    }
}

#[derive(Debug)]
struct SignupValidator;

impl Validator for SignupValidator {
    fn rules(&self, _args: &JsonMap<String, JsonValue>) -> BTreeMap<String, Vec<String>> {
        let mut map = BTreeMap::new();
        map.insert("email".to_owned(), vec!["required".to_owned(), "email".to_owned()]);
        map
    }
}

#[derive(Debug)]
struct ShippingAddressInputValidator;

impl Validator for ShippingAddressInputValidator {
    fn rules(&self, _args: &JsonMap<String, JsonValue>) -> BTreeMap<String, Vec<String>> {
        let mut map = BTreeMap::new();
        map.insert(
            "postal_code".to_owned(),
            vec!["required".to_owned(), "digits:5".to_owned()],
        );
        map
    }
}

fn validation_http_app() -> laravel::Application {
    let sdl = r#"
        input CredentialsInput @validate {
            username: String! @trim @rules(apply: ["min:3", "reserved_handle"])
            password: String! @rules(apply: ["min:8"])
            password_confirmation: String! @rules(apply: ["same:password"])
        }

        input ShippingAddressInput @validator {
            city: String!
            postal_code: String!
        }

        type Query {
            ok: Boolean!
        }

        type Mutation {
            register(
                email: String
                    @rules(
                        apply: ["required", "email"]
                        attribute: "contact email"
                        messages: [{ rule: "email", message: "The :attribute must be valid." }]
                    )
                tags: [String!]!
                    @rulesForArray(apply: ["min:2", "distinct"])
                    @rules(apply: ["min:3"])
                credentials: CredentialsInput!
                shipping: ShippingAddressInput
            ): String! @validator(class: "SignupValidator")
        }
    "#;

    laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_providers(|providers| {
            providers.add(
                MeridiasBeaconServiceProvider::new()
                    .schema_sdl(sdl)
                    .register_async_validation_rule(ReservedHandleRule)
                    .register_validator_instance("SignupValidator", SignupValidator)
                    .register_validator_instance(
                        "ShippingAddressInputValidator",
                        ShippingAddressInputValidator,
                    )
                    .register_resolver("Query.ok", |_args| async { Ok(json!(true)) })
                    .register_resolver("Mutation.register", |args| async move {
                        let email = args.get("email").and_then(JsonValue::as_str).unwrap_or("");
                        let username = args
                            .get("credentials")
                            .and_then(|c| c.get("username"))
                            .and_then(JsonValue::as_str)
                            .unwrap_or("");
                        Ok(json!(format!("{username}<{email}>")))
                    }),
            );
        })
        .create()
}

#[laravel::test(app = validation_http_app)]
async fn validation_directives_rules_rules_for_array_validate_and_validator_work_end_to_end_http(
    app: laravel::Application,
) {
    let query = r#"
        mutation Register(
            $email: String
            $tags: [String!]!
            $credentials: CredentialsInput!
            $shipping: ShippingAddressInput
        ) {
            register(
                email: $email
                tags: $tags
                credentials: $credentials
                shipping: $shipping
            )
        }
    "#;

    // 1. Invalid inputs across @rules (bad email), @rulesForArray (too few + duplicate),
    //    @rules element min:3, @trim + @rules + async reserved_handle, @validate same:password,
    //    and convention @validator on ShippingAddressInput.
    let invalid = app
        .graphql_with_variables(
            query,
            json!({
                "email": "not-an-email",
                "tags": ["go"],
                "credentials": {
                    "username": "  ab  ",
                    "password": "secret123",
                    "password_confirmation": "mismatch"
                },
                "shipping": {
                    "city": "Rome",
                    "postal_code": "123"
                }
            }),
        )
        .await;

    invalid
        .assert_graphql_error_category("validation")
        .assert_graphql_validation_error("email")
        .assert_graphql_validation_error("tags")
        .assert_graphql_validation_error("tags.0")
        .assert_graphql_validation_error("credentials.username")
        .assert_graphql_validation_error("credentials.password_confirmation")
        .assert_graphql_validation_error("shipping.postal_code");

    let validation_ext = &invalid.graphql_errors()[0]["extensions"]["validation"];
    assert_eq!(
        validation_ext["email"][0],
        json!("The contact email must be valid.")
    );

    // 2. Distinct check in @rulesForArray + async custom rule + omitted nullable @rules(required).
    let invalid_distinct = app
        .graphql_with_variables(
            query,
            json!({
                "tags": ["rust", "rust"],
                "credentials": {
                    "username": "root",
                    "password": "secret123",
                    "password_confirmation": "secret123"
                }
            }),
        )
        .await;
    invalid_distinct
        .assert_graphql_validation_error("email")
        .assert_graphql_validation_error("tags")
        .assert_graphql_validation_error("credentials.username");

    // 3. Valid input succeeds cleanly and preserves @trim inside nested input!
    let valid = app
        .graphql_with_variables(
            query,
            json!({
                "email": "alice@example.com",
                "tags": ["rust", "graphql"],
                "credentials": {
                    "username": "  alice  ",
                    "password": "secret123",
                    "password_confirmation": "secret123"
                },
                "shipping": {
                    "city": "Rome",
                    "postal_code": "00100"
                }
            }),
        )
        .await;
    valid.assert_graphql_data(json!({
        "register": "alice<alice@example.com>"
    }));
}

#[test]
fn schema_validator_validates_fase4_directives() {
    let valid_sdl = r#"
        input FilterInput @validate @validator(class: "FilterValidator") {
            tags: [String!]! @rulesForArray(apply: ["min:1"])
            email: String! @rules(apply: ["email"], attribute: "email")
        }

        type Query {
            search(input: FilterInput!): String!
                @complexity(cost: 3)
                @throttle(maxAttempts: 10, decayMinutes: 0.5)
                @validator
        }
    "#;
    let valid_doc = DocumentAST::from_sdl(valid_sdl).expect("valid AST");
    SchemaValidator::new()
        .validate(&valid_doc)
        .expect("valid Fase 4 schema");

    let invalid_cases = [
        ("negative complexity", "type Query { a: String! @complexity(cost: -1) }"),
        ("empty complexity resolver", r#"type Query { a: String! @complexity(resolver: "") }"#),
        ("mixed throttle", r#"type Query { a: String! @throttle(name: "api", maxAttempts: 5) }"#),
        ("zero throttle attempts", "type Query { a: String! @throttle(maxAttempts: 0) }"),
        ("empty throttle name", r#"type Query { a: String! @throttle(name: " ") }"#),
        ("empty rules apply", "type Query { a(x: String @rules(apply: [])): String! }"),
        (
            "rulesForArray on non-list",
            r#"type Query { a(x: String! @rulesForArray(apply: ["min:1"])): String! }"#,
        ),
        ("empty validator class", r#"type Query { a: String! @validator(class: "") }"#),
    ];

    for (label, sdl) in invalid_cases {
        let doc = DocumentAST::from_sdl(sdl).expect("syntax valid AST");
        let err = SchemaValidator::new()
            .validate(&doc)
            .expect_err(&format!("case `{label}` must fail SchemaValidator"));
        assert!(
            matches!(err, MeridiasBeaconError::Directive(_)),
            "case `{label}` expected Directive error, got {err:?}"
        );
    }
}
