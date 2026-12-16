//! Subscription broadcast drivers ([`SubscriptionBroadcaster`],
//! [`BroadcastDriverManager`]) and all 4 built-in drivers:
//! [`ReverbBroadcaster`], [`PusherBroadcaster`], [`EchoBroadcaster`] (SSE),
//! and [`LogBroadcaster`].

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use laravel::broadcast;
use laravel::config::broadcasting::Reverb as ReverbSettings;
use laravel::context::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast as tokio_broadcast;

use crate::error::{MeridiasBeaconError, Result};

use super::subscription::Subscriber;

/// Default Pusher / Reverb / SSE event name emitted for Lighthouse GraphQL subscriptions.
pub const MERIDIAS_BEACON_SUBSCRIPTION_EVENT: &str = "lighthouse-subscription";

/// Default ring-buffer capacity for in-memory [`BroadcastRecord`] history across drivers.
///
/// Prevents unbounded memory growth under high-volume production fan-out while preserving
/// full inspection history for tests and diagnostics.
pub const DEFAULT_MAX_RECORDED_BROADCASTS: usize = 1024;

fn push_bounded_record(
    recorded: &Mutex<VecDeque<BroadcastRecord>>,
    max_recorded: usize,
    record: BroadcastRecord,
) {
    if max_recorded == 0 {
        return;
    }
    if let Ok(mut guard) = recorded.lock() {
        while guard.len() >= max_recorded {
            guard.pop_front();
        }
        guard.push_back(record);
    }
}

/// Recorded broadcast emission captured by drivers for inspection and `TestsSubscriptions`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BroadcastRecord {
    /// Driver name (`"reverb"`, `"pusher"`, `"echo"`, or `"log"`).
    pub driver: String,
    /// Target private channel name.
    pub channel: String,
    /// Event name (defaults to [`MERIDIAS_BEACON_SUBSCRIPTION_EVENT`]).
    pub event: String,
    /// Broadcasted JSON payload (`{"result": ..., "more": true}`).
    pub payload: JsonValue,
    /// Whether more subscription messages may follow on this channel.
    pub more: bool,
}

/// Server-Sent Event frame emitted by [`EchoBroadcaster`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SseEvent {
    /// SSE event name (`event: ...`).
    pub event: String,
    /// Target channel name.
    pub channel: String,
    /// JSON data payload (`data: ...`).
    pub data: JsonValue,
}

impl SseEvent {
    /// Renders this event in standard `text/event-stream` wire format.
    #[must_use]
    pub fn to_wire_frame(&self) -> String {
        let json_str = serde_json::to_string(&self.data).unwrap_or_else(|_| "{}".to_owned());
        format!("event: {}\ndata: {json_str}\n\n", self.event)
    }
}

/// Contract implemented by all Lighthouse subscription broadcast drivers.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\Contracts\Broadcaster`.
#[async_trait]
pub trait SubscriptionBroadcaster: Send + Sync + fmt::Debug {
    /// Exact driver name (`"reverb"`, `"pusher"`, `"echo"`, `"log"`).
    fn driver_name(&self) -> &str;

    /// Broadcasts `data` (a GraphQL response object) to `subscriber.channel`.
    async fn broadcast(&self, subscriber: &Subscriber, data: JsonValue) -> Result<()>;

    /// Authorizes a client channel subscription request (`POST /graphql/subscriptions/auth`).
    async fn authorize_channel(
        &self,
        channel: &str,
        socket_id: Option<&str>,
        user_data: Option<JsonValue>,
    ) -> Result<JsonValue> {
        let _ = (socket_id, user_data);
        Ok(json!({
            "authorized": true,
            "channel": channel,
            "driver": self.driver_name(),
        }))
    }

    /// Processes an incoming driver webhook payload (`POST /graphql/subscriptions/webhook`),
    /// returning any vacated channel names that should be evicted from storage.
    async fn hook(&self, payload: &JsonValue) -> Result<Vec<String>> {
        Ok(extract_vacated_channels(payload))
    }

    /// Returns all broadcasts recorded by this broadcaster (for tests & diagnostics).
    fn recorded(&self) -> Vec<BroadcastRecord>;

    /// Clears recorded broadcast history.
    fn clear_recorded(&self);
}

