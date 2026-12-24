use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use campfire_cable::{Authenticate, Config, ConnectRequest, Identified, Server};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
pub struct User {
    pub id: u64,
    pub room_ids: Vec<u64>,
}

impl Identified for User {
    fn connection_identifier(&self) -> String {
        format!("user-{}", self.id)
    }
}

/// Told when a `session_token=slow` starts to be checked.
pub static SLOW_CHECK: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// `Cookie: session_token=<user id>`; users 1 and 2 exist, and both are members of room 1 only.
/// Checking `session_token=slow` never ends.
struct CookieAuth;

#[async_trait::async_trait]
impl Authenticate<User> for CookieAuth {
    async fn connect(&self, request: &ConnectRequest) -> Option<User> {
        let cookie = request.headers.get("cookie")?.to_str().ok()?;
        let token = cookie.strip_prefix("session_token=")?;
        if token == "slow" {
            SLOW_CHECK.notify_one();
            return std::future::pending().await;
        }
        let id: u64 = token.parse().ok()?;
        (id == 1 || id == 2).then(|| User {
            id,
            room_ids: vec![1],
        })
    }
}

pub struct TestServer {
    pub server: Server<User>,
}
pub fn start(config: Config) -> TestServer {
    TestServer {
        server: Server::new(config, CookieAuth),
    }
}
/// Restricts listening ports on a shared worker host; unset, lets the OS choose.
pub async fn bind_listener() -> tokio::net::TcpListener {
    let Ok(range) = std::env::var("CABLE_TEST_PORT_RANGE") else {
        return tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    };
    let (start, end) = range
        .split_once('-')
        .expect("CABLE_TEST_PORT_RANGE=start-end");
    let (start, end): (u16, u16) = (start.parse().unwrap(), end.parse().unwrap());
    assert!(start > 0 && start <= end, "invalid test port range");
    for port in start..=end {
        match tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => return listener,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(error) => panic!("binding {port}: {error}"),
        }
    }
    panic!("no free listening port in {range}");
}

pub fn test_config() -> Config {
    Config {
        assume_ssl: false,
        ..Config::default()
    }
}

pub type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Counts the bytes the server reads from each connection, in the order they were accepted.
pub struct CountingListener {
    listener: TcpListener,
    pub read: Arc<Mutex<Vec<usize>>>,
}

impl CountingListener {
    pub fn new(listener: TcpListener) -> Self {
        let read = Arc::default();
        Self { listener, read }
    }
}

impl axum::serve::Listener for CountingListener {
    type Io = CountingStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (CountingStream, SocketAddr) {
        let (stream, addr) = self.listener.accept().await.unwrap();
        let mut read = self.read.lock().unwrap();
        read.push(0);
        let stream = CountingStream {
            stream,
            connection: read.len() - 1,
            read: self.read.clone(),
        };
        (stream, addr)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

pub struct CountingStream {
    stream: TcpStream,
    connection: usize,
    read: Arc<Mutex<Vec<usize>>>,
}

impl AsyncRead for CountingStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.stream).poll_read(cx, buf);
        self.read.lock().unwrap()[self.connection] += buf.filled().len() - before;
        polled
    }
}

impl AsyncWrite for CountingStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
