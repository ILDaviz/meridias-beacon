//! Error hierarchy and client-safe GraphQL error traits for `meridias-beacon`.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use thiserror::Error;

/// Convenience result alias using [`MeridiasBeaconError`].
pub type Result<T, E = MeridiasBeaconError> = std::result::Result<T, E>;

/// Trait implemented by errors that can classify whether their message and
/// metadata may be exposed to GraphQL clients.
///
/// Mirrors `Nuwave\Lighthouse\Exceptions\ClientSafe` / `GraphQL\Error\ClientAware`.
///
/// ```
/// use meridias_beacon::{ClientSafe, MeridiasBeaconError};
///
/// let auth_err = MeridiasBeaconError::authentication("Unauthenticated.");
/// assert!(auth_err.is_client_safe());
/// assert_eq!(auth_err.get_category(), "authentication");
///
/// let internal_err = MeridiasBeaconError::internal("database connection refused");
/// assert!(!internal_err.is_client_safe());
/// assert_eq!(internal_err.get_category(), "internal");
/// ```
pub trait ClientSafe {
    /// Returns `true` when the error message is safe to expose to GraphQL clients.
    ///
    /// When `false`, production error formatters should redact the underlying message
    /// into a generic internal server error unless debug mode is enabled.
    fn is_client_safe(&self) -> bool;

    /// Returns the error category exposed under `extensions.category`.
    fn get_category(&self) -> &str;

    /// Returns optional structured metadata to merge into GraphQL `extensions`.
    fn extensions(&self) -> Option<Map<String, Value>> {
        None
    }
}

/// Unified error type for `meridias-beacon`, mapping all 9 core PHP Lighthouse
/// exception types alongside Rust-native I/O, serialization, and execution errors.
#[derive(Debug, Error)]
pub enum MeridiasBeaconError {
    /// Invalid schema or type definition (PHP: `DefinitionException`).
    #[error("Definition error: {0}")]
    Definition(String),

    /// Invalid or misconfigured SDL directive (PHP: `DirectiveException`).
    #[error("Directive error: {0}")]
    Directive(String),

    /// Internal server or infrastructure failure (redacted when `debug == false`).
    #[error("Internal error: {0}")]
    Internal(String),

    /// Syntax error while parsing GraphQL SDL (PHP: `SchemaSyntaxError`).
    #[error("Schema syntax error{}: {message}", format_location(*.line, *.column))]
    SchemaSyntax {
        /// Human-readable parser error message.
        message: String,
        /// Optional 1-based line number in the schema source.
        line: Option<usize>,
        /// Optional 1-based column number in the schema source.
        column: Option<usize>,
    },

    /// Request is unauthenticated (PHP: `AuthenticationException`).
    #[error("{0}")]
    Authentication(String),

    /// Authenticated user is not authorized for the requested action (PHP: `AuthorizationException`).
    #[error("{0}")]
    Authorization(String),

    /// Input validation failed (PHP: `ValidationException`).
    #[error("{message}")]
    Validation {
        /// Summary validation error message.
        message: String,
        /// Field-keyed validation error messages.
        errors: BTreeMap<String, Vec<String>>,
    },

    /// Rate limit exceeded (PHP: `RateLimitException`).
    #[error("{message}")]
    RateLimit {
        /// Rate limit message shown to the client.
        message: String,
        /// Optional retry-after duration in seconds.
        retry_after_seconds: Option<u64>,
    },

    /// Requested model record was not found (PHP: `ClientSafeModelNotFoundException`).
    #[error("{message}")]
    ClientSafeModelNotFound {
        /// Name of the missing model type.
        model: String,
        /// Client-safe not-found message.
        message: String,
    },

    /// Configured driver name is unsupported or invalid (PHP: `InvalidDriverException`).
    #[error("Invalid driver: {0}")]
    InvalidDriver(String),

    /// GraphQL query syntax, validation, or execution error.
    #[error("{0}")]
    Execution(String),

    /// Underlying I/O failure (e.g. reading schema files).
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

fn format_location(line: Option<usize>, column: Option<usize>) -> String {
    match (line, column) {
        (Some(l), Some(c)) => format!(" at {l}:{c}"),
        (Some(l), None) => format!(" at line {l}"),
        _ => String::new(),
    }
}

impl MeridiasBeaconError {
    /// Creates a [`MeridiasBeaconError::Definition`].
    #[must_use]
    pub fn definition(message: impl Into<String>) -> Self {
        Self::Definition(message.into())
    }

