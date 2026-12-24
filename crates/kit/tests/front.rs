//! The front server end to end, over real sockets.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, Response};
use axum::routing::{any, get, post};
use campfire_kit::front::{self, AcmeOptions, FrontConfig};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

struct Server {
    http: u16,
    target: u16,
    stop: Option<oneshot::Sender<()>>,
    done: tokio::task::JoinHandle<()>,
}

impl Server {
    /// On fresh ports, picking new ones when something took one between `free_port` and the bind.
    async fn start(vars: &[(&str, &str)], app: Router) -> Self {
        for _ in 0..5 {
            if let Some(server) =
                Self::try_start(vars, app.clone(), None, free_port(), free_port()).await
            {
                return server;
            }
        }
        panic!("front server didn't start");
    }

    /// `None` when the server stops before it's listening (a port was taken).
    async fn try_start(
        vars: &[(&str, &str)],
        app: Router,
        acme: Option<AcmeOptions>,
        http: u16,
        https: u16,
    ) -> Option<Self> {
        let target = free_port();
        let mut env: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        env.entry("HTTP_PORT".into()).or_insert(http.to_string());
        env.entry("HTTPS_PORT".into()).or_insert(https.to_string());
        env.insert("TARGET_PORT".into(), target.to_string());
        env.insert("LOG_REQUESTS".into(), "false".into());
        let config = FrontConfig::from_lookup(|name| env.get(name).cloned());
        let (stop, stopped) = oneshot::channel::<()>();
        let (ready, started) = oneshot::channel();
        let done = tokio::spawn(async move {
            if let Err(error) = front::serve_with_ready(
                config,
                app,
                acme,
                move || {
                    let _ = ready.send(());
                },
                async move {
                    let _ = stopped.await;
                },
            )
            .await
            {
                eprintln!("front server stopped: {error}");
            }
        });
        if !matches!(
            tokio::time::timeout(Duration::from_secs(2), started).await,
            Ok(Ok(()))
        ) {
            let _ = stop.send(());
            let _ = tokio::time::timeout(Duration::from_secs(10), done).await;
            return None;
        }
        Some(Self {
            http,
            target,
            stop: Some(stop),
            done,
        })
    }

    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        let _ = tokio::time::timeout(Duration::from_secs(10), &mut self.done).await;
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test]
async fn readiness_does_not_accept_another_servers_listener() {
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = occupied.local_addr().unwrap().port();
    let server = Server::try_start(&[], Router::new(), None, port, free_port()).await;
    let incorrectly_started = server.is_some();
    if let Some(server) = server {
        server.stop().await;
    }
    assert!(
        !incorrectly_started,
        "a connection to another listener must not establish readiness"
    );
}

/// A raw HTTP/1.1 exchange on a fresh connection, read to EOF.
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.all(name).first().copied()
    }
}

async fn exchange(port: u16, request: &str) -> Reply {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
        .await
        .unwrap()
        .unwrap();
    parse(&raw)
}

fn parse(raw: &[u8]) -> Reply {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a complete head");
    let head = std::str::from_utf8(&raw[..split]).unwrap();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers: Vec<(String, String)> = lines
        .map(|l| {
            l.split_once(": ")
                .map(|(n, v)| (n.to_ascii_lowercase(), v.to_string()))
                .unwrap()
        })
        .collect();
    let mut body = raw[split + 4..].to_vec();
    if headers
        .iter()
        .any(|(n, v)| n == "transfer-encoding" && v == "chunked")
    {
        body = dechunk(&body);
    }
    Reply {
        status,
        headers,
        body,
    }
}

fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n").unwrap();
        let size =
            usize::from_str_radix(std::str::from_utf8(&data[..line_end]).unwrap().trim(), 16)
                .unwrap();
        data = &data[line_end + 2..];
        if size == 0 {
            return out;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn get_request(path: &str, extra: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: chat.test\r\nConnection: close\r\n{extra}\r\n")
}

/// An app with the kinds of responses Campfire sends.
fn test_app() -> (Router, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let router = Router::new()
        .route(
            "/public",
            get(move || {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                async move {
                    Response::builder()
                        .header("cache-control", "public, max-age=60")
                        .header("content-type", "text/css")
                        .header("etag", "\"v1\"")
                        .header("set-cookie", "tracked=1; path=/")
                        .header("vary", "Accept-Encoding")
                        .body(Body::from(format!("render {n}")))
                        .unwrap()
                }
            }),
        )
        .route(
            "/streamed",
            get(|| async {
                // `send_file`: a streamed body whose length is declared up front, so the server
                // never polls it past its last byte.
                let chunks = futures_util::stream::iter(
                    ["stream", "ed"].map(|c| Ok::<_, std::io::Error>(axum::body::Bytes::from(c))),
                );
                Response::builder()
                    .header("cache-control", "public, max-age=60")
                    .header("content-length", "8")
                    .header("vary", "Accept-Encoding")
                    .body(Body::from_stream(chunks))
                    .unwrap()
            }),
        )
        .route(
            "/private",
            get(|| async {
                Response::builder()
                    .header("cache-control", "max-age=0, private, must-revalidate")
                    .header("vary", "Accept-Encoding")
                    .header("set-cookie", "session=1; path=/")
                    .body(Body::from("private"))
                    .unwrap()
            }),
        )
        .route(
            "/page",
            get(|| async {
                Response::builder()
                    .header("content-type", "text/html; charset=utf-8")
                    .body(Body::from("<p>campfire</p>".repeat(200)))
                    .unwrap()
            }),
        )
        .route("/headers", get(echo_headers).post(echo_headers))
        .route(
            "/upload",
            post(|body: axum::body::Bytes| async move { format!("{} bytes", body.len()) }),
        )
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                "late"
            }),
        )
        .route(
            "/cable",
            any(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(message)) = socket.recv().await {
                        if let Message::Text(text) = message {
                            let _ = socket
                                .send(Message::Text(format!("echo {text}").into()))
                                .await;
                        }
                    }
                })
            }),
        );
    (router, hits)
}

