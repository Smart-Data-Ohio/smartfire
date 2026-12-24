//! Thruster's handler chain (`internal/handler.go`), outermost first: request logging, the request
//! size limit, compression, `X-Request-Start`, the response cache, and the proxy's
//! `X-Forwarded-*` headers in front of the app.

use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderValue, Method, Request, Response, StatusCode, header};
use bytes::{Bytes, BytesMut};
use hyper::body::{Body as _, Frame, SizeHint};
use tower::ServiceExt;

use super::cache::{self, CachedResponse, MemoryCache, Variant};
use super::compression::{Compression, HeaderMerge, NO_COMPRESSION};
use super::config::FrontConfig;
use crate::request::{self, IpNet};

/// The connection a request came in on.
#[derive(Debug, Clone, Copy)]
pub struct ConnInfo {
    pub remote: SocketAddr,
    pub tls: bool,
}

pub struct Handler {
    app: Router,
    cache: Arc<MemoryCache>,
    max_cacheable_body: usize,
    compression: Option<Compression>,
    max_request_body: u64,
    forward_headers: bool,
    trusted_proxies: Option<Vec<IpNet>>,
    /// GZIP_COMPRESSION_DISABLE_ON_AUTH: the app leaves compression to `compression`, which knows
    /// which responses to leave alone.
    only_front_compresses: bool,
    log_requests: bool,
}

impl Handler {
    pub fn new(config: &FrontConfig, app: Router) -> Self {
        Self {
            app,
            cache: Arc::new(MemoryCache::new(
                config.cache_size,
                config.max_cache_item_size,
            )),
            max_cacheable_body: config.max_cache_item_size.max(0) as usize,
            compression: config.gzip_compression_enabled.then(|| {
                Compression::new(
                    config.gzip_compression_jitter,
                    config.gzip_compression_disable_on_auth,
                )
            }),
            max_request_body: config.max_request_body.max(0) as u64,
            forward_headers: config.forward_headers,
            trusted_proxies: config.trusted_proxies.clone(),
            only_front_compresses: config.gzip_compression_disable_on_auth,
            log_requests: config.log_requests,
        }
    }

    pub async fn call(self: Arc<Self>, request: Request<Body>, conn: ConnInfo) -> Response<Body> {
        let log = self
            .log_requests
            .then(|| RequestLog::new(&request, &conn, self.names_visitors(&conn)));
        let mut response = self.compress(request, conn).await;
        suppress_bodiless_headers(&mut response);
        match log {
            Some(log) => log.attach(response),
            None => response,
        }
    }

    /// Whether the peer may be a proxy: TRUSTED_PROXIES names it, or there is no such list. Its
    /// word on the host and scheme then counts, which only bears on the request it sends.
    fn may_be_proxy(&self, conn: &ConnInfo) -> bool {
        self.trusted_proxies
            .as_ref()
            .is_none_or(|nets| request::any_contains(nets, &conn.remote.ip()))
    }

    /// Whether the peer's word counts for a visitor's address: TRUSTED_PROXIES names it, or it is
    /// private or loopback when there is no such list. The app has the same rule.
    fn names_visitors(&self, conn: &ConnInfo) -> bool {
        let ip = conn.remote.ip();
        self.forward_headers
            && match &self.trusted_proxies {
                Some(nets) => request::any_contains(nets, &ip),
                None => request::any_contains(&request::default_trusted_proxies(), &ip),
            }
    }

    async fn compress(&self, mut request: Request<Body>, conn: ConnInfo) -> Response<Body> {
        let negotiation = self.compression.as_ref().map(|c| c.negotiate(&request));
        set_request_start(&mut request);
        let (mut response, merge) = self.cached(request, conn).await;
        match (&self.compression, negotiation) {
            (Some(compression), Some(negotiation)) => {
                compression.apply(negotiation, response, merge).await
            }
            _ => {
                response.headers_mut().remove(NO_COMPRESSION);
                response
            }
        }
    }

