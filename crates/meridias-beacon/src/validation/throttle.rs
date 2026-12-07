//! Rate limiting for GraphQL fields via `@throttle`, [`RateLimiterRegistry`],
//! and [`RateLimitException`], backed by `laravel::rate_limit` (`laravel::cache` + mock clock).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use apollo_compiler::ast;
use laravel::context::Context;
use laravel::rate_limit::{self, Limit};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::directives::Directive;
use crate::error::{ClientSafe, MeridiasBeaconError, Result};
use crate::execution::GraphQLContext;

/// SDL definition of `@throttle`.
pub const THROTTLE_DIRECTIVE_SDL: &str = "directive @throttle(name: String, maxAttempts: Int, decayMinutes: Float, prefix: String) on FIELD_DEFINITION";

/// Client-safe rate-limit exception matching Lighthouse's `RateLimitException`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitException {
    /// Client-safe error message (e.g. `"Rate limit for Query.login exceeded. Try again later."`).
    pub message: String,
    /// Optional retry-after delay in seconds.
    pub retry_after_seconds: Option<u64>,
    /// Maximum attempts configured for this limiter.
    pub max_attempts: Option<u32>,
    /// Remaining quota (typically `0` when rejected).
    pub remaining: Option<u32>,
}

impl RateLimitException {
    /// Creates a [`RateLimitException`] for `field_label`.
    #[must_use]
    pub fn for_field(field_label: &str, retry_after_seconds: Option<u64>) -> Self {
        Self {
            message: format!("Rate limit for {field_label} exceeded. Try again later."),
            retry_after_seconds,
            max_attempts: None,
            remaining: Some(0),
        }
    }

    /// Creates a [`RateLimitException`] with a custom message.
    #[must_use]
    pub fn new(message: impl Into<String>, retry_after_seconds: Option<u64>) -> Self {
        Self {
            message: message.into(),
            retry_after_seconds,
            max_attempts: None,
            remaining: Some(0),
        }
    }

    /// Attaches quota metadata (`max_attempts`, `remaining`).
    #[must_use]
    pub const fn with_quota(mut self, max_attempts: u32, remaining: u32) -> Self {
        self.max_attempts = Some(max_attempts);
        self.remaining = Some(remaining);
        self
    }
}

impl fmt::Display for RateLimitException {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RateLimitException {}

impl ClientSafe for RateLimitException {
    fn is_client_safe(&self) -> bool {
        true
    }

    fn get_category(&self) -> &str {
        "rateLimit"
    }

    fn extensions(&self) -> Option<JsonMap<String, JsonValue>> {
        let mut map = JsonMap::new();
        if let Some(secs) = self.retry_after_seconds {
            map.insert("retryAfter".to_owned(), JsonValue::from(secs));
        }
        if let Some(max) = self.max_attempts {
            map.insert("maxAttempts".to_owned(), JsonValue::from(max));
        }
        if let Some(rem) = self.remaining {
            map.insert("remaining".to_owned(), JsonValue::from(rem));
        }
        (!map.is_empty()).then_some(map)
    }
}

impl From<RateLimitException> for MeridiasBeaconError {
    fn from(err: RateLimitException) -> Self {
        Self::RateLimit {
            message: err.message,
            retry_after_seconds: err.retry_after_seconds,
        }
    }
}

/// Configuration returned by a named rate limiter or parsed from inline `@throttle` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimiterConfig {
    /// Maximum allowed attempts within [`Self::decay_millis`].
    pub max_attempts: u32,
    /// Decay window in milliseconds (minimum `1`).
    pub decay_millis: u64,
    /// Optional explicit rate-limit key overriding the default field+user/IP key.
    pub key: Option<String>,
}

impl RateLimiterConfig {
    /// Creates a limit allowing `max_attempts` per minute.
    #[must_use]
    pub const fn per_minute(max_attempts: u32) -> Self {
        Self {
            max_attempts: if max_attempts == 0 { 1 } else { max_attempts },
            decay_millis: 60_000,
            key: None,
        }
    }

    /// Creates a limit allowing `max_attempts` per `decay_minutes` (supports fractions).
    #[must_use]
    pub fn per_minutes(max_attempts: u32, decay_minutes: f64) -> Self {
        let millis = (decay_minutes.max(0.0) * 60_000.0).round() as u64;
        Self {
            max_attempts: max_attempts.max(1),
            decay_millis: millis.max(1),
            key: None,
        }
    }

    /// Creates a limit allowing `max_attempts` per `decay_seconds`.
    #[must_use]
    pub const fn per_seconds(max_attempts: u32, decay_seconds: u64) -> Self {
        let millis = decay_seconds.saturating_mul(1_000);
        Self {
            max_attempts: if max_attempts == 0 { 1 } else { max_attempts },
            decay_millis: if millis == 0 { 1 } else { millis },
            key: None,
        }
    }

