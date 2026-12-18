//! Execution context (`GraphQLContext`, `HttpGraphQLContext`, `UserGraphQLContext`),
//! context creation/serialization, and `ResolverProvider`.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::auth::AuthenticatedUser;
use crate::error::{MeridiasBeaconError, Result};
use crate::provider::MeridiasBeaconRegistry;

use super::schema::{FieldResolverFn, ResolveInfo};
use super::value::{GraphQLObject, ResolvedValue};

/// Uploaded file payload extracted from a GraphQL Multipart Request (`operations` + `map`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedPart {
    /// Original filename from the multipart `Content-Disposition`, if provided.
    pub filename: Option<String>,
    /// MIME content type, if provided.
    pub content_type: Option<String>,
    /// Raw uploaded bytes.
    pub bytes: Vec<u8>,
}

/// Incoming request metadata passed to [`CreatesContext`] when building a [`GraphQLContext`].
#[derive(Debug, Clone, Default)]
pub struct ContextRequest {
    /// HTTP headers from the incoming request.
    pub headers: HeaderMap,
    /// HTTP method (e.g. `"POST"` or `"GET"`).
    pub method: String,
    /// Request URI path.
    pub uri: String,
    /// Optional authenticated user identifier.
    pub user_id: Option<String>,
    /// Optional type-erased authenticated user object.
    pub user: Option<Arc<dyn Any + Send + Sync>>,
    /// Multipart uploaded parts keyed by GraphQL variable path or part name.
    pub uploads: BTreeMap<String, UploadedPart>,
    /// Arbitrary initial context attributes.
    pub attributes: BTreeMap<String, JsonValue>,
}

impl ContextRequest {
    /// Attaches an [`AuthenticatedUser`] to this request, syncing `user_id` and `auth_guard`.
    #[must_use]
    pub fn with_authenticated_user(mut self, user: AuthenticatedUser) -> Self {
        self.user_id = Some(user.id.clone());
        if !user.guard.is_empty() {
            self.attributes
                .insert("auth_guard".to_owned(), JsonValue::String(user.guard.clone()));
        }
        self.user = Some(Arc::new(user));
        self
    }

    /// Attaches a typed [`GraphQLObject`] user to this request as an [`AuthenticatedUser`].
    #[must_use]
    pub fn with_user_object<U: GraphQLObject + 'static>(
        self,
        id: impl Into<String>,
        guard: impl Into<String>,
        user: U,
    ) -> Self {
        self.with_authenticated_user(AuthenticatedUser::from_object(id, guard, user))
    }

    /// Extracts an attached [`AuthenticatedUser`], if present.
    #[must_use]
    pub fn authenticated_user(&self) -> Option<&AuthenticatedUser> {
        self.user
            .as_deref()
            .and_then(|any| any.downcast_ref::<AuthenticatedUser>())
    }
}

/// Shared execution context passed across resolvers, field middleware, and directives.
pub trait GraphQLContext: Send + Sync + fmt::Debug {
    /// Returns the authenticated user identifier, if any.
    fn user_id(&self) -> Option<&str>;

    /// Returns the type-erased authenticated user object, if any.
    fn user(&self) -> Option<&(dyn Any + Send + Sync)>;

    /// Returns the structured [`AuthenticatedUser`] if attached to `user()`.
    fn authenticated_user(&self) -> Option<&AuthenticatedUser> {
        self.user()
            .and_then(|any| any.downcast_ref::<AuthenticatedUser>())
    }

    /// Returns the explicit authentication guard name associated with this context, if any.
    fn auth_guard(&self) -> Option<&str> {
        self.authenticated_user()
            .map(|u| u.guard.as_str())
            .filter(|g| !g.is_empty())
            .or_else(|| self.attribute("auth_guard").and_then(JsonValue::as_str))
    }

    /// Returns HTTP request headers when executing in an HTTP context.
    fn request_headers(&self) -> Option<&HeaderMap> {
        None
    }

    /// Returns the HTTP method (if available).
    fn request_method(&self) -> Option<&str> {
        None
    }

