//! Subscription subscriber persistence ([`SubscriptionStorage`],
//! [`CacheSubscriptionStorage`], [`RedisSubscriptionStorage`]) and chunked
//! batching via [`SubscriberBatchIterator`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use laravel::context::Context;

use crate::error::{MeridiasBeaconError, Result};

use super::subscription::Subscriber;

/// Chunked batching iterator yielding slices of [`Subscriber`]s for bounded
/// broadcast fan-out.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\Iterators\SyncIterator` / chunked batching.
#[derive(Debug, Clone)]
pub struct SubscriberBatchIterator {
    items: Vec<Subscriber>,
    chunk_size: usize,
    offset: usize,
}

impl SubscriberBatchIterator {
    /// Creates a [`SubscriberBatchIterator`] yielding chunks of at most `chunk_size`
    /// subscribers (clamped to a minimum of 1).
    #[must_use]
    pub fn new(items: Vec<Subscriber>, chunk_size: usize) -> Self {
        Self {
            items,
            chunk_size: chunk_size.max(1),
            offset: 0,
        }
    }

    /// Returns the total number of subscribers remaining.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.items.len().saturating_sub(self.offset)
    }
}

impl Iterator for SubscriberBatchIterator {
    type Item = Vec<Subscriber>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset >= self.items.len() {
            return None;
        }
        let end = (self.offset + self.chunk_size).min(self.items.len());
        let batch = self.items[self.offset..end].to_vec();
        self.offset = end;
        Some(batch)
    }
}

/// Persistence contract storing active GraphQL [`Subscriber`] records indexed
/// by both unique channel name and subscription topic.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\Contracts\StoresSubscriptions`.
#[async_trait]
pub trait SubscriptionStorage: Send + Sync + fmt::Debug {
    /// Persists `subscriber` under `topic` and indexes it by `subscriber.channel`.
    async fn store_subscriber(&self, subscriber: Subscriber, topic: &str) -> Result<()>;

    /// Looks up a subscriber by its unique private `channel` name.
    async fn subscriber_by_channel(&self, channel: &str) -> Result<Option<Subscriber>>;

    /// Returns all active subscribers registered on `topic`.
    async fn subscribers_by_topic(&self, topic: &str) -> Result<Vec<Subscriber>>;

    /// Removes a subscriber by `channel`, returning it if it existed.
    async fn delete_subscriber(&self, channel: &str) -> Result<Option<Subscriber>>;

    /// Removes all stored subscribers across all topics.
    async fn clear(&self) -> Result<()>;

    /// Returns a [`SubscriberBatchIterator`] over all subscribers on `topic` in chunks of `chunk_size`.
    async fn batched_subscribers_by_topic(
        &self,
        topic: &str,
        chunk_size: usize,
    ) -> Result<SubscriberBatchIterator> {
        let list = self.subscribers_by_topic(topic).await?;
        Ok(SubscriberBatchIterator::new(list, chunk_size))
    }
}

#[derive(Debug, Clone)]
struct StoredEntry {
    subscriber: Subscriber,
    expires_at: Option<Instant>,
}

impl StoredEntry {
    fn is_expired(&self) -> bool {
        self.expires_at.is_some_and(|exp| Instant::now() >= exp)
    }
}

#[derive(Debug, Default)]
struct MemoryIndex {
    by_channel: BTreeMap<String, StoredEntry>,
    by_topic: BTreeMap<String, BTreeSet<String>>,
}

impl MemoryIndex {
    fn insert(&mut self, subscriber: Subscriber, topic: &str, ttl: Option<Duration>) {
        let expires_at = ttl.map(|d| Instant::now() + d);
        let channel = subscriber.channel.clone();
        self.by_topic
            .entry(topic.to_owned())
            .or_default()
            .insert(channel.clone());
        self.by_channel.insert(
            channel,
            StoredEntry {
                subscriber,
                expires_at,
            },
        );
    }

    fn get_by_channel(&mut self, channel: &str) -> Option<Subscriber> {
        if let Some(entry) = self.by_channel.get(channel)
            && entry.is_expired()
        {
            self.remove(channel);
            return None;
        }
        self.by_channel.get(channel).map(|e| e.subscriber.clone())
    }

