//! Authorization policy bridge over `laravel::auth::Access` and `#[laravel::auth::policy]`.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use http::StatusCode;
use laravel::auth::Access;
use serde_json::Value as JsonValue;

use crate::error::{MeridiasBeaconError, Result};
use crate::execution::GraphQLContext;
use crate::provider::{MeridiasBeaconRegistry, PolicyRegistration};
use crate::where_conditions::WhereConditionNode;

use super::guards::AuthenticatedUser;

/// Converts a [`laravel::auth::Access`] decision into a Lighthouse [`Result<()>`].
///
/// Preserves the exact custom deny message from `Access::deny("...")` as a
/// client-safe [`MeridiasBeaconError::Authorization`] (or [`MeridiasBeaconError::Authentication`]
/// when denied with HTTP `401 Unauthorized`).
pub fn access_to_result(access: Access, ability: &str) -> Result<()> {
    match access.authorize() {
        Ok(()) => Ok(()),
        Err(err) => {
            let msg = err.to_string();
            let clean = if msg.trim().is_empty() {
                format!("You are not authorized to perform `{ability}`.")
            } else {
                msg
            };
            if err.status() == StatusCode::UNAUTHORIZED {
                Err(MeridiasBeaconError::authentication(clean))
            } else {
                Err(MeridiasBeaconError::authorization(clean))
            }
        }
    }
}

/// Authorization decision returned by `@canQuery` / [`GraphQLPolicy::authorize_query`],
/// optionally carrying a [`WhereConditionNode`] injected into the query builder.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryAuthorization {
    /// Whether the query itself is permitted to execute.
    pub allowed: bool,
    /// Optional custom denial message when `allowed == false`.
    pub deny_message: Option<String>,
    /// Optional dynamic filter condition injected into the query when `allowed == true`.
    pub where_condition: Option<WhereConditionNode>,
}

impl Default for QueryAuthorization {
    fn default() -> Self {
        Self::allow()
    }
}

impl QueryAuthorization {
    /// Allows the query without additional filtering.
    #[must_use]
    pub const fn allow() -> Self {
        Self {
            allowed: true,
            deny_message: None,
            where_condition: None,
        }
    }

    /// Allows the query and injects `condition` into its `WHERE` clause.
    #[must_use]
    pub fn allow_with_condition(condition: WhereConditionNode) -> Self {
        Self {
            allowed: true,
            deny_message: None,
            where_condition: Some(condition),
        }
    }

    /// Denies the query with a custom client-safe message.
    #[must_use]
    pub fn deny(message: impl Into<String>) -> Self {
        Self {
            allowed: false,
            deny_message: Some(message.into()),
            where_condition: None,
        }
    }

    /// Converts a [`laravel::auth::Access`] decision into a [`QueryAuthorization`].
    #[must_use]
    pub fn from_access(access: Access, ability: &str) -> Self {
        match access_to_result(access, ability) {
            Ok(()) => Self::allow(),
            Err(err) => Self::deny(err.to_string()),
        }
    }
}

/// Execution context passed to [`GraphQLPolicy`] authorization methods.
#[derive(Debug)]
pub struct PolicyContext<'a> {
    /// Authenticated user for this request, or `None` for guests.
    pub user: Option<&'a AuthenticatedUser>,
    /// Extra arguments supplied via `injectArgs: true` and/or static `args: Mixed`.
    pub args: &'a JsonValue,
    /// Optional GraphQL execution context.
    pub graphql_ctx: Option<&'a dyn GraphQLContext>,
}

impl<'a> PolicyContext<'a> {
    /// Creates a [`PolicyContext`] with optional authenticated user and arguments.
    #[must_use]
    pub fn new(user: Option<&'a AuthenticatedUser>, args: &'a JsonValue) -> Self {
        Self {
            user,
            args,
            graphql_ctx: None,
        }
    }