    /// Returns the HTTP request URI (if available).
    fn request_uri(&self) -> Option<&str> {
        None
    }

    /// Returns uploaded multipart files keyed by variable path / part name.
    fn uploads(&self) -> &BTreeMap<String, UploadedPart>;

    /// Returns custom context attributes (populated by middleware, `@auth`, etc.).
    fn attributes(&self) -> &BTreeMap<String, JsonValue>;

    /// Looks up a single attribute by exact key.
    fn attribute(&self, key: &str) -> Option<&JsonValue> {
        self.attributes().get(key)
    }

    /// Downcasts the concrete context implementation.
    fn as_any(&self) -> &dyn Any;
}

/// Context used for non-HTTP / programmatic GraphQL executions (tests, CLI, background jobs).
#[derive(Debug, Clone, Default)]
pub struct UserGraphQLContext {
    /// Authenticated user identifier, if any.
    pub user_id: Option<String>,
    /// Optional type-erased authenticated user model/struct.
    pub user: Option<Arc<dyn Any + Send + Sync>>,
    /// Uploaded multipart parts (typically empty outside HTTP).
    pub uploads: BTreeMap<String, UploadedPart>,
    /// Custom context attributes.
    pub attributes: BTreeMap<String, JsonValue>,
}

impl UserGraphQLContext {
    /// Creates an empty [`UserGraphQLContext`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches an authenticated user identifier.
    #[must_use]
    pub fn with_user_id(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    /// Attaches a typed authenticated user object.
    #[must_use]
    pub fn with_user<U: Send + Sync + 'static>(mut self, user: U) -> Self {
        self.user = Some(Arc::new(user));
        self
    }

    /// Attaches a structured [`AuthenticatedUser`] to this context, syncing `user_id` and `auth_guard`.
    #[must_use]
    pub fn with_authenticated_user(mut self, user: AuthenticatedUser) -> Self {
        self.user_id = Some(user.id.clone());
        if !user.guard.is_empty() {
            self.attributes
                .insert("auth_guard".to_owned(), JsonValue::String(user.guard.clone()));
        }
        self.user = Some(Arc::new(user));
        self
    }

    /// Attaches a typed [`GraphQLObject`] user wrapped as an [`AuthenticatedUser`].
    #[must_use]
    pub fn with_user_object<U: GraphQLObject + 'static>(
        self,
        id: impl Into<String>,
        guard: impl Into<String>,
        user: U,
    ) -> Self {
        self.with_authenticated_user(AuthenticatedUser::from_object(id, guard, user))
    }

    /// Sets the explicit guard name attribute (`"auth_guard"`).
    #[must_use]
    pub fn with_guard(mut self, guard: impl Into<String>) -> Self {
        self.attributes
            .insert("auth_guard".to_owned(), JsonValue::String(guard.into()));
        self
    }

    /// Inserts an attribute into the context.
    #[must_use]
    pub fn with_attribute(mut self, key: impl Into<String>, value: JsonValue) -> Self {
        self.attributes.insert(key.into(), value);
        self
    }
}

impl GraphQLContext for UserGraphQLContext {
    fn user_id(&self) -> Option<&str> {
        self.user_id.as_deref()
    }

    fn user(&self) -> Option<&(dyn Any + Send + Sync)> {
        self.user.as_deref()
    }

    fn uploads(&self) -> &BTreeMap<String, UploadedPart> {
        &self.uploads
    }