    /// Creates a [`MeridiasBeaconError::Directive`].
    #[must_use]
    pub fn directive(message: impl Into<String>) -> Self {
        Self::Directive(message.into())
    }

    /// Creates a [`MeridiasBeaconError::Internal`] error that is redacted in non-debug mode.
    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    /// Creates a [`MeridiasBeaconError::SchemaSyntax`].
    #[must_use]
    pub fn schema_syntax(
        message: impl Into<String>,
        line: Option<usize>,
        column: Option<usize>,
    ) -> Self {
        Self::SchemaSyntax {
            message: message.into(),
            line,
            column,
        }
    }

    /// Creates a [`MeridiasBeaconError::Authentication`].
    #[must_use]
    pub fn authentication(message: impl Into<String>) -> Self {
        Self::Authentication(message.into())
    }

    /// Creates a [`MeridiasBeaconError::Authorization`].
    #[must_use]
    pub fn authorization(message: impl Into<String>) -> Self {
        Self::Authorization(message.into())
    }

    /// Creates a [`MeridiasBeaconError::Validation`].
    #[must_use]
    pub fn validation(
        message: impl Into<String>,
        errors: BTreeMap<String, Vec<String>>,
    ) -> Self {
        Self::Validation {
            message: message.into(),
            errors,
        }
    }

    /// Creates a [`MeridiasBeaconError::RateLimit`].
    #[must_use]
    pub fn rate_limit(message: impl Into<String>, retry_after_seconds: Option<u64>) -> Self {
        Self::RateLimit {
            message: message.into(),
            retry_after_seconds,
        }
    }

    /// Creates a [`MeridiasBeaconError::ClientSafeModelNotFound`].
    #[must_use]
    pub fn model_not_found(model: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ClientSafeModelNotFound {
            model: model.into(),
            message: message.into(),
        }
    }

    /// Creates a [`MeridiasBeaconError::InvalidDriver`].
    #[must_use]
    pub fn invalid_driver(driver: impl Into<String>) -> Self {
        Self::InvalidDriver(driver.into())
    }
}

impl ClientSafe for MeridiasBeaconError {
    fn is_client_safe(&self) -> bool {
        matches!(
            self,
            Self::Authentication(_)
                | Self::Authorization(_)
                | Self::Validation { .. }
                | Self::RateLimit { .. }
                | Self::ClientSafeModelNotFound { .. }
                | Self::Execution(_)
        )
    }

    fn get_category(&self) -> &str {
        match self {
            Self::Definition(_) => "definition",
            Self::Directive(_) => "directive",
            Self::SchemaSyntax { .. } => "schema",
            Self::Authentication(_) => "authentication",
            Self::Authorization(_) => "authorization",
            Self::Validation { .. } => "validation",
            Self::RateLimit { .. } => "rateLimit",
            Self::ClientSafeModelNotFound { .. } => "modelNotFound",
            Self::InvalidDriver(_) => "invalidDriver",
            Self::Execution(_) => "graphql",
            Self::Internal(_) | Self::Io(_) | Self::Json(_) => "internal",
        }
    }

    fn extensions(&self) -> Option<Map<String, Value>> {
        match self {
            Self::Validation { errors, .. } => {
                let mut map = Map::new();
                if let Ok(val) = serde_json::to_value(errors) {
                    map.insert("validation".to_owned(), val);
                }
                Some(map)
            }
            Self::RateLimit {
                retry_after_seconds: Some(secs),
                ..
            } => {
                let mut map = Map::new();
                map.insert("retryAfter".to_owned(), Value::from(*secs));
                Some(map)
            }
            Self::ClientSafeModelNotFound { model, .. } => {
                let mut map = Map::new();
                map.insert("model".to_owned(), Value::String(model.clone()));
                Some(map)
            }
            Self::SchemaSyntax { line, column, .. } if line.is_some() || column.is_some() => {
                let mut map = Map::new();
                if let Some(l) = line {
                    map.insert("line".to_owned(), Value::from(*l));
                }
                if let Some(c) = column {
                    map.insert("column".to_owned(), Value::from(*c));
                }
                Some(map)
            }
            _ => None,
        }
    }
}
