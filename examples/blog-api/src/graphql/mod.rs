//! GraphQL schema provider, bearer guard, and real-time subscriptions.

pub mod subscriptions;

use std::sync::Arc;

use laravel::config::broadcasting::Reverb as ReverbSettings;
use laravel::db::col;
use meridias_beacon::auth::AuthenticatedUser;
use meridias_beacon::config::{SecurityConfig, SubscriptionsConfig};
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::execution::GraphQLContext;
use meridias_beacon::provider::MeridiasBeaconServiceProvider;
use meridias_beacon::subscriptions::ReverbBroadcaster;

use crate::models::{Comment, Post, Tag, User};
use crate::policies::PostPolicy;
use subscriptions::PostPublishedSubscription;

/// Embedded GraphQL SDL loaded from `graphql/schema.graphql`.
///
/// Compiled and expanded by `SchemaBuilder` at provider boot so `_` placeholders
/// (`@whereConditions`, `@whereHasConditions`, `@orderBy`) and `@paginate` are
/// rewritten prior to validation.
pub const BLOG_SCHEMA_SDL: &str = include_str!("../../graphql/schema.graphql");

/// Authenticates a caller via the `Authorization: Bearer <token>` header against `users.api_token`.
pub async fn authenticate_bearer_from_ctx(
    ctx: &dyn GraphQLContext,
) -> meridias_beacon::Result<Option<User>> {
    let Some(token) = ctx
        .request_headers()
        .and_then(|h| h.get("authorization"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::to_owned)
    else {
        return Ok(None);
    };

    User::query()
        .filter(col("api_token").eq(token))
        .first()
        .await
        .map_err(|e| MeridiasBeaconError::Execution(e.to_string()))
}

/// Builds the [`MeridiasBeaconServiceProvider`] configured for the Blog API.
#[must_use]
pub fn blog_beacon_provider() -> MeridiasBeaconServiceProvider {
    let reverb = ReverbBroadcaster::new(ReverbSettings::new(
        "blog-app",
        "blog-reverb-key",
        "blog-reverb-secret",
    ));

    MeridiasBeaconServiceProvider::new()
        .schema_sdl(BLOG_SCHEMA_SDL)
        .guards(vec!["bearer".to_owned()])
        .security(SecurityConfig {
            max_query_complexity: 250,
            max_query_depth: 7,
            disable_introspection: false,
            ..Default::default()
        })
        .subscriptions(SubscriptionsConfig {
            broadcaster: "reverb".to_owned(),
            storage: "cache".to_owned(),
            version: 2,
            queue_broadcasts: false,
            ..Default::default()
        })
        .with_subscription_broadcaster(Arc::new(reverb))
        .register_guard_fn("bearer", |ctx| {
            Box::pin(async move {
                let user = authenticate_bearer_from_ctx(ctx).await?;
                Ok(user.map(|u| AuthenticatedUser::from_object(u.id.to_string(), "bearer", u)))
            })
        })
        .register_model::<User>()
        .register_model::<Post>()
        .register_model::<Comment>()
        .register_model::<Tag>()
        .register_policy::<PostPolicy>()
        .register_subscription::<PostPublishedSubscription>()
}