async fn echo_headers(ConnectInfo(remote): ConnectInfo<SocketAddr>, request: Request) -> String {
    let headers: &HeaderMap = request.headers();
    let get = |name| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_string()
    };
    if request.uri().query() == Some("h2") {
        return format!(
            "host={} cookie={} version={:?} uri={}",
            get("host"),
            get("cookie"),
            request.version(),
            request.uri()
        );
    }
    if request.uri().query() == Some("scheme") {
        return format!(
            "ssl={} scheme={} client={}",
            get("x-forwarded-ssl"),
            get("x-forwarded-scheme"),
            get("client-ip")
        );
    }
    format!(
        "for={} host={} proto={} forwarded={} start={} peer={}",
        get("x-forwarded-for"),
        get("x-forwarded-host"),
        get("x-forwarded-proto"),
        get("forwarded"),
        get("x-request-start").starts_with("t="),
        remote.ip()
    )
}

#[tokio::test]
async fn caches_public_responses() {
    let (app, renders) = test_app();
    let server = Server::start(&[], app).await;

    let first = exchange(
        server.http,
        &get_request("/public", "Accept-Encoding: identity\r\n"),
    )
    .await;
    assert_eq!(first.status, 200);
    assert_eq!(first.get("x-cache"), Some("miss"));
    assert_eq!(
        first.get("set-cookie"),
        None,
        "cacheable responses lose their cookies"
    );
    assert_eq!(first.all("vary"), ["Accept-Encoding"]);
    assert!(first.get("date").is_some());
    assert_eq!(first.body, b"render 0");

    let second = exchange(
        server.http,
        &get_request("/public?", "Accept-Encoding: identity\r\n"),
    )
    .await;
    assert_eq!(second.get("x-cache"), Some("hit"));
    assert_eq!(second.body, b"render 0");
    assert_eq!(second.get("etag"), Some("\"v1\""));

    // Another Accept-Encoding is another variant.
    let other = exchange(
        server.http,
        &get_request("/public", "Accept-Encoding: br\r\n"),
    )
    .await;
    assert_eq!(
        (other.get("x-cache"), other.body.as_slice()),
        (Some("miss"), b"render 1".as_slice())
    );
    let again = exchange(
        server.http,
        &get_request("/public", "Accept-Encoding: br\r\n"),
    )
    .await;
    assert_eq!(
        (again.get("x-cache"), again.body.as_slice()),
        (Some("hit"), b"render 1".as_slice())
    );

    let revalidated = exchange(
        server.http,
        &get_request(
            "/public",
            "Accept-Encoding: identity\r\nIf-None-Match: \"v1\"\r\n",
        ),
    )
    .await;
    assert_eq!(
        (revalidated.status, revalidated.get("x-cache")),
        (304, Some("hit"))
    );
    assert!(revalidated.body.is_empty());

    let ranged = exchange(
        server.http,
        &get_request(
            "/public",
            "Accept-Encoding: identity\r\nRange: bytes=0-1\r\n",
        ),
    )
    .await;
    assert_eq!(
        ranged.get("x-cache"),
        Some("bypass"),
        "ranges go to the app"
    );
    assert_eq!(renders.load(Ordering::SeqCst), 3);

    // Long URIs aren't cached.
    let long = format!("/public?pad={}", "x".repeat(4096));
    for _ in 0..2 {
        let reply = exchange(
            server.http,
            &get_request(&long, "Accept-Encoding: identity\r\n"),
        )
        .await;
        assert_eq!(reply.get("x-cache"), Some("bypass"));
    }
    assert_eq!(renders.load(Ordering::SeqCst), 5);

    for _ in 0..2 {
        let private = exchange(server.http, &get_request("/private", "")).await;
        assert_eq!(private.get("x-cache"), Some("miss"));
        assert_eq!(private.get("set-cookie"), Some("session=1; path=/"));
        assert_eq!(private.all("vary"), ["Accept-Encoding"]);
    }
    server.stop().await;
}

