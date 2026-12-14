# Validation, Rate Limiting & Query Security

- [Declarative Validation (`@rules` & `@rulesForArray`)](#declarative-validation-rules--rulesforarray)
  - [Validating nested inputs (`@validate` & `WithReferenceRule`)](#validating-nested-inputs-validate--withreferencerule)
  - [Custom messages & attribute labels](#custom-messages--attribute-labels)
- [Validator Classes (`#[meridias_beacon::validator]` & `@validator`)](#validator-classes-meridias_beaconvalidator--validator)
  - [Async validation rules (`AsyncValidationRule` & `LaravelRuleAdapter`)](#async-validation-rules-asyncvalidationrule--laravelruleadapter)
- [Validation Error Format](#validation-error-format)
- [Rate Limiting (`@throttle`)](#rate-limiting-throttle)
- [Query Security (`@complexity`, Depth & Introspection)](#query-security-complexity-depth--introspection)

<a name="declarative-validation-rules--rulesforarray"></a>
## Declarative Validation (`@rules` & `@rulesForArray`)

Attach `@rules` to arguments or input fields to validate inputs using Laravel validation rules before resolvers or mutations run:

```graphql
input RegisterInput @validate {
    email: String! @rules(
        apply: ["required", "email"]
        messages: [{ rule: "email", message: "Please provide a valid :attribute." }]
        attribute: "email address"
    )
    password: String! @rules(apply: ["required", "min:8"])
    password_confirm: String! @rules(apply: ["same:password"])
    tags: [String!]!
        @rulesForArray(apply: ["min:1", "max:5", "distinct"])
        @rules(apply: ["alpha_num", "min:2"])
}

type Mutation {
    register(input: RegisterInput!): Boolean! @validate
}
```

- `@rules` validates scalar values and individual elements of a list (reporting indexed keys such as `input.tags.2`).
- `@rulesForArray` validates the list container itself (such as `min:1`, `max:5`, `distinct`).

<a name="validating-nested-inputs-validate--withreferencerule"></a>
### Validating nested inputs (`@validate` & `WithReferenceRule`)

Place `@validate` on nested input arguments or `INPUT_OBJECT` definitions so `RulesGatherer` traverses the argument tree recursively. Cross-field rules such as `same:password`, `confirmed`, `different:*`, and `required_with:*` are automatically qualified with their parent path via `WithReferenceRule` (for example `same:input.password`).

<a name="custom-messages--attribute-labels"></a>
### Custom messages & attribute labels

Both `@rules` and `@rulesForArray` support:
- `messages: [{ rule: "...", message: "..." }]` with `:attribute` placeholder interpolation
- `attribute: "friendly label"`

<a name="validator-classes-meridias_beaconvalidator--validator"></a>
## Validator Classes (`#[meridias_beacon::validator]` & `@validator`)

For complex or reusable validation logic, implement `meridias_beacon::validation::Validator` and annotate the struct with `#[meridias_beacon::validator]`:

```rust
use std::collections::BTreeMap;
use serde_json::Value as JsonValue;
use meridias_beacon::validation::Validator;

#[derive(Debug, Default)]
#[meridias_beacon::validator]
pub struct MutationRegisterAccountValidator;

impl Validator for MutationRegisterAccountValidator {
    fn rules(&self, _args: &serde_json::Map<String, JsonValue>) -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([
            ("handle".to_owned(), vec!["required".to_owned(), "min:3".to_owned()]),
            ("email".to_owned(), vec!["required".to_owned(), "email".to_owned()]),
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
}
```

Bind it in SDL either implicitly by naming convention (`<ParentType><PascalField>Validator`) or explicitly via `class:`:

```graphql
input UpdateProfileInput @validator(class: "CustomProfileInputValidator") {
    bio: String!
}

type Mutation {
    registerAccount(handle: String!, email: String!): String! @validator
    updateProfile(input: UpdateProfileInput!): String! @validate
}
```

<a name="async-validation-rules-asyncvalidationrule--laravelruleadapter"></a>
### Async validation rules (`AsyncValidationRule` & `LaravelRuleAdapter`)

Inside `Validator::async_rules()` (or globally via `MeridiasBeaconServiceProvider::register_async_validation_rule`), attach custom async rules—or adapt any `laravel::validation::ValidationRule` using `LaravelRuleAdapter::new("rule_name", MyRule)`.

<a name="validation-error-format"></a>
## Validation Error Format

`ValidationErrorHandler` formats validation failures as standard client-safe GraphQL errors with `extensions.category = "validation"` and `extensions.validation` mapping each field path to its list of messages:

```json
{
  "errors": [
    {
      "message": "Validation failed for the field [Mutation.register].",
      "extensions": {
        "category": "validation",
        "validation": {
          "input.email": ["Please provide a valid email address."]
        }
      }
    }
  ]
}
```

<a name="rate-limiting-throttle"></a>
## Rate Limiting (`@throttle`)

Protect fields from abuse with `@throttle`:

- **Inline window**: `@throttle(maxAttempts: 5, decayMinutes: 1.0, prefix: "auth")`
- **Named limiter**: `@throttle(name: "strict-export")` backed by `MeridiasBeaconServiceProvider::register_fixed_rate_limiter` or `register_rate_limiter`

```rust
let provider = MeridiasBeaconServiceProvider::new()
    .register_fixed_rate_limiter("strict-export", 10, 60);
```

When exceeded, `@throttle` returns a `RateLimitException` (`extensions.category = "rateLimit"`, with optional `extensions.retryAfter`, `maxAttempts`, and `remaining`).

<a name="query-security-complexity-depth--introspection"></a>
## Query Security (`@complexity`, Depth & Introspection)

Configure global query, batch, body, and upload limits via `SecurityConfig` (or `BEACON_SECURITY_*` environment variables, or `MeridiasBeaconConfig::production()`):

```rust
use meridias_beacon::config::SecurityConfig;

let provider = MeridiasBeaconServiceProvider::new().security(SecurityConfig {
    max_query_complexity: 250,
    max_query_depth: 10,
    disable_introspection: true,
    max_batch_size: 10,
    ..Default::default()
});
```

- **Query Depth (`MaxQueryDepthRule`)**: Rejects queries exceeding `max_query_depth` (fragments are traversed accurately; introspection fields are excluded).
- **Query Complexity (`MaxQueryComplexityRule` + `@complexity`)**: Assign static costs (`@complexity(cost: 15)`) or register dynamic `ComplexityResolverDirective` calculators (`@complexity(resolver: "listMultiplier")` via `MeridiasBeaconServiceProvider::register_complexity_resolver`).
- **Introspection (`DisableIntrospectionRule`)**: Blocks `__schema` and `__type` when `disable_introspection` is `true`.
- **Custom Query Validation Rules**: Register additional `QueryValidationRule` implementations via `MeridiasBeaconServiceProvider::register_validation_rule(...)`.
- **Batch, Body & Upload Caps**: `SecurityConfig` also bounds `max_batch_size`, `max_batch_complexity` (`effective_max_batch_complexity()`), `max_body_bytes`, `max_upload_file_bytes`, `max_upload_files`, and `max_upload_total_bytes`. See [Security, Threat Model & Hardening](security.md) for the full threat model.
