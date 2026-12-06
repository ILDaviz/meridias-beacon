//! Subscription HTTP endpoints (`SubscriptionController` and `SubscriptionRouter`):
//! - `POST /graphql/subscriptions/auth`
//! - `POST /graphql/subscriptions/webhook`
//! - `GET /graphql/subscriptions/sse/{channel}`

use axum::body::Body;
use axum::extract::{Path, Request as AxumRequest};
use http::{StatusCode, header};
use laravel::container::{Inject, Registrar};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};

use super::registry::SubscriptionService;

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Request payload accepted by `POST /graphql/subscriptions/auth`.
#[derive(Debug, Clone, Deserialize)]
pub struct ChannelAuthRequest {
    /// Target private channel name (e.g. `"private-lighthouse-postUpdated-1"`).
    pub channel_name: String,
    /// Optional client WebSocket socket ID (e.g. `"1234.5678"`).
    #[serde(default)]
    pub socket_id: Option<String>,
}

/// HTTP controller exposing Lighthouse subscription endpoints:
/// - `POST /graphql/subscriptions/auth` (channel authorization)
/// - `POST /graphql/subscriptions/webhook` (driver disconnect / `channel_vacated` webhook)
/// - `GET /graphql/subscriptions/sse/{channel}` (Echo/SSE `text/event-stream` endpoint)
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\SubscriptionController`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SubscriptionController;

impl SubscriptionController {
    /// Handles `POST /graphql/subscriptions/auth` (JSON or `application/x-www-form-urlencoded`).
    pub async fn authorize(
        service: Inject<SubscriptionService>,
        request: AxumRequest,
    ) -> axum::response::Response {
        let content_type = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();

        let bytes = match axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES).await {
            Ok(b) => b,
            Err(err) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("Failed to read request body: {err}") }),
                );
            }
        };

        let parsed: Option<ChannelAuthRequest> = if content_type.contains("application/json") {
            serde_json::from_slice(&bytes).ok()
        } else {
            serde_json::from_slice(&bytes)
                .ok()
                .or_else(|| parse_form_auth(&bytes))
        };

        let Some(auth_req) = parsed else {
            return json_response(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "Missing `channel_name` in subscription auth payload." }),
            );
        };

        match service
            .authorizer()
            .authorize_channel(&auth_req.channel_name, auth_req.socket_id.as_deref())
            .await
        {
            Ok(grant) => json_response(StatusCode::OK, &grant),
            Err(err) => json_response(
                StatusCode::FORBIDDEN,
                &json!({ "error": err.to_string() }),
            ),
        }
    }

    /// Handles `POST /graphql/subscriptions/webhook` (evicts vacated channels from storage).
    pub async fn webhook(
        service: Inject<SubscriptionService>,
        request: AxumRequest,
    ) -> axum::response::Response {
        let bytes = match axum::body::to_bytes(request.into_body(), MAX_BODY_BYTES).await {
            Ok(b) => b,
            Err(err) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("Failed to read webhook body: {err}") }),
                );
            }
        };

        let payload: JsonValue = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(err) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": format!("Invalid webhook JSON: {err}") }),
                );
            }
        };

        let driver = match service.drivers().driver(None) {
            Ok(d) => d,
            Err(err) => {
                return json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": err.to_string() }),
                );
            }
        };

        let vacated = match driver.hook(&payload).await {
            Ok(v) => v,
            Err(err) => {
                return json_response(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": err.to_string() }),
                );
            }
        };

        let mut removed = 0usize;
        for channel in &vacated {
            if let Ok(Some(_)) = service.storage().delete_subscriber(channel).await {
                removed += 1;
            }
        }

        json_response(
            StatusCode::OK,
            &json!({
                "status": "ok",
                "vacated": vacated,
                "removed": removed,
            }),
        )
    }

    /// Handles `GET /graphql/subscriptions/sse/{channel}` returning buffered
    /// Server-Sent Events (`text/event-stream`) from [`crate::subscriptions::EchoBroadcaster`].
    pub async fn sse(
        service: Inject<SubscriptionService>,
        Path(channel): Path<String>,
    ) -> axum::response::Response {
        match service.storage().subscriber_by_channel(&channel).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return json_response(
                    StatusCode::NOT_FOUND,
                    &json!({ "error": format!("Unknown subscription channel `{channel}`.") }),
                );
            }
            Err(err) => {
                return json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({ "error": err.to_string() }),
                );
            }
        }

        let events = service.drivers().echo().drain_channel_events(&channel);
        let mut body = String::new();
        if events.is_empty() {
            body.push_str(": connected\n\n");
        } else {
            for ev in events {
                body.push_str(&ev.to_wire_frame());
            }
        }

        axum::response::Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-cache")
            .body(Body::from(body))
            .expect("valid SSE response")
    }
}

/// Mounts all Lighthouse subscription HTTP routes onto a Laravel application [`Registrar`].
///
/// Mirrors `Nuwave\Lighthouse\Subscriptions\SubscriptionRouter`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SubscriptionRouter;

impl SubscriptionRouter {
    /// Registers [`SubscriptionService`] in the container and mounts:
    /// - `POST /graphql/subscriptions/auth`
    /// - `POST /graphql/subscriptions/webhook`
    /// - `GET /graphql/subscriptions/sse/{channel}`
    pub fn register(app: &mut Registrar, service: SubscriptionService) {
        Self::register_with_prefix(app, "/graphql/subscriptions", service);
    }

    /// Registers [`SubscriptionService`] and mounts subscription routes under `prefix`.
    pub fn register_with_prefix(
        app: &mut Registrar,
        prefix: &str,
        service: SubscriptionService,
    ) {
        app.instance(service);
        let base = prefix.trim_end_matches('/').to_owned();
        let auth_uri = format!("{base}/auth");
        let webhook_uri = format!("{base}/webhook");
        let sse_uri = format!("{base}/sse/{{channel}}");

        app.routing().routes(move |route| {
            route.post(&auth_uri, SubscriptionController::authorize);
            route.post(&webhook_uri, SubscriptionController::webhook);
            route.get(&sse_uri, SubscriptionController::sse);
        });
    }
}

fn json_response(status: StatusCode, body: &JsonValue) -> axum::response::Response {
    let payload = serde_json::to_string(body).unwrap_or_else(|_| "{}".to_owned());
    axum::response::Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload))
        .expect("valid JSON response")
}

fn parse_form_auth(bytes: &[u8]) -> Option<ChannelAuthRequest> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut channel_name = None;
    let mut socket_id = None;
    for pair in text.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            let decoded = percent_decode(v);
            match k {
                "channel_name" => channel_name = Some(decoded),
                "socket_id" => socket_id = Some(decoded),
                _ => {}
            }
        }
    }
    Some(ChannelAuthRequest {
        channel_name: channel_name?,
        socket_id,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
