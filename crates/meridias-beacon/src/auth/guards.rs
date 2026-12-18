//! Authentication guards (`AuthGuard`, `AuthenticatedUser`, `GuardRegistry`)
//! bridging `GraphQLContext` and `laravel::auth`.

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::{GraphQLContext, GraphQLObject, ResolvedValue};

/// Boxed future returned by closure-based [`AuthGuard`] registrations.
pub type BoxGuardFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<AuthenticatedUser>>> + Send + 'a>>;

/// Type-erased async guard callback.
pub type GuardFn =
    Arc<dyn for<'a> Fn(&'a dyn GraphQLContext) -> BoxGuardFuture<'a> + Send + Sync + 'static>;

/// Authenticated user resolved by an [`AuthGuard`], carrying both its GraphQL
/// representation (for `@auth`) and its typed Rust payload (for `#[meridias_beacon::policy]`).
#[derive(Clone)]
pub struct AuthenticatedUser {
    /// Canonical string identifier (e.g. primary key `"1"` or UUID).
    pub id: String,
    /// Guard name that authenticated this user (e.g. `"web"`, `"api"`).
    pub guard: String,
    /// Optional GraphQL object representation exposed directly by `@auth`.
    pub object: Option<Arc<dyn GraphQLObject>>,
    /// Optional fallback resolved value exposed by `@auth` when `object` is `None`.
    pub value: Option<ResolvedValue>,
    /// Type-erased Rust user struct (`Arc<U>`) downcastable by policies and gates.
    pub raw: Arc<dyn Any + Send + Sync>,
}

impl fmt::Debug for AuthenticatedUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthenticatedUser")
            .field("id", &self.id)
            .field("guard", &self.guard)
            .field("has_object", &self.object.is_some())
            .field("has_value", &self.value.is_some())
            .finish()
    }
}

impl AuthenticatedUser {
    /// Creates an [`AuthenticatedUser`] backed by a typed [`GraphQLObject`] (such as a `#[meridias_beacon::model]`).
    #[must_use]
    pub fn from_object<U: GraphQLObject + 'static>(
        id: impl Into<String>,
        guard: impl Into<String>,
        user: U,
    ) -> Self {
        let arc = Arc::new(user);
        let object: Arc<dyn GraphQLObject> = arc.clone();
        let raw: Arc<dyn Any + Send + Sync> = arc;
        Self {
            id: id.into(),
            guard: guard.into(),
            object: Some(object),
            value: None,
            raw,
        }
    }

    /// Creates an [`AuthenticatedUser`] backed by an already-boxed [`GraphQLObject`].
    #[must_use]
    pub fn from_arc_object(
        id: impl Into<String>,
        guard: impl Into<String>,
        object: Arc<dyn GraphQLObject>,
    ) -> Self {
        let raw: Arc<dyn Any + Send + Sync> = Arc::new(Arc::clone(&object));
        Self {
            id: id.into(),
            guard: guard.into(),
            object: Some(object),
            value: None,
            raw,
        }
    }

    /// Creates an [`AuthenticatedUser`] backed by any `Send + Sync + 'static` Rust user struct.
    #[must_use]
    pub fn from_any<U: Send + Sync + 'static>(
        id: impl Into<String>,
        guard: impl Into<String>,
        user: U,
    ) -> Self {
        Self {
            id: id.into(),
            guard: guard.into(),
            object: None,
            value: None,
            raw: Arc::new(user),
        }
    }

    /// Creates a minimal [`AuthenticatedUser`] carrying only its `id` and `guard` name.
    #[must_use]
    pub fn from_id(id: impl Into<String>, guard: impl Into<String>) -> Self {
        let id_str = id.into();
        let raw: Arc<dyn Any + Send + Sync> = Arc::new(id_str.clone());
        Self {
            id: id_str,
            guard: guard.into(),
            object: None,
            value: None,
            raw,
        }
    }

    /// Attaches an explicit [`ResolvedValue`] returned by `@auth` when no `GraphQLObject` is set.
    #[must_use]
    pub fn with_value(mut self, value: ResolvedValue) -> Self {
        self.value = Some(value);
        self
    }

    /// Attempts to downcast the underlying Rust user struct to `&U`.
    #[must_use]
    pub fn downcast_ref<U: 'static>(&self) -> Option<&U> {
        if let Some(u) = self.raw.downcast_ref::<U>() {
            return Some(u);
        }
        if let Some(arc_u) = self.raw.downcast_ref::<Arc<U>>() {
            return Some(arc_u.as_ref());
        }
        if let Some(obj) = &self.object
            && let Some(u) = obj.as_any().downcast_ref::<U>()
        {
            return Some(u);
        }
        None
    }

    /// Converts this authenticated user into a [`ResolvedValue`] suitable for `@auth`.
    #[must_use]
    pub fn to_resolved_value(&self) -> ResolvedValue {
        if let Some(obj) = &self.object {
            return ResolvedValue::Object(Arc::clone(obj));
        }
        if let Some(val) = &self.value {
            return val.clone();
        }
        let mut map = BTreeMap::new();
        map.insert("id".to_owned(), ResolvedValue::from_json(serde_json::Value::String(self.id.clone())));
        map.insert("guard".to_owned(), ResolvedValue::from_json(serde_json::Value::String(self.guard.clone())));
        ResolvedValue::Map(map)
    }
}