#[tokio::test]
async fn caches_streamed_responses_of_declared_length() {
    let (app, _) = test_app();
    let server = Server::start(&[], app).await;
    for (encoding, expected) in [
        ("identity", "miss"),
        ("identity", "hit"),
        ("gzip", "miss"),
        ("gzip", "hit"),
    ] {
        let reply = exchange(
            server.http,
            &get_request("/streamed", &format!("Accept-Encoding: {encoding}\r\n")),
        )
        .await;
        assert_eq!(
            (reply.get("x-cache"), reply.body.as_slice()),
            (Some(expected), b"streamed".as_slice()),
            "{encoding}"
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn bypassed_requests_repeat_vary() {
    let (app, _) = test_app();
    let server = Server::start(&[], app).await;
    let request = "POST /headers HTTP/1.1\r\nHost: chat.test\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
    let reply = exchange(server.http, request).await;
    assert_eq!(reply.get("x-cache"), Some("bypass"));
    assert_eq!(reply.all("vary"), ["Accept-Encoding"]);

    let (app, _) = test_app();
    let with_vary = app.layer(axum::middleware::map_response(
        |mut response: Response<Body>| async move {
            response
                .headers_mut()
                .insert("vary", "Accept-Encoding".parse().unwrap());
            response
        },
    ));
    let server2 = Server::start(&[], with_vary).await;
    let reply = exchange(server2.http, request).await;
    assert_eq!(reply.all("vary"), ["Accept-Encoding", "Accept-Encoding"]);
    server.stop().await;
    server2.stop().await;
}

#[tokio::test]
async fn compresses_what_the_app_left_unencoded() {
    let (app, _) = test_app();
    let server = Server::start(&[], app).await;
    let zstd = exchange(
        server.http,
        &get_request("/page", "Accept-Encoding: zstd\r\n"),
    )
    .await;
    assert_eq!(zstd.get("content-encoding"), Some("zstd"));
    assert_eq!(
        zstd::stream::decode_all(&zstd.body[..]).unwrap(),
        "<p>campfire</p>".repeat(200).as_bytes()
    );
    let plain = exchange(server.http, &get_request("/page", "")).await;
    assert_eq!(plain.get("content-encoding"), None);
    let head = exchange(server.http, "HEAD /page HTTP/1.1\r\nHost: chat.test\r\nConnection: close\r\nAccept-Encoding: gzip\r\n\r\n").await;
    assert_eq!(head.get("content-encoding"), None);
    server.stop().await;
}

#[tokio::test]
async fn forwards_client_addresses() {
    let (app, _) = test_app();
    let server = Server::start(&[], app).await;
    let reply = exchange(server.http, &get_request("/headers", "X-Forwarded-For: 203.0.113.9\r\nX-Forwarded-Proto: https\r\nForwarded: for=1.2.3.4\r\n")).await;
    assert_eq!(
        String::from_utf8(reply.body).unwrap(),
        "for=203.0.113.9, 127.0.0.1 host=chat.test proto=https forwarded=- start=true peer=127.0.0.1"
    );

    let (app, _) = test_app();
    let untrusting = Server::start(&[("FORWARD_HEADERS", "false")], app).await;
    let reply = exchange(
        untrusting.http,
        &get_request(
            "/headers",
            "X-Forwarded-For: 203.0.113.9\r\nX-Forwarded-Proto: https\r\n",
        ),
    )
    .await;
    assert_eq!(
        String::from_utf8(reply.body).unwrap(),
        "for=127.0.0.1 host=chat.test proto=http forwarded=- start=true peer=127.0.0.1"
    );
    server.stop().await;
    untrusting.stop().await;
}

/// With TRUSTED_PROXIES only those peers' headers count.
#[tokio::test]
async fn only_named_proxies_forward_headers() {
    let claims = get_request(
        "/headers",
        "X-Forwarded-For: 203.0.113.9\r\nX-Forwarded-Host: other.test\r\nX-Forwarded-Proto: https\r\n",
    );
    for (proxies, expected) in [
        (
            "127.0.0.0/8",
            "for=203.0.113.9, 127.0.0.1 host=other.test proto=https forwarded=- start=true peer=127.0.0.1",
        ),
        (
            "10.0.0.2",
            "for=127.0.0.1 host=chat.test proto=http forwarded=- start=true peer=127.0.0.1",
        ),
        // A list that doesn't parse names nobody (and keeps the app from starting).
        (
            "proxy.internal",
            "for=127.0.0.1 host=chat.test proto=http forwarded=- start=true peer=127.0.0.1",
        ),
    ] {
        let (app, _) = test_app();
        let server = Server::start(&[("TRUSTED_PROXIES", proxies)], app).await;
        let reply = exchange(server.http, &claims).await;
        assert_eq!(
            String::from_utf8(reply.body).unwrap(),
            expected,
            "{proxies}"
        );
        server.stop().await;
    }
    for setting in [
        ("TRUSTED_PROXIES", "10.0.0.2"),
        ("FORWARD_HEADERS", "false"),
    ] {
        let (app, _) = test_app();
        let server = Server::start(&[setting], app).await;
        let reply = exchange(
            server.http,
            &get_request(
                "/headers?scheme",
                "X-Forwarded-Ssl: on\r\nX-Forwarded-Scheme: https\r\nClient-Ip: 203.0.113.9\r\n",
            ),
        )
        .await;
        assert_eq!(
            String::from_utf8(reply.body).unwrap(),
            "ssl=- scheme=- client=-",
            "{setting:?}"
        );
        server.stop().await;
    }
}

/// A proxy may say the visitor came over https in any of the ways Rack reads.
#[tokio::test]
async fn forwards_https_however_the_proxy_says_it() {
    let (app, _) = test_app();
    let server = Server::start(&[], app).await;
    for (headers, proto) in [
        ("X-Forwarded-Ssl: on\r\n", "https"),
        ("X-Forwarded-Scheme: https\r\n", "https"),
        ("Forwarded: for=203.0.113.9;proto=https\r\n", "https"),
        ("Forwarded: for=203.0.113.9;proto=http\r\n", "http"),
        ("", "http"),
    ] {
        let reply = exchange(server.http, &get_request("/headers", headers)).await;
        let body = String::from_utf8(reply.body).unwrap();
        assert!(
            body.contains(&format!("proto={proto} ")),
            "{headers}: {body}"
        );
    }
    server.stop().await;
}

/// GZIP_COMPRESSION_DISABLE_ON_AUTH covers the app's own compression too.
#[tokio::test]
async fn compression_can_leave_signed_in_responses_alone() {
    let deflating = || {
        let (app, _) = test_app();
        app.layer(axum::middleware::from_fn(campfire_kit::deflater::deflater))
    };
    let encoding = async |server: &Server, extra: &str| {
        let extra = format!("Accept-Encoding: gzip\r\n{extra}");
        let reply = exchange(server.http, &get_request("/page", &extra)).await;
        assert_eq!(reply.status, 200);
        reply.get("content-encoding").map(str::to_string)
    };
    let gzip = Some("gzip".to_string());
    let on_auth = Server::start(&[("GZIP_COMPRESSION_DISABLE_ON_AUTH", "true")], deflating()).await;
    assert_eq!(
        encoding(&on_auth, "Cookie: session_token=1\r\n").await,
        None
    );
    assert_eq!(
        encoding(&on_auth, "Authorization: Bearer x\r\n").await,
        None
    );
    assert_eq!(encoding(&on_auth, "").await, gzip);
    on_auth.stop().await;
    let default = Server::start(&[], deflating()).await;
    assert_eq!(
        encoding(&default, "Cookie: session_token=1\r\n").await,
        gzip
    );
    default.stop().await;
}

/// A response that says it isn't to be compressed is sent as it is, by the app and by the front.
#[tokio::test]
async fn a_response_can_refuse_compression() {
    let image = || async { ([("no-gzip-compression", "1")], vec![b'x'; 4096]) };
    let request = get_request("/image", "Accept-Encoding: gzip\r\n");
    for front_compresses in ["true", "false"] {
        let (app, _) = test_app();
        let app = app
            .route("/image", axum::routing::get(image))
            .layer(axum::middleware::from_fn(campfire_kit::deflater::deflater));
        let settings = [("GZIP_COMPRESSION_ENABLED", front_compresses)];
        let server = Server::start(&settings, app).await;
        for port in [server.http, server.target] {
            let reply = exchange(port, &request).await;
            assert_eq!(reply.get("content-encoding"), None);
            assert_eq!(reply.get("no-gzip-compression"), None);
            assert_eq!(reply.body, [b'x'; 4096]);
        }
        server.stop().await;
    }
}

#[tokio::test]
async fn the_app_still_listens_on_the_target_port() {
    let (app, _) = test_app();
    let server = Server::start(&[], app).await;
    let reply = exchange(server.target, &get_request("/public", "")).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.get("x-cache"), None);
    assert_eq!(reply.get("date"), None);
    assert_eq!(reply.get("set-cookie"), Some("tracked=1; path=/"));
    server.stop().await;
}

#[tokio::test]
async fn the_target_port_is_loopback_only_and_limited() {
    let (app, _) = test_app();
    let server = Server::start(
        &[("HTTP_READ_TIMEOUT", "1"), ("MAX_REQUEST_BODY", "10")],
        app,
    )
    .await;
    if let Some(address) = non_loopback_address() {
        assert!(
            TcpStream::connect((address, server.target)).await.is_err(),
            "reachable on {address}"
        );
    }

    let large = exchange(server.target, "POST /upload HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 11\r\n\r\nhello world").await;
    assert_eq!(large.status, 413);

    let mut stream = TcpStream::connect(("127.0.0.1", server.target))
        .await
        .unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n")
        .await
        .unwrap();
    let mut buffer = vec![0; 4096];
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
        .await
        .expect("closed by the read timeout")
        .unwrap_or(0);
    assert!(n == 0 || buffer.starts_with(b"HTTP/1.1 408"));
    server.stop().await;
}

/// This machine's address on its default route, if it has one.
fn non_loopback_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
}

#[tokio::test]
async fn limits_request_bodies() {
    let (app, _) = test_app();
    let server = Server::start(&[("MAX_REQUEST_BODY", "10")], app).await;
    let small = exchange(
        server.http,
        "POST /upload HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 5\r\n\r\nhello",
    )
    .await;
    assert_eq!(
        (small.status, small.body.as_slice()),
        (200, b"5 bytes".as_slice())
    );
    let large = exchange(server.http, "POST /upload HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 11\r\n\r\nhello world").await;
    assert_eq!(large.status, 413);
    let chunked = "POST /upload HTTP/1.1\r\nHost: x\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nhello \r\n5\r\nworld\r\n0\r\n\r\n";
    assert_eq!(exchange(server.http, chunked).await.status, 413);
    server.stop().await;
}

/// Reads one reply that has a `Content-Length` and leaves the connection open.
async fn read_reply(stream: &mut TcpStream) -> std::io::Result<Reply> {
    let mut raw = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let n = stream.read(&mut buffer).await?;
        raw.extend_from_slice(&buffer[..n]);
        if n == 0 || raw.windows(4).any(|w| w == b"\r\n\r\n") {
            let reply = parse(&raw);
            let length: usize = reply.get("content-length").unwrap().parse().unwrap();
            if n == 0 || reply.body.len() >= length {
                assert_eq!(reply.body.len(), length, "one whole reply");
                return Ok(reply);
            }
        }
    }
}