    /// `CacheHandler.ServeHTTP`, except that requests the cache can't serve bypass it before the
    /// lookup (Thruster looks them up first, so a range request could get a whole cached body).
    async fn cached(
        &self,
        request: Request<Body>,
        conn: ConnInfo,
    ) -> (Response<Body>, HeaderMerge) {
        if !cache::should_cache_request(&request) {
            let mut response = self.proxy(request, conn).await;
            response
                .headers_mut()
                .insert("x-cache", HeaderValue::from_static("bypass"));
            return (response, HeaderMerge::Append);
        }

        let now = Instant::now();
        let mut variant = Variant::new(&request);
        let mut key = variant.cache_key();
        let mut found = self.cache.get(&key, now);
        if let Some(cached) = &found {
            variant.set_response_headers(&cached.headers);
            if !variant.matches(&cached.variant) {
                key = variant.cache_key();
                found = self.cache.get(&key, now);
            }
        }
        if let Some(cached) = found {
            return (hit(&cached, &request), HeaderMerge::Replace);
        }

        let head = request.method() == Method::HEAD;
        let mut response = self.proxy(request, conn).await;
        let lifetime = cache::cache_lifetime(response.status(), response.headers());
        if lifetime.is_some() {
            response.headers_mut().remove(header::SET_COOKIE);
        }
        response
            .headers_mut()
            .insert("x-cache", HeaderValue::from_static("miss"));
        let Some(lifetime) = lifetime else {
            return (response, HeaderMerge::Replace);
        };

        variant.set_response_headers(response.headers());
        let (status, mut headers) = (response.status(), response.headers().clone());
        headers.remove("x-cache");
        let (cache, variant) = (self.cache.clone(), variant.variant_headers());
        let store = move |body: Bytes| {
            cache.set(
                key,
                CachedResponse {
                    status,
                    headers,
                    body,
                    variant,
                },
                now + lifetime,
                now,
            )
        };
        if head || hyper::body::Body::is_end_stream(response.body()) {
            // A HEAD response has no body to record (the connection never reads one), and neither
            // has an empty one (it's never polled).
            store(Bytes::new());
            return (response, HeaderMerge::Replace);
        }
        let declared = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse().ok());
        let (parts, body) = response.into_parts();
        let body = RecordingBody {
            inner: body,
            limit: self.max_cacheable_body,
            recorded: BytesMut::new(),
            seen: 0,
            declared,
            overflowed: false,
            store: Some(Box::new(store)),
        };
        (
            Response::from_parts(parts, Body::new(body)),
            HeaderMerge::Replace,
        )
    }

    /// The proxy (`internal/proxy_handler.go`): the request size limit Thruster's
    /// `http.MaxBytesHandler` enforces (an oversized body gets an empty 413, and the app never
    /// sees the part past the limit), the `X-Forwarded-*` headers `httputil.ReverseProxy` sets,
    /// then the app.
    async fn proxy(&self, request: Request<Body>, conn: ConnInfo) -> Response<Body> {
        let Ok((mut request, limit)) = within_limit(request, self.max_request_body) else {
            return too_large();
        };
        as_proxied_http1(&mut request);
        let forward_headers = self.forward_headers && self.may_be_proxy(&conn);
        if !forward_headers {
            for name in ["x-forwarded-ssl", "x-forwarded-scheme", "client-ip"] {
                request.headers_mut().remove(name);
            }
        }
        set_forwarded_headers(&mut request, &conn, forward_headers);
        request.extensions_mut().insert(ConnectInfo(conn.remote));
        if self.only_front_compresses {
            request
                .extensions_mut()
                .insert(crate::deflater::LeaveToFront);
        }
        match self.app.clone().oneshot(request).await {
            Ok(response) => limit.checked(response),
            Err(infallible) => match infallible {},
        }
    }
}