/// Extracts `channel` names from Pusher/Reverb `channel_vacated` webhook payloads.
#[must_use]
pub fn extract_vacated_channels(payload: &JsonValue) -> Vec<String> {
    let mut vacated = Vec::new();
    if let Some(events) = payload.get("events").and_then(JsonValue::as_array) {
        for ev in events {
            let name = ev.get("name").and_then(JsonValue::as_str).unwrap_or("");
            if name == "channel_vacated"
                && let Some(ch) = ev.get("channel").and_then(JsonValue::as_str)
            {
                vacated.push(ch.to_owned());
            }
        }
    }
    vacated
}

fn wrap_subscription_payload(data: JsonValue, more: bool) -> JsonValue {
    json!({
        "result": data,
        "more": more,
    })
}

/// Verifies a Pusher / Laravel Reverb webhook HMAC-SHA256 signature (`X-Pusher-Signature`)
/// in constant time against `secret` and the raw request body bytes.
#[must_use]
pub fn verify_pusher_webhook_signature(secret: &str, raw_body: &[u8], signature_hex: &str) -> bool {
    let trimmed = signature_hex.trim();
    if trimmed.is_empty() || !trimmed.len().is_multiple_of(2) {
        return false;
    }
    let Some(sig_bytes) = decode_hex(trimmed) else {
        return false;
    };
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(raw_body);
    mac.verify_slice(&sig_bytes).is_ok()
}

/// Computes an official Pusher / Laravel Reverb HMAC-SHA256 channel authorization grant
/// (`{"auth": "<key>:<signature>"}`, plus `"channel_data"` when provided).
#[must_use]
pub fn sign_pusher_channel_grant(
    key: &str,
    secret: &str,
    socket_id: &str,
    channel: &str,
    channel_data: Option<&str>,
) -> JsonValue {
    let string_to_sign = match channel_data {
        Some(data) => format!("{socket_id}:{channel}:{data}"),
        None => format!("{socket_id}:{channel}"),
    };
    let sig = hmac_sha256_hex(secret.as_bytes(), string_to_sign.as_bytes());
    let auth = format!("{key}:{sig}");
    match channel_data {
        Some(data) => json!({
            "auth": auth,
            "channel_data": data,
        }),
        None => json!({ "auth": auth }),
    }
}

/// **Laravel Reverb** broadcast driver integrating natively with `laravel::broadcast`
/// (HMAC-SHA256 channel authorization grants + `laravel::broadcast::private`/`public`
/// WebSocket publishing) while recording emitted events for deterministic testing.
#[derive(Clone)]
pub struct ReverbBroadcaster {
    settings: ReverbSettings,
    live_publish: bool,
    recorded: Arc<Mutex<VecDeque<BroadcastRecord>>>,
    max_recorded: usize,
}

impl fmt::Debug for ReverbBroadcaster {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReverbBroadcaster")
            .field("app_id", &self.settings.app_id)
            .field("live_publish", &self.live_publish)
            .finish()
    }
}

impl Default for ReverbBroadcaster {
    fn default() -> Self {
        Self::new(ReverbSettings::new(
            "lighthouse-app",
            "lighthouse-key",
            "lighthouse-secret",
        ))
    }
}

impl ReverbBroadcaster {
    /// Creates a [`ReverbBroadcaster`] using the provided `laravel::config::broadcasting::Reverb` settings.
    #[must_use]
    pub fn new(settings: ReverbSettings) -> Self {
        Self {
            settings,
            live_publish: false,
            recorded: Arc::new(Mutex::new(VecDeque::new())),
            max_recorded: DEFAULT_MAX_RECORDED_BROADCASTS,
        }
    }

    /// Configures maximum in-memory recorded broadcasts (`0` disables recording).
    #[must_use]
    pub const fn with_max_recorded(mut self, max_recorded: usize) -> Self {
        self.max_recorded = max_recorded;
        self
    }

    /// Enables live publishing through `laravel::broadcast` when executing inside a Laravel app context.
    #[must_use]
    pub const fn with_live_publish(mut self, enabled: bool) -> Self {
        self.live_publish = enabled;
        self
    }

    /// Returns the underlying `laravel::config::broadcasting::Reverb` settings.
    #[must_use]
    pub const fn settings(&self) -> &ReverbSettings {
        &self.settings
    }
}

#[async_trait]
impl SubscriptionBroadcaster for ReverbBroadcaster {
    fn driver_name(&self) -> &str {
        "reverb"
    }