    fn list_by_topic(&mut self, topic: &str) -> Vec<Subscriber> {
        let channels: Vec<String> = self
            .by_topic
            .get(topic)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default();

        let mut out = Vec::with_capacity(channels.len());
        let mut expired = Vec::new();
        for ch in channels {
            if let Some(entry) = self.by_channel.get(&ch) {
                if entry.is_expired() {
                    expired.push(ch);
                } else {
                    out.push(entry.subscriber.clone());
                }
            }
        }
        for ch in expired {
            self.remove(&ch);
        }
        out
    }

    fn remove(&mut self, channel: &str) -> Option<Subscriber> {
        let removed = self.by_channel.remove(channel)?;
        if let Some(set) = self.by_topic.get_mut(&removed.subscriber.topic) {
            set.remove(channel);
            if set.is_empty() {
                self.by_topic.remove(&removed.subscriber.topic);
            }
        }
        Some(removed.subscriber)
    }

    fn clear(&mut self) {
        self.by_channel.clear();
        self.by_topic.clear();
    }
}

/// Cache-backed [`SubscriptionStorage`] integrating with `laravel::cache` when
/// running inside a Laravel application context and maintaining a synchronized
/// in-memory index for topic lookup and testing.
///
/// By default (`CacheSubscriptionStorage::new` / `CacheSubscriptionStorage::in_memory`),
/// operations performed outside an active `laravel::context::Context` fall back to the
/// local in-memory index so unit tests work without booting an application. Call
/// [`Self::strict_production`] to require an active Laravel context (unless
/// [`Self::allow_in_memory_fallback`] is explicitly enabled) and surface `laravel::cache`
/// errors without silent fallback.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\Storage\CacheStorageManager`.
#[derive(Debug, Clone)]
pub struct CacheSubscriptionStorage {
    prefix: String,
    ttl: Option<Duration>,
    strict_production: bool,
    allow_in_memory_fallback: bool,
    index: Arc<RwLock<MemoryIndex>>,
}

impl Default for CacheSubscriptionStorage {
    fn default() -> Self {
        Self::new(None)
    }
}

impl CacheSubscriptionStorage {
    /// Creates a [`CacheSubscriptionStorage`] with optional TTL in seconds.
    #[must_use]
    pub fn new(ttl_seconds: Option<u64>) -> Self {
        Self {
            prefix: "beacon:subscriber".to_owned(),
            ttl: ttl_seconds.map(Duration::from_secs),
            strict_production: false,
            allow_in_memory_fallback: true,
            index: Arc::new(RwLock::new(MemoryIndex::default())),
        }
    }

    /// Explicitly creates an in-memory test [`CacheSubscriptionStorage`] with
    /// local fallback enabled when no Laravel application context is active.
    #[must_use]
    pub fn in_memory(ttl_seconds: Option<u64>) -> Self {
        Self::new(ttl_seconds)
    }

    /// Enables strict production guardrails: requires an active `laravel::context::Context`
    /// (unless [`Self::allow_in_memory_fallback`] is explicitly set to `true`) and
    /// propagates `laravel::cache` failures without masking them.
    #[must_use]
    pub const fn strict_production(mut self) -> Self {
        self.strict_production = true;
        self.allow_in_memory_fallback = false;
        self
    }

    /// Explicitly allows or disallows falling back to the local in-memory index when
    /// no Laravel application context is active.
    #[must_use]
    pub const fn allow_in_memory_fallback(mut self, allow: bool) -> Self {
        self.allow_in_memory_fallback = allow;
        self
    }

    /// Returns `true` when strict production guardrails are active.
    #[must_use]
    pub const fn is_strict_production(&self) -> bool {
        self.strict_production
    }

    /// Returns `true` when falling back to the local in-memory index is allowed.
    #[must_use]
    pub const fn allows_in_memory_fallback(&self) -> bool {
        self.allow_in_memory_fallback
    }

    /// Customizes the cache key prefix.
    #[must_use]
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    /// Returns the cache key prefix.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Returns the configured TTL.
    #[must_use]
    pub const fn ttl(&self) -> Option<Duration> {
        self.ttl
    }

    fn channel_key(&self, channel: &str) -> String {
        format!("{}:channel:{channel}", self.prefix)
    }

