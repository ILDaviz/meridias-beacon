//! Thread-safe per-request HTTP `Cache-Control` collector.

use std::sync::{Arc, Mutex};

use super::directives::{CacheControlDirective, CacheControlScope};

#[derive(Debug, Clone, Default)]
struct CacheControlState {
    max_age: Option<u64>,
    scope: Option<CacheControlScope>,
}

/// Thread-safe per-request collector computing the strictest HTTP `Cache-Control`
/// policy across all visited GraphQL types, fields, and auth/cache directives.
///
/// - `max_age`: takes the **minimum** `maxAge` across all applied directives.
/// - `scope`: narrows `Public -> Private` if any visited node is `Private`.
/// - `inheritMaxAge`: propagates `parent_max_age` down to child fields/types.
#[derive(Debug, Clone, Default)]
pub struct CacheControl {
    state: Arc<Mutex<CacheControlState>>,
}

impl CacheControl {
    /// Creates an empty [`CacheControl`] collector for a single GraphQL request.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a `max-age` constraint, keeping the minimum across all visited nodes.
    pub fn add_max_age(&self, max_age: u64) {
        if let Ok(mut state) = self.state.lock() {
            state.max_age = Some(state.max_age.map_or(max_age, |cur| cur.min(max_age)));
        }
    }

    /// Marks the response as `private`, overriding any prior or future `public` scope.
    pub fn set_private(&self) {
        self.apply_scope(CacheControlScope::Private);
    }

    /// Records a `public` scope unless the response has already been marked `private`.
    pub fn set_public(&self) {
        self.apply_scope(CacheControlScope::Public);
    }

    /// Applies a [`CacheControlScope`] using strictest-wins semantics (`Private` overrides `Public`).
    pub fn apply_scope(&self, scope: CacheControlScope) {
        if let Ok(mut state) = self.state.lock() {
            state.scope = Some(match state.scope {
                Some(existing) => existing.merge(scope),
                None => scope,
            });
        }
    }

    /// Applies a parsed [`CacheControlDirective`] with optional `parent_max_age` for
    /// `inheritMaxAge` propagation, returning the effective `maxAge` for child selections.
    pub fn apply_directive(
        &self,
        directive: &CacheControlDirective,
        parent_max_age: Option<u64>,
    ) -> Option<u64> {
        if let Some(scope) = directive.scope {
            self.apply_scope(scope);
        }

        let effective_max_age = match (directive.max_age, parent_max_age) {
            (Some(explicit), Some(parent)) => Some(explicit.min(parent)),
            (Some(explicit), None) => Some(explicit),
            (None, Some(parent)) if directive.inherit_max_age => Some(parent),
            (None, _) => {
                if directive.inherit_max_age {
                    None
                } else {
                    parent_max_age
                }
            }
        };

        if let Some(explicit) = directive.max_age {
            self.add_max_age(explicit);
        } else if directive.inherit_max_age
            && let Some(parent) = parent_max_age
        {
            self.add_max_age(parent);
        }

        effective_max_age
    }

    /// Returns the minimum `maxAge` recorded so far, if any.
    #[must_use]
    pub fn max_age(&self) -> Option<u64> {
        self.state.lock().ok().and_then(|s| s.max_age)
    }

    /// Returns the strictest [`CacheControlScope`] recorded so far, if any.
    #[must_use]
    pub fn scope(&self) -> Option<CacheControlScope> {
        self.state.lock().ok().and_then(|s| s.scope)
    }

    /// Returns `true` if the response scope has been narrowed to [`CacheControlScope::Private`].
    #[must_use]
    pub fn is_private(&self) -> bool {
        self.scope() == Some(CacheControlScope::Private)
    }

    /// Clears all collected `max_age` and `scope` state.
    pub fn reset(&self) {
        if let Ok(mut state) = self.state.lock() {
            *state = CacheControlState::default();
        }
    }

    /// Formats the RFC-compliant HTTP `Cache-Control` header value, or `None` if no
    /// cache-control metadata or privacy constraint was collected during execution.
    ///
    /// Examples:
    /// - `max_age = Some(60)`, `scope = Public | None` -> `Some("public, max-age=60")`
    /// - `max_age = Some(30)`, `scope = Private` -> `Some("private, max-age=30")`
    /// - `max_age = Some(0)`, `scope = Public | None` -> `Some("no-cache")`
    /// - `max_age = Some(0) | None`, `scope = Private` -> `Some("no-cache, private")`
    #[must_use]
    pub fn to_header_value(&self) -> Option<String> {
        let state = self.state.lock().ok()?;
        match (state.max_age, state.scope) {
            (None, None) => None,
            (None, Some(CacheControlScope::Public)) => Some("public".to_owned()),
            (None, Some(CacheControlScope::Private)) => Some("no-cache, private".to_owned()),
            (Some(0), None | Some(CacheControlScope::Public)) => Some("no-cache".to_owned()),
            (Some(0), Some(CacheControlScope::Private)) => Some("no-cache, private".to_owned()),
            (Some(secs), None | Some(CacheControlScope::Public)) => {
                Some(format!("public, max-age={secs}"))
            }
            (Some(secs), Some(CacheControlScope::Private)) => {
                Some(format!("private, max-age={secs}"))
            }
        }
    }
}