/// Contract implemented by authentication guards checked by `@guard`, `@auth`,
/// `@whereAuth`, and `@can*`.
#[async_trait]
pub trait AuthGuard: Send + Sync + fmt::Debug {
    /// Exact guard name (e.g. `"web"`, `"api"`, `"sanctum"`).
    fn name(&self) -> &str;

    /// Attempts to resolve an authenticated user from the incoming [`GraphQLContext`].
    async fn authenticate(&self, ctx: &dyn GraphQLContext) -> Result<Option<AuthenticatedUser>>;
}

/// Closure-backed [`AuthGuard`] adapter.
#[derive(Clone)]
pub struct FnAuthGuard {
    name: String,
    handler: GuardFn,
}

impl fmt::Debug for FnAuthGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FnAuthGuard")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl FnAuthGuard {
    /// Creates a named closure-backed guard.
    #[must_use]
    pub fn new(name: impl Into<String>, handler: GuardFn) -> Self {
        Self {
            name: name.into(),
            handler,
        }
    }
}

#[async_trait]
impl AuthGuard for FnAuthGuard {
    fn name(&self) -> &str {
        &self.name
    }

    async fn authenticate(&self, ctx: &dyn GraphQLContext) -> Result<Option<AuthenticatedUser>> {
        (self.handler)(ctx).await
    }
}

/// Default context-backed guard reading [`AuthenticatedUser`], `Arc<dyn GraphQLObject>`,
/// or `user_id` directly from [`GraphQLContext`].
#[derive(Debug, Clone)]
pub struct ContextAuthGuard {
    name: String,
}

impl ContextAuthGuard {
    /// Creates a [`ContextAuthGuard`] with the given guard name.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }
}

#[async_trait]
impl AuthGuard for ContextAuthGuard {
    fn name(&self) -> &str {
        &self.name
    }

    async fn authenticate(&self, ctx: &dyn GraphQLContext) -> Result<Option<AuthenticatedUser>> {
        // Respect explicit guard tag on context attributes if present.
        if let Some(ctx_guard) = ctx.attribute("auth_guard").and_then(|v| v.as_str())
            && !ctx_guard.is_empty()
            && ctx_guard != self.name
        {
            return Ok(None);
        }

        if let Some(raw_user) = ctx.user() {
            if let Some(auth_user) = raw_user.downcast_ref::<AuthenticatedUser>() {
                if auth_user.guard.is_empty()
                    || auth_user.guard == "default"
                    || auth_user.guard == self.name
                {
                    return Ok(Some(auth_user.clone()));
                }
                return Ok(None);
            }
            if let Some(gql_obj) = raw_user.downcast_ref::<Arc<dyn GraphQLObject>>() {
                let id = ctx
                    .user_id()
                    .map(str::to_owned)
                    .or_else(|| {
                        gql_obj
                            .resolve_field("id")
                            .ok()
                            .flatten()
                            .and_then(|v| match v {
                                ResolvedValue::Scalar(serde_json::Value::String(s)) => Some(s),
                                ResolvedValue::Scalar(serde_json::Value::Number(n)) => {
                                    Some(n.to_string())
                                }
                                _ => None,
                            })
                    })
                    .unwrap_or_default();
                return Ok(Some(AuthenticatedUser::from_arc_object(
                    id,
                    self.name.clone(),
                    Arc::clone(gql_obj),
                )));
            }
        }

        if let Some(uid) = ctx.user_id() {
            let mut user = AuthenticatedUser::from_id(uid, self.name.clone());
            if let Some(user_json) = ctx.attribute("auth_user") {
                user = user.with_value(ResolvedValue::from_json(user_json.clone()));
            }
            return Ok(Some(user));
        }

        Ok(None)
    }
}

/// Per-request memoization cache for [`GuardRegistry`] evaluations.
///
/// Scoped strictly to a single GraphQL operation execution (never shared across requests)
/// so repeated `@guard`, `@auth`, `@whereAuth`, and `@can*` checks on the same guard within
/// one request execute the underlying guard at most once (matching Laravel's `RequestGuard`).
#[derive(Debug, Default)]
pub(crate) struct RequestAuthCache {
    entries: Mutex<HashMap<String, Option<AuthenticatedUser>>>,
}

