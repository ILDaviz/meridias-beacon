//! Subscription registry, resolver provider, channel authorizer, guard,
//! exception handler, [`BroadcastSubscriptionJob`], and [`SubscriptionService`].

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use apollo_compiler::ast::FieldDefinition;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

use crate::config::SubscriptionsConfig;
use crate::error::{MeridiasBeaconError, Result};
use crate::execution::GraphQLContext;
use crate::provider::{MeridiasBeaconRegistry, SubscriptionRegistration};

use super::broadcasters::{BroadcastDriverManager, SubscriptionBroadcaster};
use super::directives::SubscriptionDirective;
use super::storage::{CacheSubscriptionStorage, RedisSubscriptionStorage, SubscriptionStorage};
use super::subscription::{
    GraphQLSubscription, NotFoundSubscription, Subscriber, unbox_subscription,
};

/// Boxed future returned by a subscription query re-execution callback.
pub type BoxBroadcastExecFuture = Pin<Box<dyn Future<Output = Result<JsonValue>> + Send>>;

/// Callback executing a [`Subscriber`]'s GraphQL subscription document against a broadcast
/// root payload and returning the serialized GraphQL JSON response (`{"data": ...}`).
pub type BroadcastExecutionFn =
    Arc<dyn Fn(Subscriber, JsonValue) -> BoxBroadcastExecFuture + Send + Sync + 'static>;

/// Contract handling errors occurring during subscription channel authorization
/// or broadcast fan-out so a single failing subscriber does not abort a batch.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\Contracts\SubscriptionExceptionHandler`.
pub trait SubscriptionExceptionHandler: Send + Sync + fmt::Debug {
    /// Handles an error raised during subscription channel authorization.
    fn handle_auth_error(&self, channel: &str, error: &MeridiasBeaconError);

    /// Handles an error raised while filtering, resolving, or broadcasting to a subscriber.
    fn handle_broadcast_error(&self, subscriber: &Subscriber, error: &MeridiasBeaconError);
}

const DEFAULT_MAX_RECORDED_SUB_ERRORS: usize = 1024;

/// Default [`SubscriptionExceptionHandler`] logging errors via `tracing` and recording
/// recent error messages (bounded to 1024 entries) for diagnostics.
#[derive(Debug, Clone, Default)]
pub struct DefaultSubscriptionExceptionHandler {
    recorded: Arc<Mutex<VecDeque<String>>>,
}

impl DefaultSubscriptionExceptionHandler {
    /// Creates a new [`DefaultSubscriptionExceptionHandler`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns recorded error messages (useful in tests).
    #[must_use]
    pub fn recorded_errors(&self) -> Vec<String> {
        self.recorded
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn push_recorded(&self, msg: String) {
        if let Ok(mut g) = self.recorded.lock() {
            if g.len() >= DEFAULT_MAX_RECORDED_SUB_ERRORS {
                g.pop_front();
            }
            g.push_back(msg);
        }
    }
}

impl SubscriptionExceptionHandler for DefaultSubscriptionExceptionHandler {
    fn handle_auth_error(&self, channel: &str, error: &MeridiasBeaconError) {
        let msg = format!("Subscription auth error on `{channel}`: {error}");
        tracing::warn!("{msg}");
        self.push_recorded(msg);
    }

    fn handle_broadcast_error(&self, subscriber: &Subscriber, error: &MeridiasBeaconError) {
        let msg = format!(
            "Subscription broadcast error on channel `{}` (topic `{}`): {error}",
            subscriber.channel, subscriber.topic
        );
        tracing::error!("{msg}");
        self.push_recorded(msg);
    }
}

/// Registry storing all registered [`GraphQLSubscription`] implementations from
/// `inventory` auto-discovery and explicit provider registrations, falling back to
/// [`NotFoundSubscription`] when a field is unregistered.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\SubscriptionRegistry`.
#[derive(Debug, Clone, Default)]
pub struct SubscriptionRegistry {
    subscriptions: BTreeMap<String, Arc<dyn GraphQLSubscription>>,
}

impl SubscriptionRegistry {
    /// Creates an empty [`SubscriptionRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`SubscriptionRegistry`] populated from `inventory`-discovered subscriptions.
    #[must_use]
    pub fn from_inventory() -> Self {
        let mut registry = Self::new();
        for entry in inventory::iter::<SubscriptionRegistration> {
            if let Some(meta) = (entry.metadata)()
                && let Some(sub) = unbox_subscription(&*meta)
            {
                registry.register_under(entry.name, sub);
            }
        }
        registry
    }

