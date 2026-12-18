//! HTTP middleware for Lighthouse GraphQL endpoints (`AcceptJson`, `AttemptAuthentication`,
//! `EnsureXHR`, and `LogGraphQLQueries`).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use http::{HeaderValue, Method, StatusCode, header};
use laravel::http::{Middleware, Next, Request, Response};

use crate::config::MeridiasBeaconConfig;

/// Middleware that ensures incoming GraphQL requests declare `Accept: application/json`
/// when no JSON media type is preferred, so Laravel error/auth handlers always return JSON.
///
/// Mirrors `Nuwave\Lighthouse\Http\Middleware\AcceptJson`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AcceptJson;

impl Middleware for AcceptJson {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        if !request.wants_json() {
            request
                .headers_mut()
                .insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        }
        Ok(next.run(request).await)
    }
}

/// Authentication state resolved by [`AttemptAuthentication`] and attached to request extensions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttemptedAuth {
    /// Whether the incoming request carried a valid authenticated identity.
    pub authenticated: bool,
    /// Guard names configured in [`MeridiasBeaconConfig::guards`].
    pub guards: Vec<String>,
    /// Bearer token extracted from `Authorization: Bearer ...`, if present.
    pub bearer_token: Option<String>,
}

/// Middleware that attempts to resolve the request's authenticated user (via `laravel::auth`
/// or `Authorization: Bearer`) without rejecting unauthenticated guests.
///
/// Mirrors `Nuwave\Lighthouse\Http\Middleware\AttemptAuthentication`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AttemptAuthentication;

impl Middleware for AttemptAuthentication {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        let authenticated = request.authenticated().await.unwrap_or(false);
        let bearer_token = request.bearer_token().map(str::to_owned);
        let guards = if laravel::context::Context::current().is_some() {
            laravel::resolve::<MeridiasBeaconConfig>()
                .await
                .map(|cfg| cfg.guards.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        request.extensions_mut().insert(AttemptedAuth {
            authenticated,
            guards,
            bearer_token,
        });

        Ok(next.run(request).await)
    }
}

/// Middleware that protects GraphQL endpoints from simple cross-site requests by requiring
/// either `X-Requested-With: XMLHttpRequest` or a JSON `Content-Type` on non-`GET` requests.
///
/// Mirrors `Nuwave\Lighthouse\Http\Middleware\EnsureXHR`.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnsureXHR {
    strict_header: bool,
}

impl EnsureXHR {
    /// Creates an [`EnsureXHR`] middleware matching PHP Lighthouse defaults (`GET` and non-JSON
    /// requests require `X-Requested-With: XMLHttpRequest`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            strict_header: false,
        }
    }

    /// Creates an [`EnsureXHR`] middleware that strictly requires `X-Requested-With: XMLHttpRequest`
    /// on every request, including `POST application/json`.
    #[must_use]
    pub const fn strict() -> Self {
        Self {
            strict_header: true,
        }
    }
}

impl Middleware for EnsureXHR {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let is_xhr = request.ajax();
        let is_json_post = *request.method() != Method::GET && is_json_content_type(&request);

        let allowed = if self.strict_header {
            is_xhr
        } else {
            is_xhr || is_json_post
        };

        if !allowed {
            return Err(laravel::abort_with(
                StatusCode::BAD_REQUEST,
                "Content-Type application/json or X-Requested-With header required.",
            ));
        }

        Ok(next.run(request).await)
    }
}

fn is_json_content_type(request: &Request) -> bool {
    let Some(ct) = request.header(header::CONTENT_TYPE) else {
        return false;
    };
    let media = ct
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    media == "application/json" || media.ends_with("+json")
}

/// Entry recorded by [`LogGraphQLQueries`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoggedGraphQLQuery {
    /// HTTP method (`"POST"` or `"GET"`).
    pub method: String,
    /// Request URI path (and query string when present).
    pub uri: String,
    /// HTTP response status code.
    pub status: u16,
    /// Elapsed execution time in milliseconds.
    pub duration_ms: u64,
}

