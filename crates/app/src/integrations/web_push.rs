//! Web Push: `WebPush::Notification` and `WebPush::Pool` (reference/lib/web_push), the gem
//! request they make (web-push 3.1.0 with the `WebPush::PersistentRequest` patch in
//! reference/config/initializers/web_push.rb), and `Room::MessagePusher#push`.
//!
//! Delivery resolves the endpoint on the worker, only for a permitted `https://…:443` push
//! service, through the private network guard, and connects to that address with no proxy.

pub mod encryption;
pub mod pool;
mod vapid;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use campfire_db::{Connection, Message, PushPayload, PushSubscription, RichText, Timestamp};

use crate::net::http::{self, Endpoint, HttpError, Timeouts};
use crate::net::{Network, guard};

pub use encryption::EncryptionError;
pub use pool::Pool;
pub use vapid::{VapidConfig, VapidError};

/// `WebPush::Request#default_options[:ttl]`: four weeks.
const TTL_SECONDS: u64 = 60 * 60 * 24 * 7 * 4;
const URGENCY: &str = "high";
/// Per connect and read. The web-push gem leaves `Net::HTTP`'s 60 seconds, which let a slow push
/// service hold one of the pool's few workers for minutes.
const TIMEOUTS: Timeouts = Timeouts {
    open: Duration::from_secs(10),
    read: Duration::from_secs(10),
    write: http::NET_HTTP_DEFAULT_TIMEOUT,
};
/// For a whole delivery, from resolving the push service's host to its last reply byte.
const DELIVERY_DEADLINE: Duration = Duration::from_secs(30);
/// `Rails.application.routes.url_helpers.account_logo_path`
const ICON_PATH: &str = "/account/logo";
/// The most of a refusal's body read for its reason code; a longer body is left unread.
const BODY_READ_LIMIT: usize = 8 * 1024;
/// How long a refusal's body may take to arrive. The status alone decides what happens to the
/// subscription, so a slow body must never turn a 410 into a timeout.
const REFUSAL_BODY_WAIT: Duration = Duration::from_secs(2);

/// `Push::Subscription#notification(title:, body:, path:)`: built on the enqueuing side, with
/// the badge counted there. The endpoint is resolved only when it's delivered.
#[derive(Debug, Clone)]
pub struct Notification {
    pub title: String,
    pub body: String,
    pub path: String,
    pub tag: Option<String>,
    pub badge: i64,
    pub subscription: PushSubscription,
}

impl Notification {
    /// `subscription.notification(**payload)`: the badge is `user.memberships.unread.count`.
    pub fn build(
        conn: &Connection,
        subscription: &PushSubscription,
        payload: &PushPayload,
        now: Timestamp,
    ) -> campfire_db::Result<Self> {
        Ok(Self::with_badge(
            subscription,
            payload,
            subscription.badge(conn, now)?,
        ))
    }

    fn with_badge(subscription: &PushSubscription, payload: &PushPayload, badge: i64) -> Self {
        Self {
            title: payload.title.clone(),
            body: payload.body.clone(),
            path: payload.path.clone(),
            tag: payload.tag.clone(),
            badge,
            subscription: subscription.clone(),
        }
    }

    /// `encoded_message`: `JSON.generate` (plain JSON, no HTML escaping).
    pub fn encoded_message(&self) -> String {
        serde_json::json!({
            "title": self.title,
            "options": { "body": self.body, "icon": ICON_PATH, "tag": self.tag, "data": { "path": self.path, "badge": self.badge } }
        })
        .to_string()
    }

    /// `WebPush::Notification#deliver`: nothing happens when the endpoint isn't a permitted push
    /// service or doesn't resolve to a public address (`Ok(None)`); otherwise the push
    /// service's status.
    pub async fn deliver(
        &self,
        net: &Network,
        vapid: &VapidConfig,
    ) -> Result<Option<u16>, DeliveryError> {
        let Some(host) = self
            .subscription
            .resolved_endpoint_ip(&|host| Some(host.to_string()))
        else {
            return Ok(None);
        };
        // One deadline covers the lookup and the exchange, so a stalled resolver can't add to it.
        let deadline = tokio::time::Instant::now() + DELIVERY_DEADLINE;
        let lookup =
            tokio::time::timeout_at(deadline, guard::resolve(net.resolver.as_ref(), &host))
                .await
                .map_err(|_| HttpError::OpenTimeout)?;
        let endpoint_ip = match lookup {
            Ok(ip) => ip,
            Err(error) => {
                tracing::warn!(
                    %error,
                    host,
                    subscription_id = self.subscription.id,
                    "web push: the push service's host has no public address; not delivered"
                );
                return Ok(None);
            }
        };
        payload_send(
            net,
            vapid,
            endpoint_ip,
            &self.subscription,
            self.encoded_message().as_bytes(),
            unix_now(),
            deadline,
        )
        .await
        .map(Some)
    }
}

