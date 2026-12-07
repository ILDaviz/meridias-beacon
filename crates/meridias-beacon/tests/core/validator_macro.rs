//! Fase 4 tests for `#[meridias_beacon::validator]` procedural macro:
//! `RegisteredValidator`, `inventory` auto-discovery, explicit provider registration,
//! `ValidationEngine`, and end-to-end GraphQL `@validator` execution.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use meridias_beacon::error::{ClientSafe, MeridiasBeaconError, Result};
use meridias_beacon::execution::{ExecutableSchema, execute_query};
use meridias_beacon::prelude::{MeridiasBeaconServiceProvider, RegisteredValidator, Validator};
use meridias_beacon::provider::ValidatorRegistration;
use meridias_beacon::resolver;
use meridias_beacon::validation::{AsyncValidationRule, ValidationEngine, ValidatorRegistry};
use meridias_beacon::validator;

// ---------------------------------------------------------------------------
// 1. #[meridias_beacon::validator] with default struct name + async rule
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct NotReservedHandleRule;

#[async_trait]
impl AsyncValidationRule for NotReservedHandleRule {
    fn name(&self) -> &str {
        "not_reserved_handle"
    }

    async fn validate(
        &self,
        attribute: &str,
        value: &JsonValue,
        _all_args: &JsonMap<String, JsonValue>,
    ) -> Result<Option<String>> {
        if value.as_str().is_some_and(|s| s.eq_ignore_ascii_case("admin")) {
            return Ok(Some(format!("The {attribute} cannot be reserved.")));
        }
        Ok(None)
    }
}

/// Default name matches `<ParentType><PascalField>Validator`: `MutationRegisterAccountValidator`.
#[derive(Debug)]
#[validator]
struct MutationRegisterAccountValidator;

impl Validator for MutationRegisterAccountValidator {
    fn rules(&self, _args: &JsonMap<String, JsonValue>) -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([
            (
                "handle".to_owned(),
                vec!["required".to_owned(), "min:3".to_owned()],
            ),
            (
                "email".to_owned(),
                vec!["required".to_owned(), "email".to_owned()],
            ),
        ])
    }

    fn messages(&self) -> BTreeMap<String, String> {
        BTreeMap::from([(
            "handle.min".to_owned(),
            "The :attribute must be at least 3 chars.".to_owned(),
        )])
    }

    fn attributes(&self) -> BTreeMap<String, String> {
        BTreeMap::from([("handle".to_owned(), "account handle".to_owned())])
    }

    fn async_rules(&self) -> BTreeMap<String, Vec<Arc<dyn AsyncValidationRule>>> {
        BTreeMap::from([(
            "handle".to_owned(),
            vec![Arc::new(NotReservedHandleRule) as Arc<dyn AsyncValidationRule>],
        )])
    }
}

// ---------------------------------------------------------------------------
// 2. #[meridias_beacon::validator(name = "...")] on a struct with Default
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
#[validator(name = "CustomProfileInputValidator")]
struct ProfileValidatorImpl {
    _marker: (),
}

impl Validator for ProfileValidatorImpl {
    fn rules(&self, _args: &JsonMap<String, JsonValue>) -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([("bio".to_owned(), vec!["required".to_owned(), "min:5".to_owned()])])
    }
}

#[resolver(name = "Mutation.registerAccount")]
async fn register_account(args: JsonValue) -> Result<String> {
    let handle = args
        .get("handle")
        .and_then(JsonValue::as_str)
        .unwrap_or("unknown");
    Ok(format!("registered:{handle}"))
}