    /// Creates a [`SubscriptionRegistry`] merging `inventory` discoveries with explicit
    /// registrations from [`MeridiasBeaconRegistry`] (explicit wins on name conflicts).
    #[must_use]
    pub fn from_meridias_beacon_registry(lighthouse: &MeridiasBeaconRegistry) -> Self {
        let mut registry = Self::from_inventory();
        for (name, entry) in &lighthouse.subscriptions {
            if let Some(meta) = &entry.metadata
                && let Some(sub) = unbox_subscription(&**meta)
            {
                registry.register_under(name.clone(), sub);
            }
        }
        for (name, sub) in &lighthouse.subscription_instances {
            registry.register_under(name.clone(), Arc::clone(sub));
        }
        registry
    }

    /// Registers a [`GraphQLSubscription`] under its own [`GraphQLSubscription::name`].
    pub fn register(&mut self, subscription: Arc<dyn GraphQLSubscription>) {
        let name = subscription.name().to_owned();
        self.subscriptions.insert(name, subscription);
    }

    /// Registers a [`GraphQLSubscription`] under an explicit `key` as well as its own name.
    pub fn register_under(
        &mut self,
        key: impl Into<String>,
        subscription: Arc<dyn GraphQLSubscription>,
    ) {
        let canonical = subscription.name().to_owned();
        self.subscriptions
            .insert(canonical, Arc::clone(&subscription));
        self.subscriptions.insert(key.into(), subscription);
    }

    /// Looks up a registered subscription by exact name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<dyn GraphQLSubscription>> {
        self.subscriptions.get(name)
    }

    /// Returns the registered subscription for `name`, or [`NotFoundSubscription`] if absent.
    #[must_use]
    pub fn get_or_not_found(&self, name: &str) -> Arc<dyn GraphQLSubscription> {
        self.subscriptions
            .get(name)
            .cloned()
            .unwrap_or_else(|| Arc::new(NotFoundSubscription))
    }

    /// Returns all registered subscription keys.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.subscriptions.keys().map(String::as_str).collect()
    }
}

/// Resolves GraphQL `Subscription` fields to their backing [`GraphQLSubscription`]
/// using `@subscription(class: "...")` or the exact field name.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\SubscriptionResolverProvider`.
#[derive(Debug, Clone)]
pub struct SubscriptionResolverProvider {
    registry: Arc<SubscriptionRegistry>,
}

impl SubscriptionResolverProvider {
    /// Creates a [`SubscriptionResolverProvider`] backed by `registry`.
    #[must_use]
    pub fn new(registry: Arc<SubscriptionRegistry>) -> Self {
        Self { registry }
    }

    /// Resolves the [`GraphQLSubscription`] for a `Subscription` field definition,
    /// returning [`NotFoundSubscription`] when no matching subscription is registered.
    pub fn resolve_for_field(&self, field: &FieldDefinition) -> Result<Arc<dyn GraphQLSubscription>> {
        let lookup_name = if let Some(dir) = field.directives.get("subscription") {
            let parsed = SubscriptionDirective::from_directive(dir)?;
            parsed.class.unwrap_or_else(|| field.name.as_str().to_owned())
        } else {
            field.name.as_str().to_owned()
        };
        Ok(self.registry.get_or_not_found(&lookup_name))
    }

    /// Resolves a subscription by explicit name (for `@broadcast(subscription: "...")`).
    #[must_use]
    pub fn resolve_by_name(&self, name: &str) -> Arc<dyn GraphQLSubscription> {
        self.registry.get_or_not_found(name)
    }
}

/// Guard validating subscription handshakes and channel authorization requests.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\SubscriptionGuard`.
#[derive(Debug, Clone, Default)]
pub struct SubscriptionGuard {
    require_authenticated: bool,
}

