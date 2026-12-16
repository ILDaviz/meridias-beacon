//! Testing helpers for `meridias-beacon`: GraphQL HTTP requests, response assertions,
//! inline test schemas, `@mock` resolver helpers, schema cache refreshing, and
//! [`RethrowingErrorHandler`].

pub mod assertions;
pub mod cache;
pub mod mocks;
pub mod prelude;
pub mod requests;
pub mod schema;
#[cfg(feature = "subscriptions")]
pub mod subscriptions;

use serde_json::Value as JsonValue;

use crate::error::{ClientSafe, MeridiasBeaconError};
use crate::execution::error_handler::{ErrorHandler, GraphQLErrorItem, GraphQLLocation, format_lighthouse_error};

pub use assertions::GraphQLTestResponseExt;
pub use cache::{RefreshesSchemaCache, SchemaCacheGuard};
pub use mocks::{
    MockCall, MockDirective, MockResolverFn, MockResolverService, MockableResolver, MocksResolvers,
};
pub use requests::{MakesGraphQLRequests, graphql_endpoint_uri};
pub use schema::{TestSchemaProvider, UsesTestSchema};
#[cfg(feature = "subscriptions")]
pub use subscriptions::{SubscriptionTestHelper, TestsSubscriptions};

/// Test [`ErrorHandler`] that rethrows (panics on) internal GraphQL errors instead of
/// swallowing them into a generic `"Internal server error"` response.
///
/// By default, client-safe errors (`error.is_client_safe() == true`) are formatted normally
/// while unexpected non-client-safe errors panic immediately so tests fail loudly with the
/// underlying error message. Use [`RethrowingErrorHandler::all`] to panic on all errors.
///
/// Mirrors `Nuwave\Lighthouse\Testing\RethrowingErrorHandler`.
#[derive(Debug, Clone, Copy, Default)]
pub struct RethrowingErrorHandler {
    rethrow_client_safe: bool,
}

impl RethrowingErrorHandler {
    /// Creates a [`RethrowingErrorHandler`] that rethrows non-client-safe internal errors.
    #[must_use]
    pub fn new() -> Self {
        Self {
            rethrow_client_safe: false,
        }
    }

    /// Creates a [`RethrowingErrorHandler`] that rethrows **all** GraphQL errors,
    /// including client-safe ones.
    #[must_use]
    pub fn all() -> Self {
        Self {
            rethrow_client_safe: true,
        }
    }
}

impl ErrorHandler for RethrowingErrorHandler {
    fn handle(
        &self,
        error: &MeridiasBeaconError,
        path: Vec<JsonValue>,
        locations: Vec<GraphQLLocation>,
        debug: bool,
    ) -> Option<GraphQLErrorItem> {
        if self.rethrow_client_safe || !error.is_client_safe() {
            panic!("RethrowingErrorHandler caught GraphQL error at {path:?}: {error}");
        }
        Some(format_lighthouse_error(error, path, locations, debug))
    }
}
