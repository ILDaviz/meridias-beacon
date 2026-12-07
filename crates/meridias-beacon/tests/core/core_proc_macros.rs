//! Fase 3 end-to-end tests for procedural macros:
//! `#[meridias_beacon::scalar]`, `#[meridias_beacon::enum_type]`, `#[meridias_beacon::resolver]`,
//! and `#[meridias_beacon::directive]`.

use std::sync::Arc;

use apollo_compiler::ast;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

use meridias_beacon::directives::{Directive, FieldMiddleware, FieldValue, NextField};
use meridias_beacon::error::{MeridiasBeaconError, Result};
use meridias_beacon::execution::{ExecutableSchema, GraphQLContext, ResolvedValue, execute_query};
use meridias_beacon::prelude::{
    GraphQLEnum, GraphQLScalar, MeridiasBeaconServiceProvider, RegisteredDirective, RegisteredScalar,
};
use meridias_beacon::provider::{DirectiveRegistration, ResolverRegistration, ScalarRegistration};
use meridias_beacon::scalars::{EnumRegistration, EnumRegistry, ScalarRegistry};
use meridias_beacon::schema::DirectiveLocator;
use meridias_beacon::{directive, enum_type, resolver, scalar};

// ---------------------------------------------------------------------------
// 1. #[meridias_beacon::scalar]
// ---------------------------------------------------------------------------

#[derive(Debug)]
#[scalar]
struct Email;

impl GraphQLScalar for Email {
    fn name(&self) -> &str {
        "Email"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        match value.into_scalar_json() {
            JsonValue::String(s) if s.contains('@') => Ok(JsonValue::String(s)),
            JsonValue::Null => Ok(JsonValue::Null),
            other => Err(MeridiasBeaconError::Execution(format!(
                "Invalid Email output: {other}"
            ))),
        }
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        let Some(raw) = value.as_str() else {
            return Err(MeridiasBeaconError::Execution(
                "Email scalar expects a string".to_owned(),
            ));
        };
        let normalized = raw.trim().to_lowercase();
        if !normalized.contains('@') {
            return Err(MeridiasBeaconError::Execution(format!(
                "Invalid Email `{raw}`"
            )));
        }
        Ok(JsonValue::String(normalized))
    }
}

#[derive(Debug, Default)]
#[scalar(name = "PositiveInt")]
struct PositiveIntScalar {
    _marker: (),
}

impl GraphQLScalar for PositiveIntScalar {
    fn name(&self) -> &str {
        "PositiveInt"
    }

    fn serialize(&self, value: &ResolvedValue) -> Result<JsonValue> {
        match value.into_scalar_json() {
            JsonValue::Number(n) if n.as_i64().is_some_and(|v| v > 0) => Ok(JsonValue::Number(n)),
            other => Err(MeridiasBeaconError::Execution(format!(
                "Invalid PositiveInt output: {other}"
            ))),
        }
    }

    fn parse_value(&self, value: &JsonValue) -> Result<JsonValue> {
        let Some(n) = value.as_i64() else {
            return Err(MeridiasBeaconError::Execution(
                "PositiveInt expects an integer".to_owned(),
            ));
        };
        if n <= 0 {
            return Err(MeridiasBeaconError::Execution(format!(
                "PositiveInt must be > 0, got {n}"
            )));
        }
        Ok(json!(n))
    }
}