/// An app that answers without reading the body, which it lets go of a little earlier.
fn refusing_app() -> Router {
    let refuse = || async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        (axum::http::StatusCode::UNAUTHORIZED, "no")
    };
    let size = |body: axum::body::Bytes| async move { body.len().to_string() };
    Router::new()
        .route("/refuse", post(refuse))
        .route("/size", post(size))
}

/// A proxy that can't finish sending never looks for the answer: Go's, kamal-proxy among them,
/// reports the broken pipe as a 502.
#[tokio::test]
async fn an_early_answer_reaches_a_client_that_sends_its_whole_body_first() {
    const SIZE: usize = 32 * 1024 * 1024;
    let server = Server::start(&[("MAX_REQUEST_BODY", "40000000")], refusing_app()).await;
    let limited = Server::start(&[("MAX_REQUEST_BODY", "4096")], refusing_app()).await;
    let declared = (format!("Content-Length: {SIZE}\r\n"), vec![b'x'; SIZE]);
    // A proxy may pass the header on and send the body without waiting to be asked for it.
    let expecting = (
        format!("Expect: 100-continue\r\n{}", declared.0),
        declared.1.clone(),
    );
    // Over the limit only once some of it has been read.
    let mut chunks = [b"10000\r\n", &[b'x'; 0x10000][..], b"\r\n"]
        .concat()
        .repeat(SIZE / 0x10000);
    chunks.extend_from_slice(b"0\r\n\r\n");
    let chunked = ("Transfer-Encoding: chunked\r\n".to_string(), chunks);
    for (port, path, status, (headers, body)) in [
        (server.http, "/refuse", 401, &declared),
        (server.target, "/refuse", 401, &declared),
        (server.http, "/refuse", 401, &expecting),
        (server.http, "/refuse", 401, &chunked),
        (limited.http, "/size", 413, &declared),
        (limited.target, "/size", 413, &declared),
        (limited.http, "/size", 413, &expecting),
        (limited.http, "/size", 413, &chunked),
    ] {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        // Twice, since the connection is as good as new once the body has been read.
        for attempt in 1..=2 {
            let what = format!("{path} on port {port}, {headers}request {attempt}");
            let head = format!("POST {path} HTTP/1.1\r\nHost: x\r\n{headers}\r\n");
            stream.write_all(head.as_bytes()).await.expect(&what);
            stream.write_all(body).await.expect(&what);
            let reply = tokio::time::timeout(Duration::from_secs(10), read_reply(&mut stream))
                .await
                .expect(&what)
                .expect(&what);
            assert_eq!(reply.status, status, "{what}");
        }
    }
    server.stop().await;
    limited.stop().await;
}

