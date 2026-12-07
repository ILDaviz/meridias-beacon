//! Real-time Reverb subscription for newly published or updated posts.

use std::sync::Arc;

use async_trait::async_trait;
use laravel::db::col;
use meridias_beacon::error::MeridiasBeaconError;
use meridias_beacon::execution::{GraphQLContext, ResolveInfo, ResolvedValue};
use meridias_beacon::subscriptions::{GraphQLSubscription, Subscriber};
use serde_json::Value as JsonValue;

use crate::graphql::authenticate_bearer_from_ctx;
use crate::models::Post;

/// Real-time Reverb subscription for newly published or updated posts.
#[derive(Debug, Clone, Default)]
#[meridias_beacon::subscription(name = "postPublished")]
pub struct PostPublishedSubscription;

#[async_trait]
impl GraphQLSubscription for PostPublishedSubscription {
    fn name(&self) -> &str {
        "postPublished"
    }

    async fn authorize(
        &self,
        _subscriber: &Subscriber,
        ctx: &dyn GraphQLContext,
    ) -> meridias_beacon::Result<bool> {
        if ctx.user_id().is_some() {
            return Ok(true);
        }
        Ok(authenticate_bearer_from_ctx(ctx).await?.is_some())
    }

    async fn filter(
        &self,
        subscriber: &Subscriber,
        root: &JsonValue,
    ) -> meridias_beacon::Result<bool> {
        let is_published = root
            .get("published")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        if !is_published {
            return Ok(false);
        }
        if let Some(target_author) = subscriber.args.get("authorId").and_then(JsonValue::as_i64) {
            return Ok(root.get("author_id").and_then(JsonValue::as_i64) == Some(target_author));
        }
        Ok(true)
    }

    async fn resolve(
        &self,
        root: &JsonValue,
        _info: &ResolveInfo,
        _ctx: &dyn GraphQLContext,
    ) -> meridias_beacon::Result<ResolvedValue> {
        if let Some(id) = root
            .get("id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            && let Some(post) = Post::query()
                .filter(col("id").eq(id))
                .first()
                .await
                .map_err(|e| MeridiasBeaconError::Execution(e.to_string()))?
        {
            return Ok(ResolvedValue::Object(Arc::new(post)));
        }
        Ok(ResolvedValue::from_json(root.clone()))
    }

    fn encode_topic(&self, subscriber: &Subscriber) -> String {
        if let Some(author_id) = subscriber.args.get("authorId").and_then(JsonValue::as_i64) {
            format!("POST_PUBLISHED:{author_id}")
        } else {
            "POST_PUBLISHED".to_owned()
        }
    }

    fn decode_topic(&self, _field_name: &str, root: &JsonValue) -> String {
        if let Some(author_id) = root.get("author_id").and_then(JsonValue::as_i64) {
            format!("POST_PUBLISHED:{author_id}")
        } else {
            "POST_PUBLISHED".to_owned()
        }
    }
}