/// Go's `http.Server` drops the headers a status can't carry when it writes them
/// (`suppressedHeaders`): `Content-Type`, `Content-Length` and `Transfer-Encoding` on a 304
/// (whether Rails or the cache produced it), the length on 1xx and 204.
fn suppress_bodiless_headers(response: &mut Response<Body>) {
    let status = response.status().as_u16();
    let suppressed: &[header::HeaderName] = match status {
        304 => &[
            header::CONTENT_TYPE,
            header::CONTENT_LENGTH,
            header::TRANSFER_ENCODING,
        ],
        100..=199 | 204 => &[header::CONTENT_LENGTH, header::TRANSFER_ENCODING],
        _ => &[],
    };
    for name in suppressed {
        response.headers_mut().remove(name);
    }
}

/// A cache hit (`WriteCachedResponse`): the stored response, or a 304 when the request already
/// has it.
fn hit(cached: &CachedResponse, request: &Request<Body>) -> Response<Body> {
    let not_modified = cache::was_not_modified(cached, request);
    let mut response = Response::new(if not_modified {
        Body::empty()
    } else {
        Body::from(cached.body.clone())
    });
    *response.status_mut() = if not_modified {
        StatusCode::NOT_MODIFIED
    } else {
        cached.status
    };
    *response.headers_mut() = cached.headers.clone();
    response
        .headers_mut()
        .insert("x-cache", HeaderValue::from_static("hit"));
    response
}

/// Records a cacheable response's body as it's sent (`stashingWriter`), and stores it at the end
/// unless it grew past the cache's item limit. The end is the body's end of stream or, for a body
/// of declared length, its last byte: hyper stops polling a streamed body (`send_file`'s) once the
/// `Content-Length` is written, so its end of stream would never be seen. (Thruster stores the
/// response when the handler returns, however it was written.)
struct RecordingBody {
    inner: Body,
    limit: usize,
    recorded: BytesMut,
    seen: u64,
    declared: Option<u64>,
    overflowed: bool,
    store: Option<Box<dyn FnOnce(Bytes) + Send>>,
}

impl RecordingBody {
    fn finish(&mut self) {
        if let Some(store) = self.store.take()
            && !self.overflowed
        {
            store(std::mem::take(&mut self.recorded).freeze());
        }
    }
}