    fn channel_topic_key(&self, channel: &str) -> String {
        format!("{}:ch_topic:{channel}", self.prefix)
    }

    fn topic_key(&self, topic: &str) -> String {
        format!("{}:topic:{topic}", self.prefix)
    }

    fn topics_registry_key(&self) -> String {
        format!("{}:topics", self.prefix)
    }

    fn ensure_context_or_fallback(&self, op: &str) -> Result<bool> {
        if Context::current().is_some() {
            return Ok(true);
        }
        if self.strict_production && !self.allow_in_memory_fallback {
            return Err(MeridiasBeaconError::Execution(format!(
                "CacheSubscriptionStorage::{op} requires an active Laravel application context in strict production mode (or explicit `allow_in_memory_fallback(true)`)"
            )));
        }
        Ok(false)
    }
}

fn cache_storage_err(op: &str, err: impl fmt::Display) -> MeridiasBeaconError {
    MeridiasBeaconError::internal(format!(
        "CacheSubscriptionStorage::{op} failed on `laravel::cache`: {err}"
    ))
}

#[cfg(feature = "redis")]
fn redis_storage_err(op: &str, err: impl fmt::Display) -> MeridiasBeaconError {
    MeridiasBeaconError::internal(format!(
        "RedisSubscriptionStorage::{op} failed on `laravel::redis`: {err}"
    ))
}

#[async_trait]
impl SubscriptionStorage for CacheSubscriptionStorage {
    async fn store_subscriber(&self, mut subscriber: Subscriber, topic: &str) -> Result<()> {
        subscriber.topic = topic.to_owned();
        if self.ensure_context_or_fallback("store_subscriber")? {
            let key = self.channel_key(&subscriber.channel);
            let ttl = self.ttl.unwrap_or_else(|| Duration::from_secs(3600));
            laravel::cache::put(&key, &subscriber, ttl)
                .await
                .map_err(|err| cache_storage_err("store_subscriber", err))?;

            laravel::cache::put(&self.channel_topic_key(&subscriber.channel), &topic.to_owned(), ttl)
                .await
                .map_err(|err| cache_storage_err("store_subscriber", err))?;

            let topic_key = self.topic_key(topic);
            let mut channels: Vec<String> = laravel::cache::get::<Vec<String>>(&topic_key)
                .await
                .map_err(|err| cache_storage_err("store_subscriber", err))?
                .unwrap_or_default();
            if !channels.iter().any(|c| c == &subscriber.channel) {
                channels.push(subscriber.channel.clone());
            }
            laravel::cache::put(&topic_key, &channels, ttl)
                .await
                .map_err(|err| cache_storage_err("store_subscriber", err))?;

            let reg_key = self.topics_registry_key();
            let mut topics: Vec<String> = laravel::cache::get::<Vec<String>>(&reg_key)
                .await
                .map_err(|err| cache_storage_err("store_subscriber", err))?
                .unwrap_or_default();
            if !topics.iter().any(|t| t == topic) {
                topics.push(topic.to_owned());
                laravel::cache::put(&reg_key, &topics, ttl)
                    .await
                    .map_err(|err| cache_storage_err("store_subscriber", err))?;
            }
        }
        if let Ok(mut guard) = self.index.write() {
            guard.insert(subscriber, topic, self.ttl);
        }
        Ok(())
    }

    async fn subscriber_by_channel(&self, channel: &str) -> Result<Option<Subscriber>> {
        let has_ctx = self.ensure_context_or_fallback("subscriber_by_channel")?;
        if has_ctx {
            let key = self.channel_key(channel);
            return laravel::cache::get::<Subscriber>(&key)
                .await
                .map_err(|err| cache_storage_err("subscriber_by_channel", err));
        }

        if let Ok(mut guard) = self.index.write() {
            return Ok(guard.get_by_channel(channel));
        }
        Ok(None)
    }