// ---------------------------------------------------------------------------
// 2. #[meridias_beacon::enum_type]
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[enum_type]
enum Role {
    #[graphql(name = "ADMIN", value = "admin_role")]
    Admin,
    #[graphql(name = "MEMBER", value = "member_role")]
    Member,
    Guest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[enum_type(name = "Priority")]
enum TaskPriority {
    #[graphql(name = "LOW", value = 1)]
    Low,
    #[graphql(name = "HIGH", value = 10)]
    High,
}

// ---------------------------------------------------------------------------
// 3. #[meridias_beacon::resolver]
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct EchoArgs {
    email: String,
    count: i64,
}

#[derive(Debug, Serialize)]
struct EchoPayload {
    email: String,
    count: i64,
}

#[resolver]
async fn ping_macro() -> Result<String> {
    Ok("pong_macro".to_owned())
}

#[resolver(name = "Query.echo_macro")]
async fn echo_macro_impl(args: EchoArgs) -> Result<EchoPayload> {
    Ok(EchoPayload {
        email: args.email,
        count: args.count,
    })
}

#[derive(Debug, Deserialize)]
struct RoleArgs {
    role: String,
}

#[resolver]
async fn normalize_role(
    _root: &JsonValue,
    args: RoleArgs,
    _ctx: &dyn GraphQLContext,
) -> Result<String> {
    assert_eq!(args.role, "admin_role");
    Ok(args.role)
}

#[resolver(name = "Query.direct_ctx_test")]
async fn direct_ctx_test(
    _root: &ResolvedValue,
    args: &JsonValue,
    _ctx: Arc<dyn GraphQLContext>,
) -> String {
    args.get("tag")
        .and_then(JsonValue::as_str)
        .unwrap_or("none")
        .to_owned()
}

// ---------------------------------------------------------------------------
// 4. #[meridias_beacon::directive]
// ---------------------------------------------------------------------------

#[derive(Debug)]
#[directive]
struct UpperCaseDirective;

impl Directive for UpperCaseDirective {
    fn name(&self) -> &str {
        "upperCase"
    }

    fn definition(&self) -> &str {
        "directive @upperCase on FIELD_DEFINITION"
    }
}

#[async_trait]
impl FieldMiddleware for UpperCaseDirective {
    async fn handle_field(
        &self,
        field: FieldValue,
        next: NextField<'_>,
    ) -> Result<ResolvedValue> {
        let val = next.run(field).await?;
        Ok(match val {
            ResolvedValue::Scalar(JsonValue::String(s)) => {
                ResolvedValue::Scalar(JsonValue::String(s.to_uppercase()))
            }
            other => other,
        })
    }
}

#[derive(Debug, Default)]
#[directive(name = "exclaim")]
struct ExclaimDirective {
    _marker: (),
}

impl Directive for ExclaimDirective {
    fn name(&self) -> &str {
        "exclaim"
    }

    fn definition(&self) -> &str {
        "directive @exclaim on FIELD_DEFINITION"
    }
}

#[async_trait]
impl FieldMiddleware for ExclaimDirective {
    async fn handle_field(
        &self,
        field: FieldValue,
        next: NextField<'_>,
    ) -> Result<ResolvedValue> {
        let val = next.run(field).await?;
        Ok(match val {
            ResolvedValue::Scalar(JsonValue::String(s)) => {
                ResolvedValue::Scalar(JsonValue::String(format!("{s}!")))
            }
            other => other,
        })
    }
}

#[derive(Debug)]
#[directive]
struct HTTPPrefixDirective;

impl Directive for HTTPPrefixDirective {
    fn name(&self) -> &str {
        "httpPrefix"
    }

    fn definition(&self) -> &str {
        "directive @httpPrefix on FIELD_DEFINITION"
    }
}

#[derive(Debug)]
#[directive]
struct MarkerOnlyDirective;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn scalar_macro_registers_trait_and_inventory() {
    assert_eq!(Email::scalar_name(), "Email");
    assert!(Email::scalar_metadata().is_some());
    assert_eq!(PositiveIntScalar::scalar_name(), "PositiveInt");
    assert!(PositiveIntScalar::scalar_metadata().is_some());

    let names: Vec<&str> = inventory::iter::<ScalarRegistration>
        .into_iter()
        .map(|s| s.name)
        .collect();
    assert!(names.contains(&"Email"));
    assert!(names.contains(&"PositiveInt"));

