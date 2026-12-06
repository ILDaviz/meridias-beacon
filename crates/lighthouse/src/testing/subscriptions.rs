//! Testing helper [`TestsSubscriptions`] and [`SubscriptionTestHelper`] for
//! asserting GraphQL subscription handshakes, channels, and broadcasts.

use serde_json::Value as JsonValue;

use crate::error::Result;
use crate::subscriptions::{BroadcastRecord, SubscriptionService};

/// Helper trait mirroring `Nuwave\Lighthouse\Testing\TestsSubscriptions`.
///
/// Implemented automatically for [`laravel::Application`] and [`SubscriptionService`]
/// so tests can assert subscription broadcasts, extract subscribed channels, and
/// trigger/clear subscription state ergonomically.
pub trait TestsSubscriptions {
    /// Returns a [`SubscriptionTestHelper`] bound to this test harness's [`SubscriptionService`].
    fn subscriptions_helper(&self) -> SubscriptionTestHelper;
}

impl TestsSubscriptions for SubscriptionService {
    fn subscriptions_helper(&self) -> SubscriptionTestHelper {
        SubscriptionTestHelper::new(self.clone())
    }
}

/// Stateful helper for inspecting and asserting GraphQL subscription broadcasts in tests.
#[derive(Debug, Clone)]
pub struct SubscriptionTestHelper {
    service: SubscriptionService,
}

impl SubscriptionTestHelper {
    /// Wraps a [`SubscriptionService`] for test assertions.
    #[must_use]
    pub fn new(service: SubscriptionService) -> Self {
        Self { service }
    }

    /// Resolves [`SubscriptionService`] from a booted [`laravel::Application`].
    pub async fn from_app(app: &laravel::Application) -> Self {
        let service = app.resolve::<SubscriptionService>().await;
        Self::new((*service).clone())
    }

    /// Returns the underlying [`SubscriptionService`].
    #[must_use]
    pub const fn service(&self) -> &SubscriptionService {
        &self.service
    }

    /// Triggers a broadcast on `subscription_name` with payload `root` immediately.
    pub async fn broadcast(&self, subscription_name: &str, root: JsonValue) -> Result<usize> {
        self.service
            .broadcast(subscription_name, root, Some(false))
            .await
    }

    /// Returns all broadcasts recorded on the active default broadcast driver.
    #[must_use]
    pub fn recorded_broadcasts(&self) -> Vec<BroadcastRecord> {
        self.service
            .drivers()
            .driver(None)
            .map(|d| d.recorded())
            .unwrap_or_default()
    }

    /// Returns all recorded broadcasts targeted at a specific `channel`.
    #[must_use]
    pub fn broadcasts_for_channel(&self, channel: &str) -> Vec<BroadcastRecord> {
        self.recorded_broadcasts()
            .into_iter()
            .filter(|r| r.channel == channel)
            .collect()
    }

    /// Clears recorded broadcasts on the active driver and clears stored subscribers.
    pub async fn reset(&self) -> Result<()> {
        if let Ok(driver) = self.service.drivers().driver(None) {
            driver.clear_recorded();
        }
        self.service.job_queue().clear();
        self.service.storage().clear().await
    }

    /// Extracts the subscription channel name from a GraphQL response JSON
    /// (`extensions.lighthouse_subscriptions.channel` or `channels.<field>`).
    #[must_use]
    pub fn extract_channel(response_json: &JsonValue, field_name: Option<&str>) -> Option<String> {
        let ext = response_json
            .get("extensions")
            .and_then(|e| e.get("lighthouse_subscriptions"))?;
        if let Some(ch) = ext.get("channel").and_then(JsonValue::as_str) {
            return Some(ch.to_owned());
        }
        let channels = ext.get("channels").and_then(JsonValue::as_object)?;
        if let Some(field) = field_name {
            channels
                .get(field)
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        } else {
            channels
                .values()
                .next()
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        }
    }

    /// Asserts that at least one broadcast was emitted on `channel`.
    pub fn assert_broadcasted(&self, channel: &str) {
        let count = self.broadcasts_for_channel(channel).len();
        assert!(
            count > 0,
            "Expected at least one broadcast on channel `{channel}`, found 0 (all recorded: {:?})",
            self.recorded_broadcasts()
        );
    }

    /// Asserts that `expected` broadcasts were emitted on `channel`.
    pub fn assert_broadcasted_count(&self, channel: &str, expected: usize) {
        let actual = self.broadcasts_for_channel(channel).len();
        assert_eq!(
            actual, expected,
            "Expected {expected} broadcasts on channel `{channel}`, found {actual}"
        );
    }

    /// Asserts that NO broadcast was emitted on `channel`.
    pub fn assert_not_broadcasted(&self, channel: &str) {
        let actual = self.broadcasts_for_channel(channel);
        assert!(
            actual.is_empty(),
            "Expected no broadcasts on channel `{channel}`, found {}: {actual:?}",
            actual.len()
        );
    }
}