    async fn subscribers_by_topic(&self, topic: &str) -> Result<Vec<Subscriber>> {
        let has_ctx = self.ensure_context_or_fallback("subscribers_by_topic")?;
        if has_ctx {
            let topic_key = self.topic_key(topic);
            let channels: Vec<String> = laravel::cache::get::<Vec<String>>(&topic_key)
                .await
                .map_err(|err| cache_storage_err("subscribers_by_topic", err))?
                .unwrap_or_default();
            let mut active = Vec::with_capacity(channels.len());
            let mut live_channels = Vec::with_capacity(channels.len());
            for ch in &channels {
                if let Some(sub) = laravel::cache::get::<Subscriber>(&self.channel_key(ch))
                    .await
                    .map_err(|err| cache_storage_err("subscribers_by_topic", err))?
                {
                    live_channels.push(ch.clone());
                    active.push(sub);
                }
            }
            if live_channels.len() != channels.len() {
                let ttl = self.ttl.unwrap_or_else(|| Duration::from_secs(3600));
                laravel::cache::put(&topic_key, &live_channels, ttl)
                    .await
                    .map_err(|err| cache_storage_err("subscribers_by_topic", err))?;
            }
            return Ok(active);
        }

        let mut out = Vec::new();
        if let Ok(mut guard) = self.index.write() {
            out = guard.list_by_topic(topic);
        }
        Ok(out)
    }

    async fn delete_subscriber(&self, channel: &str) -> Result<Option<Subscriber>> {
        let mut removed_cache: Option<Subscriber> = None;
        if self.ensure_context_or_fallback("delete_subscriber")? {
            let key = self.channel_key(channel);
            removed_cache = laravel::cache::get::<Subscriber>(&key)
                .await
                .map_err(|err| cache_storage_err("delete_subscriber", err))?;
            laravel::cache::forget(&key)
                .await
                .map_err(|err| cache_storage_err("delete_subscriber", err))?;

            let ch_topic_key = self.channel_topic_key(channel);
            let topic_opt = laravel::cache::get::<String>(&ch_topic_key)
                .await
                .map_err(|err| cache_storage_err("delete_subscriber", err))?
                .or_else(|| removed_cache.as_ref().map(|s| s.topic.clone()));
            laravel::cache::forget(&ch_topic_key)
                .await
                .map_err(|err| cache_storage_err("delete_subscriber", err))?;

            if let Some(topic) = topic_opt {
                let topic_key = self.topic_key(&topic);
                if let Some(mut channels) = laravel::cache::get::<Vec<String>>(&topic_key)
                    .await
                    .map_err(|err| cache_storage_err("delete_subscriber", err))?
                {
                    channels.retain(|c| c != channel);
                    let ttl = self.ttl.unwrap_or_else(|| Duration::from_secs(3600));
                    laravel::cache::put(&topic_key, &channels, ttl)
                        .await
                        .map_err(|err| cache_storage_err("delete_subscriber", err))?;
                }
            }
        }
        let removed_mem = self
            .index
            .write()
            .ok()
            .and_then(|mut guard| guard.remove(channel));
        Ok(removed_cache.or(removed_mem))
    }

    async fn clear(&self) -> Result<()> {
        let has_ctx = self.ensure_context_or_fallback("clear")?;
        if has_ctx {
            let reg_key = self.topics_registry_key();
            let topics: Vec<String> = laravel::cache::get::<Vec<String>>(&reg_key)
                .await
                .map_err(|err| cache_storage_err("clear", err))?
                .unwrap_or_default();
            for topic in topics {
                let topic_key = self.topic_key(&topic);
                let channels: Vec<String> = laravel::cache::get::<Vec<String>>(&topic_key)
                    .await
                    .map_err(|err| cache_storage_err("clear", err))?
                    .unwrap_or_default();
                for ch in channels {
                    laravel::cache::forget(&self.channel_key(&ch))
                        .await
                        .map_err(|err| cache_storage_err("clear", err))?;
                    laravel::cache::forget(&self.channel_topic_key(&ch))
                        .await
                        .map_err(|err| cache_storage_err("clear", err))?;
                }
                laravel::cache::forget(&topic_key)
                    .await
                    .map_err(|err| cache_storage_err("clear", err))?;
            }
            laravel::cache::forget(&reg_key)
                .await
                .map_err(|err| cache_storage_err("clear", err))?;
        }
        if let Ok(mut guard) = self.index.write() {
            guard.clear();
        }
        Ok(())
    }
}