    async fn broadcast(&self, subscriber: &Subscriber, data: JsonValue) -> Result<()> {
        let payload = wrap_subscription_payload(data, true);

        if self.live_publish && Context::current().is_some() {
            let pending = if let Some(bare) = subscriber.channel.strip_prefix("private-") {
                broadcast::private(bare)
            } else if let Some(bare) = subscriber.channel.strip_prefix("presence-") {
                broadcast::presence(bare)
            } else {
                broadcast::public(subscriber.channel.clone())
            };
            pending
                .send_now(MERIDIAS_BEACON_SUBSCRIPTION_EVENT, payload.clone())
                .await
                .map_err(|err| {
                    MeridiasBeaconError::internal(format!("Reverb broadcast failed: {err}"))
                })?;
        }

        push_bounded_record(
            &self.recorded,
            self.max_recorded,
            BroadcastRecord {
                driver: "reverb".to_owned(),
                channel: subscriber.channel.clone(),
                event: MERIDIAS_BEACON_SUBSCRIPTION_EVENT.to_owned(),
                payload,
                more: true,
            },
        );
        Ok(())
    }

    async fn authorize_channel(
        &self,
        channel: &str,
        socket_id: Option<&str>,
        user_data: Option<JsonValue>,
    ) -> Result<JsonValue> {
        let socket = socket_id.unwrap_or("0.0");
        let channel_data = user_data.map(|v| v.to_string());
        Ok(sign_pusher_channel_grant(
            &self.settings.key,
            &self.settings.secret,
            socket,
            channel,
            channel_data.as_deref(),
        ))
    }