    /// Overrides the rate-limiter bucket key (e.g. per-tenant or per-email throttling).
    #[must_use]
    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Converts this configuration into a `laravel::rate_limit::Limit`.
    #[must_use]
    pub fn to_laravel_limit(&self) -> Limit {
        Limit::per(
            self.max_attempts.max(1),
            Duration::from_millis(self.decay_millis.max(1)),
        )
    }
}

/// Execution context passed to named rate limiter closures and key builders.
#[derive(Debug, Clone)]
pub struct ThrottleContext<'a> {
    /// GraphQL parent type name (e.g. `"Query"` or `"Mutation"`).
    pub parent_type: &'a str,
    /// GraphQL field name (e.g. `"login"`).
    pub field_name: &'a str,
    /// Coerced field arguments.
    pub args: &'a BTreeMap<String, JsonValue>,
    /// Optional authenticated user identifier.
    pub user_id: Option<&'a str>,
    /// Optional client IP address.
    pub client_ip: Option<&'a str>,
    /// Optional prefix declared on `@throttle(prefix: "...")`.
    pub prefix: Option<&'a str>,
}

impl<'a> ThrottleContext<'a> {
    /// Builds a [`ThrottleContext`] from a [`GraphQLContext`] and field metadata.
    #[must_use]
    pub fn from_graphql_context(
        parent_type: &'a str,
        field_name: &'a str,
        args: &'a BTreeMap<String, JsonValue>,
        ctx: &'a dyn GraphQLContext,
    ) -> Self {
        let client_ip = ctx
            .request_headers()
            .and_then(|headers| {
                headers
                    .get("x-forwarded-for")
                    .or_else(|| headers.get("x-real-ip"))
                    .and_then(|v| v.to_str().ok())
                    .map(|raw| raw.split(',').next().unwrap_or(raw).trim())
            })
            .or_else(|| ctx.attribute("ip").and_then(JsonValue::as_str));

        Self {
            parent_type,
            field_name,
            args,
            user_id: ctx.user_id(),
            client_ip,
            prefix: None,
        }
    }

    /// Attaches a prefix string to this context.
    #[must_use]
    pub const fn with_prefix(mut self, prefix: Option<&'a str>) -> Self {
        self.prefix = prefix;
        self
    }

    /// Returns the default client identity segment (`user:<id>`, `ip:<addr>`, or `anonymous`).
    #[must_use]
    pub fn identity_key(&self) -> String {
        if let Some(uid) = self.user_id {
            format!("user:{uid}")
        } else if let Some(ip) = self.client_ip {
            format!("ip:{ip}")
        } else {
            "anonymous".to_owned()
        }
    }
}

/// Callback computing a dynamic [`RateLimiterConfig`] for a named `@throttle(name: "...")`.
///
/// Returning `None` bypasses throttling for the request (equivalent to Laravel's `Limit::none()`).
pub type RateLimiterFn =
    Arc<dyn Fn(&ThrottleContext<'_>) -> Option<RateLimiterConfig> + Send + Sync + 'static>;

/// Successful rate-limit check outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleDecision {
    /// Maximum attempts configured for the bucket.
    pub limit: u32,
    /// Remaining attempts currently available in the bucket.
    pub remaining: u32,
}

/// Built-in `@throttle` directive parsed from SDL.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThrottleDirective {
    /// Optional registered rate-limiter name (`@throttle(name: "...")`).
    pub name: Option<String>,
    /// Inline maximum attempts (`@throttle(maxAttempts: 5)`).
    pub max_attempts: Option<u32>,
    /// Inline decay window in minutes (`@throttle(decayMinutes: 1.0)`).
    pub decay_minutes: Option<f64>,
    /// Optional custom key prefix (`@throttle(prefix: "auth.")`).
    pub prefix: Option<String>,
}