/// Redis-backed [`SubscriptionStorage`] persisting subscriber entries and topic sets on
/// `laravel::redis` (`--features redis`) when an application context is active, with an
/// explicit local in-memory fallback for standalone unit tests.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\Storage\RedisStorageManager`.
#[derive(Debug, Clone)]
pub struct RedisSubscriptionStorage {
    connection: String,
    prefix: String,
    ttl: Option<Duration>,
    strict_production: bool,
    allow_in_memory_fallback: bool,
    index: Arc<RwLock<MemoryIndex>>,
}

impl Default for RedisSubscriptionStorage {
    fn default() -> Self {
        Self::new("default", None)
    }
}

impl RedisSubscriptionStorage {
    /// Creates a [`RedisSubscriptionStorage`] targeting `connection` with optional TTL in seconds.
    #[must_use]
    pub fn new(connection: impl Into<String>, ttl_seconds: Option<u64>) -> Self {
        Self {
            connection: connection.into(),
            prefix: "beacon:redis:subscriber".to_owned(),
            ttl: ttl_seconds.map(Duration::from_secs),
            strict_production: false,
            allow_in_memory_fallback: true,
            index: Arc::new(RwLock::new(MemoryIndex::default())),
        }
    }

    /// Enables strict production guardrails: requires an active `laravel::context::Context`
    /// and the `redis` feature enabled (unless [`Self::allow_in_memory_fallback`] is true).
    #[must_use]
    pub const fn strict_production(mut self) -> Self {
        self.strict_production = true;
        self.allow_in_memory_fallback = false;
        self
    }

    /// Explicitly allows or disallows falling back to the local in-memory index when
    /// no Laravel context or Redis feature is active.
    #[must_use]
    pub const fn allow_in_memory_fallback(mut self, allow: bool) -> Self {
        self.allow_in_memory_fallback = allow;
        self
    }

    /// Customizes the Redis key prefix.
    #[must_use]
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    /// Returns the configured Redis connection name.
    #[must_use]
    pub fn connection(&self) -> &str {
        &self.connection
    }

    /// Returns the configured Redis key prefix.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Formats the Redis key for a channel subscriber.
    #[must_use]
    pub fn subscriber_key(&self, channel: &str) -> String {
        format!("{}:channel:{channel}", self.prefix)
    }

    /// Formats the Redis key mapping a channel back to its topic.
    #[must_use]
    pub fn channel_topic_key(&self, channel: &str) -> String {
        format!("{}:ch_topic:{channel}", self.prefix)
    }

    /// Formats the Redis set key for a topic.
    #[must_use]
    pub fn topic_key(&self, topic: &str) -> String {
        format!("{}:topic:{topic}", self.prefix)
    }

    /// Formats the Redis set key tracking all topic keys for [`SubscriptionStorage::clear`].
    #[must_use]
    pub fn topics_registry_key(&self) -> String {
        format!("{}:topics", self.prefix)
    }

    fn use_live_redis(&self, op: &str) -> Result<bool> {
        #[cfg(feature = "redis")]
        if Context::current().is_some() {
            return Ok(true);
        }
        if self.strict_production && !self.allow_in_memory_fallback {
            return Err(MeridiasBeaconError::Execution(format!(
                "RedisSubscriptionStorage::{op} requires an active Laravel context with the `redis` feature enabled in strict production mode"
            )));
        }
        Ok(false)
    }
}