impl SubscriptionGuard {
    /// Creates a [`SubscriptionGuard`] (by default delegating user checks to each
    /// subscription's [`GraphQLSubscription::authorize`] method).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            require_authenticated: false,
        }
    }

    /// Configures whether all subscriptions require a non-empty authenticated user in context.
    #[must_use]
    pub const fn require_authenticated(mut self, required: bool) -> Self {
        self.require_authenticated = required;
        self
    }

    /// Checks whether `ctx` satisfies the guard and `subscription.authorize(subscriber, ctx)`.
    pub async fn authorize_subscribe(
        &self,
        subscription: &dyn GraphQLSubscription,
        subscriber: &Subscriber,
        ctx: &dyn GraphQLContext,
    ) -> Result<bool> {
        if self.require_authenticated && ctx.user_id().is_none() && ctx.user().is_none() {
            return Ok(false);
        }
        subscription.authorize(subscriber, ctx).await
    }
}

/// Authorizes private subscription channels on `POST /graphql/subscriptions/auth`.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\Authorizer`.
#[derive(Debug, Clone)]
pub struct SubscriptionAuthorizer {
    storage: Arc<dyn SubscriptionStorage>,
    drivers: Arc<BroadcastDriverManager>,
    exception_handler: Arc<dyn SubscriptionExceptionHandler>,
}

impl SubscriptionAuthorizer {
    /// Creates a [`SubscriptionAuthorizer`].
    #[must_use]
    pub fn new(
        storage: Arc<dyn SubscriptionStorage>,
        drivers: Arc<BroadcastDriverManager>,
        exception_handler: Arc<dyn SubscriptionExceptionHandler>,
    ) -> Self {
        Self {
            storage,
            drivers,
            exception_handler,
        }
    }

    /// Verifies that `channel_name` belongs to an active stored [`Subscriber`] and
    /// issues a driver-signed channel authorization response.
    pub async fn authorize_channel(
        &self,
        channel_name: &str,
        socket_id: Option<&str>,
    ) -> Result<JsonValue> {
        let Some(subscriber) = self.storage.subscriber_by_channel(channel_name).await? else {
            let err = MeridiasBeaconError::authorization(format!(
                "Subscription channel `{channel_name}` is not authorized or has expired."
            ));
            self.exception_handler.handle_auth_error(channel_name, &err);
            return Err(err);
        };

        let driver = self.drivers.driver(None)?;
        let user_data = subscriber
            .restore_context()
            .ok()
            .and_then(|ctx| ctx.user_id().map(str::to_owned))
            .map(|uid| json!({ "user_id": uid }));

        match driver
            .authorize_channel(&subscriber.channel, socket_id, user_data)
            .await
        {
            Ok(grant) => Ok(grant),
            Err(err) => {
                self.exception_handler.handle_auth_error(channel_name, &err);
                Err(err)
            }
        }
    }
}