/// The answer doesn't wait for the body, and a client that stops sending doesn't keep its
/// connection. One that waits for a `100 Continue` isn't asked for a body nobody reads.
#[tokio::test]
async fn an_early_answer_is_immediate_and_a_client_that_pauses_is_cut_off() {
    let server = Server::start(&[], refusing_app()).await;
    let check = |extra: &'static str, sent: &'static str| async move {
        let mut stream = refused(server.http, extra).await;
        stream.write_all(sent.as_bytes()).await.unwrap();
        let mut buffer = [0; 16];
        let closed = tokio::time::timeout(Duration::from_secs(8), stream.read(&mut buffer));
        assert_eq!(closed.await.expect("closed").unwrap_or(0), 0, "{extra}");
    };
    tokio::join!(
        check("", "some of it"),
        check("Expect: 100-continue\r\n", "")
    );
    server.stop().await;
}

/// Sends the head of a request that declares a megabyte, and reads the refusal that comes at once.
async fn refused(port: u16, extra: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let head =
        format!("POST /refuse HTTP/1.1\r\nHost: x\r\n{extra}Content-Length: 1000000\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    // Less than the pause that ends the reading.
    let reply = tokio::time::timeout(Duration::from_millis(1500), read_reply(&mut stream));
    let reply = reply.await.expect("an immediate answer").unwrap();
    assert_eq!(reply.status, 401, "{extra}");
    stream
}

#[tokio::test]
async fn a_client_that_never_stops_sending_is_cut_off_after_its_answer() {
    let server = Server::start(&[], refusing_app()).await;
    let mut stream = refused(server.http, "").await;
    let started = std::time::Instant::now();
    while stream.write_all(b"x").await.is_ok() {
        assert!(started.elapsed() < Duration::from_secs(15), "still open");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(started.elapsed() > Duration::from_secs(5));
    server.stop().await;
}

/// A connection whose client is still sending isn't idle, even though it has its answer.
#[tokio::test]
async fn the_idle_timeout_waits_for_the_rest_of_an_answered_body() {
    let timeouts = [("HTTP_IDLE_TIMEOUT", "1"), ("HTTP_WRITE_TIMEOUT", "1")];
    let server = Server::start(&timeouts, refusing_app()).await;
    let mut stream = refused(server.http, "").await;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        stream.write_all(&[b'x'; 50_000]).await.unwrap();
    }
    let next = b"POST /refuse HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n";
    stream.write_all(next).await.unwrap();
    assert_eq!(read_reply(&mut stream).await.unwrap().status, 401);
    server.stop().await;
}

#[tokio::test]
async fn a_stop_does_not_wait_for_the_rest_of_an_answered_body() {
    let server = Server::start(&[], refusing_app()).await;
    let mut stream = refused(server.http, "").await;
    let sending = tokio::spawn(async move {
        while stream.write_all(b"x").await.is_ok() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let started = std::time::Instant::now();
    server.stop().await;
    assert!(started.elapsed() < Duration::from_secs(3));
    sending.await.unwrap();
}

/// Counts the bytes allocated and not yet freed, and their peak, so a test can see whether a
/// body was held in memory on its way through.
struct CountingAllocator;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl std::alloc::GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let pointer = unsafe { std::alloc::System.alloc(layout) };
        if !pointer.is_null() {
            let live = LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(pointer, layout) };
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// How far allocations rose above where they were while `f` ran.
async fn allocation_rise<T>(f: impl std::future::Future<Output = T>) -> (T, usize) {
    let base = LIVE_BYTES.load(Ordering::Relaxed);
    PEAK_BYTES.store(base, Ordering::Relaxed);
    let value = f.await;
    (
        value,
        PEAK_BYTES.load(Ordering::Relaxed).saturating_sub(base),
    )
}

/// A kit app with the CSP reports' shape (an `unparsed_action` that keeps a prefix of its body and
/// drains the rest) and an ordinary action, whose body the kit parses first.
fn kit_app() -> Router {
    async fn report(c: &mut campfire_kit::Ctx) -> campfire_kit::Result {
        let kept = c.read_body(16 * 1024).await;
        Ok(c.head(if kept.is_empty() {
            campfire_kit::StatusCode::BAD_REQUEST
        } else {
            campfire_kit::StatusCode::NO_CONTENT
        }))
    }
    async fn parsed(c: &mut campfire_kit::Ctx) -> campfire_kit::Result {
        Ok(c.head(campfire_kit::StatusCode::NO_CONTENT))
    }
    async fn file(c: &mut campfire_kit::Ctx) -> campfire_kit::Result {
        c.parse_spooled_params().await?;
        let body = c
            .take_body_file()
            .await
            .map_err(campfire_kit::Error::internal)?;
        let size = body
            .metadata()
            .map_err(campfire_kit::Error::internal)?
            .len();
        Ok(c.render_as(campfire_kit::StatusCode::OK, "text/plain", size.to_string()))
    }
    let router = Router::new()
        .route("/report", post(campfire_kit::unparsed_action(report)))
        .route("/file", post(campfire_kit::unparsed_action(file)))
        .route("/spooled", post(campfire_kit::spooled_action(file)))
        .route("/parsed", post(campfire_kit::action(parsed)));
    let kit = campfire_kit::Kit::new(
        campfire_kit::KitConfig {
            default_body_bytes: usize::MAX,
            ..Default::default()
        },
        campfire_kit::testing::crypto(),
        campfire_kit::testing::frozen_clock(),
        (),
    );
    campfire_kit::app(router, kit)
}

/// POSTs `total` bytes of report to `path`, chunked 64 KiB at a time with no `Content-Length`,
/// ending the body when `end` (else leaving it open, as a client still uploading does), and
/// returns the reply's status.
async fn post_chunked(port: u16, path: &str, total: usize, end: bool) -> u16 {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let content_type = if path == "/spooled" {
        "application/json"
    } else {
        "application/csp-report"
    };
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    if path == "/spooled" {
        stream.write_all(b"1\r\n\"\r\n").await.unwrap();
    }
    let chunk = vec![if path == "/spooled" { b'x' } else { b' ' }; 64 * 1024];
    let mut sent = 0;
    while sent < total {
        let n = (total - sent).min(chunk.len());
        let frame = [format!("{n:x}\r\n").as_bytes(), &chunk[..n], b"\r\n"].concat();
        if stream.write_all(&frame).await.is_err() {
            break;
        }
        sent += n;
    }
    if end {
        if path == "/spooled" {
            stream.write_all(b"1\r\n\"\r\n").await.unwrap();
        }
        let _ = stream.write_all(b"0\r\n\r\n").await;
    }
    let reply = async {
        if end {
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await.map(|_| parse(&raw))
        } else {
            // The server keeps the connection for a while, in case the rest still comes.
            read_reply(&mut stream).await
        }
    };
    tokio::time::timeout(Duration::from_secs(30), reply)
        .await
        .expect("a reply")
        .unwrap()
        .status
}

#[tokio::test]
async fn raw_file_uploads_are_spooled_with_bounded_memory_and_keep_configured_limits() {
    let server = Server::start(&[], kit_app()).await;
    const SIZE: usize = 100_000_000;
    for port in [server.http, server.target] {
        let (status, rise) = allocation_rise(post_chunked(port, "/file", SIZE, true)).await;
        assert_eq!(status, 200, "port {port}");
        assert!(
            rise < SIZE / 4,
            "{rise} bytes retained for a {SIZE}-byte file on port {port}"
        );
    }
    server.stop().await;
    let limited = Server::start(&[("MAX_REQUEST_BODY", "4096")], kit_app()).await;
    for port in [limited.http, limited.target] {
        assert_eq!(post_chunked(port, "/file", 64 * 1024, true).await, 413);
        assert_eq!(post_chunked(port, "/file", 4096, true).await, 200);
    }
    limited.stop().await;
}

#[tokio::test]
async fn spooled_json_validates_large_strings_with_bounded_memory() {
    let server = Server::start(&[], kit_app()).await;
    const SIZE: usize = 100_000_000;
    for port in [server.http, server.target] {
        let (status, rise) = allocation_rise(post_chunked(port, "/spooled", SIZE, true)).await;
        assert_eq!(status, 200, "port {port}");
        assert!(
            rise < SIZE / 4,
            "{rise} bytes retained validating a {SIZE}-byte JSON string on port {port}"
        );
    }
    server.stop().await;
}

/// MAX_REQUEST_BODY is enforced as the upload streams through validation, never held whole
/// in memory: a raw upload under the limit is spooled and replayed in bounded chunks, and one
/// over it is cut off with a 413 as soon as it crosses the limit, before entering the action.
#[tokio::test]
async fn request_bodies_stream_to_the_app_within_the_limit() {
    const LIMIT: usize = 8 * 1024 * 1024;
    let limit = LIMIT.to_string();
    let server = Server::start(&[("MAX_REQUEST_BODY", limit.as_str())], kit_app()).await;
    for port in [server.http, server.target] {
        let (status, rise) =
            allocation_rise(post_chunked(port, "/report", LIMIT * 3 / 4, true)).await;
        assert_eq!(status, 204, "under the limit, port {port}");
        assert!(
            rise < LIMIT / 4,
            "{rise} bytes held for a body of {} under a limit of {LIMIT}, port {port}",
            LIMIT * 3 / 4
        );

        let (status, rise) =
            allocation_rise(post_chunked(port, "/report", LIMIT + 256 * 1024, false)).await;
        assert_eq!(status, 413, "over the limit, port {port}");
        assert!(
            rise < LIMIT / 4,
            "{rise} bytes held for a body over a limit of {LIMIT}, port {port}"
        );

        assert_eq!(
            post_chunked(port, "/parsed", LIMIT + 256 * 1024, false).await,
            413,
            "a parsed action, port {port}"
        );
        assert_eq!(
            post_chunked(port, "/parsed", 1024, true).await,
            204,
            "a parsed action under the limit, port {port}"
        );
    }
    server.stop().await;
}

/// An unparsed action must not make a change before discovering that its body is too large,
/// even if it never asks for the body at all.
#[tokio::test]
async fn raw_actions_wait_for_the_whole_body_before_running() {
    async fn change(c: &mut campfire_kit::Ctx) -> campfire_kit::Result {
        c.state::<Arc<AtomicUsize>>().fetch_add(1, Ordering::SeqCst);
        Ok(c.head(campfire_kit::StatusCode::NO_CONTENT))
    }
    let changes = Arc::new(AtomicUsize::new(0));
    let kit = campfire_kit::Kit::new(
        campfire_kit::KitConfig::default(),
        campfire_kit::testing::crypto(),
        campfire_kit::testing::frozen_clock(),
        changes.clone(),
    );
    let app = campfire_kit::app(
        Router::new().route("/change", post(campfire_kit::unparsed_action(change))),
        kit,
    );
    let server = Server::start(&[("MAX_REQUEST_BODY", "4096")], app).await;
    let mut outcomes = Vec::new();
    for port in [server.http, server.target] {
        let before = changes.load(Ordering::SeqCst);
        let status = post_chunked(port, "/change", 64 * 1024, true).await;
        outcomes.push((status, changes.load(Ordering::SeqCst) - before));
        assert_eq!(
            post_chunked(port, "/change", 4096, true).await,
            204,
            "exact limit, port {port}"
        );
    }
    server.stop().await;
    assert_eq!(
        outcomes,
        [(413, 0), (413, 0)],
        "front and target must refuse before entering the action"
    );
}

#[tokio::test]
async fn parsed_actions_wait_for_the_whole_body_before_running() {
    async fn change(c: &mut campfire_kit::Ctx) -> campfire_kit::Result {
        c.state::<Arc<AtomicUsize>>().fetch_add(1, Ordering::SeqCst);
        Ok(c.head(campfire_kit::StatusCode::NO_CONTENT))
    }
    let changes = Arc::new(AtomicUsize::new(0));
    let kit = campfire_kit::Kit::new(
        campfire_kit::KitConfig::default(),
        campfire_kit::testing::crypto(),
        campfire_kit::testing::frozen_clock(),
        changes.clone(),
    );
    let app = campfire_kit::app(
        Router::new().route("/change", post(campfire_kit::action(change))),
        kit,
    );
    let server = Server::start(&[("MAX_REQUEST_BODY", "4096")], app).await;
    let mut outcomes = Vec::new();
    for port in [server.http, server.target] {
        for (content_type, prefix) in [
            (
                "multipart/form-data; boundary=B",
                "--B\r\nContent-Disposition: form-data; name=\"value\"\r\n\r\nok\r\n--B--\r\n",
            ),
            ("application/x-www-form-urlencoded", "value=ok&padding="),
            ("application/json", "{\"value\":\"ok\"}"),
            ("application/octet-stream", "ok"),
        ] {
            for total in [4096, 4097] {
                let before = changes.load(Ordering::SeqCst);
                let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                let head = format!(
                    "POST /change HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n\r\n"
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream
                    .write_all(format!("{:x}\r\n{prefix}\r\n", prefix.len()).as_bytes())
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                let early = changes.load(Ordering::SeqCst) - before;
                let tail = vec![b' '; total - prefix.len()];
                let suffix = [
                    format!("{:x}\r\n", tail.len()).as_bytes(),
                    &tail,
                    b"\r\n0\r\n\r\n",
                ]
                .concat();
                let _ = stream.write_all(&suffix).await;
                let mut raw = Vec::new();
                tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
                    .await
                    .unwrap()
                    .unwrap();
                let status = parse(&raw).status;
                let added = changes.load(Ordering::SeqCst) - before;
                let expected = if total == 4096 {
                    (204, 0, 1)
                } else {
                    (413, 0, 0)
                };
                outcomes.push((port, content_type, total, (status, early, added), expected));
            }
        }
    }
    server.stop().await;
    for (port, content_type, total, actual, expected) in outcomes {
        assert_eq!(
            actual, expected,
            "port {port}, {content_type}, {total} bytes"
        );
    }
}

#[tokio::test]
async fn refuses_oversized_request_heads() {
    for h2c in ["false", "true"] {
        let (app, _) = test_app();
        let server = Server::start(&[("H2C_ENABLED", h2c)], app).await;
        for (length, status) in [(48 * 1024, 200), (160 * 1024, 431)] {
            let mut stream = TcpStream::connect(("127.0.0.1", server.http))
                .await
                .unwrap();
            let head = format!(
                "GET /private HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Long: {}\r\n\r\n",
                "a".repeat(length)
            );
            // The server may answer and close before it has read everything.
            let _ = stream.write_all(head.as_bytes()).await;
            let mut start = [0; 12];
            stream.read_exact(&mut start).await.unwrap();
            assert_eq!(start, format!("HTTP/1.1 {status}").as_bytes());
        }
        server.stop().await;
    }
}

#[tokio::test]
async fn closes_idle_and_slow_connections() {
    let (app, _) = test_app();
    let server = Server::start(
        &[
            ("HTTP_IDLE_TIMEOUT", "1"),
            ("HTTP_READ_TIMEOUT", "1"),
            ("HTTP_WRITE_TIMEOUT", "2"),
        ],
        app,
    )
    .await;

    // Idle keep-alive connection.
    let mut stream = TcpStream::connect(("127.0.0.1", server.http))
        .await
        .unwrap();
    stream
        .write_all(b"GET /private HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut buffer = vec![0; 4096];
    let n = stream.read(&mut buffer).await.unwrap();
    assert!(n > 0 && buffer.starts_with(b"HTTP/1.1 200"));
    let started = std::time::Instant::now();
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n, 0, "closed");
    assert!(started.elapsed() >= Duration::from_millis(800));

    // A request that never finishes its headers.
    let mut stream = TcpStream::connect(("127.0.0.1", server.http))
        .await
        .unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n")
        .await
        .unwrap();
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
        .await
        .unwrap()
        .unwrap_or(0);
    assert!(n == 0 || buffer.starts_with(b"HTTP/1.1 408"), "closed");

    // A response that takes longer than the write timeout: no response at all.
    let mut stream = TcpStream::connect(("127.0.0.1", server.http))
        .await
        .unwrap();
    stream
        .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buffer))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(n, 0, "dropped without a response");
    server.stop().await;
}

/// A response body that reports when the server lets go of it.
struct Held(Vec<u8>, tokio::sync::mpsc::UnboundedSender<()>);

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.1.send(());
    }
}