/// What `WebPush.payload_send` raised.
#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// `WebPush::ExpiredSubscription` (410) and `WebPush::InvalidSubscription` (404): the push
    /// service doesn't know the subscription (any more).
    #[error("{kind}: host: {host}, status: {status}{}", reason_suffix(*.reason))]
    SubscriptionGone {
        kind: &'static str,
        host: String,
        status: u16,
        /// The push service's error code, when its reply named a known one.
        reason: Option<&'static str>,
    },
    /// The gem's other `ResponseError`s: 401/403 and 400 "UnauthorizedRegistration"
    /// (`Unauthorized`), 413, 429, 5xx, and any other non-2xx.
    #[error("{kind}: host: {host}, status: {status}{}", reason_suffix(*.reason))]
    Response {
        kind: &'static str,
        host: String,
        status: u16,
        /// The push service's error code, when its reply named a known one.
        reason: Option<&'static str>,
    },
    /// `OpenSSL::PKey::EC::Point::Error`: the subscription's key isn't a P-256 point.
    #[error("{0}")]
    InvalidSubscriptionKey(String),
    /// `ArgumentError`: blank or malformed keys, an oversized payload.
    #[error("{0}")]
    Argument(String),
    /// `OpenSSL::SSL::SSLError`: a failed TLS session, which may well be our side's fault (a
    /// clock or CA store problem).
    #[error("{0}")]
    Tls(String),
    /// Connection failures and timeouts.
    #[error("{0}")]
    Http(HttpError),
}

fn reason_suffix(reason: Option<&str>) -> String {
    reason.map_or_else(String::new, |reason| format!(", reason: {reason}"))
}

impl DeliveryError {
    /// Match our WebPush::Pool#deliver rescue: expired (410) or OpenSSL errors.
    /// A 404 is logged and retained; TLS errors invalidate, exactly as in Rails.
    pub fn invalidates_subscription(&self) -> bool {
        matches!(
            self,
            DeliveryError::SubscriptionGone { status: 410, .. }
                | DeliveryError::InvalidSubscriptionKey(_)
                | DeliveryError::Tls(_)
        )
    }

    /// The Ruby exception class, for the pool's log line.
    pub fn class_name(&self) -> &'static str {
        match self {
            DeliveryError::SubscriptionGone { kind, .. } | DeliveryError::Response { kind, .. } => {
                kind
            }
            DeliveryError::InvalidSubscriptionKey(_) => "OpenSSL::PKey::EC::Point::Error",
            DeliveryError::Argument(_) => "ArgumentError",
            DeliveryError::Tls(_) => "OpenSSL::SSL::SSLError",
            DeliveryError::Http(HttpError::OpenTimeout) => "Net::OpenTimeout",
            DeliveryError::Http(HttpError::ReadTimeout) => "Net::ReadTimeout",
            DeliveryError::Http(_) => "SystemCallError",
        }
    }
}

impl From<EncryptionError> for DeliveryError {
    fn from(error: EncryptionError) -> Self {
        match error {
            EncryptionError::Argument(message) => DeliveryError::Argument(message),
            EncryptionError::InvalidKey(message) => DeliveryError::InvalidSubscriptionKey(message),
        }
    }
}

impl From<HttpError> for DeliveryError {
    fn from(error: HttpError) -> Self {
        match error {
            HttpError::Tls(message) => DeliveryError::Tls(message),
            other => DeliveryError::Http(other),
        }
    }
}

