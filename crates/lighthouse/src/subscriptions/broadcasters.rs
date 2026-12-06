//! Subscription broadcast drivers ([`SubscriptionBroadcaster`],
//! [`BroadcastDriverManager`]) and all 4 built-in drivers:
//! [`ReverbBroadcaster`], [`PusherBroadcaster`], [`EchoBroadcaster`] (SSE),
//! and [`LogBroadcaster`].

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use laravel::broadcast;
use laravel::config::broadcasting::Reverb as ReverbSettings;
use laravel::context::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use tokio::sync::broadcast as tokio_broadcast;

use crate::error::{LighthouseError, Result};

use super::subscription::Subscriber;

/// Default Pusher / Reverb / SSE event name emitted for Lighthouse GraphQL subscriptions.
pub const LIGHTHOUSE_SUBSCRIPTION_EVENT: &str = "lighthouse-subscription";

/// Recorded broadcast emission captured by drivers for inspection and `TestsSubscriptions`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BroadcastRecord {
    /// Driver name (`"reverb"`, `"pusher"`, `"echo"`, or `"log"`).
    pub driver: String,
    /// Target private channel name.
    pub channel: String,
    /// Event name (defaults to [`LIGHTHOUSE_SUBSCRIPTION_EVENT`]).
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
    recorded: Arc<Mutex<Vec<BroadcastRecord>>>,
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
            recorded: Arc::new(Mutex::new(Vec::new())),
        }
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
                .send_now(LIGHTHOUSE_SUBSCRIPTION_EVENT, payload.clone())
                .await
                .map_err(|err| {
                    LighthouseError::Execution(format!("Reverb broadcast failed: {err}"))
                })?;
        }

        if let Ok(mut guard) = self.recorded.lock() {
            guard.push(BroadcastRecord {
                driver: "reverb".to_owned(),
                channel: subscriber.channel.clone(),
                event: LIGHTHOUSE_SUBSCRIPTION_EVENT.to_owned(),
                payload,
                more: true,
            });
        }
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
            .map(|g| g.clone())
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
    recorded: Arc<Mutex<Vec<BroadcastRecord>>>,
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
            recorded: Arc::new(Mutex::new(Vec::new())),
        }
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
            "name": LIGHTHOUSE_SUBSCRIPTION_EVENT,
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

        if let Ok(mut guard) = self.recorded.lock() {
            guard.push(BroadcastRecord {
                driver: "pusher".to_owned(),
                channel: subscriber.channel.clone(),
                event: LIGHTHOUSE_SUBSCRIPTION_EVENT.to_owned(),
                payload,
                more: true,
            });
        }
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
            .map(|g| g.clone())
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
    recorded: Arc<Mutex<Vec<BroadcastRecord>>>,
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
            recorded: Arc::new(Mutex::new(Vec::new())),
            capacity: capacity.max(1),
        }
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
            event: LIGHTHOUSE_SUBSCRIPTION_EVENT.to_owned(),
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
        if let Ok(mut guard) = self.recorded.lock() {
            guard.push(BroadcastRecord {
                driver: "echo".to_owned(),
                channel: subscriber.channel.clone(),
                event: LIGHTHOUSE_SUBSCRIPTION_EVENT.to_owned(),
                payload,
                more: true,
            });
        }
        Ok(())
    }

    fn recorded(&self) -> Vec<BroadcastRecord> {
        self.recorded
            .lock()
            .map(|g| g.clone())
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

/// **Log** broadcast driver for local development: logs each broadcast via `tracing::info!`
/// and captures records in memory for diagnostics and tests.
#[derive(Debug, Clone, Default)]
pub struct LogBroadcaster {
    recorded: Arc<Mutex<Vec<BroadcastRecord>>>,
}

impl LogBroadcaster {
    /// Creates a new [`LogBroadcaster`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl SubscriptionBroadcaster for LogBroadcaster {
    fn driver_name(&self) -> &str {
        "log"
    }

    async fn broadcast(&self, subscriber: &Subscriber, data: JsonValue) -> Result<()> {
        let payload = wrap_subscription_payload(data, true);
        tracing::info!(
            driver = "log",
            channel = %subscriber.channel,
            topic = %subscriber.topic,
            event = LIGHTHOUSE_SUBSCRIPTION_EVENT,
            payload = %payload,
            "Lighthouse GraphQL subscription broadcast"
        );
        if let Ok(mut guard) = self.recorded.lock() {
            guard.push(BroadcastRecord {
                driver: "log".to_owned(),
                channel: subscriber.channel.clone(),
                event: LIGHTHOUSE_SUBSCRIPTION_EVENT.to_owned(),
                payload,
                more: true,
            });
        }
        Ok(())
    }

    fn recorded(&self) -> Vec<BroadcastRecord> {
        self.recorded
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn clear_recorded(&self) {
        if let Ok(mut guard) = self.recorded.lock() {
            guard.clear();
        }
    }
}

/// Manager resolving subscription broadcast drivers (`"reverb"`, `"pusher"`, `"echo"`, `"log"`)
/// and raising [`LighthouseError::InvalidDriver`] for unrecognized driver names.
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
    /// returning [`LighthouseError::InvalidDriver`] for unknown driver names.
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
            other => Err(LighthouseError::invalid_driver(format!(
                "Unsupported subscription broadcast driver `{other}`; expected `reverb`, `pusher`, `echo`, or `log`."
            ))),
        }
    }
}

// Pure-Rust FIPS 180-4 SHA-256 and RFC 2104 HMAC-SHA256 (`#![forbid(unsafe_code)]`)
// for Pusher / Reverb channel authorization signatures and signed API queries.

const SHA256_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4,
    0xab1c_5ed5, 0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe,
    0x9bdc_06a7, 0xc19b_f174, 0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f,
    0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da, 0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967, 0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc,
    0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85, 0xa2bf_e8a1, 0xa81a_664b,
    0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070, 0x19a4_c116,
    0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7,
    0xc671_78f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (blocks, _) = padded.as_chunks::<64>();
    for block in blocks {
        let mut w = [0u32; 64];
        let (words, _) = block.as_chunks::<4>();
        for (i, word) in words.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut digest = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        digest[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        block[..32].copy_from_slice(&hashed);
    } else {
        block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= block[i];
        opad[i] ^= block[i];
    }

    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = sha256(&inner);

    let mut outer = [0u8; 96];
    outer[..64].copy_from_slice(&opad);
    outer[64..].copy_from_slice(&inner_hash);
    sha256(&outer)
}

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
    to_hex(&sha256(data))
}

fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    to_hex(&hmac_sha256(key, message))
}