const LARGE: usize = 16 * 1024 * 1024;

/// `test_app` with `/large`, whose body is one 16 MB piece, and what tells when one is released.
fn large_app() -> (Router, tokio::sync::mpsc::UnboundedReceiver<()>) {
    let (sender, released) = tokio::sync::mpsc::unbounded_channel();
    let app = test_app().0.route(
        "/large",
        get(move || {
            let held = Held(vec![7; LARGE], sender.clone());
            async move {
                Response::builder()
                    .header("content-type", "video/mp4")
                    .body(Body::from(axum::body::Bytes::from_owner(held)))
                    .unwrap()
            }
        }),
    );
    (app, released)
}

const SHORT_TIMEOUTS: [(&str, &str); 4] = [
    ("H2C_ENABLED", "true"),
    ("HTTP_IDLE_TIMEOUT", "1"),
    ("HTTP_READ_TIMEOUT", "1"),
    ("HTTP_WRITE_TIMEOUT", "1"),
];

#[tokio::test]
async fn closes_a_connection_whose_client_stops_reading() {
    let (app, mut released) = large_app();
    let server = Server::start(&SHORT_TIMEOUTS, app).await;
    let mut stream = TcpStream::connect(("127.0.0.1", server.http))
        .await
        .unwrap();
    stream
        .write_all(get_request("/large", "").as_bytes())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), released.recv())
        .await
        .expect("the response is let go of");
    drop(stream);
    server.stop().await;
}