impl ThrottleDirective {
    /// Parses a `@throttle` SDL directive node.
    pub fn from_ast(directive: &ast::Directive) -> Result<Self> {
        let mut out = Self::default();

        for arg in &directive.arguments {
            match arg.name.as_str() {
                "name" => {
                    if let Some(s) = arg.value.as_str() {
                        out.name = Some(s.to_owned());
                    }
                }
                "maxAttempts" => match arg.value.as_ref() {
                    ast::Value::Int(i) => {
                        let v = i.as_str().parse::<i64>().map_err(|err| {
                            MeridiasBeaconError::directive(format!(
                                "invalid @throttle(maxAttempts) `{}`: {err}",
                                i.as_str()
                            ))
                        })?;
                        if v <= 0 {
                            return Err(MeridiasBeaconError::directive(
                                "@throttle(maxAttempts) must be greater than 0",
                            ));
                        }
                        out.max_attempts = Some(u32::try_from(v).unwrap_or(u32::MAX));
                    }
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@throttle(maxAttempts) expects an Int, got {other:?}"
                        )));
                    }
                },
                "decayMinutes" => match arg.value.as_ref() {
                    ast::Value::Float(f) => {
                        let v = f.as_str().parse::<f64>().map_err(|err| {
                            MeridiasBeaconError::directive(format!(
                                "invalid @throttle(decayMinutes) `{}`: {err}",
                                f.as_str()
                            ))
                        })?;
                        if v <= 0.0 || !v.is_finite() {
                            return Err(MeridiasBeaconError::directive(
                                "@throttle(decayMinutes) must be a positive finite number",
                            ));
                        }
                        out.decay_minutes = Some(v);
                    }
                    ast::Value::Int(i) => {
                        let v = i.as_str().parse::<f64>().map_err(|err| {
                            MeridiasBeaconError::directive(format!(
                                "invalid @throttle(decayMinutes) `{}`: {err}",
                                i.as_str()
                            ))
                        })?;
                        if v <= 0.0 {
                            return Err(MeridiasBeaconError::directive(
                                "@throttle(decayMinutes) must be positive",
                            ));
                        }
                        out.decay_minutes = Some(v);
                    }
                    ast::Value::Null => {}
                    other => {
                        return Err(MeridiasBeaconError::directive(format!(
                            "@throttle(decayMinutes) expects a Float, got {other:?}"
                        )));
                    }
                },
                "prefix" => {
                    if let Some(s) = arg.value.as_str() {
                        out.prefix = Some(s.to_owned());
                    }
                }
                _ => {}
            }
        }

        if out.name.is_some() && (out.max_attempts.is_some() || out.decay_minutes.is_some()) {
            return Err(MeridiasBeaconError::directive(
                "@throttle cannot combine `name` with inline `maxAttempts` or `decayMinutes`",
            ));
        }

        Ok(out)
    }

    /// Computes the default cache/rate-limiter bucket key for `ctx`.
    #[must_use]
    pub fn build_key(&self, ctx: &ThrottleContext<'_>) -> String {
        let prefix = self.prefix.as_deref().or(ctx.prefix).unwrap_or("");
        let limiter_id = self.name.as_deref().unwrap_or("inline");
        format!(
            "beacon:throttle:{prefix}{limiter_id}:{}.{}:{}",
            ctx.parent_type,
            ctx.field_name,
            ctx.identity_key()
        )
    }

    /// Resolves the active [`RateLimiterConfig`] from `registry` or inline directive parameters.
    pub fn resolve_config(
        &self,
        registry: &RateLimiterRegistry,
        ctx: &ThrottleContext<'_>,
    ) -> Result<Option<RateLimiterConfig>> {
        if let Some(name) = &self.name {
            let limiter = registry.get(name).ok_or_else(|| {
                MeridiasBeaconError::directive(format!("Rate limiter `{name}` is not registered."))
            })?;
            return Ok(limiter(ctx));
        }

        let max_attempts = self.max_attempts.unwrap_or(60);
        let decay_minutes = self.decay_minutes.unwrap_or(1.0);
        Ok(Some(RateLimiterConfig::per_minutes(
            max_attempts,
            decay_minutes,
        )))
    }
}

impl Directive for ThrottleDirective {
    fn name(&self) -> &str {
        "throttle"
    }

    fn definition(&self) -> &str {
        THROTTLE_DIRECTIVE_SDL
    }
}

/// Registry of named rate limiters and runtime `@throttle` enforcer.
///
/// Inside a booted `laravel::Application` context, attempts are tracked via
/// `laravel::rate_limit::attempt`, which stores buckets in `laravel::cache` and uses
/// Laravel's application clock (so `app.travel(...)` and `app.freeze_time()` work automatically).
/// Outside an application context, a lightweight in-memory fallback is used for unit tests.
#[derive(Clone, Default)]
pub struct RateLimiterRegistry {
    limiters: BTreeMap<String, RateLimiterFn>,
    fallback_buckets: Arc<Mutex<BTreeMap<String, Vec<Instant>>>>,
}