    fn attributes(&self) -> &BTreeMap<String, JsonValue> {
        &self.attributes
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// HTTP-backed GraphQL execution context holding headers, method, URI, user, and uploads.
#[derive(Debug, Clone, Default)]
pub struct HttpGraphQLContext {
    /// HTTP headers of the incoming request.
    pub headers: HeaderMap,
    /// HTTP method (`"POST"` or `"GET"`).
    pub method: String,
    /// Request URI path (e.g. `"/graphql"`).
    pub uri: String,
    /// Authenticated user identifier, if resolved by authentication middleware.
    pub user_id: Option<String>,
    /// Optional type-erased authenticated user model/struct.
    pub user: Option<Arc<dyn Any + Send + Sync>>,
    /// Uploaded multipart parts keyed by GraphQL variable path.
    pub uploads: BTreeMap<String, UploadedPart>,
    /// Custom context attributes.
    pub attributes: BTreeMap<String, JsonValue>,
}

impl HttpGraphQLContext {
    /// Builds an [`HttpGraphQLContext`] from a [`ContextRequest`].
    #[must_use]
    pub fn from_request(req: ContextRequest) -> Self {
        Self {
            headers: req.headers,
            method: req.method,
            uri: req.uri,
            user_id: req.user_id,
            user: req.user,
            uploads: req.uploads,
            attributes: req.attributes,
        }
    }

    /// Attaches a structured [`AuthenticatedUser`] to this HTTP context.
    #[must_use]
    pub fn with_authenticated_user(mut self, user: AuthenticatedUser) -> Self {
        self.user_id = Some(user.id.clone());
        if !user.guard.is_empty() {
            self.attributes
                .insert("auth_guard".to_owned(), JsonValue::String(user.guard.clone()));
        }
        self.user = Some(Arc::new(user));
        self
    }

    /// Attaches a typed [`GraphQLObject`] user wrapped as an [`AuthenticatedUser`].
    #[must_use]
    pub fn with_user_object<U: GraphQLObject + 'static>(
        self,
        id: impl Into<String>,
        guard: impl Into<String>,
        user: U,
    ) -> Self {
        self.with_authenticated_user(AuthenticatedUser::from_object(id, guard, user))
    }

    /// Sets the explicit guard name attribute (`"auth_guard"`).
    #[must_use]
    pub fn with_guard(mut self, guard: impl Into<String>) -> Self {
        self.attributes
            .insert("auth_guard".to_owned(), JsonValue::String(guard.into()));
        self
    }
}

impl GraphQLContext for HttpGraphQLContext {
    fn user_id(&self) -> Option<&str> {
        self.user_id.as_deref()
    }

    fn user(&self) -> Option<&(dyn Any + Send + Sync)> {
        self.user.as_deref()
    }

    fn request_headers(&self) -> Option<&HeaderMap> {
        Some(&self.headers)
    }

    fn request_method(&self) -> Option<&str> {
        if self.method.is_empty() {
            None
        } else {
            Some(&self.method)
        }
    }

    fn request_uri(&self) -> Option<&str> {
        if self.uri.is_empty() {
            None
        } else {
            Some(&self.uri)
        }
    }

    fn uploads(&self) -> &BTreeMap<String, UploadedPart> {
        &self.uploads
    }

