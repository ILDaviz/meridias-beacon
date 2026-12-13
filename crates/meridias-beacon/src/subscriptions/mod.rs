//! Real-time GraphQL Subscriptions (`subscriptions` feature).
//!
//! Provides:
//! - [`GraphQLSubscription`] trait (`authorize`, `filter`, `resolve`, `encode_topic`, `decode_topic`),
//!   [`Subscriber`], and [`NotFoundSubscription`].
//! - [`SubscriptionDirective`] (`@subscription`) and [`BroadcastDirective`] (`@broadcast`).
//! - [`SubscriptionStorage`] ([`CacheSubscriptionStorage`], [`RedisSubscriptionStorage`]) and
//!   [`SubscriberBatchIterator`].
//! - [`SubscriptionBroadcaster`], [`BroadcastDriverManager`], and all 4 built-in drivers:
//!   [`ReverbBroadcaster`], [`PusherBroadcaster`], [`EchoBroadcaster`] (SSE), and [`LogBroadcaster`].
//! - [`SubscriptionRegistry`], [`SubscriptionResolverProvider`], [`SubscriptionAuthorizer`],
//!   [`SubscriptionGuard`], [`SubscriptionExceptionHandler`], [`BroadcastSubscriptionJob`],
//!   [`BroadcastJobQueue`], and [`SubscriptionService`].
//! - [`SubscriptionController`] and [`SubscriptionRouter`] mounting `/graphql/subscriptions/{auth,webhook,sse/{channel}}`.

pub mod broadcasters;
pub mod directives;
pub mod http;
pub mod registry;
pub mod storage;
pub mod subscription;

pub use broadcasters::{
    BroadcastDriverManager, BroadcastRecord, EchoBroadcaster, MERIDIAS_BEACON_SUBSCRIPTION_EVENT,
    LogBroadcaster, PusherBroadcaster, PusherTransportFn, ReverbBroadcaster, SseEvent,
    SubscriptionBroadcaster, extract_vacated_channels, verify_pusher_webhook_signature,
};
pub use directives::{
    BROADCAST_DIRECTIVE_SDL, BroadcastDirective, SUBSCRIPTION_DIRECTIVE_SDL, SubscriptionDirective,
};
pub use http::{ChannelAuthRequest, SubscriptionController, SubscriptionRouter};
pub use registry::{
    BoxBroadcastExecFuture, BroadcastExecutionFn, BroadcastJobQueue, BroadcastSubscriptionJob,
    DefaultSubscriptionExceptionHandler, SubscriptionAuthorizer, SubscriptionExceptionHandler,
    SubscriptionGuard, SubscriptionRegistry, SubscriptionResolverProvider, SubscriptionService,
    build_subscription_extensions,
};
pub use storage::{
    CacheSubscriptionStorage, RedisSubscriptionStorage, SubscriberBatchIterator,
    SubscriptionStorage,
};
pub use subscription::{
    GraphQLSubscription, NotFoundSubscription, RegisteredSubscription, Subscriber,
    box_subscription, unbox_subscription,
};