    fn recorded(&self) -> Vec<BroadcastRecord> {
        self.recorded
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn clear_recorded(&self) {
        if let Ok(mut guard) = self.recorded.lock() {
            guard.clear();
        }
    }
}

/// Optional async HTTP transport callback for [`PusherBroadcaster`] receiving
/// `(endpoint_path, signed_query_params, json_body)`.
pub type PusherTransportFn = Arc<
    dyn Fn(String, Vec<(&'static str, String)>, Vec<u8>) -> Pin<Box<dyn Future<Output = Result<()>> + Send>>
        + Send
        + Sync
        + 'static,
>;

/// **Pusher** HTTP API compatible broadcast driver.
///
/// Computes Pusher-spec HMAC-SHA256 channel authorization grants and signed
/// `/apps/{app_id}/events` HTTP payloads, optionally delegating delivery to a custom
/// HTTP transport callback.
#[derive(Clone)]
pub struct PusherBroadcaster {
    settings: ReverbSettings,
    cluster: String,
    transport: Option<PusherTransportFn>,
    recorded: Arc<Mutex<VecDeque<BroadcastRecord>>>,
    max_recorded: usize,
}

impl fmt::Debug for PusherBroadcaster {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PusherBroadcaster")
            .field("app_id", &self.settings.app_id)
            .field("cluster", &self.cluster)
            .field("has_transport", &self.transport.is_some())
            .finish()
    }
}

impl Default for PusherBroadcaster {
    fn default() -> Self {
        Self::new("pusher-app", "pusher-key", "pusher-secret", "mt1")
    }
}

impl PusherBroadcaster {
    /// Creates a [`PusherBroadcaster`] with the given Pusher credentials and cluster.
    #[must_use]
    pub fn new(
        app_id: impl Into<String>,
        key: impl Into<String>,
        secret: impl Into<String>,
        cluster: impl Into<String>,
    ) -> Self {
        Self {
            settings: ReverbSettings::new(app_id, key, secret),
            cluster: cluster.into(),
            transport: None,
            recorded: Arc::new(Mutex::new(VecDeque::new())),
            max_recorded: DEFAULT_MAX_RECORDED_BROADCASTS,
        }
    }

    /// Configures maximum in-memory recorded broadcasts (`0` disables recording).
    #[must_use]
    pub const fn with_max_recorded(mut self, max_recorded: usize) -> Self {
        self.max_recorded = max_recorded;
        self
    }

    /// Attaches an async HTTP transport callback invoked on every Pusher broadcast.
    #[must_use]
    pub fn with_transport(mut self, transport: PusherTransportFn) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Returns the configured Pusher cluster name (e.g. `"mt1"`, `"eu"`).
    #[must_use]
    pub fn cluster(&self) -> &str {
        &self.cluster
    }

    /// Returns the configured Pusher application key.
    #[must_use]
    pub fn settings_key(&self) -> &str {
        &self.settings.key
    }

    /// Returns the configured Pusher application secret.
    #[must_use]
    pub fn settings_secret(&self) -> &str {
        &self.settings.secret
    }
}

#[async_trait]
impl SubscriptionBroadcaster for PusherBroadcaster {
    fn driver_name(&self) -> &str {
        "pusher"
    }

    async fn broadcast(&self, subscriber: &Subscriber, data: JsonValue) -> Result<()> {
        let payload = wrap_subscription_payload(data, true);
        let data_str = serde_json::to_string(&payload)?;
        let body = serde_json::to_vec(&json!({
            "name": MERIDIAS_BEACON_SUBSCRIPTION_EVENT,
            "channels": [subscriber.channel.clone()],
            "data": data_str,
        }))?;

        if let Some(transport) = &self.transport {
            let path = format!("/apps/{}/events", self.settings.app_id);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
                .to_string();
            let body_sha = sha256_hex(&body);
            let canonical_query = format!(
                "auth_key={}&auth_timestamp={ts}&auth_version=1.0&body_sha256={body_sha}",
                self.settings.key
            );
            let string_to_sign = format!("POST\n{path}\n{canonical_query}");
            let sig = hmac_sha256_hex(self.settings.secret.as_bytes(), string_to_sign.as_bytes());
            let query = vec![
                ("auth_key", self.settings.key.clone()),
                ("auth_timestamp", ts),
                ("auth_version", "1.0".to_owned()),
                ("body_sha256", body_sha),
                ("auth_signature", sig),
            ];
            transport(path, query, body).await?;
        }

        push_bounded_record(
            &self.recorded,
            self.max_recorded,
            BroadcastRecord {
                driver: "pusher".to_owned(),
                channel: subscriber.channel.clone(),
                event: MERIDIAS_BEACON_SUBSCRIPTION_EVENT.to_owned(),
                payload,
                more: true,
            },
        );
        Ok(())
    }

    async fn authorize_channel(
        &self,
        channel: &str,
        socket_id: Option<&str>,
        user_data: Option<JsonValue>,
    ) -> Result<JsonValue> {
        let socket = socket_id.unwrap_or("0.0");
        let channel_data = user_data.map(|v| v.to_string());
        Ok(sign_pusher_channel_grant(
            &self.settings.key,
            &self.settings.secret,
            socket,
            channel,
            channel_data.as_deref(),
        ))
    }

    fn recorded(&self) -> Vec<BroadcastRecord> {
        self.recorded
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn clear_recorded(&self) {
        if let Ok(mut guard) = self.recorded.lock() {
            guard.clear();
        }
    }
}

/// **Echo / SSE** (Server-Sent Events) broadcast driver built on `tokio::sync::broadcast`
/// channels plus a per-channel event buffer so `GET /graphql/subscriptions/sse/{channel}`
/// can stream both buffered and live `text/event-stream` events cleanly.
#[derive(Debug, Clone)]
pub struct EchoBroadcaster {
    channels: Arc<RwLock<BTreeMap<String, tokio_broadcast::Sender<SseEvent>>>>,
    buffers: Arc<RwLock<BTreeMap<String, Vec<SseEvent>>>>,
    recorded: Arc<Mutex<VecDeque<BroadcastRecord>>>,
    max_recorded: usize,
    capacity: usize,
}

impl Default for EchoBroadcaster {
    fn default() -> Self {
        Self::new(64)
    }
}

impl EchoBroadcaster {
    /// Creates an [`EchoBroadcaster`] with per-channel broadcast ring buffer `capacity`.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            channels: Arc::new(RwLock::new(BTreeMap::new())),
            buffers: Arc::new(RwLock::new(BTreeMap::new())),
            recorded: Arc::new(Mutex::new(VecDeque::new())),
            max_recorded: DEFAULT_MAX_RECORDED_BROADCASTS,
            capacity: capacity.max(1),
        }
    }

    /// Configures maximum in-memory recorded broadcasts (`0` disables recording).
    #[must_use]
    pub const fn with_max_recorded(mut self, max_recorded: usize) -> Self {
        self.max_recorded = max_recorded;
        self
    }

    /// Subscribes to live [`SseEvent`]s published on `channel`.
    #[must_use]
    pub fn subscribe_channel(&self, channel: &str) -> tokio_broadcast::Receiver<SseEvent> {
        if let Ok(mut guard) = self.channels.write() {
            let sender = guard
                .entry(channel.to_owned())
                .or_insert_with(|| tokio_broadcast::channel(self.capacity).0);
            sender.subscribe()
        } else {
            tokio_broadcast::channel(self.capacity).1
        }
    }

    /// Returns a snapshot of buffered [`SseEvent`]s emitted on `channel`.
    #[must_use]
    pub fn buffered_events(&self, channel: &str) -> Vec<SseEvent> {
        self.buffers
            .read()
            .ok()
            .and_then(|g| g.get(channel).cloned())
            .unwrap_or_default()
    }

    /// Drains and returns buffered [`SseEvent`]s for `channel`.
    #[must_use]
    pub fn drain_channel_events(&self, channel: &str) -> Vec<SseEvent> {
        self.buffers
            .write()
            .ok()
            .and_then(|mut g| g.remove(channel))
            .unwrap_or_default()
    }
}

#[async_trait]
impl SubscriptionBroadcaster for EchoBroadcaster {
    fn driver_name(&self) -> &str {
        "echo"
    }