    /// Attaches the active [`GraphQLContext`].
    #[must_use]
    pub fn with_graphql_ctx(mut self, ctx: &'a dyn GraphQLContext) -> Self {
        self.graphql_ctx = Some(ctx);
        self
    }
}

/// Contract implemented by policies registered in [`PolicyRegistry`]
/// (typically generated automatically by `#[meridias_beacon::policy]`).
#[async_trait]
pub trait GraphQLPolicy: Send + Sync + fmt::Debug {
    /// Exact policy name (e.g. `"PostPolicy"`).
    fn policy_name(&self) -> &str;

    /// Optional target GraphQL/ORM model name (e.g. `"Post"`).
    fn model_name(&self) -> Option<&str> {
        None
    }

    /// Authorizes a class/model-level ability without a model instance (e.g. `create`, `viewAny`).
    async fn authorize_model(&self, ability: &str, ctx: &PolicyContext<'_>) -> Result<Access> {
        let _ = ctx;
        Ok(Access::deny(format!(
            "Ability `{ability}` is not defined on policy `{}`.",
            self.policy_name()
        )))
    }

    /// Authorizes an instance-level ability against a type-erased model instance.
    async fn authorize_instance(
        &self,
        ability: &str,
        model: &(dyn Any + Send + Sync),
        ctx: &PolicyContext<'_>,
    ) -> Result<Access> {
        let _ = model;
        self.authorize_model(ability, ctx).await
    }

    /// Authorizes and optionally scopes a database query (`@canQuery` / `@can(query: true)`).
    async fn authorize_query(
        &self,
        ability: &str,
        ctx: &PolicyContext<'_>,
    ) -> Result<QueryAuthorization> {
        let access = self.authorize_model(ability, ctx).await?;
        Ok(QueryAuthorization::from_access(access, ability))
    }
}

/// Boxed future returned by closure-based gate callbacks.
pub type BoxAccessFuture<'a> = Pin<Box<dyn Future<Output = Result<Access>> + Send + 'a>>;

/// Type-erased gate ability callback receiving `(user, optional_model_instance, args)`.
pub type GateCallback = Arc<
    dyn for<'a> Fn(
            Option<&'a AuthenticatedUser>,
            Option<&'a (dyn Any + Send + Sync)>,
            &'a JsonValue,
        ) -> BoxAccessFuture<'a>
        + Send
        + Sync
        + 'static,
>;

/// Boxed future returned by closure-based `@canQuery` policy filter callbacks.
pub type BoxQueryAuthFuture<'a> =
    Pin<Box<dyn Future<Output = Result<QueryAuthorization>> + Send + 'a>>;

/// Type-erased query policy filter callback receiving `(user, args)`.
pub type QueryPolicyCallback = Arc<
    dyn for<'a> Fn(Option<&'a AuthenticatedUser>, &'a JsonValue) -> BoxQueryAuthFuture<'a>
        + Send
        + Sync
        + 'static,
>;

/// Type-erases a [`GraphQLPolicy`] for storage in `PolicyRegistration` / `RegisteredPolicy`.
#[must_use]
pub fn box_policy<P: GraphQLPolicy + 'static>(policy: P) -> Arc<dyn Any + Send + Sync> {
    let erased: Arc<dyn GraphQLPolicy> = Arc::new(policy);
    Arc::new(erased)
}

/// Extracts an `Arc<dyn GraphQLPolicy>` stored via [`box_policy`].
#[must_use]
pub fn unbox_policy(meta: &(dyn Any + Send + Sync)) -> Option<Arc<dyn GraphQLPolicy>> {
    meta.downcast_ref::<Arc<dyn GraphQLPolicy>>().map(Arc::clone)
}

/// Registry storing [`GraphQLPolicy`] instances, named closure gates, and `@canQuery`
/// query filter callbacks.
#[derive(Clone, Default)]
pub struct PolicyRegistry {
    policies: BTreeMap<String, Arc<dyn GraphQLPolicy>>,
    gates: BTreeMap<String, GateCallback>,
    query_policies: BTreeMap<(String, String), QueryPolicyCallback>,
}