#[tokio::test]
async fn a_slow_client_gets_a_response_that_outlasts_every_timeout() {
    let (app, _released) = large_app();
    let timeouts = [("HTTP_IDLE_TIMEOUT", "1"), ("HTTP_WRITE_TIMEOUT", "2")];
    let server = Server::start(&timeouts, app).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(64 * 1024).unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], server.http));
    let mut stream = socket.connect(address).await.unwrap();
    stream
        .write_all(get_request("/large", "").as_bytes())
        .await
        .unwrap();
    let (mut total, mut buffer) = (0, vec![0; 1024 * 1024]);
    loop {
        let mut read = 0;
        while read < buffer.len() {
            match stream.read(&mut buffer[read..]).await.unwrap() {
                0 => break,
                n => read += n,
            }
        }
        total += read;
        if read < buffer.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(total > LARGE, "{total} bytes");
    server.stop().await;
}

#[tokio::test]
async fn resets_an_http2_stream_whose_client_stops_reading() {
    let (app, mut released) = large_app();
    let server = Server::start(&SHORT_TIMEOUTS, app).await;
    let stream = TcpStream::connect(("127.0.0.1", server.http))
        .await
        .unwrap();
    let (mut sender, connection) =
        hyper::client::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new())
            .initial_stream_window_size(1024)
            .handshake(hyper_util::rt::TokioIo::new(stream))
            .await
            .unwrap();
    tokio::spawn(connection);
    let mut request = |path: &str| {
        let url = format!("http://127.0.0.1:{}{path}", server.http);
        let request = axum::http::Request::get(url).body(Body::empty()).unwrap();
        sender.send_request(request)
    };
    let unread = request("/large").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), released.recv())
        .await
        .expect("the response is let go of");
    // The connection and its other streams go on.
    assert_eq!(request("/private").await.unwrap().status(), 200);
    let body = http_body_util::BodyExt::collect(unread.into_body()).await;
    assert!(body.is_err(), "the stream was reset");
    server.stop().await;
}