    fn attributes(&self) -> &BTreeMap<String, JsonValue> {
        &self.attributes
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Factory contract creating a [`GraphQLContext`] for each incoming GraphQL operation.
#[async_trait]
pub trait CreatesContext: Send + Sync + fmt::Debug {
    /// Generates a [`GraphQLContext`] from an optional [`ContextRequest`].
    async fn generate(&self, request: Option<&ContextRequest>) -> Result<Arc<dyn GraphQLContext>>;
}

/// Default [`CreatesContext`] producing [`HttpGraphQLContext`] when a [`ContextRequest`]
/// is supplied or [`UserGraphQLContext`] otherwise.
#[derive(Debug, Default, Clone, Copy)]
pub struct ContextFactory;

#[async_trait]
impl CreatesContext for ContextFactory {
    async fn generate(&self, request: Option<&ContextRequest>) -> Result<Arc<dyn GraphQLContext>> {
        match request {
            Some(req) => Ok(Arc::new(HttpGraphQLContext::from_request(req.clone()))),
            None => Ok(Arc::new(UserGraphQLContext::new())),
        }
    }
}

/// Contract for serializing and restoring a [`GraphQLContext`] across queued jobs
/// (used by `@async` mutations and queued subscription broadcasts).
pub trait SerializesContext: Send + Sync + fmt::Debug {
    /// Serializes `context` into a portable string representation.
    fn serialize(&self, context: &dyn GraphQLContext) -> Result<String>;

    /// Restores a [`GraphQLContext`] from a previously serialized payload.
    fn unserialize(&self, serialized: &str) -> Result<Arc<dyn GraphQLContext>>;
}

#[derive(Debug, Serialize, Deserialize)]
struct SerializedContextPayload {
    user_id: Option<String>,
    method: Option<String>,
    uri: Option<String>,
    headers: BTreeMap<String, String>,
    attributes: BTreeMap<String, JsonValue>,
}

/// Default JSON-based [`SerializesContext`] implementation.
#[derive(Debug, Default, Clone, Copy)]
pub struct ContextSerializer;

impl SerializesContext for ContextSerializer {
    fn serialize(&self, context: &dyn GraphQLContext) -> Result<String> {
        let mut headers = BTreeMap::new();
        if let Some(header_map) = context.request_headers() {
            for (name, val) in header_map {
                if let Ok(text) = val.to_str() {
                    headers.insert(name.as_str().to_owned(), text.to_owned());
                }
            }
        }

        let mut attributes = context.attributes().clone();
        if let Some(guard) = context.auth_guard() {
            attributes
                .entry("auth_guard".to_owned())
                .or_insert_with(|| JsonValue::String(guard.to_owned()));
        }

        let payload = SerializedContextPayload {
            user_id: context.user_id().map(str::to_owned),
            method: context.request_method().map(str::to_owned),
            uri: context.request_uri().map(str::to_owned),
            headers,
            attributes,
        };
        Ok(serde_json::to_string(&payload)?)
    }

    fn unserialize(&self, serialized: &str) -> Result<Arc<dyn GraphQLContext>> {
        let payload: SerializedContextPayload = serde_json::from_str(serialized)?;
        if payload.method.is_some() || payload.uri.is_some() || !payload.headers.is_empty() {
            let mut header_map = HeaderMap::new();
            for (k, v) in payload.headers {
                if let (Ok(name), Ok(val)) = (
                    http::HeaderName::from_bytes(k.as_bytes()),
                    http::HeaderValue::from_str(&v),
                ) {
                    header_map.insert(name, val);
                }
            }
            Ok(Arc::new(HttpGraphQLContext {
                headers: header_map,
                method: payload.method.unwrap_or_default(),
                uri: payload.uri.unwrap_or_default(),
                user_id: payload.user_id,
                user: None,
                uploads: BTreeMap::new(),
                attributes: payload.attributes,
            }))
        } else {
            Ok(Arc::new(UserGraphQLContext {
                user_id: payload.user_id,
                user: None,
                uploads: BTreeMap::new(),
                attributes: payload.attributes,
            }))
        }
    }
}

/// Resolves registered field resolvers by coordinate (`"Type.field"`) or explicit key.
#[derive(Clone, Default)]
pub struct ResolverProvider {
    resolvers: std::collections::HashMap<String, FieldResolverFn>,
    has_qualified: bool,
}

impl fmt::Debug for ResolverProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolverProvider")
            .field("resolvers", &self.resolvers.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ResolverProvider {
    /// Creates an empty [`ResolverProvider`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Populates a [`ResolverProvider`] from a [`MeridiasBeaconRegistry`].
    #[must_use]
    pub fn from_registry(registry: &MeridiasBeaconRegistry) -> Self {
        let mut provider = Self::new();
        for (name, callback) in &registry.resolvers {
            let cb = Arc::clone(callback);
            let wrapped: FieldResolverFn = Arc::new(move |_root, info| {
                let cb = Arc::clone(&cb);
                let args_json = JsonValue::Object(info.args.into_iter().collect());
                Box::pin(async move {
                    let val = cb(args_json).await?;
                    Ok(ResolvedValue::from_json(val))
                })
            });
            provider.register_fn(name.clone(), wrapped);
        }
        for (name, resolver) in &registry.field_resolvers {
            provider.register_fn(name.clone(), Arc::clone(resolver));
        }
        provider
    }

    /// Registers (or overrides) an async field resolver under `key`.
    pub fn register<F, Fut>(&mut self, key: impl Into<String>, resolver: F)
    where
        F: Fn(ResolvedValue, ResolveInfo) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<ResolvedValue>> + Send + 'static,
    {
        self.register_fn(key, Arc::new(move |root, info| Box::pin(resolver(root, info))));
    }

    /// Registers a pre-boxed [`FieldResolverFn`] under `key`.
    pub fn register_fn(&mut self, key: impl Into<String>, resolver: FieldResolverFn) {
        let key = key.into();
        if key.contains('.') {
            self.has_qualified = true;
        }
        self.resolvers.insert(key, resolver);
    }

    /// Returns `true` when no custom field resolvers are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.resolvers.is_empty()
    }

    /// Looks up a resolver by `"ParentType.fieldName"` coordinate or exact `field_name`.
    #[must_use]
    pub fn provide(&self, parent_type: &str, field_name: &str) -> Option<&FieldResolverFn> {
        if self.resolvers.is_empty() {
            return None;
        }
        if self.has_qualified {
            let coord = format!("{parent_type}.{field_name}");
            if let Some(found) = self.resolvers.get(&coord) {
                return Some(found);
            }
        }
        self.resolvers.get(field_name)
    }

    /// Looks up a resolver by exact registered key (e.g. `@field(resolver: "...")`).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&FieldResolverFn> {
        self.resolvers.get(key)
    }

    /// Returns all registered resolver keys.
    #[must_use]
    pub fn keys(&self) -> Vec<&str> {
        self.resolvers.keys().map(String::as_str).collect()
    }
}

/// Convenience helper for downcasting a typed user from [`GraphQLContext`].
#[must_use]
pub fn context_user<U: 'static>(ctx: &dyn GraphQLContext) -> Option<&U> {
    ctx.user().and_then(|any| any.downcast_ref::<U>())
}

/// Context wrapper overlaying an [`AuthenticatedUser`] onto an existing [`GraphQLContext`]
/// when field-level guards (`@guard`, `@auth`, `@whereAuth`, `@can*`, `@cache(private: true)`)
/// authenticate lazily during execution.
#[derive(Debug)]
pub(crate) struct AuthenticatedContextWrapper {
    inner: Arc<dyn GraphQLContext>,
    auth_user: AuthenticatedUser,
}

impl AuthenticatedContextWrapper {
    #[must_use]
    pub(crate) fn new(inner: Arc<dyn GraphQLContext>, auth_user: AuthenticatedUser) -> Self {
        Self { inner, auth_user }
    }
}

impl GraphQLContext for AuthenticatedContextWrapper {
    fn user_id(&self) -> Option<&str> {
        Some(self.auth_user.id.as_str())
    }

