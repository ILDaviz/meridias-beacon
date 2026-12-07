//! Query security rules, rate limiting (`@throttle`), and Laravel-backed GraphQL
//! argument validation (`@rules`, `@rulesForArray`, `@validate`, `@validator`).

pub mod engine;
pub mod error_handler;
pub mod gatherer;
pub mod query_rules;
pub mod throttle;
pub mod validator;

pub use engine::ValidationEngine;
pub use error_handler::ValidationErrorHandler;
pub use gatherer::{
    ArgumentSetValidation, ArgumentValidation, RULES_DIRECTIVE_SDL, RULES_FOR_ARRAY_DIRECTIVE_SDL,
    RulesDirective, RulesForArrayDirective, RulesGatherer, VALIDATE_DIRECTIVE_SDL,
    VALIDATOR_DIRECTIVE_SDL, ValidateDirective, ValidatorDirective, WithReferenceRule,
};
pub use query_rules::{
    COMPLEXITY_DIRECTIVE_SDL, CacheableValidationRulesProvider, ComplexityDirective,
    DisableIntrospectionRule, MaxQueryComplexityRule, MaxQueryDepthRule,
    ProvidesCacheableValidationRules, ProvidesValidationRules, QueryValidationContext,
    QueryValidationRule, ValidationRulesProvider,
};
pub use throttle::{
    RateLimitException, RateLimiterConfig, RateLimiterFn, RateLimiterRegistry,
    THROTTLE_DIRECTIVE_SDL, ThrottleContext, ThrottleDecision, ThrottleDirective,
};
pub use validator::{
    AsyncValidationRule, LaravelRuleAdapter, RegisteredValidator, Validator, ValidatorRegistry,
    box_validator, unbox_validator,
};