/// `WebPush.payload_send(message:, endpoint:, endpoint_ip:, p256dh:, auth:, vapid:,
/// urgency: "high")` through the pinned-address branch of `WebPush::PersistentRequest`.
async fn payload_send(
    net: &Network,
    vapid: &VapidConfig,
    endpoint_ip: std::net::IpAddr,
    subscription: &PushSubscription,
    message: &[u8],
    now: i64,
    deadline: tokio::time::Instant,
) -> Result<u16, DeliveryError> {
    let endpoint = subscription.endpoint.as_deref().unwrap_or_default();
    let uri = campfire_richtext::uri::parse(endpoint)
        .map_err(|_| DeliveryError::Argument(format!("bad URI(is not URI?): {endpoint:?}")))?;
    let host = uri.host.clone().unwrap_or_default();
    let payload = encryption::encrypt(
        message,
        subscription.p256dh_key.as_deref(),
        subscription.auth_key.as_deref(),
    )?;

    let mut headers = vec![
        (
            "Content-Type".to_string(),
            "application/octet-stream".to_string(),
        ),
        ("Ttl".to_string(), TTL_SECONDS.to_string()),
        ("Urgency".to_string(), URGENCY.to_string()),
        ("Content-Encoding".to_string(), "aes128gcm".to_string()),
        ("Content-Length".to_string(), payload.len().to_string()),
    ];
    let audience = format!(
        "{}://{}",
        uri.scheme.as_deref().unwrap_or("").to_ascii_lowercase(),
        host
    );
    headers.push((
        "Authorization".to_string(),
        vapid.authorization(&audience, now),
    ));

    let endpoint = Endpoint {
        https: true,
        host: host.clone(),
        port: uri.port.unwrap_or(443) as u16,
        pinned_ip: Some(endpoint_ip),
    };
    let mut request =
        http::Request::net_http(hyper::Method::POST, http::request_uri(&uri), None, headers)
            .transport(true, &endpoint);
    request.body = payload;
    let response =
        tokio::time::timeout_at(deadline, http::exchange(net, &endpoint, request, &TIMEOUTS))
            .await
            .map_err(|_| HttpError::ReadTimeout)??;
    let (status, reason) = (response.status, response.reason.clone());
    let code = if (200..=299).contains(&status) {
        None
    } else {
        let wait_until = deadline.min(tokio::time::Instant::now() + REFUSAL_BODY_WAIT);
        tokio::time::timeout_at(wait_until, refusal_reason(response))
            .await
            .unwrap_or(None)
    };
    verify_response(status, &reason, &host, code)
}

/// The push service's error code from a refusal's body, if it names one we know. Only these
/// fixed codes reach the log: a reply's free text can echo the endpoint or our credentials.
async fn refusal_reason(response: http::Response) -> Option<&'static str> {
    match response.read_body(BODY_READ_LIMIT).await {
        Ok(http::Body::Complete(bytes)) => known_refusal_reason(&bytes),
        Ok(http::Body::TooLarge) | Err(_) => None,
    }
}

/// Error codes push services put in a refusal: APNs' `reason`, FCM's `status` and `errorCode`,
/// and autopush's `errno` (as `errno <n>`).
const KNOWN_REFUSAL_REASONS: &[&str] = &[
    // APNs (Safari and iOS web push)
    "BadCollapseId",
    "BadDeviceToken",
    "BadExpirationDate",
    "BadJwtToken",
    "BadMessageId",
    "BadPath",
    "BadPriority",
    "BadTopic",
    "BadWebPushTopic",
    "BadWebPushUrgency",
    "DeviceTokenNotForTopic",
    "ExpiredProviderToken",
    "ExpiredToken",
    "Forbidden",
    "IdleTimeout",
    "InternalServerError",
    "InvalidProviderToken",
    "MissingProviderToken",
    "MissingTopic",
    "PayloadEmpty",
    "PayloadTooLarge",
    "ServiceUnavailable",
    "Shutdown",
    "TooManyProviderTokenUpdates",
    "TooManyRequests",
    "TopicDisallowed",
    "Unregistered",
    // FCM
    "INTERNAL",
    "INVALID_ARGUMENT",
    "NOT_FOUND",
    "PERMISSION_DENIED",
    "QUOTA_EXCEEDED",
    "RESOURCE_EXHAUSTED",
    "SENDER_ID_MISMATCH",
    "THIRD_PARTY_AUTH_ERROR",
    "UNAUTHENTICATED",
    "UNAVAILABLE",
    "UNREGISTERED",
    "InvalidRegistration",
    "NotRegistered",
    "MismatchSenderId",
    "MessageTooBig",
    "UnauthorizedRegistration",
    // Mozilla autopush `errno`
    "errno 102",
    "errno 103",
    "errno 104",
    "errno 105",
    "errno 106",
    "errno 107",
    "errno 108",
    "errno 109",
    "errno 110",
    "errno 111",
    "errno 112",
    "errno 113",
    "errno 114",
    "errno 115",
    "errno 116",
    "errno 117",
    "errno 118",
    "errno 119",
    "errno 120",
    "errno 121",
    "errno 122",
    "errno 123",
    "errno 124",
    "errno 125",
    "errno 126",
    "errno 127",
    "errno 128",
    "errno 129",
    "errno 201",
    "errno 202",
    "errno 203",
    "errno 999",
];