#[async_trait]
impl SubscriptionStorage for RedisSubscriptionStorage {
    async fn store_subscriber(&self, mut subscriber: Subscriber, topic: &str) -> Result<()> {
        subscriber.topic = topic.to_owned();

        #[cfg(feature = "redis")]
        if self.use_live_redis("store_subscriber")? {
            let conn = laravel::redis::manager()
                .connection(&self.connection)
                .map_err(|err| redis_storage_err("store_subscriber", err))?;
            let sub_key = self.subscriber_key(&subscriber.channel);
            let ch_topic_key = self.channel_topic_key(&subscriber.channel);
            let topic_key = self.topic_key(topic);
            let topics_key = self.topics_registry_key();
            let payload = serde_json::to_string(&subscriber)?;

            let () = conn
                .pipeline(|pipe| {
                    if let Some(ttl) = self.ttl {
                        let secs = ttl.as_secs().max(1);
                        pipe.cmd("SETEX")
                            .arg(&sub_key)
                            .arg(secs)
                            .arg(&payload)
                            .ignore();
                        pipe.cmd("SETEX")
                            .arg(&ch_topic_key)
                            .arg(secs)
                            .arg(topic)
                            .ignore();
                        pipe.cmd("SADD")
                            .arg(&topic_key)
                            .arg(&subscriber.channel)
                            .ignore();
                        pipe.cmd("EXPIRE")
                            .arg(&topic_key)
                            .arg(secs as i64)
                            .ignore();
                    } else {
                        pipe.cmd("SET").arg(&sub_key).arg(&payload).ignore();
                        pipe.cmd("SET").arg(&ch_topic_key).arg(topic).ignore();
                        pipe.cmd("SADD")
                            .arg(&topic_key)
                            .arg(&subscriber.channel)
                            .ignore();
                    }
                    pipe.cmd("SADD").arg(&topics_key).arg(topic).ignore();
                })
                .await
                .map_err(|err| redis_storage_err("store_subscriber", err))?;
            return Ok(());
        }

        #[cfg(not(feature = "redis"))]
        let _ = self.use_live_redis("store_subscriber")?;

        if let Ok(mut guard) = self.index.write() {
            guard.insert(subscriber, topic, self.ttl);
        }
        Ok(())
    }

    async fn subscriber_by_channel(&self, channel: &str) -> Result<Option<Subscriber>> {
        #[cfg(feature = "redis")]
        if self.use_live_redis("subscriber_by_channel")? {
            use laravel::redis::Commands;
            let mut conn = laravel::redis::manager()
                .connection(&self.connection)
                .map_err(|err| redis_storage_err("subscriber_by_channel", err))?;
            let raw = conn
                .get(self.subscriber_key(channel))
                .await
                .map_err(|err| redis_storage_err("subscriber_by_channel", err))?;
            return raw
                .map(|s| serde_json::from_str::<Subscriber>(&s))
                .transpose()
                .map_err(Into::into);
        }

        #[cfg(not(feature = "redis"))]
        let _ = self.use_live_redis("subscriber_by_channel")?;

        Ok(self
            .index
            .write()
            .ok()
            .and_then(|mut guard| guard.get_by_channel(channel)))
    }

    async fn subscribers_by_topic(&self, topic: &str) -> Result<Vec<Subscriber>> {
        #[cfg(feature = "redis")]
        if self.use_live_redis("subscribers_by_topic")? {
            use laravel::redis::Commands;
            let mut conn = laravel::redis::manager()
                .connection(&self.connection)
                .map_err(|err| redis_storage_err("subscribers_by_topic", err))?;
            let topic_key = self.topic_key(topic);
            let channels: Vec<String> = conn
                .smembers(&topic_key)
                .await
                .map_err(|err| redis_storage_err("subscribers_by_topic", err))?
                .into_iter()
                .collect();
            if channels.is_empty() {
                return Ok(Vec::new());
            }

            let mut mget = conn.command::<Vec<Option<String>>>("MGET");
            for ch in &channels {
                mget = mget.arg(self.subscriber_key(ch));
            }
            let raws = mget
                .await
                .map_err(|err| redis_storage_err("subscribers_by_topic", err))?;

            let mut active = Vec::with_capacity(channels.len());
            let mut stale = Vec::new();
            for (ch, raw) in channels.into_iter().zip(raws) {
                if let Some(s) = raw {
                    active.push(serde_json::from_str::<Subscriber>(&s)?);
                } else {
                    stale.push(ch);
                }
            }
            if !stale.is_empty() {
                let mut srem = conn.command::<usize>("SREM").arg(&topic_key);
                for ch in &stale {
                    srem = srem.arg(ch);
                }
                let _ = srem
                    .await
                    .map_err(|err| redis_storage_err("subscribers_by_topic", err))?;
            }
            return Ok(active);
        }

        #[cfg(not(feature = "redis"))]
        let _ = self.use_live_redis("subscribers_by_topic")?;

        Ok(self
            .index
            .write()
            .ok()
            .map(|mut guard| guard.list_by_topic(topic))
            .unwrap_or_default())
    }

