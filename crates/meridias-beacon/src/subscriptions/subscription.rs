//! Core GraphQL subscription contracts: [`GraphQLSubscription`], [`Subscriber`],
//! [`NotFoundSubscription`], [`RegisteredSubscription`], and type-erasure helpers.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::Result;
use crate::execution::{
    ContextSerializer, GraphQLContext, ResolveInfo, ResolvedValue, SerializesContext,
};

static CHANNEL_SEQ: AtomicU64 = AtomicU64::new(1);

/// Persisted state representing a single active GraphQL subscription client.
///
/// Stored in [`crate::subscriptions::SubscriptionStorage`] during the initial
/// `subscription { ... }` handshake and reloaded when `@broadcast` fires.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Subscriber {
    /// Unique private channel name assigned to this subscriber (e.g. `"private-beacon-postUpdated-1"`).
    pub channel: String,
    /// Encoded subscription topic key used to group subscribers (e.g. `"POST_UPDATED"`).
    pub topic: String,
    /// Exact GraphQL `Subscription` field name (e.g. `"postUpdated"`).
    pub field_name: String,
    /// Original executable GraphQL subscription query string.
    pub query: String,
    /// Optional GraphQL operation name.
    pub operation_name: Option<String>,
    /// Optional GraphQL variables map supplied at subscribe time.
    pub variables: Option<JsonMap<String, JsonValue>>,
    /// Serialized execution context (from [`ContextSerializer`]) captured at subscribe time.
    pub serialized_context: String,
    /// Coerced subscription field arguments.
    pub args: BTreeMap<String, JsonValue>,
}

impl Subscriber {
    /// Generates a unique, Reverb/Pusher-compliant private channel name for `field_name`.
    #[must_use]
    pub fn unique_channel_name(field_name: &str) -> String {
        let seq = CHANNEL_SEQ.fetch_add(1, Ordering::Relaxed);
        let sanitized: String = field_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("private-beacon-{sanitized}-{seq}")
    }

    /// Creates a new [`Subscriber`] with an auto-generated unique channel name and
    /// serialized `context`.
    pub fn from_context(
        field_name: impl Into<String>,
        topic: impl Into<String>,
        query: impl Into<String>,
        operation_name: Option<String>,
        variables: Option<JsonMap<String, JsonValue>>,
        context: &dyn GraphQLContext,
        args: BTreeMap<String, JsonValue>,
    ) -> Result<Self> {
        let serialized_context = ContextSerializer.serialize(context)?;
        Ok(Self::new(
            field_name,
            topic,
            query,
            operation_name,
            variables,
            serialized_context,
            args,
        ))
    }

    /// Creates a new [`Subscriber`] with an auto-generated unique channel name.
    #[must_use]
    pub fn new(
        field_name: impl Into<String>,
        topic: impl Into<String>,
        query: impl Into<String>,
        operation_name: Option<String>,
        variables: Option<JsonMap<String, JsonValue>>,
        serialized_context: String,
        args: BTreeMap<String, JsonValue>,
    ) -> Self {
        let field_name = field_name.into();
        let channel = Self::unique_channel_name(&field_name);
        Self {
            channel,
            topic: topic.into(),
            field_name,
            query: query.into(),
            operation_name,
            variables,
            serialized_context,
            args,
        }
    }

    /// Restores the [`GraphQLContext`] captured when this subscriber subscribed.
    pub fn restore_context(&self) -> Result<Arc<dyn GraphQLContext>> {
        ContextSerializer.unserialize(&self.serialized_context)
    }
}

/// Contract implemented by real-time GraphQL subscription definitions
/// (registered via `#[meridias_beacon::subscription]` or `MeridiasBeaconServiceProvider::register_subscription`).
///
/// Mirrors `Nuwave\Lighthouse\Schema\Types\GraphQLSubscription`.
#[async_trait]
pub trait GraphQLSubscription: Send + Sync + fmt::Debug {
    /// Exact registered name for this subscription (matches field name or `@subscription(class: "...")`).
    fn name(&self) -> &str;

    /// Determines whether the subscribing client is authorized to subscribe to this channel.
    async fn authorize(&self, subscriber: &Subscriber, ctx: &dyn GraphQLContext) -> Result<bool>;

    /// Determines whether an already-authorized `subscriber` should receive a broadcast for `root`.
    async fn filter(&self, subscriber: &Subscriber, root: &JsonValue) -> Result<bool>;

    /// Resolves the GraphQL field value for a broadcast payload `root`.
    ///
    /// Defaults to converting `root` directly into [`ResolvedValue::from_json`].
    async fn resolve(
        &self,
        root: &JsonValue,
        info: &ResolveInfo,
        ctx: &dyn GraphQLContext,
    ) -> Result<ResolvedValue> {
        let _ = (info, ctx);
        Ok(ResolvedValue::from_json(root.clone()))
    }

    /// Encodes the subscription topic key from `subscriber` during the subscribe handshake.
    fn encode_topic(&self, subscriber: &Subscriber) -> String {
        subscriber.field_name.to_ascii_uppercase()
    }

    /// Decodes the subscription topic key when broadcasting `root` for `field_name`.
    fn decode_topic(&self, field_name: &str, _root: &JsonValue) -> String {
        field_name.to_ascii_uppercase()
    }
}

/// Fallback subscription used when a `Subscription` field references an unregistered
/// subscription class; rejects all authorizations and filters out all broadcasts.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\NotFoundSubscription`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NotFoundSubscription;

#[async_trait]
impl GraphQLSubscription for NotFoundSubscription {
    fn name(&self) -> &str {
        "NotFoundSubscription"
    }

    async fn authorize(&self, _subscriber: &Subscriber, _ctx: &dyn GraphQLContext) -> Result<bool> {
        Ok(false)
    }

    async fn filter(&self, _subscriber: &Subscriber, _root: &JsonValue) -> Result<bool> {
        Ok(false)
    }
}

/// Trait implemented by subscriptions registered via `#[meridias_beacon::subscription]`
/// or `MeridiasBeaconServiceProvider::register_subscription::<S>()`.
pub trait RegisteredSubscription: Send + Sync + 'static {
    /// Exact subscription registration name.
    fn subscription_name() -> &'static str;

    /// Optional type-erased [`GraphQLSubscription`] instance.
    fn subscription_metadata() -> Option<Arc<dyn Any + Send + Sync>> {
        None
    }
}

/// Type-erases a [`GraphQLSubscription`] for storage in `SubscriptionRegistration`.
#[must_use]
pub fn box_subscription<S: GraphQLSubscription + 'static>(
    subscription: S,
) -> Arc<dyn Any + Send + Sync> {
    let erased: Arc<dyn GraphQLSubscription> = Arc::new(subscription);
    Arc::new(erased)
}

/// Extracts an `Arc<dyn GraphQLSubscription>` previously boxed via [`box_subscription`].
#[must_use]
pub fn unbox_subscription(meta: &(dyn Any + Send + Sync)) -> Option<Arc<dyn GraphQLSubscription>> {
    meta.downcast_ref::<Arc<dyn GraphQLSubscription>>()
        .map(Arc::clone)
}