impl hyper::body::Body for RecordingBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.seen += data.len() as u64;
                    if this.recorded.len() + data.len() > this.limit {
                        this.overflowed = true;
                    } else if !this.overflowed {
                        this.recorded.extend_from_slice(data);
                    }
                }
                if this.inner.is_end_stream() || this.declared == Some(this.seen) {
                    this.finish();
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(None) => {
                this.finish();
                Poll::Ready(None)
            }
            Poll::Ready(Some(Err(error))) => {
                this.store = None;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// `NewRequestStartHandler`
fn set_request_start(request: &mut Request<Body>) {
    if request
        .headers()
        .get("x-request-start")
        .is_none_or(|v| v.is_empty())
    {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        request.headers_mut().insert(
            "x-request-start",
            HeaderValue::from_str(&format!("t={millis}")).unwrap(),
        );
    }
}

/// The app saw every request as Thruster's HTTP/1.1 request to Puma: an HTTP/2 request's
/// `:authority` becomes its `Host`, its path is in origin form, and its cookie fields are one
/// `Cookie` header (Go's HTTP/2 server joins them with "; ").
fn as_proxied_http1(request: &mut Request<Body>) {
    if request.version() != axum::http::Version::HTTP_2 {
        return;
    }
    *request.version_mut() = axum::http::Version::HTTP_11;
    if !request.headers().contains_key(header::HOST)
        && let Some(authority) = request
            .uri()
            .authority()
            .and_then(|a| HeaderValue::from_str(a.as_str()).ok())
    {
        request.headers_mut().insert(header::HOST, authority);
    }
    if let Some(path) = request
        .uri()
        .path_and_query()
        .and_then(|p| p.as_str().parse().ok())
    {
        *request.uri_mut() = path;
    }
    let cookies: Vec<String> = request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::to_string)
        .collect();
    if cookies.len() > 1
        && let Ok(joined) = HeaderValue::from_str(&cookies.join("; "))
    {
        request.headers_mut().insert(header::COOKIE, joined);
    }
}

/// `setXForwarded` over `ProxyRequest.SetXForwarded`: the client's address is appended to
/// `X-Forwarded-For`, and `X-Forwarded-Host`/`-Proto` name this request's host and scheme. With
/// FORWARD_HEADERS the client's own `X-Forwarded-*` are kept (it's trusted to be a proxy);
/// without it they're replaced. `Forwarded` never reaches the app (`Rewrite` drops it), so https
/// that a trusted proxy told in any way but `X-Forwarded-Proto` is told in that one.
fn set_forwarded_headers(request: &mut Request<Body>, conn: &ConnInfo, forward_headers: bool) {
    let headers = request.headers();
    let join = |name| {
        headers
            .get_all(name)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let prior_for = if forward_headers {
        join("x-forwarded-for")
    } else {
        String::new()
    };
    let incoming_host = headers
        .get("x-forwarded-host")
        .filter(|v| !v.is_empty())
        .cloned();
    let incoming_proto = headers
        .get("x-forwarded-proto")
        .filter(|v| !v.is_empty())
        .cloned();
    let host = headers.get(header::HOST).cloned().or_else(|| {
        request
            .uri()
            .authority()
            .and_then(|a| HeaderValue::from_str(a.as_str()).ok())
    });

    let https = conn.tls
        || (forward_headers
            && request::scheme_is_https(headers, &axum::http::Uri::from_static("/")));

    let client = conn.remote.ip().to_canonical().to_string();
    let forwarded_for = if prior_for.is_empty() {
        client
    } else {
        format!("{prior_for}, {client}")
    };
    let headers = request.headers_mut();
    headers.remove(header::FORWARDED);
    if let Ok(value) = HeaderValue::from_str(&forwarded_for) {
        headers.insert("x-forwarded-for", value);
    }
    match host {
        Some(host) => headers.insert("x-forwarded-host", host),
        None => headers.insert("x-forwarded-host", HeaderValue::from_static("")),
    };
    headers.insert(
        "x-forwarded-proto",
        HeaderValue::from_static(if https { "https" } else { "http" }),
    );
    if forward_headers {
        if let Some(host) = incoming_host {
            headers.insert("x-forwarded-host", host);
        }
        if let Some(proto) = incoming_proto {
            headers.insert("x-forwarded-proto", proto);
        }
    }
}

/// MAX_REQUEST_BODY, 0 for none: the request with its body limited, and what tells whether the
/// body crossed the limit while the app read it. A body that declares more than the limit fails
/// here, before the app sees it.
pub(super) fn within_limit(
    request: Request<Body>,
    limit: u64,
) -> Result<(Request<Body>, BodyLimit), ()> {
    if limit == 0 {
        return Ok((request, BodyLimit(None)));
    }
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|length| length > limit) {
        return Err(());
    }
    let crossed = Arc::new(AtomicBool::new(false));
    let (parts, body) = request.into_parts();
    let body = LimitedBody {
        inner: http_body_util::Limited::new(body, usize::try_from(limit).unwrap_or(usize::MAX)),
        crossed: crossed.clone(),
    };
    Ok((
        Request::from_parts(parts, Body::new(body)),
        BodyLimit(Some(crossed)),
    ))
}

/// Whether a request's body crossed MAX_REQUEST_BODY.
pub(super) struct BodyLimit(Option<Arc<AtomicBool>>);

impl BodyLimit {
    /// The app's response, or the empty 413 when the body crossed the limit while the app read it.
    /// That's `http.MaxBytesHandler`'s: the read past the limit fails, and Thruster's proxy
    /// answers 413 for it, whatever the app was going to say. Kit parsers and raw-body validation
    /// read through EOF before entering an action, as Puma does before calling Rails.
    pub(super) fn checked(&self, response: Response<Body>) -> Response<Body> {
        match &self.0 {
            Some(crossed) if crossed.load(Ordering::Acquire) => too_large(),
            _ => response,
        }
    }
}

/// The empty 413 for a body over MAX_REQUEST_BODY.
pub(super) fn too_large() -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::PAYLOAD_TOO_LARGE;
    response
}

