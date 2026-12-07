//! GraphQL `ValidationErrorHandler` formatting validation failures into structured
//! `extensions.validation` + `extensions.category = "validation"` responses.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use laravel::validation::InvalidInput;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::MeridiasBeaconError;
use crate::execution::{ErrorHandler, GraphQLErrorItem, GraphQLLocation, format_lighthouse_error};

/// GraphQL [`ErrorHandler`] dedicated to [`MeridiasBeaconError::Validation`].
///
/// Formats validation errors into Lighthouse's standard GraphQL response structure:
/// ```json
/// {
///   "message": "Validation failed for the field [createUser].",
///   "extensions": {
///     "category": "validation",
///     "validation": {
///       "email": ["The email field must be a valid email address."]
///     }
///   }
/// }
/// ```
///
/// When used in a chained [`ErrorPool`](crate::execution::ErrorPool) pipeline (e.g.
/// `[ValidationErrorHandler::new(), ReportingErrorHandler::new()]`), non-validation errors
/// return `None` so subsequent handlers process them. Use [`ValidationErrorHandler::with_fallback`]
/// or [`ValidationErrorHandler::standalone`] when this handler is the sole handler.
#[derive(Clone, Default)]
pub struct ValidationErrorHandler {
    fallback: Option<Arc<dyn ErrorHandler>>,
    standalone: bool,
}

impl fmt::Debug for ValidationErrorHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidationErrorHandler")
            .field("has_fallback", &self.fallback.is_some())
            .field("standalone", &self.standalone)
            .finish()
    }
}

impl ValidationErrorHandler {
    /// Creates a pipeline [`ValidationErrorHandler`] that handles [`MeridiasBeaconError::Validation`]
    /// and passes other errors to subsequent handlers (`None`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a standalone [`ValidationErrorHandler`] that formats non-validation errors
    /// via [`format_lighthouse_error`] when no subsequent handler is registered.
    #[must_use]
    pub fn standalone() -> Self {
        Self {
            fallback: None,
            standalone: true,
        }
    }

    /// Creates a [`ValidationErrorHandler`] delegating non-validation errors to `fallback`.
    #[must_use]
    pub fn with_fallback(fallback: Arc<dyn ErrorHandler>) -> Self {
        Self {
            fallback: Some(fallback),
            standalone: false,
        }
    }

    /// Converts a `laravel::validation::InvalidInput` into a [`MeridiasBeaconError::Validation`].
    #[must_use]
    pub fn from_invalid_input(
        field_label: Option<&str>,
        invalid: &InvalidInput,
    ) -> MeridiasBeaconError {
        let mut errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (field, messages) in invalid.errors() {
            errors.insert(field.clone(), messages.clone());
        }

        let message = match field_label {
            Some(label) => format!("Validation failed for the field [{label}]."),
            None => "Validation failed.".to_owned(),
        };

        MeridiasBeaconError::validation(message, errors)
    }
}

impl ErrorHandler for ValidationErrorHandler {
    fn handle(
        &self,
        error: &MeridiasBeaconError,
        path: Vec<JsonValue>,
        locations: Vec<GraphQLLocation>,
        debug: bool,
    ) -> Option<GraphQLErrorItem> {
        match error {
            MeridiasBeaconError::Validation { message, errors } => {
                let mut extensions = JsonMap::new();
                extensions.insert(
                    "category".to_owned(),
                    JsonValue::String("validation".to_owned()),
                );
                let validation_value = serde_json::to_value(errors)
                    .unwrap_or_else(|_| JsonValue::Object(JsonMap::new()));
                extensions.insert("validation".to_owned(), validation_value);

                Some(GraphQLErrorItem {
                    message: message.clone(),
                    locations,
                    path,
                    extensions,
                })
            }
            other => {
                if let Some(fallback) = &self.fallback {
                    fallback.handle(other, path, locations, debug)
                } else if self.standalone {
                    Some(format_lighthouse_error(other, path, locations, debug))
                } else {
                    None
                }
            }
        }
    }
}