/// Serializable job representing a queued subscription broadcast (`@broadcast(shouldQueue: true)`
/// or `SubscriptionsConfig::queue_broadcasts = true`).
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\BroadcastSubscriptionJob`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BroadcastSubscriptionJob {
    /// Target subscription name.
    pub subscription_name: String,
    /// Decoded topic key.
    pub topic: String,
    /// Broadcast payload root JSON.
    pub root: JsonValue,
    /// Optional queue name (from `SubscriptionsConfig::broadcasts_queue_name`).
    pub queue: Option<String>,
    /// Subscriber fan-out chunk size for [`crate::subscriptions::SubscriberBatchIterator`].
    pub batch_size: usize,
}

impl BroadcastSubscriptionJob {
    /// Creates a [`BroadcastSubscriptionJob`] with default batch size `100`.
    #[must_use]
    pub fn new(
        subscription_name: impl Into<String>,
        topic: impl Into<String>,
        root: JsonValue,
        queue: Option<String>,
    ) -> Self {
        Self {
            subscription_name: subscription_name.into(),
            topic: topic.into(),
            root,
            queue,
            batch_size: 100,
        }
    }

    /// Sets the chunk size used when iterating subscribers.
    #[must_use]
    pub fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = batch_size.max(1);
        self
    }

    /// Executes this broadcast job against `storage`, `registry`, `broadcaster`,
    /// optional query re-execution `executor`, and `exception_handler`, returning
    /// the number of subscribers that received a broadcast.
    pub async fn execute(
        &self,
        storage: &dyn SubscriptionStorage,
        registry: &SubscriptionRegistry,
        broadcaster: &dyn SubscriptionBroadcaster,
        executor: Option<&BroadcastExecutionFn>,
        exception_handler: &dyn SubscriptionExceptionHandler,
        exclude_empty: bool,
    ) -> Result<usize> {
        let subscription = registry.get_or_not_found(&self.subscription_name);
        let batches = storage
            .batched_subscribers_by_topic(&self.topic, self.batch_size)
            .await?;

        #[cfg(feature = "database")]
        let fanout_conc = if crate::execution::concurrency::can_parallelize_db_queries(None).await {
            8
        } else {
            1
        };
        #[cfg(not(feature = "database"))]
        let fanout_conc = 16;

        let mut delivered = 0usize;
        for batch in batches {
            let futs: Vec<_> = batch
                .into_iter()
                .map(|subscriber| {
                    let subscription = Arc::clone(&subscription);
                    let root = &self.root;
                    async move {
                        let should_deliver = match subscription.filter(&subscriber, root).await {
                            Ok(ok) => ok,
                            Err(err) => {
                                exception_handler.handle_broadcast_error(&subscriber, &err);
                                return 0usize;
                            }
                        };
                        if !should_deliver {
                            return 0usize;
                        }

                        let response_json = if let Some(exec_fn) = executor {
                            match exec_fn(subscriber.clone(), root.clone()).await {
                                Ok(json) => json,
                                Err(err) => {
                                    exception_handler.handle_broadcast_error(&subscriber, &err);
                                    return 0usize;
                                }
                            }
                        } else {
                            json!({
                                "data": {
                                    subscriber.field_name.clone(): root.clone()
                                }
                            })
                        };

                        if exclude_empty
                            && response_json
                                .get("data")
                                .and_then(|d| d.get(&subscriber.field_name))
                                .is_some_and(JsonValue::is_null)
                        {
                            return 0usize;
                        }

                        if let Err(err) = broadcaster.broadcast(&subscriber, response_json).await {
                            exception_handler.handle_broadcast_error(&subscriber, &err);
                            return 0usize;
                        }
                        1usize
                    }
                })
                .collect();

            let counts = crate::execution::concurrency::join_all_bounded(futs, fanout_conc).await;
            delivered += counts.into_iter().sum::<usize>();
        }

        Ok(delivered)
    }
}

/// Thread-safe in-memory queue storing queued [`BroadcastSubscriptionJob`]s for
/// inspection and deterministic draining in tests and local workers.
#[derive(Debug, Clone, Default)]
pub struct BroadcastJobQueue {
    jobs: Arc<Mutex<VecDeque<BroadcastSubscriptionJob>>>,
}

impl BroadcastJobQueue {
    /// Creates an empty [`BroadcastJobQueue`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueues a [`BroadcastSubscriptionJob`].
    pub fn push(&self, job: BroadcastSubscriptionJob) {
        if let Ok(mut guard) = self.jobs.lock() {
            guard.push_back(job);
        }
    }

    /// Pops the oldest queued [`BroadcastSubscriptionJob`].
    #[must_use]
    pub fn pop(&self) -> Option<BroadcastSubscriptionJob> {
        self.jobs.lock().ok().and_then(|mut g| g.pop_front())
    }

    /// Returns a snapshot of all pending jobs without removing them.
    #[must_use]
    pub fn pending(&self) -> Vec<BroadcastSubscriptionJob> {
        self.jobs
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns the number of pending queued broadcast jobs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.jobs.lock().map_or(0, |g| g.len())
    }

    /// Returns `true` if no broadcast jobs are pending.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Clears all pending broadcast jobs.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.jobs.lock() {
            guard.clear();
        }
    }
}

/// Builds the Lighthouse subscription handshake `extensions` object matching
/// Lighthouse PHP protocol v1 (`channels: { field: channel }`) and v2 (`channel: "..."`).
#[must_use]
pub fn build_subscription_extensions(version: u8, field_name: &str, channel: &str) -> JsonValue {
    if version <= 1 {
        json!({
            "lighthouse_subscriptions": {
                "version": 1,
                "channels": {
                    field_name: channel
                }
            }
        })
    } else {
        json!({
            "lighthouse_subscriptions": {
                "version": version,
                "channel": channel
            }
        })
    }
}

/// High-level facade coordinating subscription registration, storage, authorization,
/// broadcasting, queued jobs, and HTTP routes.
#[derive(Clone)]
pub struct SubscriptionService {
    config: SubscriptionsConfig,
    registry: Arc<SubscriptionRegistry>,
    storage: Arc<dyn SubscriptionStorage>,
    drivers: Arc<BroadcastDriverManager>,
    guard: SubscriptionGuard,
    authorizer: Arc<SubscriptionAuthorizer>,
    exception_handler: Arc<dyn SubscriptionExceptionHandler>,
    job_queue: BroadcastJobQueue,
    executor: Arc<Mutex<Option<BroadcastExecutionFn>>>,
}

impl fmt::Debug for SubscriptionService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubscriptionService")
            .field("config", &self.config)
            .field("registry", &self.registry)
            .field("drivers", &self.drivers)
            .field("pending_jobs", &self.job_queue.len())
            .finish()
    }
}

impl SubscriptionService {
    /// Builds a [`SubscriptionService`] from [`SubscriptionsConfig`] and [`MeridiasBeaconRegistry`].
    #[must_use]
    pub fn from_config_and_registry(
        config: &SubscriptionsConfig,
        lighthouse: &MeridiasBeaconRegistry,
    ) -> Self {
        let registry = Arc::new(SubscriptionRegistry::from_meridias_beacon_registry(lighthouse));
        let storage: Arc<dyn SubscriptionStorage> = if let Some(custom) = &lighthouse.subscription_storage {
            Arc::clone(custom)
        } else if config.storage.eq_ignore_ascii_case("redis") {
            Arc::new(RedisSubscriptionStorage::new("default", config.storage_ttl))
        } else {
            Arc::new(CacheSubscriptionStorage::new(config.storage_ttl))
        };

        let mut drivers = BroadcastDriverManager::new(config.broadcaster.clone());
        if let Some(custom) = &lighthouse.subscription_broadcaster {
            let name = custom.driver_name().to_owned();
            drivers.register_driver(name.clone(), Arc::clone(custom));
            drivers.set_default_driver(name);
        }
        let drivers = Arc::new(drivers);
        let exception_handler: Arc<dyn SubscriptionExceptionHandler> =
            Arc::new(DefaultSubscriptionExceptionHandler::new());
        let authorizer = Arc::new(SubscriptionAuthorizer::new(
            Arc::clone(&storage),
            Arc::clone(&drivers),
            Arc::clone(&exception_handler),
        ));

        Self {
            config: config.clone(),
            registry,
            storage,
            drivers,
            guard: SubscriptionGuard::new(),
            authorizer,
            exception_handler,
            job_queue: BroadcastJobQueue::new(),
            executor: Arc::new(Mutex::new(None)),
        }
    }

    /// Returns the active [`SubscriptionsConfig`].
    #[must_use]
    pub const fn config(&self) -> &SubscriptionsConfig {
        &self.config
    }

    /// Returns the [`SubscriptionRegistry`].
    #[must_use]
    pub fn registry(&self) -> &Arc<SubscriptionRegistry> {
        &self.registry
    }

    /// Returns a [`SubscriptionResolverProvider`] over this service's registry.
    #[must_use]
    pub fn resolver_provider(&self) -> SubscriptionResolverProvider {
        SubscriptionResolverProvider::new(Arc::clone(&self.registry))
    }

    /// Returns the active [`SubscriptionStorage`].
    #[must_use]
    pub fn storage(&self) -> &Arc<dyn SubscriptionStorage> {
        &self.storage
    }

    /// Returns the [`BroadcastDriverManager`].
    #[must_use]
    pub fn drivers(&self) -> &Arc<BroadcastDriverManager> {
        &self.drivers
    }

    /// Returns the [`SubscriptionAuthorizer`].
    #[must_use]
    pub fn authorizer(&self) -> &Arc<SubscriptionAuthorizer> {
        &self.authorizer
    }

    /// Returns the [`SubscriptionGuard`].
    #[must_use]
    pub const fn guard(&self) -> &SubscriptionGuard {
        &self.guard
    }

    /// Returns the [`SubscriptionExceptionHandler`].
    #[must_use]
    pub fn exception_handler(&self) -> &Arc<dyn SubscriptionExceptionHandler> {
        &self.exception_handler
    }

    /// Returns the [`BroadcastJobQueue`] for queued broadcast jobs.
    #[must_use]
    pub const fn job_queue(&self) -> &BroadcastJobQueue {
        &self.job_queue
    }

    /// Attaches a GraphQL query re-execution callback invoked when broadcasting to subscribers.
    pub fn set_executor(&self, executor: BroadcastExecutionFn) {
        if let Ok(mut guard) = self.executor.lock() {
            *guard = Some(executor);
        }
    }

    /// Handles a subscription subscribe handshake: authorizes `subscriber`, encodes its
    /// topic, persists it in `storage`, and returns the stored [`Subscriber`] + extensions JSON.
    pub async fn subscribe(
        &self,
        subscription_name: &str,
        mut subscriber: Subscriber,
        ctx: &dyn GraphQLContext,
    ) -> Result<(Subscriber, JsonValue)> {
        let subscription = self.registry.get_or_not_found(subscription_name);
        let allowed = self
            .guard
            .authorize_subscribe(subscription.as_ref(), &subscriber, ctx)
            .await?;
        if !allowed {
            return Err(MeridiasBeaconError::authorization(format!(
                "You are not authorized to subscribe to `{subscription_name}`."
            )));
        }

        let topic = subscription.encode_topic(&subscriber);
        subscriber.topic = topic.clone();
        self.storage
            .store_subscriber(subscriber.clone(), &topic)
            .await?;

        let extensions = build_subscription_extensions(
            self.config.version,
            &subscriber.field_name,
            &subscriber.channel,
        );
        Ok((subscriber, extensions))
    }

    /// Triggers a broadcast for `subscription_name` with payload `root`.
    ///
    /// When `should_queue_override.unwrap_or(self.config.queue_broadcasts)` is `true`,
    /// enqueues a [`BroadcastSubscriptionJob`] onto [`Self::job_queue`] and returns `Ok(0)`;
    /// otherwise executes inline immediately and returns the number of delivered broadcasts.
    pub async fn broadcast(
        &self,
        subscription_name: &str,
        root: JsonValue,
        should_queue_override: Option<bool>,
    ) -> Result<usize> {
        let subscription = self.registry.get_or_not_found(subscription_name);
        let topic = subscription.decode_topic(subscription_name, &root);
        let job = BroadcastSubscriptionJob::new(
            subscription_name.to_owned(),
            topic,
            root,
            self.config.broadcasts_queue_name.clone(),
        );

        let should_queue = should_queue_override.unwrap_or(self.config.queue_broadcasts);
        if should_queue {
            self.job_queue.push(job);
            return Ok(0);
        }

        self.run_job(&job).await
    }

    /// Executes a single [`BroadcastSubscriptionJob`] immediately.
    pub async fn run_job(&self, job: &BroadcastSubscriptionJob) -> Result<usize> {
        let broadcaster = self.drivers.driver(None)?;
        let exec = self.executor.lock().ok().and_then(|g| g.clone());
        job.execute(
            self.storage.as_ref(),
            self.registry.as_ref(),
            broadcaster.as_ref(),
            exec.as_ref(),
            self.exception_handler.as_ref(),
            self.config.exclude_empty,
        )
        .await
    }

    /// Drains and executes all pending queued [`BroadcastSubscriptionJob`]s, returning
    /// the total number of delivered subscriber broadcasts.
    pub async fn drain_queued_broadcasts(&self) -> Result<usize> {
        let mut total = 0usize;
        while let Some(job) = self.job_queue.pop() {
            total += self.run_job(&job).await?;
        }
        Ok(total)
    }

    /// Helper restoring a [`GraphQLContext`] from a subscriber's serialized context.
    pub fn restore_subscriber_context(subscriber: &Subscriber) -> Result<Arc<dyn GraphQLContext>> {
        subscriber.restore_context()
    }
}