    fn user(&self) -> Option<&(dyn Any + Send + Sync)> {
        Some(&self.auth_user)
    }

    fn auth_guard(&self) -> Option<&str> {
        if self.auth_user.guard.is_empty() {
            self.inner.auth_guard()
        } else {
            Some(self.auth_user.guard.as_str())
        }
    }

    fn request_headers(&self) -> Option<&HeaderMap> {
        self.inner.request_headers()
    }

    fn request_method(&self) -> Option<&str> {
        self.inner.request_method()
    }

    fn request_uri(&self) -> Option<&str> {
        self.inner.request_uri()
    }

    fn uploads(&self) -> &BTreeMap<String, UploadedPart> {
        self.inner.uploads()
    }

    fn attributes(&self) -> &BTreeMap<String, JsonValue> {
        self.inner.attributes()
    }

    fn attribute(&self, key: &str) -> Option<&JsonValue> {
        self.inner.attribute(key)
    }

    fn as_any(&self) -> &dyn Any {
        self.inner.as_any()
    }
}

/// Ensures [`MeridiasBeaconError`] is reported cleanly when a context user is required.
pub fn require_context_user<U: 'static>(ctx: &dyn GraphQLContext) -> Result<&U> {
    context_user::<U>(ctx)
        .ok_or_else(|| MeridiasBeaconError::authentication("Unauthenticated"))
}