const DEFAULT_MAX_LOGGED_QUERIES: usize = 1024;

/// Thread-safe bounded in-memory log of GraphQL HTTP requests recorded by [`LogGraphQLQueries`].
///
/// Retains the most recent [`DEFAULT_MAX_LOGGED_QUERIES`] entries (`1024`) to prevent unbounded
/// memory growth under long-running production workloads.
#[derive(Debug, Clone, Default)]
pub struct GraphQLQueryLog {
    entries: Arc<Mutex<VecDeque<LoggedGraphQLQuery>>>,
}

impl GraphQLQueryLog {
    /// Creates an empty [`GraphQLQueryLog`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a [`LoggedGraphQLQuery`] entry, evicting the oldest entry when full.
    pub fn push(&self, entry: LoggedGraphQLQuery) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= DEFAULT_MAX_LOGGED_QUERIES {
            guard.pop_front();
        }
        guard.push_back(entry);
    }

    /// Returns a snapshot of all logged GraphQL HTTP requests.
    #[must_use]
    pub fn entries(&self) -> Vec<LoggedGraphQLQuery> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    /// Clears all recorded entries.
    pub fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

/// Middleware that logs incoming GraphQL HTTP requests using `tracing` and an optional
/// [`GraphQLQueryLog`] recorder.
///
/// Mirrors `Nuwave\Lighthouse\Http\Middleware\LogGraphQLQueries`.
#[derive(Debug, Clone, Default)]
pub struct LogGraphQLQueries {
    log: Option<GraphQLQueryLog>,
}

impl LogGraphQLQueries {
    /// Creates a [`LogGraphQLQueries`] middleware that emits `tracing::info!` events.
    #[must_use]
    pub fn new() -> Self {
        Self { log: None }
    }

    /// Creates a [`LogGraphQLQueries`] middleware that also records entries into `log`.
    #[must_use]
    pub fn with_log(log: GraphQLQueryLog) -> Self {
        Self { log: Some(log) }
    }
}

impl Middleware for LogGraphQLQueries {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let method = request.method().to_string();
        let uri = request
            .uri()
            .path_and_query()
            .map_or_else(|| request.path().to_owned(), |pq| pq.as_str().to_owned());
        let start = Instant::now();

        let response = next.run(request).await;
        let status = response.status().as_u16();
        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);

        tracing::info!(
            method = %method,
            uri = %uri,
            status = status,
            duration_ms = duration_ms,
            "GraphQL HTTP request"
        );

        let entry = LoggedGraphQLQuery {
            method,
            uri,
            status,
            duration_ms,
        };

        if let Some(log) = &self.log {
            log.push(entry);
        } else if laravel::context::Context::current().is_some()
            && let Ok(log) = laravel::resolve::<GraphQLQueryLog>().await
        {
            log.push(entry);
        }

        Ok(response)
    }
}

/// Attaches the Lighthouse HTTP middleware listed in `names` (`MeridiasBeaconConfig::route.middleware`)
/// onto `route`.
pub(crate) fn apply_configured_middleware(
    route: &mut laravel::routing::Route,
    names: &[String],
    query_log: &GraphQLQueryLog,
) {
    for name in names {
        match name.trim() {
            "AcceptJson" | "meridias_beacon::AcceptJson" => {
                route.middleware(AcceptJson);
            }
            "AttemptAuthentication" | "meridias_beacon::AttemptAuthentication" => {
                route.middleware(AttemptAuthentication);
            }
            "EnsureXHR" | "meridias_beacon::EnsureXHR" => {
                route.middleware(EnsureXHR::new());
            }
            "LogGraphQLQueries" | "meridias_beacon::LogGraphQLQueries" => {
                route.middleware(LogGraphQLQueries::with_log(query_log.clone()));
            }
            _ => {}
        }
    }
}