impl fmt::Debug for PolicyRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PolicyRegistry")
            .field("policies", &self.policies.keys().collect::<Vec<_>>())
            .field("gates", &self.gates.keys().collect::<Vec<_>>())
            .field(
                "query_policies",
                &self.query_policies.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl PolicyRegistry {
    /// Creates an empty [`PolicyRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`PolicyRegistry`] populated from `inventory`-discovered policies.
    #[must_use]
    pub fn from_inventory() -> Self {
        let mut registry = Self::new();
        for entry in inventory::iter::<PolicyRegistration> {
            if let Some(meta) = (entry.metadata)()
                && let Some(policy) = unbox_policy(&*meta)
            {
                registry.register_policy_under(entry.name, policy);
            }
        }
        registry
    }

    /// Builds a [`PolicyRegistry`] merging `inventory` policies and explicit registrations
    /// from [`MeridiasBeaconRegistry`] (explicit wins on conflicts).
    #[must_use]
    pub fn from_meridias_beacon_registry(lighthouse: &MeridiasBeaconRegistry) -> Self {
        let mut registry = Self::from_inventory();
        for (name, entry) in &lighthouse.policies {
            if let Some(meta) = &entry.metadata
                && let Some(policy) = unbox_policy(&**meta)
            {
                registry.register_policy_under(name.clone(), policy);
            }
        }
        for (name, policy) in &lighthouse.policy_instances {
            registry.register_policy_under(name.clone(), Arc::clone(policy));
        }
        for (ability, gate) in &lighthouse.gates {
            registry.gates.insert(ability.clone(), Arc::clone(gate));
        }
        for (key, cb) in &lighthouse.query_policies {
            registry.query_policies.insert(key.clone(), Arc::clone(cb));
        }
        registry
    }

    /// Registers a [`GraphQLPolicy`] under its policy name and optional model name.
    pub fn register_policy(&mut self, policy: Arc<dyn GraphQLPolicy>) {
        let policy_name = policy.policy_name().to_owned();
        if let Some(model) = policy.model_name() {
            self.policies.insert(model.to_owned(), Arc::clone(&policy));
        } else if let Some(stripped) = policy_name.strip_suffix("Policy")
            && !stripped.is_empty()
        {
            self.policies
                .insert(stripped.to_owned(), Arc::clone(&policy));
        }
        self.policies.insert(policy_name, policy);
    }

    /// Registers a [`GraphQLPolicy`] under an explicit lookup key (plus its policy/model aliases).
    pub fn register_policy_under(
        &mut self,
        key: impl Into<String>,
        policy: Arc<dyn GraphQLPolicy>,
    ) {
        let key = key.into();
        self.register_policy(Arc::clone(&policy));
        self.policies.insert(key, policy);
    }

    /// Registers a named gate ability callback.
    pub fn register_gate(&mut self, ability: impl Into<String>, callback: GateCallback) {
        self.gates.insert(ability.into(), callback);
    }

    /// Registers a named `@canQuery` policy filter callback for `(model, ability)`.
    pub fn register_query_policy(
        &mut self,
        model: impl Into<String>,
        ability: impl Into<String>,
        callback: QueryPolicyCallback,
    ) {
        self.query_policies
            .insert((model.into(), ability.into()), callback);
    }

    /// Resolves a registered [`GraphQLPolicy`] by exact name, `"<Name>Policy"`, or stripped `"Policy"`.
    #[must_use]
    pub fn resolve_policy(&self, model_or_policy: &str) -> Option<&Arc<dyn GraphQLPolicy>> {
        if let Some(p) = self.policies.get(model_or_policy) {
            return Some(p);
        }
        let with_suffix = format!("{model_or_policy}Policy");
        if let Some(p) = self.policies.get(&with_suffix) {
            return Some(p);
        }
        if let Some(stripped) = model_or_policy.strip_suffix("Policy")
            && let Some(p) = self.policies.get(stripped)
        {
            return Some(p);
        }
        None
    }

    /// Looks up a named gate callback by ability name.
    #[must_use]
    pub fn get_gate(&self, ability: &str) -> Option<&GateCallback> {
        self.gates.get(ability)
    }

    /// Authorizes a model/class-level ability (e.g. `@canModel`, `@can` without instance).
    pub async fn authorize_model(
        &self,
        model: Option<&str>,
        ability: &str,
        ctx: &PolicyContext<'_>,
    ) -> Result<()> {
        if let Some(model_name) = model
            && let Some(policy) = self.resolve_policy(model_name)
        {
            let access = policy.authorize_model(ability, ctx).await?;
            return access_to_result(access, ability);
        }

        if let Some(gate) = self.gates.get(ability) {
            let access = gate(ctx.user, None, ctx.args).await?;
            return access_to_result(access, ability);
        }

        Err(MeridiasBeaconError::authorization(format!(
            "You are not authorized to perform `{ability}`."
        )))
    }

    /// Authorizes an instance-level ability (e.g. `@canFind`, `@can`, `@canResolved`, `@canRoot`).
    pub async fn authorize_instance(
        &self,
        model_name: Option<&str>,
        ability: &str,
        instance: &(dyn Any + Send + Sync),
        ctx: &PolicyContext<'_>,
    ) -> Result<()> {
        if let Some(name) = model_name
            && let Some(policy) = self.resolve_policy(name)
        {
            let access = policy.authorize_instance(ability, instance, ctx).await?;
            return access_to_result(access, ability);
        }

        if let Some(gate) = self.gates.get(ability) {
            let access = gate(ctx.user, Some(instance), ctx.args).await?;
            return access_to_result(access, ability);
        }

        Err(MeridiasBeaconError::authorization(format!(
            "You are not authorized to perform `{ability}`."
        )))
    }

    /// Authorizes a query-level ability (`@canQuery` / `@can(query: true)`), returning
    /// an optional [`WhereConditionNode`] to inject into the query builder.
    pub async fn authorize_query(
        &self,
        model: Option<&str>,
        ability: &str,
        ctx: &PolicyContext<'_>,
    ) -> Result<Option<WhereConditionNode>> {
        if let Some(model_name) = model {
            if let Some(cb) = self
                .query_policies
                .get(&(model_name.to_owned(), ability.to_owned()))
                .or_else(|| {
                    self.query_policies
                        .get(&(format!("{model_name}Policy"), ability.to_owned()))
                })
                .or_else(|| {
                    model_name
                        .strip_suffix("Policy")
                        .and_then(|s| self.query_policies.get(&(s.to_owned(), ability.to_owned())))
                })
            {
                let auth = cb(ctx.user, ctx.args).await?;
                return finalize_query_auth(auth, ability);
            }

            if let Some(policy) = self.resolve_policy(model_name) {
                let auth = policy.authorize_query(ability, ctx).await?;
                return finalize_query_auth(auth, ability);
            }
        }

        if let Some(cb) = self.query_policies.get(&(String::new(), ability.to_owned())) {
            let auth = cb(ctx.user, ctx.args).await?;
            return finalize_query_auth(auth, ability);
        }

        if let Some(gate) = self.gates.get(ability) {
            let access = gate(ctx.user, None, ctx.args).await?;
            access_to_result(access, ability)?;
            return Ok(None);
        }

        Err(MeridiasBeaconError::authorization(format!(
            "You are not authorized to perform `{ability}`."
        )))
    }
}

fn finalize_query_auth(auth: QueryAuthorization, ability: &str) -> Result<Option<WhereConditionNode>> {
    if auth.allowed {
        Ok(auth.where_condition)
    } else {
        let msg = auth
            .deny_message
            .unwrap_or_else(|| format!("You are not authorized to perform `{ability}`."));
        Err(MeridiasBeaconError::authorization(msg))
    }
}
