//! `app/models/slack/client.rb`: fixed-host, user-token, read-only Slack Web API client.
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::rate_limit::{MAX_RETRY_AFTER, MethodBucket, SlackRateLimiter};
use hyper::Method;
use serde_json::Value;

use crate::net::{
    Network,
    http::{self, Body, Endpoint, HttpPool, Request, Timeouts},
};

pub const HOST: &str = "slack.com";
const MAX_ATTEMPTS: usize = 4;
const BACKOFF: [u64; 3] = [1, 2, 4];
const DEFAULT_RETRY_AFTER: u64 = 60;
#[derive(Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Auth,
    Scope,
    RateLimited,
    Request,
    Transient,
    Http,
    Network,
    Exception(&'static str),
}
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    pub retry_after: Option<u64>,
    pub slack_error: Option<String>,
    pub needed: Box<Value>,
    pub provided: Box<Value>,
}
impl Error {
    pub fn is_conversation_inaccessible(&self) -> bool {
        self.slack_error
            .as_deref()
            .is_some_and(conversation_inaccessible)
    }

    pub(super) fn is_reply_target_missing(&self) -> bool {
        self.slack_error
            .as_deref()
            .is_some_and(reply_target_missing)
    }

    pub fn ruby_class(&self) -> &'static str {
        match self.kind {
            ErrorKind::Auth => "Slack::Client::AuthError",
            ErrorKind::Scope => "Slack::Client::ScopeError",
            ErrorKind::RateLimited => "Slack::Client::RateLimited",
            ErrorKind::Http => "Slack::Client::HttpError",
            ErrorKind::Exception(class) => class,
            _ => "Slack::Client::RequestError",
        }
    }
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        let retry_after = (kind == ErrorKind::RateLimited).then_some(DEFAULT_RETRY_AFTER);
        Self {
            kind,
            message: message.into(),
            retry_after,
            slack_error: None,
            needed: Box::new(Value::Null),
            provided: Box::new(Value::Null),
        }
    }
}
pub type OnRequest = Arc<dyn Fn(&str) + Send + Sync>;
#[derive(Clone)]
pub struct Client {
    token: Arc<str>,
    pool: Arc<HttpPool>,
    workspace_id: i64,
    limiter: Arc<SlackRateLimiter>,
    pub pacing: bool,
    max_wait: Option<Duration>,
    on_request: Option<OnRequest>,
    requests: Arc<AtomicU64>,
}
impl Client {
    pub fn new(token: String, on_request: Option<OnRequest>) -> Self {
        Self::with_network(token, on_request, true, Network::system())
    }
    pub fn with_network(
        token: String,
        on_request: Option<OnRequest>,
        pacing: bool,
        network: Network,
    ) -> Self {
        Self {
            token: token.into(),
            pool: Arc::new(Self::pool(network)),
            workspace_id: 0,
            limiter: Default::default(),
            pacing,
            max_wait: None,
            on_request,
            requests: Default::default(),
        }
    }

    pub fn for_workspace(
        app: &crate::app::AppState,
        workspace_id: i64,
        token: String,
        on_request: Option<OnRequest>,
    ) -> Self {
        Self {
            token: token.into(),
            pool: app
                .slack_http_pool
                .get_or_init(|| Arc::new(Self::pool(app.slack_network.clone())))
                .clone(),
            workspace_id,
            limiter: app.slack_rate_limiter.clone(),
            pacing: app.config.environment != "test",
            max_wait: None,
            on_request,
            requests: Default::default(),
        }
    }

    pub(super) fn with_runner_queue_limit(mut self) -> Self {
        self.max_wait = Some(Duration::from_secs(30));
        self
    }

    fn pool(network: Network) -> HttpPool {
        let endpoint = Endpoint {
            https: true,
            host: HOST.into(),
            port: 443,
            pinned_ip: None,
        };
        HttpPool::new(
            network,
            endpoint,
            Timeouts {
                open: Duration::from_secs(10),
                read: Duration::from_secs(30),
                write: Duration::from_secs(60),
            },
        )
    }