    let scalars = ScalarRegistry::from_inventory();
    let email = scalars.get("Email").expect("Email discovered");
    assert_eq!(
        email.parse_value(&json!("  Alice@Example.COM ")).unwrap(),
        json!("alice@example.com")
    );
    assert!(email.parse_value(&json!("not-an-email")).is_err());

    let pos = scalars
        .get("PositiveInt")
        .expect("PositiveInt discovered");
    assert_eq!(
        pos.parse_literal(&ast::Value::Int(42.into())).unwrap(),
        json!(42)
    );
    assert!(pos.parse_value(&json!(0)).is_err());
}

#[test]
fn enum_type_macro_maps_variants_and_submits_inventory() {
    assert_ne!(Role::Admin, Role::Member);
    assert_ne!(Role::Member, Role::Guest);
    assert_ne!(TaskPriority::Low, TaskPriority::High);

    assert_eq!(Role::Admin.name(), "Role");
    assert_eq!(Role::Admin.variants().len(), 3);
    assert_eq!(
        Role::Admin.resolve_graphql_name("ADMIN"),
        Some(json!("admin_role"))
    );
    assert_eq!(
        Role::Admin.resolve_graphql_name("Guest"),
        Some(json!("Guest"))
    );
    assert_eq!(Role::Admin.to_graphql_name(&json!("member_role")), Some("MEMBER"));

    assert_eq!(TaskPriority::High.name(), "Priority");
    assert_eq!(
        TaskPriority::High.resolve_graphql_name("HIGH"),
        Some(json!(10))
    );
    assert_eq!(TaskPriority::High.to_graphql_name(&json!(1)), Some("LOW"));

    let discovered_names: Vec<&str> = inventory::iter::<EnumRegistration>
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert!(discovered_names.contains(&"Role"));
    assert!(discovered_names.contains(&"Priority"));

    let enums = EnumRegistry::from_inventory();
    assert_eq!(
        enums
            .get("Role")
            .unwrap()
            .resolve_graphql_name("MEMBER"),
        Some(json!("member_role"))
    );
    assert_eq!(
        enums
            .get("Priority")
            .unwrap()
            .to_graphql_name(&json!(10)),
        Some("HIGH")
    );
}

#[test]
fn directive_macro_derives_names_and_boxes_middleware_metadata() {
    assert_eq!(UpperCaseDirective::directive_name(), "upperCase");
    assert!(UpperCaseDirective::directive_metadata().is_some());

    assert_eq!(ExclaimDirective::directive_name(), "exclaim");
    assert!(ExclaimDirective::directive_metadata().is_some());

    assert_eq!(HTTPPrefixDirective::directive_name(), "httpPrefix");
    assert!(HTTPPrefixDirective::directive_metadata().is_none());

    assert_eq!(MarkerOnlyDirective::directive_name(), "markerOnly");
    assert!(MarkerOnlyDirective::directive_metadata().is_none());

    let names: Vec<&str> = inventory::iter::<DirectiveRegistration>
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert!(names.contains(&"upperCase"));
    assert!(names.contains(&"exclaim"));
    assert!(names.contains(&"httpPrefix"));
    assert!(names.contains(&"markerOnly"));

    let locator = DirectiveLocator::from_inventory();
    assert!(locator.contains("upperCase"));
    assert!(locator.contains("exclaim"));
    assert!(locator.contains("httpPrefix"));
    assert!(locator.contains("markerOnly"));
}

#[laravel::test]
async fn resolver_registration_inventory_and_end_to_end_graphql_execution() {
    let resolver_names: Vec<&str> = inventory::iter::<ResolverRegistration>
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert!(resolver_names.contains(&"ping_macro"));
    assert!(resolver_names.contains(&"Query.echo_macro"));
    assert!(resolver_names.contains(&"normalize_role"));
    assert!(resolver_names.contains(&"Query.direct_ctx_test"));

    let sdl = r#"
        scalar Email
        scalar PositiveInt

        enum Role {
            ADMIN
            MEMBER
            Guest
        }

        directive @upperCase on FIELD_DEFINITION
        directive @exclaim on FIELD_DEFINITION

        type EchoPayload {
            email: Email!
            count: PositiveInt!
        }

        type Query {
            ping: String! @field(resolver: "ping_macro") @upperCase @exclaim
            echo_macro(email: Email!, count: PositiveInt!): EchoPayload!
            role_roundtrip(role: Role!): Role! @field(resolver: "normalize_role")
            direct_ctx_test(tag: String): String! @upperCase
        }
    "#;

    let registry = MeridiasBeaconServiceProvider::new().build_registry();
    let schema = ExecutableSchema::from_sdl(sdl, &registry).expect("valid schema");

    // 1. Custom directive middleware + @field(resolver: "ping_macro")
    let ping_res = execute_query(&schema, "{ ping }", None, None, true).await;
    assert!(ping_res.errors.is_empty(), "errors: {:?}", ping_res.errors);
    assert_eq!(ping_res.data, Some(json!({ "ping": "PONG_MACRO!" })));

    // 2. Custom scalars + named resolver "Query.echo_macro" + typed struct args
    let echo_res = execute_query(
        &schema,
        r#"{ echo_macro(email: "  USER@Example.ORG ", count: 7) { email count } }"#,
        None,
        None,
        true,
    )
    .await;
    assert!(echo_res.errors.is_empty(), "errors: {:?}", echo_res.errors);
    assert_eq!(
        echo_res.data,
        Some(json!({
            "echo_macro": {
                "email": "user@example.org",
                "count": 7
            }
        }))
    );

    // 3. Invalid custom scalar input is rejected cleanly
    let bad_scalar_res = execute_query(
        &schema,
        r#"{ echo_macro(email: "invalid", count: 7) { email count } }"#,
        None,
        None,
        true,
    )
    .await;
    assert!(!bad_scalar_res.errors.is_empty());

    // 4. #[meridias_beacon::enum_type] roundtrip + 3-arg (root, args, ctx) resolver
    let role_res = execute_query(
        &schema,
        "{ role_roundtrip(role: ADMIN) }",
        None,
        None,
        true,
    )
    .await;
    assert!(role_res.errors.is_empty(), "errors: {:?}", role_res.errors);
    assert_eq!(role_res.data, Some(json!({ "role_roundtrip": "ADMIN" })));

    // 5. Direct return type + Arc<dyn GraphQLContext> + &ResolvedValue + &JsonValue
    let direct_res = execute_query(
        &schema,
        r#"{ direct_ctx_test(tag: "hello") }"#,
        None,
        None,
        true,
    )
    .await;
    assert!(direct_res.errors.is_empty(), "errors: {:?}", direct_res.errors);
    assert_eq!(direct_res.data, Some(json!({ "direct_ctx_test": "HELLO" })));

    // 6. Explicit provider registration with auto_discovery(false)
    let explicit_registry = MeridiasBeaconServiceProvider::new()
        .auto_discovery(false)
        .register_scalar::<Email>()
        .register_scalar::<PositiveIntScalar>()
        .register_enum(Role::Admin)
        .register_directive::<UpperCaseDirective>()
        .register_directive::<ExclaimDirective>()
        .register_resolver("ping_macro", |_| async { Ok(json!("explicit_pong")) })
        .build_registry();
    let explicit_schema = ExecutableSchema::from_sdl(sdl, &explicit_registry).expect("explicit");
    let explicit_res = execute_query(&explicit_schema, "{ ping }", None, None, true).await;
    assert!(explicit_res.errors.is_empty(), "errors: {:?}", explicit_res.errors);
    assert_eq!(explicit_res.data, Some(json!({ "ping": "EXPLICIT_PONG!" })));
}