    async fn broadcast(&self, subscriber: &Subscriber, data: JsonValue) -> Result<()> {
        let payload = wrap_subscription_payload(data, true);
        let sse = SseEvent {
            event: MERIDIAS_BEACON_SUBSCRIPTION_EVENT.to_owned(),
            channel: subscriber.channel.clone(),
            data: payload.clone(),
        };

        if let Ok(mut buf) = self.buffers.write() {
            buf.entry(subscriber.channel.clone())
                .or_default()
                .push(sse.clone());
        }
        if let Ok(mut guard) = self.channels.write() {
            let sender = guard
                .entry(subscriber.channel.clone())
                .or_insert_with(|| tokio_broadcast::channel(self.capacity).0);
            let _ = sender.send(sse);
        }
        push_bounded_record(
            &self.recorded,
            self.max_recorded,
            BroadcastRecord {
                driver: "echo".to_owned(),
                channel: subscriber.channel.clone(),
                event: MERIDIAS_BEACON_SUBSCRIPTION_EVENT.to_owned(),
                payload,
                more: true,
            },
        );
        Ok(())
    }

    fn recorded(&self) -> Vec<BroadcastRecord> {
        self.recorded
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn clear_recorded(&self) {
        if let Ok(mut guard) = self.recorded.lock() {
            guard.clear();
        }
        if let Ok(mut buf) = self.buffers.write() {
            buf.clear();
        }
    }
}

/// **Log** broadcast driver for local development: logs each broadcast via `tracing::debug!`
/// and captures bounded records in memory for diagnostics and tests.
#[derive(Debug, Clone)]
pub struct LogBroadcaster {
    recorded: Arc<Mutex<VecDeque<BroadcastRecord>>>,
    max_recorded: usize,
}

impl Default for LogBroadcaster {
    fn default() -> Self {
        Self::new()
    }
}

impl LogBroadcaster {
    /// Creates a new [`LogBroadcaster`] with [`DEFAULT_MAX_RECORDED_BROADCASTS`] retention.
    #[must_use]
    pub fn new() -> Self {
        Self {
            recorded: Arc::new(Mutex::new(VecDeque::new())),
            max_recorded: DEFAULT_MAX_RECORDED_BROADCASTS,
        }
    }

    /// Configures maximum in-memory recorded broadcasts (`0` disables recording).
    #[must_use]
    pub const fn with_max_recorded(mut self, max_recorded: usize) -> Self {
        self.max_recorded = max_recorded;
        self
    }
}

#[async_trait]
impl SubscriptionBroadcaster for LogBroadcaster {
    fn driver_name(&self) -> &str {
        "log"
    }

    async fn broadcast(&self, subscriber: &Subscriber, data: JsonValue) -> Result<()> {
        let payload = wrap_subscription_payload(data, true);
        tracing::debug!(
            driver = "log",
            channel = %subscriber.channel,
            topic = %subscriber.topic,
            event = MERIDIAS_BEACON_SUBSCRIPTION_EVENT,
            payload = %payload,
            "Lighthouse GraphQL subscription broadcast"
        );
        push_bounded_record(
            &self.recorded,
            self.max_recorded,
            BroadcastRecord {
                driver: "log".to_owned(),
                channel: subscriber.channel.clone(),
                event: MERIDIAS_BEACON_SUBSCRIPTION_EVENT.to_owned(),
                payload,
                more: true,
            },
        );
        Ok(())
    }

