//! What the three HTTP clients share: name resolution, connecting (to a pinned address when a
//! policy requires one), TLS, and a small HTTP/1.1 exchange that behaves like `Net::HTTP`.
//! Each client keeps its own policy (see plans/rust-conversion.md, "HTTP clients: three
//! distinct policies"); none of them uses a proxy.

pub mod guard;
pub mod http;
pub mod redirect;
mod resolver;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use tokio::net::TcpStream;

pub use resolver::SystemResolver;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Name resolution. The system one is `getaddrinfo` (Ruby's `Resolv.getaddresses` reads
/// /etc/hosts, then DNS); tests substitute fixed answers.
pub trait Resolver: Send + Sync {
    fn lookup<'a>(&'a self, host: &'a str) -> BoxFuture<'a, io::Result<Vec<IpAddr>>>;
}

/// Opens the TCP connection to an address. Tests redirect fake public addresses to a local
/// server; everything else connects for real.
pub trait Dialer: Send + Sync {
    fn connect(&self, addr: SocketAddr) -> BoxFuture<'_, io::Result<TcpStream>>;
}

pub struct TcpDialer;

impl Dialer for TcpDialer {
    fn connect(&self, addr: SocketAddr) -> BoxFuture<'_, io::Result<TcpStream>> {
        Box::pin(TcpStream::connect(addr))
    }
}

/// The resolver, dialer and TLS trust the clients use. [`Network::system`] in production.
#[derive(Clone)]
pub struct Network {
    pub resolver: Arc<dyn Resolver>,
    pub dialer: Arc<dyn Dialer>,
    pub tls: Arc<rustls::ClientConfig>,
}

impl Network {
    /// The system resolver, real connections, and the system's CA certificates (OpenSSL's
    /// default store, which `Net::HTTP` verifies peers against).
    pub fn system() -> Self {
        static RESOLVER: OnceLock<Arc<SystemResolver>> = OnceLock::new();
        Self::with_resolver(
            RESOLVER
                .get_or_init(|| Arc::new(SystemResolver::new(resolver::LOOKUPS)))
                .clone(),
        )
    }

    /// [`Network::system`] for what messages link to: previews and their images. Its lookups have
    /// slots of their own, so slow links leave the ones deliveries and sign-ins use free.
    pub fn for_links() -> Self {
        static RESOLVER: OnceLock<Arc<SystemResolver>> = OnceLock::new();
        Self::with_resolver(
            RESOLVER
                .get_or_init(|| Arc::new(SystemResolver::new(resolver::LINK_LOOKUPS)))
                .clone(),
        )
    }

    fn with_resolver(resolver: Arc<dyn Resolver>) -> Self {
        static TLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
        let tls = TLS.get_or_init(|| {
            let mut roots = rustls::RootCertStore::empty();
            let native = rustls_native_certs::load_native_certs();
            for error in &native.errors {
                tracing::warn!("Failed to load a system CA certificate: {error}");
            }
            roots.add_parsable_certificates(native.certs);
            tls_config(roots)
        });
        Self {
            resolver,
            dialer: Arc::new(TcpDialer),
            tls: tls.clone(),
        }
    }
}

pub fn tls_config(roots: rustls::RootCertStore) -> Arc<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    Arc::new(config)
}