fn text(value: Option<&serde_json::Value>) -> Option<&str> {
    value.and_then(serde_json::Value::as_str)
}

/// The first known code in a refusal body: a JSON reply's `reason`, `error.details[].errorCode`,
/// `error.status`, `error` or `errno`, or a body that is just a known code.
fn known_refusal_reason(body: &[u8]) -> Option<&'static str> {
    let known = |candidate: &str| {
        KNOWN_REFUSAL_REASONS
            .iter()
            .copied()
            .find(|code| *code == candidate)
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) else {
        return std::str::from_utf8(body)
            .ok()
            .and_then(|text| known(text.trim()));
    };
    let error = json.get("error");
    let error_codes = error
        .and_then(|error| error.get("details"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .map(|detail| text(detail.get("errorCode")));
    let errno = json
        .get("errno")
        .and_then(serde_json::Value::as_u64)
        .and_then(|errno| known(&format!("errno {errno}")));
    [text(json.get("reason"))]
        .into_iter()
        .chain(error_codes)
        .chain([
            text(error.and_then(|error| error.get("status"))),
            text(error),
        ])
        .flatten()
        .find_map(known)
        .or(errno)
}

/// `WebPush::Request#verify_response`
fn verify_response(
    status: u16,
    reason: &str,
    host: &str,
    refusal_reason: Option<&'static str>,
) -> Result<u16, DeliveryError> {
    let error = |kind| {
        Err(DeliveryError::Response {
            kind,
            host: host.to_string(),
            status,
            reason: refusal_reason,
        })
    };
    let gone = |kind| {
        Err(DeliveryError::SubscriptionGone {
            kind,
            host: host.to_string(),
            status,
            reason: refusal_reason,
        })
    };
    match status {
        410 => gone("WebPush::ExpiredSubscription"),
        404 => gone("WebPush::InvalidSubscription"),
        401 | 403 => error("WebPush::Unauthorized"),
        400 if reason == "UnauthorizedRegistration" => error("WebPush::Unauthorized"),
        413 => error("WebPush::PayloadTooLarge"),
        429 => error("WebPush::TooManyRequests"),
        500..=599 => error("WebPush::PushServiceError"),
        200..=299 => Ok(status),
        _ => error("WebPush::ResponseError"),
    }
}

/// `Users::PushSubscriptions::TestNotificationsController#create`: a "Campfire Test"
/// notification with a random body, delivered inline. `path` is `user_push_subscriptions_url`
/// (a full URL); `badge` is the subscriber's unread count. Errors propagate, as in Rails.
#[cfg(any(test, feature = "test-support"))]
pub async fn deliver_test_notification(
    net: &Network,
    vapid: &VapidConfig,
    subscription: &PushSubscription,
    badge: i64,
    path: &str,
) -> Result<(), DeliveryError> {
    let notification = Notification {
        title: "Smartfire Test".into(),
        tag: Some("test-notification".into()),
        body: uuid::Uuid::new_v4().to_string(),
        path: path.to_string(),
        badge,
        subscription: subscription.clone(),
    };
    notification.deliver(net, vapid).await.map(|_| ())
}

/// `Room::PushMessageJob#perform` / `Room::MessagePusher#push`: the payload goes to the
/// distinct union of eligible subscriptions, as one pool handoff. Badges are counted here;
/// delivery happens on the pool.
pub fn push_message(
    pool: &Pool,
    conn: &Connection,
    rich_text: &dyn RichText,
    message: &Message,
    now: Timestamp,
) -> campfire_db::Result<PushPayload> {
    let (payload, mut subscriptions) = PushSubscription::pushes_for(conn, rich_text, message, now)?;
    subscriptions.sort_by_key(|s| s.id);
    pool.queue(conn, &payload, subscriptions, now)?;
    Ok(payload)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `WebPush.decode64` (`Base64.urlsafe_decode64`): either alphabet, padding optional.
pub fn decode64(value: &str) -> Result<Vec<u8>, EncryptionError> {
    let mut value = value.replace('-', "+").replace('_', "/");
    if !value.ends_with('=') && !value.len().is_multiple_of(4) {
        value.push_str(&"=".repeat(4 - value.len() % 4));
    }
    STANDARD
        .decode(value)
        .map_err(|_| EncryptionError::Argument("invalid base64".into()))
}

/// `trim_encode64`: urlsafe Base64 without padding.
pub fn encode64_nopad(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}