    async fn delete_subscriber(&self, channel: &str) -> Result<Option<Subscriber>> {
        #[cfg(feature = "redis")]
        if self.use_live_redis("delete_subscriber")? {
            let conn = laravel::redis::manager()
                .connection(&self.connection)
                .map_err(|err| redis_storage_err("delete_subscriber", err))?;
            let sub_key = self.subscriber_key(channel);
            let ch_topic_key = self.channel_topic_key(channel);
            let raws: Vec<Option<String>> = conn
                .command("MGET")
                .arg(&sub_key)
                .arg(&ch_topic_key)
                .await
                .map_err(|err| redis_storage_err("delete_subscriber", err))?;
            let raw = raws.first().and_then(Option::as_deref);
            let existing = raw
                .map(serde_json::from_str::<Subscriber>)
                .transpose()?;
            let topic_opt = raws
                .get(1)
                .and_then(|v| v.clone())
                .or_else(|| existing.as_ref().map(|s| s.topic.clone()));
            let topic_key = topic_opt.as_deref().map(|t| self.topic_key(t));
            let () = conn
                .pipeline(|pipe| {
                    pipe.cmd("DEL").arg(&sub_key).arg(&ch_topic_key).ignore();
                    if let Some(ref tk) = topic_key {
                        pipe.cmd("SREM").arg(tk).arg(channel).ignore();
                    }
                })
                .await
                .map_err(|err| redis_storage_err("delete_subscriber", err))?;
            return Ok(existing);
        }

        #[cfg(not(feature = "redis"))]
        let _ = self.use_live_redis("delete_subscriber")?;

        Ok(self
            .index
            .write()
            .ok()
            .and_then(|mut guard| guard.remove(channel)))
    }

    async fn clear(&self) -> Result<()> {
        #[cfg(feature = "redis")]
        if self.use_live_redis("clear")? {
            use laravel::redis::Commands;
            let mut conn = laravel::redis::manager()
                .connection(&self.connection)
                .map_err(|err| redis_storage_err("clear", err))?;
            let topics_key = self.topics_registry_key();
            let topics: Vec<String> = conn
                .smembers(&topics_key)
                .await
                .map_err(|err| redis_storage_err("clear", err))?
                .into_iter()
                .collect();
            for topic in topics {
                let topic_key = self.topic_key(&topic);
                let channels: Vec<String> = conn
                    .smembers(&topic_key)
                    .await
                    .map_err(|err| redis_storage_err("clear", err))?
                    .into_iter()
                    .collect();
                for ch in channels {
                    let _: usize = conn
                        .del(self.subscriber_key(&ch))
                        .await
                        .map_err(|err| redis_storage_err("clear", err))?;
                    let _: usize = conn
                        .del(self.channel_topic_key(&ch))
                        .await
                        .map_err(|err| redis_storage_err("clear", err))?;
                }
                let _: usize = conn
                    .del(&topic_key)
                    .await
                    .map_err(|err| redis_storage_err("clear", err))?;
            }
            let _: usize = conn
                .del(&topics_key)
                .await
                .map_err(|err| redis_storage_err("clear", err))?;
            return Ok(());
        }

        #[cfg(not(feature = "redis"))]
        let _ = self.use_live_redis("clear")?;

        if let Ok(mut guard) = self.index.write() {
            guard.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn cache_storage_strict_production_rejects_missing_context_without_opt_in() {
        let strict = CacheSubscriptionStorage::new(Some(60)).strict_production();
        assert!(strict.is_strict_production());
        assert!(!strict.allows_in_memory_fallback());

        let sub = Subscriber::new(
            "postUpdated",
            "POST_UPDATED",
            "subscription { postUpdated { id } }",
            None,
            None,
            "{}".to_owned(),
            BTreeMap::from([("id".to_owned(), json!("1"))]),
        );

        let err = strict
            .store_subscriber(sub.clone(), "POST_UPDATED")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("strict production"));
        assert!(strict.subscriber_by_channel(&sub.channel).await.is_err());

        let opted_in = strict.allow_in_memory_fallback(true);
        opted_in
            .store_subscriber(sub.clone(), "POST_UPDATED")
            .await
            .unwrap();
        assert!(
            opted_in
                .subscriber_by_channel(&sub.channel)
                .await
                .unwrap()
                .is_some()
        );
    }
}