/// `http.MaxBytesReader`: the body as it arrives, frame by frame, failing at the frame that takes
/// it past the limit (which the app never sees). Nothing is buffered here, so an upload is only
/// held in memory as far as the app keeps it.
struct LimitedBody {
    inner: http_body_util::Limited<Body>,
    crossed: Arc<AtomicBool>,
}

impl hyper::body::Body for LimitedBody {
    type Data = Bytes;
    type Error = axum::BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        if let Poll::Ready(Some(Err(error))) = &polled
            && error.is::<http_body_util::LengthLimitError>()
        {
            self.crossed.store(true, Ordering::Release);
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// Thruster's request log line (`internal/logging_handler.go`), written when the response ends.
struct RequestLog {
    started: Instant,
    path: String,
    query: String,
    method: String,
    proto: &'static str,
    req_content_length: i64,
    req_content_type: String,
    remote_addr: String,
    user_agent: String,
}

impl RequestLog {
    fn new(request: &Request<Body>, conn: &ConnInfo, names_visitors: bool) -> Self {
        let header = |name| {
            request
                .headers()
                .get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        let forwarded_for = header("x-forwarded-for");
        let path = request.uri().path().to_string();
        // OAuth callbacks carry provider diagnostics, state and authorization codes in their
        // query string; omit the query completely from the request access log.
        let query = if oauth_callback(&path) {
            String::new()
        } else {
            // Thruster logs the raw query; Rails' own request log filters it (`filtered_path`),
            // and here this is the only request log there is.
            crate::param_filter::global().filtered_query(request.uri().query().unwrap_or(""))
        };
        Self {
            started: Instant::now(),
            path,
            query,
            method: request.method().to_string(),
            proto: match request.version() {
                axum::http::Version::HTTP_2 => "HTTP/2.0",
                axum::http::Version::HTTP_10 => "HTTP/1.0",
                _ => "HTTP/1.1",
            },
            req_content_length: header("content-length").parse().unwrap_or(
                if request.body().is_end_stream() {
                    0
                } else {
                    -1
                },
            ),
            req_content_type: header("content-type"),
            remote_addr: if forwarded_for.is_empty() || !names_visitors {
                conn.remote.to_string()
            } else {
                forwarded_for
            },
            user_agent: header("user-agent"),
        }
    }

    fn attach(self, response: Response<Body>) -> Response<Body> {
        let status = if response.status() == StatusCode::SWITCHING_PROTOCOLS {
            101
        } else {
            response.status().as_u16()
        };
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|v: &HeaderValue| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        let entry = LogEntry {
            request: self,
            status,
            resp_content_type: header("content-type"),
            cache: header("x-cache"),
            bytes: 0,
        };
        let (parts, body) = response.into_parts();
        Response::from_parts(
            parts,
            Body::new(LoggedBody {
                inner: body,
                entry: Some(entry),
            }),
        )
    }
}

struct LogEntry {
    request: RequestLog,
    status: u16,
    resp_content_type: String,
    cache: String,
    bytes: u64,
}

impl LogEntry {
    fn write(self) {
        let r = &self.request;
        tracing::info!(
            target: "thruster",
            path = %r.path, status = self.status, dur = r.started.elapsed().as_millis() as u64, method = %r.method,
            req_content_length = r.req_content_length, req_content_type = %r.req_content_type,
            resp_content_length = self.bytes, resp_content_type = %self.resp_content_type,
            remote_addr = %r.remote_addr, user_agent = %r.user_agent, cache = %self.cache, query = %r.query, proto = r.proto,
            "Request"
        );
    }
}

/// Counts the bytes sent and logs the request when the body ends (or the client goes away).
struct LoggedBody {
    inner: Body,
    entry: Option<LogEntry>,
}

impl hyper::body::Body for LoggedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        if let Poll::Ready(Some(Ok(frame))) = &polled
            && let (Some(data), Some(entry)) = (frame.data_ref(), self.entry.as_mut())
        {
            entry.bytes += data.len() as u64;
        }
        if (matches!(polled, Poll::Ready(None)) || self.inner.is_end_stream())
            && let Some(entry) = self.entry.take()
        {
            entry.write();
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for LoggedBody {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.take() {
            entry.write();
        }
    }
}

/// An OAuth callback path, with or without a Rails `.:format` suffix (`/google/callback.json`).
fn oauth_callback(path: &str) -> bool {
    let path = path
        .rsplit_once('.')
        .filter(|(_, format)| !format.is_empty() && !format.contains('/'))
        .map_or(path, |(path, _)| path);
    matches!(
        path,
        "/google/callback"
            | "/session/google/callback"
            | "/github/app/callback"
            | "/slack/oauth/callback"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    fn test_conn() -> ConnInfo {
        ConnInfo {
            remote: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 12345),
            tls: false,
        }
    }

    /// Without TRUSTED_PROXIES the log believes the same peers the app does.
    #[test]
    fn request_log_takes_a_visitors_address_from_a_proxy_only() {
        for (setting, peer, believed) in [
            (None, "127.0.0.1", true),
            (None, "172.18.0.2", true),
            (None, "::ffff:172.18.0.2", true),
            (None, "203.0.113.9", false),
            (
                Some(("TRUSTED_PROXIES", "203.0.113.9")),
                "203.0.113.9",
                true,
            ),
            (
                Some(("TRUSTED_PROXIES", "203.0.113.9")),
                "172.18.0.2",
                false,
            ),
            (Some(("FORWARD_HEADERS", "false")), "172.18.0.2", false),
        ] {
            let config = FrontConfig::from_lookup(|name| {
                let (_, value) = setting.filter(|(key, _)| *key == name)?;
                Some(value.to_string())
            });
            let handler = Handler::new(&config, Router::new());
            let conn = ConnInfo {
                remote: SocketAddr::new(peer.parse().unwrap(), 12345),
                tls: false,
            };
            let request = Request::builder()
                .uri("/")
                .header("x-forwarded-for", "192.0.2.7")
                .body(Body::empty())
                .unwrap();
            let logged = RequestLog::new(&request, &conn, handler.names_visitors(&conn));
            let expected = if believed {
                "192.0.2.7".to_string()
            } else {
                conn.remote.to_string()
            };
            assert_eq!(logged.remote_addr, expected, "{setting:?} {peer}");
        }
    }

    #[test]
    fn request_log_omits_query_strings_for_oauth_callbacks() {
        for path in [
            "/google/callback",
            "/session/google/callback",
            "/github/app/callback",
            "/slack/oauth/callback",
            "/google/callback.json",
            "/session/google/callback.json",
        ] {
            let req = Request::builder()
                .uri(format!(
                    "{path}?error=access_denied&error_description=provider-secret&state=opaque&code=secret"
                ))
                .body(Body::empty())
                .unwrap();
            let logged = RequestLog::new(&req, &test_conn(), true);
            assert_eq!(logged.path, path);
            assert!(
                logged.query.is_empty(),
                "OAuth callback query must not be logged for {path}: {}",
                logged.query
            );
        }
        let normal = Request::builder()
            .uri("/rooms/1?filter=open")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            RequestLog::new(&normal, &test_conn(), true).query,
            "filter=open"
        );
        for path in [
            "/google/callbacks",
            "/google/callback./x",
            "/x.json/google/callback.y",
        ] {
            assert!(!oauth_callback(path), "{path}");
        }
    }
}
