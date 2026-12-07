//! Dedicated GraphQL error handlers for authentication and authorization errors:
//! [`AuthenticationErrorHandler`] and [`AuthorizationErrorHandler`].

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::MeridiasBeaconError;
use crate::execution::{ErrorHandler, GraphQLErrorItem, GraphQLLocation};

/// GraphQL [`ErrorHandler`] formatting [`MeridiasBeaconError::Authentication`] with
/// `extensions.category = "authentication"` (and optional `extensions.guards`).
///
/// Returns `None` for non-authentication errors so it composes cleanly inside
/// multi-handler error pipelines.
///
/// Mirrors `Nuwave\Lighthouse\Execution\AuthenticationErrorHandler`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthenticationErrorHandler {
    /// Optional guard names attached under `extensions.guards`.
    pub guards: Vec<String>,
}

impl AuthenticationErrorHandler {
    /// Creates an [`AuthenticationErrorHandler`] with no explicit guard metadata.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an [`AuthenticationErrorHandler`] attaching `guards` under `extensions.guards`.
    #[must_use]
    pub fn with_guards(guards: Vec<String>) -> Self {
        Self { guards }
    }
}

impl ErrorHandler for AuthenticationErrorHandler {
    fn handle(
        &self,
        error: &MeridiasBeaconError,
        path: Vec<JsonValue>,
        locations: Vec<GraphQLLocation>,
        _debug: bool,
    ) -> Option<GraphQLErrorItem> {
        let MeridiasBeaconError::Authentication(message) = error else {
            return None;
        };

        let mut extensions = JsonMap::new();
        extensions.insert(
            "category".to_owned(),
            JsonValue::String("authentication".to_owned()),
        );
        if !self.guards.is_empty() {
            extensions.insert(
                "guards".to_owned(),
                JsonValue::Array(
                    self.guards
                        .iter()
                        .cloned()
                        .map(JsonValue::String)
                        .collect(),
                ),
            );
        }

        Some(GraphQLErrorItem {
            message: message.clone(),
            locations,
            path,
            extensions,
        })
    }
}

/// GraphQL [`ErrorHandler`] formatting [`MeridiasBeaconError::Authorization`] with
/// `extensions.category = "authorization"` and preserving custom deny messages.
///
/// Returns `None` for non-authorization errors so it composes cleanly inside
/// multi-handler error pipelines.
///
/// Mirrors `Nuwave\Lighthouse\Execution\AuthorizationErrorHandler`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuthorizationErrorHandler;

impl AuthorizationErrorHandler {
    /// Creates a new [`AuthorizationErrorHandler`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl ErrorHandler for AuthorizationErrorHandler {
    fn handle(
        &self,
        error: &MeridiasBeaconError,
        path: Vec<JsonValue>,
        locations: Vec<GraphQLLocation>,
        _debug: bool,
    ) -> Option<GraphQLErrorItem> {
        let MeridiasBeaconError::Authorization(message) = error else {
            return None;
        };

        let mut extensions = JsonMap::new();
        extensions.insert(
            "category".to_owned(),
            JsonValue::String("authorization".to_owned()),
        );

        Some(GraphQLErrorItem {
            message: message.clone(),
            locations,
            path,
            extensions,
        })
    }
}