#[tokio::test]
async fn drops_an_idle_http2_connection_its_client_keeps_open() {
    let (app, _) = test_app();
    let server = Server::start(&SHORT_TIMEOUTS, app).await;
    const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0";
    // The client never answers the server's GOAWAY and PING.
    let mut stream = TcpStream::connect(("127.0.0.1", server.http))
        .await
        .unwrap();
    stream.write_all(PREFACE).await.unwrap();
    let closed = async {
        let mut buffer = [0; 1024];
        while matches!(stream.read(&mut buffer).await, Ok(1..)) {}
    };
    tokio::time::timeout(Duration::from_secs(10), closed)
        .await
        .expect("closed");
    server.stop().await;
}

#[tokio::test]
async fn websockets_pass_through_and_outlive_the_timeouts() {
    let (app, _) = test_app();
    let server = Server::start(
        &[
            ("HTTP_IDLE_TIMEOUT", "1"),
            ("HTTP_READ_TIMEOUT", "1"),
            ("HTTP_WRITE_TIMEOUT", "1"),
        ],
        app,
    )
    .await;
    let (mut socket, response) =
        tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{}/cable", server.http))
            .await
            .unwrap();
    assert_eq!(response.status(), 101);
    assert_eq!(response.headers()["x-cache"], "bypass");
    assert_eq!(response.headers()["vary"], "Accept-Encoding");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text("ping".into()))
        .await
        .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(reply.into_text().unwrap().as_str(), "echo ping");
    drop(socket);
    server.stop().await;
}

#[tokio::test]
async fn speaks_h2c_only_when_enabled() {
    let (app, _) = test_app();
    let server = Server::start(&[("H2C_ENABLED", "true")], app).await;
    let reply = h2_get(server.http, "/private").await.unwrap();
    assert_eq!(reply.status(), 200);
    assert_eq!(reply.headers()["x-cache"], "miss");
    // The app gets it as Thruster's HTTP/1.1 request: a Host, an origin-form path, one Cookie.
    let reply = h2_get(server.http, "/headers?h2").await.unwrap();
    let body = http_body_util::BodyExt::collect(reply.into_body())
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        format!(
            "host=127.0.0.1:{} cookie=a=1; b=2 version=HTTP/1.1 uri=/headers?h2",
            server.http
        )
    );
    server.stop().await;

    let (app, _) = test_app();
    let server = Server::start(&[], app).await;
    assert!(h2_get(server.http, "/private").await.is_err());
    server.stop().await;
}

async fn h2_get(port: u16, path: &str) -> Result<Response<hyper::body::Incoming>, hyper::Error> {
    let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http2::handshake(
        hyper_util::rt::TokioExecutor::new(),
        hyper_util::rt::TokioIo::new(stream),
    )
    .await?;
    tokio::spawn(connection);
    let request = axum::http::Request::get(format!("http://127.0.0.1:{port}{path}"))
        .header("cookie", "a=1")
        .header("cookie", "b=2")
        .body(Body::empty())
        .unwrap();
    sender.send_request(request).await
}

// --- ACME (Pebble) -------------------------------------------------------------------------------
