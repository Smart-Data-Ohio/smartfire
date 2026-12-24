use campfire_cable::{Authenticate, Config, ConnectRequest, Identified, Server};
use tokio::net::TcpStream;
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