    pub fn request_count(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }
    pub async fn auth_test(&self) -> Result<Value, Error> {
        self.request("auth.test", &[], MethodBucket::Auth).await
    }
    pub async fn team_info(&self) -> Result<Value, Error> {
        self.request("team.info", &[], MethodBucket::Auth).await
    }
    pub async fn users_list(&self, cursor: Option<&str>, limit: usize) -> Result<Value, Error> {
        self.request(
            "users.list",
            &[
                ("cursor", cursor.map(str::to_owned)),
                ("limit", Some(limit.to_string())),
            ],
            MethodBucket::UsersList,
        )
        .await
    }
    pub async fn conversations_list(
        &self,
        types: &str,
        exclude_archived: bool,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Value, Error> {
        self.request(
            "conversations.list",
            &[
                ("types", Some(types.to_owned())),
                ("exclude_archived", Some(exclude_archived.to_string())),
                ("cursor", cursor.map(str::to_owned)),
                ("limit", Some(limit.to_string())),
            ],
            MethodBucket::ConversationsList,
        )
        .await
    }
    pub async fn conversations_info(&self, channel: &str) -> Result<Value, Error> {
        self.request(
            "conversations.info",
            &[("channel", Some(channel.to_owned()))],
            MethodBucket::ConversationsInfo,
        )
        .await
    }

    pub async fn conversations_members(
        &self,
        channel: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Value, Error> {
        self.request(
            "conversations.members",
            &[
                ("channel", Some(channel.to_owned())),
                ("cursor", cursor.map(str::to_owned)),
                ("limit", Some(limit.to_string())),
            ],
            MethodBucket::ConversationsMembers,
        )
        .await
    }
    pub async fn conversations_history(
        &self,
        channel: &str,
        bounds: Bounds<'_>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Value, Error> {
        self.request(
            "conversations.history",
            &[
                ("channel", Some(channel.to_owned())),
                ("oldest", bounds.oldest.map(str::to_owned)),
                ("latest", bounds.latest.map(str::to_owned)),
                ("cursor", cursor.map(str::to_owned)),
                ("limit", Some(limit.to_string())),
            ],
            MethodBucket::ConversationsHistory,
        )
        .await
    }
    pub async fn conversations_replies(
        &self,
        channel: &str,
        ts: &str,
        bounds: Bounds<'_>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<Value, Error> {
        self.request(
            "conversations.replies",
            &[
                ("channel", Some(channel.to_owned())),
                ("ts", Some(ts.to_owned())),
                ("oldest", bounds.oldest.map(str::to_owned)),
                ("latest", bounds.latest.map(str::to_owned)),
                ("cursor", cursor.map(str::to_owned)),
                ("limit", Some(limit.to_string())),
            ],
            MethodBucket::ConversationsReplies,
        )
        .await
    }
    async fn request(
        &self,
        method: &str,
        params: &[(&str, Option<String>)],
        bucket: MethodBucket,
    ) -> Result<Value, Error> {
        for attempt in 0..MAX_ATTEMPTS {
            if self.pacing {
                if let Some(max_wait) = self.max_wait {
                    if let Err(wait) = self
                        .limiter
                        .acquire_with_max_wait(self.workspace_id, bucket, max_wait)
                        .await
                    {
                        let mut error = Error::new(
                            ErrorKind::RateLimited,
                            format!("Slack rate limited {method}"),
                        );
                        error.retry_after = Some(
                            wait.as_secs_f64().ceil().clamp(1.0, MAX_RETRY_AFTER as f64) as u64,
                        );
                        return Err(error);
                    }
                } else {
                    self.limiter.acquire(self.workspace_id, bucket).await;
                }
            }
            self.requests.fetch_add(1, Ordering::Relaxed);
            let result = self.get(method, params).await;
            match result {
                Err(error)
                    if matches!(
                        error.kind,
                        ErrorKind::Http | ErrorKind::Network | ErrorKind::Transient
                    ) && attempt + 1 < MAX_ATTEMPTS =>
                {
                    if self.pacing {
                        tokio::time::sleep(Duration::from_secs(
                            BACKOFF.get(attempt).copied().unwrap_or(4),
                        ))
                        .await;
                    }
                }
                Err(error) if error.kind == ErrorKind::RateLimited => {
                    self.limiter.note_rate_limited(
                        self.workspace_id,
                        bucket,
                        Duration::from_secs(error.retry_after.unwrap_or(DEFAULT_RETRY_AFTER)),
                    );
                    return Err(error);
                }
                Ok(value) => {
                    self.limiter.note_success(self.workspace_id, bucket);
                    return Ok(value);
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("final attempt returns")
    }
    async fn get(&self, method: &str, params: &[(&str, Option<String>)]) -> Result<Value, Error> {
        if let Some(on_request) = &self.on_request {
            on_request(method);
        }
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(
                params
                    .iter()
                    .filter_map(|(key, value)| value.as_deref().map(|value| (*key, value))),
            )
            .finish();
        let request = Request::net_http(
            Method::GET,
            format!("/api/{method}?{query}"),
            Some(HOST.into()),
            vec![
                ("Accept".into(), "application/json; charset=utf-8".into()),
                ("User-Agent".into(), "Smartfire-Slack-Import".into()),
                ("Authorization".into(), format!("Bearer {}", self.token)),
            ],
        );
        let transport_error = |error: http::HttpError| network_error(method, error);
        let response = self.pool.exchange(request).await.map_err(transport_error)?;
        let status = response.status;
        if status == 429 {
            let mut error = Error::new(
                ErrorKind::RateLimited,
                format!("Slack rate limited {method}"),
            );
            error.retry_after = Some(retry_after(response.header("Retry-After").as_deref()));
            return Err(error);
        }
        if !((200..300).contains(&status) || matches!(status, 400 | 401 | 403 | 404)) {
            return Err(Error::new(
                ErrorKind::Http,
                format!("Slack HTTP {status} for {method}"),
            ));
        }
        let body = match response
            .read_body(usize::MAX)
            .await
            .map_err(transport_error)?
        {
            Body::Complete(bytes) => bytes,
            Body::TooLarge => unreachable!("fixed-host unbounded body"),
        };
        let payload = std::str::from_utf8(&body)
            .ok()
            .and_then(campfire_richtext::ruby::json_parse)
            .ok_or_else(|| {
                if (200..300).contains(&status) {
                    Error::new(
                        ErrorKind::Http,
                        format!("Slack returned invalid JSON for {method}"),
                    )
                } else {
                    Error::new(
                        ErrorKind::Request,
                        format!("Slack HTTP {status} for {method}"),
                    )
                }
            })?;
        if !(200..300).contains(&status) && payload.is_null() {
            return Err(Error::new(
                ErrorKind::Request,
                format!("Slack HTTP {status} for {method}"),
            ));
        }
        check_ok(payload, method)
    }
}
#[derive(Clone, Copy, Default)]
pub struct Bounds<'a> {
    pub oldest: Option<&'a str>,
    pub latest: Option<&'a str>,
}
fn retry_after(header: Option<&str>) -> u64 {
    let h = header.unwrap_or("").trim_start();
    let h = h.strip_prefix('+').unwrap_or(h);
    let delay = h
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0u64, |delay, digit| {
            (delay * 10 + u64::from(digit - b'0')).min(MAX_RETRY_AFTER)
        });
    if delay == 0 {
        DEFAULT_RETRY_AFTER
    } else {
        delay
    }
}
pub fn network_error(method: &str, error: http::HttpError) -> Error {
    use http::HttpError;
    let (class, message, retry) = match error {
        HttpError::OpenTimeout => ("Net::OpenTimeout", "execution expired".into(), true),
        HttpError::ReadTimeout => ("Net::ReadTimeout", "Net::ReadTimeout".into(), true),
        HttpError::WriteTimeout => ("Net::WriteTimeout", "Net::WriteTimeout".into(), true),
        HttpError::Unresolvable(message) => ("SocketError", message, true),
        HttpError::ConnectionClosed => ("EOFError", "end of file reached".into(), true),
        HttpError::Tls(message) => ("OpenSSL::SSL::SSLError", message, false),
        HttpError::Inflate(message) => ("Zlib::Error", message, false),
        HttpError::Http(message) => ("Net::HTTPBadResponse", message, false),
        HttpError::Io(error) => {
            let (class, prefix) = match error.kind() {
                std::io::ErrorKind::ConnectionReset => {
                    ("Errno::ECONNRESET", Some("Connection reset by peer"))
                }
                std::io::ErrorKind::ConnectionRefused => {
                    ("Errno::ECONNREFUSED", Some("Connection refused"))
                }
                std::io::ErrorKind::BrokenPipe => ("Errno::EPIPE", Some("Broken pipe")),
                std::io::ErrorKind::Interrupted => {
                    ("Errno::EINTR", Some("Interrupted system call"))
                }
                std::io::ErrorKind::UnexpectedEof => ("EOFError", None),
                std::io::ErrorKind::TimedOut => ("Timeout::Error", None),
                _ => ("IOError", None),
            };
            let message = match prefix {
                Some(prefix) if error.raw_os_error().is_none() => format!("{prefix} - {error}"),
                Some(prefix) => prefix.to_owned(),
                None => error.to_string(),
            };
            (class, message, true)
        }
    };
    if retry {
        Error::new(
            ErrorKind::Network,
            format!("Slack network error for {method}: {class}: {message}"),
        )
    } else {
        Error::new(ErrorKind::Exception(class), message)
    }
}
fn conversation_inaccessible(code: &str) -> bool {
    matches!(
        code,
        "channel_not_found"
            | "not_in_channel"
            | "is_archived"
            | "ekm_access_denied"
            | "access_denied"
            | "channel_not_accessible"
    )
}

fn reply_target_missing(code: &str) -> bool {
    matches!(code, "thread_not_found" | "message_not_found")
}

pub fn check_ok(payload: Value, method: &str) -> Result<Value, Error> {
    let at = |key| {
        super::payload::at(&payload, key)
            .map_err(|error| Error::new(ErrorKind::Exception(error.class), error.message))
    };
    let ok = at("ok")?;
    if !ok.is_null() && ok != false {
        return Ok(payload);
    }
    let raw_code = at("error")?;
    let code = campfire_richtext::ruby::json_value_to_s(&raw_code);
    let mut error = match code.as_str() {
        "invalid_auth" | "token_revoked" | "account_inactive" | "not_authed" => Error::new(
            ErrorKind::Auth,
            format!("Slack authentication failed for {method} ({code})"),
        ),
        "missing_scope" | "not_allowed_token_type" => {
            // Array(hash) yields pairs; Array#join recursively flattens nested arrays.
            let needed = match &payload["needed"] {
                Value::Null => String::new(),
                Value::Array(a) => ruby_join(a),
                Value::Object(o) => ruby_join(
                    &o.iter()
                        .map(|(k, v)| serde_json::json!([k, v]))
                        .collect::<Vec<_>>(),
                ),
                value => campfire_richtext::ruby::json_value_to_s(value),
            };
            Error::new(
                ErrorKind::Scope,
                format!(
                    "Slack token is missing a required scope for {method} (needed: {})",
                    if campfire_richtext::ruby::is_blank(&needed) {
                        "unknown"
                    } else {
                        &needed
                    }
                ),
            )
        }
        "ratelimited" => Error::new(
            ErrorKind::RateLimited,
            format!("Slack rate limited {method}"),
        ),
        _ => Error::new(
            if conversation_inaccessible(&code)
                || (method == "conversations.replies" && reply_target_missing(&code))
                || raw_code.as_str().is_none_or(str::is_empty)
            {
                ErrorKind::Request
            } else {
                ErrorKind::Transient
            },
            format!(
                "Slack error for {method}: {}",
                if campfire_richtext::ruby::is_blank(&code) {
                    "unknown"
                } else {
                    &code
                }
            ),
        ),
    };
    error.slack_error = raw_code.as_str().map(str::to_owned);
    if error.kind == ErrorKind::Scope {
        error.needed = Box::new(payload["needed"].clone());
        error.provided = Box::new(payload["provided"].clone());
    }
    Err(error)
}
fn ruby_join(values: &[Value]) -> String {
    values
        .iter()
        .map(|value| match value {
            Value::Array(values) => ruby_join(values),
            value => campfire_richtext::ruby::json_value_to_s(value),
        })
        .collect::<Vec<_>>()
        .join(",")
}