    fn recorded(&self) -> Vec<BroadcastRecord> {
        self.recorded
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn clear_recorded(&self) {
        if let Ok(mut guard) = self.recorded.lock() {
            guard.clear();
        }
    }
}

/// Manager resolving subscription broadcast drivers (`"reverb"`, `"pusher"`, `"echo"`, `"log"`)
/// and raising [`MeridiasBeaconError::InvalidDriver`] for unrecognized driver names.
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\BroadcastDriverManager`.
#[derive(Debug, Clone)]
pub struct BroadcastDriverManager {
    default_driver: String,
    reverb: Arc<ReverbBroadcaster>,
    pusher: Arc<PusherBroadcaster>,
    echo: Arc<EchoBroadcaster>,
    log: Arc<LogBroadcaster>,
    custom: BTreeMap<String, Arc<dyn SubscriptionBroadcaster>>,
}

impl Default for BroadcastDriverManager {
    fn default() -> Self {
        Self::new("reverb")
    }
}

impl BroadcastDriverManager {
    /// Creates a [`BroadcastDriverManager`] pre-populated with all 4 built-in drivers
    /// (`reverb`, `pusher`, `echo`, `log`) and the configured `default_driver`.
    #[must_use]
    pub fn new(default_driver: impl Into<String>) -> Self {
        Self {
            default_driver: default_driver.into(),
            reverb: Arc::new(ReverbBroadcaster::default()),
            pusher: Arc::new(PusherBroadcaster::default()),
            echo: Arc::new(EchoBroadcaster::default()),
            log: Arc::new(LogBroadcaster::new()),
            custom: BTreeMap::new(),
        }
    }

    /// Returns the configured default driver name.
    #[must_use]
    pub fn default_driver_name(&self) -> &str {
        &self.default_driver
    }

    /// Overrides the default driver name.
    pub fn set_default_driver(&mut self, driver: impl Into<String>) {
        self.default_driver = driver.into();
    }

    /// Registers or overrides a custom named [`SubscriptionBroadcaster`].
    pub fn register_driver(
        &mut self,
        name: impl Into<String>,
        broadcaster: Arc<dyn SubscriptionBroadcaster>,
    ) {
        self.custom.insert(name.into(), broadcaster);
    }

    /// Returns the built-in [`ReverbBroadcaster`].
    #[must_use]
    pub fn reverb(&self) -> Arc<ReverbBroadcaster> {
        Arc::clone(&self.reverb)
    }

    /// Returns the built-in [`PusherBroadcaster`].
    #[must_use]
    pub fn pusher(&self) -> Arc<PusherBroadcaster> {
        Arc::clone(&self.pusher)
    }

    /// Returns the built-in [`EchoBroadcaster`] (SSE hub).
    #[must_use]
    pub fn echo(&self) -> Arc<EchoBroadcaster> {
        Arc::clone(&self.echo)
    }

    /// Returns the built-in [`LogBroadcaster`].
    #[must_use]
    pub fn log(&self) -> Arc<LogBroadcaster> {
        Arc::clone(&self.log)
    }

    /// Resolves a driver by name (or the configured default when `name` is `None`),
    /// returning [`MeridiasBeaconError::InvalidDriver`] for unknown driver names.
    pub fn driver(&self, name: Option<&str>) -> Result<Arc<dyn SubscriptionBroadcaster>> {
        let target = name.unwrap_or(&self.default_driver);
        if let Some(custom) = self.custom.get(target) {
            return Ok(Arc::clone(custom));
        }
        match target {
            "reverb" => Ok(Arc::clone(&self.reverb) as Arc<dyn SubscriptionBroadcaster>),
            "pusher" => Ok(Arc::clone(&self.pusher) as Arc<dyn SubscriptionBroadcaster>),
            "echo" | "sse" => Ok(Arc::clone(&self.echo) as Arc<dyn SubscriptionBroadcaster>),
            "log" => Ok(Arc::clone(&self.log) as Arc<dyn SubscriptionBroadcaster>),
            other => Err(MeridiasBeaconError::invalid_driver(format!(
                "Unsupported subscription broadcast driver `{other}`; expected `reverb`, `pusher`, `echo`, or `log`."
            ))),
        }
    }
}

type HmacSha256 = Hmac<Sha256>;

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    to_hex(&digest)
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let bytes = hex.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key length");
    mac.update(message);
    let digest = mac.finalize().into_bytes();
    to_hex(&digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_hmac_vectors_match_rfc() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Official Pusher auth signature test vector
        assert_eq!(
            hmac_sha256_hex(b"7ad3773142a6692b25b8", b"1234.1234:private-foobar"),
            "58df8b0c36d6982b82c3ecf6b4662e34fe8c25bba48f5369f135bf843651c3a4"
        );
    }
}
