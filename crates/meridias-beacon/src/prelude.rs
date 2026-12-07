//! The traits and types most `meridias_beacon` code needs.
//!
//! Kept intentionally small — it covers everyday GraphQL service configuration,
//! schema/resolver contracts, built-in scalars, validation/policy traits, and
//! attribute macros, while leaving registries, AST internals, and directive
//! SDL constants in their own modules so every other module's name stays
//! visible at the top of the file.
//!
//! Like `laravel::prelude`, `Result` and [`MeridiasBeaconError`](crate::error::MeridiasBeaconError)
//! are intentionally omitted so `use meridias_beacon::prelude::*;` does not shadow
//! `std::result::Result`. Import them from [`meridias_beacon::error`](crate::error)
//! (or the crate root) when writing handlers returning MeridiasBeacon errors.
//!
//! For test suites, prefer [`meridias_beacon::testing::prelude`](crate::testing::prelude).
//!
//! ```
//! use meridias_beacon::prelude::*;
//!
//! fn check_non_shadowed_result() -> Result<&'static str, std::convert::Infallible> {
//!     Ok("ready")
//! }
//! assert_eq!(check_non_shadowed_result().unwrap(), "ready");
//! ```

pub use crate::auth::{AuthGuard, AuthenticatedUser, GraphQLPolicy};
pub use crate::config::MeridiasBeaconConfig;
pub use crate::directives::{
    Directive, FieldMiddleware, FieldResolver, FieldValue, NextField, NextType, TypeMiddleware,
    TypeResolver, TypeValue,
};
pub use crate::error::ClientSafe;
pub use crate::execution::{GraphQLContext, GraphQLObject, ResolveInfo, Resolved, ResolvedValue};
#[cfg(feature = "database")]
pub use crate::orm::GraphQLModel;
pub use crate::provider::{
    MeridiasBeaconServiceProvider, RegisteredDirective, RegisteredModel, RegisteredPolicy,
    RegisteredScalar,
};
pub use crate::scalars::{
    Date, DateTime, DateTimeTz, DateTimeUtc, GraphQLEnum, GraphQLScalar, Upload, UploadedFile,
};
#[cfg(feature = "subscriptions")]
pub use crate::subscriptions::{GraphQLSubscription, RegisteredSubscription};
pub use crate::validation::{
    AsyncValidationRule, QueryValidationRule, RegisteredValidator, Validator,
};
pub use meridias_beacon_macros::{
    directive, enum_type, include_schema, model, policy, resolver, scalar, scope, scopes,
    subscription, validator,
};
