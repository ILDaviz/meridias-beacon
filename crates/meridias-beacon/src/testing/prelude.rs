//! The imports most GraphQL tests need.
//!
//! Re-exports [`meridias_beacon::prelude`](crate::prelude), the GraphQL testing
//! traits and helpers from [`meridias_beacon::testing`](crate::testing), and
//! `serde_json`'s [`json!`] macro:
//!
//! ```
//! use meridias_beacon::testing::prelude::*;
//!
//! let payload = json!({ "query": "{ ping }" });
//! assert_eq!(payload["query"], "{ ping }");
//! ```

pub use crate::prelude::*;
#[cfg(feature = "subscriptions")]
pub use crate::testing::{SubscriptionTestHelper, TestsSubscriptions};
pub use crate::testing::{
    GraphQLTestResponseExt, MakesGraphQLRequests, MockableResolver, MocksResolvers,
    RefreshesSchemaCache, RethrowingErrorHandler, SchemaCacheGuard, TestSchemaProvider,
    UsesTestSchema, graphql_endpoint_uri,
};
pub use serde_json::json;