impl RequestAuthCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn get(&self, guard_name: &str) -> Option<Option<AuthenticatedUser>> {
        self.entries
            .lock()
            .ok()
            .and_then(|g| g.get(guard_name).cloned())
    }

    pub(crate) fn insert(&self, guard_name: &str, user: Option<AuthenticatedUser>) {
        if let Ok(mut g) = self.entries.lock() {
            g.insert(guard_name.to_owned(), user);
        }
    }
}

/// Registry managing named [`AuthGuard`] implementations and default guard order
/// (synced from `MeridiasBeaconConfig::guards`).
#[derive(Debug, Clone)]
pub struct GuardRegistry {
    guards: BTreeMap<String, Arc<dyn AuthGuard>>,
    default_guards: Vec<String>,
}

impl Default for GuardRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl GuardRegistry {
    /// Creates an empty [`GuardRegistry`] defaulting to `["web"]`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            guards: BTreeMap::new(),
            default_guards: vec!["web".to_owned()],
        }
    }

    /// Creates a [`GuardRegistry`] with explicit default guard names.
    #[must_use]
    pub fn with_default_guards(default_guards: Vec<String>) -> Self {
        let effective = if default_guards.is_empty() {
            vec!["web".to_owned()]
        } else {
            default_guards
        };
        Self {
            guards: BTreeMap::new(),
            default_guards: effective,
        }
    }

    /// Updates the default guard list checked when `@guard` omits `with: [...]`.
    pub fn set_default_guards(&mut self, guards: Vec<String>) {
        if !guards.is_empty() {
            self.default_guards = guards;
        }
    }

    /// Returns the configured default guard names.
    #[must_use]
    pub fn default_guards(&self) -> &[String] {
        &self.default_guards
    }

    /// Registers (or overrides) a named [`AuthGuard`].
    pub fn register(&mut self, guard: Arc<dyn AuthGuard>) {
        self.guards.insert(guard.name().to_owned(), guard);
    }

    /// Registers a closure-based async guard under `name`.
    pub fn register_fn<F>(&mut self, name: impl Into<String>, handler: F)
    where
        F: for<'a> Fn(&'a dyn GraphQLContext) -> BoxGuardFuture<'a> + Send + Sync + 'static,
    {
        let name = name.into();
        self.guards
            .insert(name.clone(), Arc::new(FnAuthGuard::new(name, Arc::new(handler))));
    }

    /// Looks up a registered custom guard by exact name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<dyn AuthGuard>> {
        self.guards.get(name)
    }

    /// Checks `requested_guards` (or `self.default_guards` if `None`/empty) in order,
    /// returning the first authenticated user found.
    pub async fn authenticate(
        &self,
        ctx: &dyn GraphQLContext,
        requested_guards: Option<&[String]>,
    ) -> Result<Option<AuthenticatedUser>> {
        self.authenticate_cached(ctx, requested_guards, None).await
    }

    /// Checks `requested_guards` (or `self.default_guards` if `None`/empty) in order,
    /// memoizing each guard's `Ok(Option<AuthenticatedUser>)` result in `cache` for the
    /// duration of a single GraphQL operation.
    pub(crate) async fn authenticate_cached(
        &self,
        ctx: &dyn GraphQLContext,
        requested_guards: Option<&[String]>,
        cache: Option<&RequestAuthCache>,
    ) -> Result<Option<AuthenticatedUser>> {
        let guard_names: &[String] = match requested_guards {
            Some(list) if !list.is_empty() => list,
            _ => &self.default_guards,
        };

        for name in guard_names {
            if let Some(memo) = cache
                && let Some(cached) = memo.get(name)
            {
                if cached.is_some() {
                    return Ok(cached);
                }
                continue;
            }

            let resolved = if let Some(guard) = self.guards.get(name) {
                if let Some(user) = guard.authenticate(ctx).await? {
                    Some(user)
                } else if ctx.request_headers().is_none() {
                    ContextAuthGuard::new(name.clone()).authenticate(ctx).await?
                } else {
                    None
                }
            } else {
                ContextAuthGuard::new(name.clone()).authenticate(ctx).await?
            };

            if let Some(memo) = cache {
                memo.insert(name, resolved.clone());
            }

            if resolved.is_some() {
                return Ok(resolved);
            }
        }

        Ok(None)
    }

    /// Requires an authenticated user on `requested_guards` (or defaults), returning
    /// [`MeridiasBeaconError::Authentication`] when unauthenticated.
    pub async fn require_authenticated(
        &self,
        ctx: &dyn GraphQLContext,
        requested_guards: Option<&[String]>,
    ) -> Result<AuthenticatedUser> {
        self.authenticate(ctx, requested_guards)
            .await?
            .ok_or_else(|| MeridiasBeaconError::authentication("Unauthenticated."))
    }
}