impl fmt::Debug for RateLimiterRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RateLimiterRegistry")
            .field("limiters", &self.limiters.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl RateLimiterRegistry {
    /// Creates an empty [`RateLimiterRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a named dynamic rate limiter closure.
    pub fn register<F>(&mut self, name: impl Into<String>, limiter: F)
    where
        F: Fn(&ThrottleContext<'_>) -> Option<RateLimiterConfig> + Send + Sync + 'static,
    {
        self.limiters.insert(name.into(), Arc::new(limiter));
    }

    /// Builder-style registration of a named dynamic rate limiter closure.
    #[must_use]
    pub fn with_limiter<F>(mut self, name: impl Into<String>, limiter: F) -> Self
    where
        F: Fn(&ThrottleContext<'_>) -> Option<RateLimiterConfig> + Send + Sync + 'static,
    {
        self.register(name, limiter);
        self
    }

    /// Registers a named fixed-window rate limiter (`max_attempts` per `decay_seconds`).
    pub fn register_fixed(
        &mut self,
        name: impl Into<String>,
        max_attempts: u32,
        decay_seconds: u64,
    ) {
        self.register(name, move |_| {
            Some(RateLimiterConfig::per_seconds(max_attempts, decay_seconds))
        });
    }

    /// Registers a raw [`RateLimiterFn`].
    pub fn insert_fn(&mut self, name: impl Into<String>, limiter: RateLimiterFn) {
        self.limiters.insert(name.into(), limiter);
    }

    /// Looks up a named rate limiter.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&RateLimiterFn> {
        self.limiters.get(name)
    }

    /// Returns all registered rate-limiter names.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.limiters.keys().map(String::as_str).collect()
    }

    /// Evaluates `@throttle` for the field in `ctx`, consuming one attempt if allowed or returning
    /// `Err(MeridiasBeaconError::RateLimit { .. })` (converted from [`RateLimitException`]) when exceeded.
    ///
    /// Returns `Ok(None)` when a named limiter explicitly allows unlimited traffic (`None`).
    pub async fn check_and_hit(
        &self,
        directive: &ThrottleDirective,
        ctx: &ThrottleContext<'_>,
    ) -> Result<Option<ThrottleDecision>> {
        let Some(cfg) = directive.resolve_config(self, ctx)? else {
            return Ok(None);
        };

        let bucket_key = cfg
            .key
            .clone()
            .unwrap_or_else(|| directive.build_key(ctx));
        let field_label = format!("{}.{}", ctx.parent_type, ctx.field_name);

        if Context::current().is_some() {
            let limit = cfg.to_laravel_limit();
            let attempt = rate_limit::attempt(&bucket_key, limit)
                .await
                .map_err(|err| MeridiasBeaconError::Execution(format!("Rate limiter error: {err}")))?;

            match attempt {
                Ok(quota) => Ok(Some(ThrottleDecision {
                    limit: quota.limit(),
                    remaining: quota.remaining(),
                })),
                Err(too_many) => {
                    let retry_secs = too_many.retry_after().as_secs().max(1);
                    let exc = RateLimitException::for_field(&field_label, Some(retry_secs))
                        .with_quota(too_many.limit(), 0);
                    Err(exc.into())
                }
            }
        } else {
            let window = Duration::from_millis(cfg.decay_millis.max(1));
            let now = Instant::now();
            let mut guard = self
                .fallback_buckets
                .lock()
                .map_err(|_| MeridiasBeaconError::Execution("rate limiter lock poisoned".to_owned()))?;
            let entries = guard.entry(bucket_key).or_default();
            entries.retain(|ts| now.saturating_duration_since(*ts) < window);

            if entries.len() >= cfg.max_attempts as usize {
                let oldest = entries.first().copied().unwrap_or(now);
                let elapsed = now.saturating_duration_since(oldest);
                let wait = window.saturating_sub(elapsed);
                let retry_secs = wait.as_secs().max(1);
                let exc = RateLimitException::for_field(&field_label, Some(retry_secs))
                    .with_quota(cfg.max_attempts, 0);
                return Err(exc.into());
            }

            entries.push(now);
            let remaining = cfg
                .max_attempts
                .saturating_sub(u32::try_from(entries.len()).unwrap_or(u32::MAX));
            Ok(Some(ThrottleDecision {
                limit: cfg.max_attempts,
                remaining,
            }))
        }
    }

    /// Clears a rate-limit bucket key (in `laravel::rate_limit` when in an app context,
    /// and in the in-memory fallback).
    pub async fn clear(&self, key: &str) -> Result<()> {
        if Context::current().is_some() {
            rate_limit::clear(key)
                .await
                .map_err(|err| MeridiasBeaconError::Execution(format!("Rate limiter clear error: {err}")))?;
        }
        if let Ok(mut guard) = self.fallback_buckets.lock() {
            guard.remove(key);
        }
        Ok(())
    }
}