#[resolver(name = "Mutation.updateProfile")]
async fn update_profile(args: JsonValue) -> Result<String> {
    let bio = args
        .get("input")
        .and_then(|v| v.get("bio"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    Ok(format!("updated:{bio}"))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn validator_macro_implements_registered_validator_and_inventory() {
    assert_eq!(
        MutationRegisterAccountValidator::validator_name(),
        "MutationRegisterAccountValidator"
    );
    assert!(MutationRegisterAccountValidator::validator_metadata().is_some());

    assert_eq!(
        ProfileValidatorImpl::validator_name(),
        "CustomProfileInputValidator"
    );
    assert!(ProfileValidatorImpl::validator_metadata().is_some());

    let discovered: Vec<&str> = inventory::iter::<ValidatorRegistration>
        .into_iter()
        .map(|v| v.name)
        .collect();
    assert!(discovered.contains(&"MutationRegisterAccountValidator"));
    assert!(discovered.contains(&"CustomProfileInputValidator"));

    let inv_registry = ValidatorRegistry::from_inventory();
    assert!(inv_registry.contains("MutationRegisterAccountValidator"));
    assert!(inv_registry.contains("CustomProfileInputValidator"));

    let explicit_registry = MeridiasBeaconServiceProvider::new()
        .auto_discovery(false)
        .register_validator::<MutationRegisterAccountValidator>()
        .register_validator::<ProfileValidatorImpl>()
        .build_registry();
    let explicit_validators = ValidatorRegistry::from_registry(&explicit_registry);
    assert!(explicit_validators.contains("MutationRegisterAccountValidator"));
    assert!(explicit_validators.contains("CustomProfileInputValidator"));
}

#[laravel::test]
async fn validator_macro_validates_end_to_end_in_graphql() {
    let sdl = r#"
        input UpdateProfileInput @validator(class: "CustomProfileInputValidator") {
            bio: String!
        }

        type Query {
            health: String!
        }

        type Mutation {
            registerAccount(handle: String!, email: String!): String! @validator
            updateProfile(input: UpdateProfileInput!): String! @validate
        }
    "#;

    let registry = MeridiasBeaconServiceProvider::new().build_registry();
    let schema = ExecutableSchema::from_sdl(sdl, &registry).expect("valid schema");

    // 1. Default `@validator` naming (`MutationRegisterAccountValidator`) rejects invalid input
    let bad_res = execute_query(
        &schema,
        r#"mutation { registerAccount(handle: "ab", email: "not-an-email") }"#,
        None,
        None,
        true,
    )
    .await;
    assert_eq!(bad_res.errors.len(), 1, "expected validation error: {:?}", bad_res.errors);
    let err = &bad_res.errors[0];
    assert_eq!(
        err.extensions.get("category").and_then(JsonValue::as_str),
        Some("validation")
    );
    let validation_ext = err
        .extensions
        .get("validation")
        .and_then(JsonValue::as_object)
        .expect("extensions.validation");
    assert_eq!(
        validation_ext
            .get("handle")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(JsonValue::as_str),
        Some("The account handle must be at least 3 chars.")
    );
    assert!(validation_ext.contains_key("email"));

    // 2. Async rule inside `#[validator]` rejects reserved handle
    let reserved_res = execute_query(
        &schema,
        r#"mutation { registerAccount(handle: "admin", email: "ok@example.com") }"#,
        None,
        None,
        true,
    )
    .await;
    assert_eq!(reserved_res.errors.len(), 1);

    // 3. Valid input passes and invokes resolver
    let ok_res = execute_query(
        &schema,
        r#"mutation { registerAccount(handle: "alice", email: "alice@example.com") }"#,
        None,
        None,
        true,
    )
    .await;
    assert!(ok_res.errors.is_empty(), "errors: {:?}", ok_res.errors);
    assert_eq!(ok_res.data, Some(json!({ "registerAccount": "registered:alice" })));

    // 4. `@validator(class: "CustomProfileInputValidator")` on INPUT_OBJECT with `@validate`
    let bad_input_res = execute_query(
        &schema,
        r#"mutation { updateProfile(input: { bio: "hi" }) }"#,
        None,
        None,
        true,
    )
    .await;
    assert_eq!(bad_input_res.errors.len(), 1);
    let ext = bad_input_res.errors[0]
        .extensions
        .get("validation")
        .and_then(JsonValue::as_object)
        .expect("input validation extensions");
    assert!(ext.contains_key("input.bio"), "expected input.bio key, got {ext:?}");

    let ok_input_res = execute_query(
        &schema,
        r#"mutation { updateProfile(input: { bio: "Rustacean" }) }"#,
        None,
        None,
        true,
    )
    .await;
    assert!(ok_input_res.errors.is_empty(), "errors: {:?}", ok_input_res.errors);
    assert_eq!(
        ok_input_res.data,
        Some(json!({ "updateProfile": "updated:Rustacean" }))
    );

    // 5. Direct ValidationEngine sanity check using ClientSafe error classification
    let engine = ValidationEngine::with_validators(ValidatorRegistry::from_inventory());
    assert!(matches!(
        MeridiasBeaconError::validation("Validation failed", BTreeMap::new()).get_category(),
        "validation"
    ));
    let _ = engine;
}
