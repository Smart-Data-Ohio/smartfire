//! Client ID Metadata Documents, fetched without redirects through the pinned public network.
use crate::{
    app::App,
    net::{
        self, Network,
        http::{self, Body, Endpoint, Request, Timeouts},
    },
};
use campfire_db::{Timestamp, models::oauth::OAuthClient};
use serde_json::Value;
use std::{io, net::IpAddr, time::Duration};
use url::Url;

const DEADLINE: Duration = Duration::from_secs(5);
const LIMIT: usize = 16 * 1024;
/// How long past its refetch time a stored document may stand in for one there's no budget to fetch.
const STALE: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);

pub fn metadata_url(value: &str) -> anyhow::Result<Url> {
    let url = Url::parse(value)?;
    anyhow::ensure!(
        value.len() <= 2048
            && url.scheme() == "https"
            && url.host_str().is_some()
            && url.path() != "/"
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Invalid client metadata URL"
    );
    Ok(url)
}

/// The host a client is known by: its metadata URL's, or the whole id if that isn't a URL.
pub fn client_host(client_id: &str) -> String {
    Url::parse(client_id)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| client_id.to_owned())
}

pub fn redirect_url(value: &str) -> Option<Url> {
    if value.len() > 2048
        || value != value.trim()
        || value.bytes().any(|b| b.is_ascii_control())
        || value.contains('\\')
    {
        return None;
    }
    let url = Url::parse(value).ok()?;
    (url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https" || loopback(&url)))
    .then_some(url)
}

/// RFC 8252 native-app redirects: `http` to a loopback literal or to `localhost` (RFC 8252 §8.3
/// advises IP literals, but Claude Code, Codex CLI, Cursor and MCP Inspector register `localhost`;
/// PKCE and local-only delivery keep it bounded).
pub fn loopback(url: &Url) -> bool {
    url.scheme() == "http"
        && match url.host() {
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
            None => false,
        }
}

pub fn valid_jwks_uri(client_id: &str, uri: &str) -> Option<Url> {
    let url = Url::parse(uri).ok()?;
    let origin = metadata_url(client_id).ok()?.origin();
    (uri.len() <= 2048
        && url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.origin() == origin)
        .then_some(url)
}

fn strip_loopback_port(uri: &str) -> Option<(&str, &str)> {
    let sep = uri.find("://")?;
    let after_scheme = &uri[sep + 3..];
    // Already validated by `redirect_url` (no userinfo, fragment, backslash, or control chars).
    let authority_end = after_scheme.find(['/', '?']).unwrap_or(after_scheme.len());
    let (authority, tail) = after_scheme.split_at(authority_end);
    let (host_len, rest) = if authority.starts_with('[') {
        let close = authority.find(']')? + 1;
        (close, &authority[close..])
    } else if let Some(colon) = authority.find(':') {
        (colon, &authority[colon..])
    } else {
        (authority.len(), "")
    };
    if !rest.is_empty() {
        let port = rest.strip_prefix(':')?;
        if !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    Some((&uri[..sep + 3 + host_len], tail))
}

pub fn redirect_matches(registered: &str, requested: &str) -> bool {
    let (Some(mut registered_url), Some(mut requested_url)) =
        (redirect_url(registered), redirect_url(requested))
    else {
        return false;
    };
    if registered == requested {
        return true;
    }
    if !loopback(&registered_url) || !loopback(&requested_url) {
        return false;
    }
    let _ = registered_url.set_port(None);
    let _ = requested_url.set_port(None);
    registered_url == requested_url
        && strip_loopback_port(registered)
            .zip(strip_loopback_port(requested))
            .is_some_and(|(a, b)| a == b)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMethod {
    None,
    PrivateKeyJwt,
}
impl AuthMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::PrivateKeyJwt => "private_key_jwt",
        }
    }
}

pub fn allows(client: &OAuthClient, method: AuthMethod) -> bool {
    serde_json::from_str::<Vec<String>>(&client.auth_methods)
        .is_ok_and(|methods| methods.iter().any(|name| name == method.as_str()))
}

pub fn has_supported_method(client: &OAuthClient) -> bool {
    allows(client, AuthMethod::None)
        || (allows(client, AuthMethod::PrivateKeyJwt)
            && client
                .jwks_uri
                .as_deref()
                .is_some_and(|uri| valid_jwks_uri(&client.client_id, uri).is_some()))
}

pub(super) fn optional<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|value| !value.is_null())
}

fn stale_default_method(client: &OAuthClient) -> bool {
    !has_supported_method(client)
        && client
            .metadata
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .is_some_and(|metadata| {
                optional(&metadata, "token_endpoint_auth_methods_supported").is_none()
                    && optional(&metadata, "token_endpoint_auth_method").is_none()
            })
}

struct PublicResolver<'a>(&'a dyn net::Resolver);
impl net::Resolver for PublicResolver<'_> {
    fn lookup<'a>(&'a self, host: &'a str) -> net::BoxFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            let ips = self.0.lookup(host).await?;
            if ips.iter().any(|ip| net::guard::blocked_address(*ip)) {
                return Err(io::Error::other(
                    "Client metadata resolves to an internal address",
                ));
            }
            Ok(ips)
        })
    }
}

pub struct Document {
    pub value: Value,
    pub redirect_uris: Vec<String>,
    pub methods: Vec<String>,
    pub cache_seconds: i64,
}

impl Document {
    fn into_client(self, client_id: &str, now: Timestamp) -> OAuthClient {
        let text = |key: &str| self.value[key].as_str().map(str::to_owned);
        OAuthClient {
            id: 0,
            client_id: client_id.to_owned(),
            registration: "cimd".into(),
            client_name: text("client_name").unwrap_or_default(),
            client_uri: text("client_uri"),
            redirect_uris: serde_json::json!(self.redirect_uris).to_string(),
            auth_methods: serde_json::json!(self.methods).to_string(),
            jwks_uri: text("jwks_uri"),
            metadata: Some(self.value.to_string()),
            fetched_at: Some(now),
            refetch_after: Some(now.since(jiff::SignedDuration::from_secs(self.cache_seconds))),
            blocked_at: None,
            created_at: now,
            updated_at: now,
        }
    }
}

/// Includes DNS, TLS, headers and the bounded body in one total deadline.
pub async fn fetch(network: &Network, client_id: &str) -> anyhow::Result<Document> {
    let url = metadata_url(client_id)?;
    let (value, cache_seconds) = fetch_json(network, &url, &["application/json"]).await?;
    parse_document(value, cache_seconds, client_id)
}

/// CIMD and JWKS share public DNS pinning, no redirects, and the same body/deadline limits.
pub async fn fetch_json(
    network: &Network,
    url: &Url,
    media_types: &[&str],
) -> anyhow::Result<(Value, i64)> {
    tokio::time::timeout(DEADLINE, async {
        let host = url.host_str().expect("validated host");
        let pinned_ip =
            net::guard::resolve(&PublicResolver(network.resolver.as_ref()), host).await?;
        let endpoint = Endpoint {
            https: true,
            host: host.into(),
            port: url.port_or_known_default().expect("https port"),
            pinned_ip: Some(pinned_ip),
        };
        let mut target = url.path().to_string();
        if let Some(query) = url.query() {
            target.push('?');
            target.push_str(query);
        }
        let request = Request::net_http(
            hyper::Method::GET,
            target,
            Some(endpoint.host_header()),
            vec![
                ("Accept".into(), media_types.join(", ")),
                ("Accept-Encoding".into(), "identity".into()),
            ],
        );
        let response = http::exchange(
            network,
            &endpoint,
            request,
            &Timeouts {
                open: DEADLINE,
                read: DEADLINE,
                write: DEADLINE,
            },
        )
        .await?;
        anyhow::ensure!(
            response.status == 200
                && response.content_type().is_some_and(|t| media_types
                    .iter()
                    .any(|media_type| t.eq_ignore_ascii_case(media_type))),
            "OAuth document must have an accepted JSON media type and a 200 response"
        );
        let cache_seconds = cache_seconds(response.header("cache-control").as_deref());
        anyhow::ensure!(
            response
                .content_length()?
                .is_none_or(|length| length <= LIMIT as u64),
            "Client metadata exceeds 16 KB"
        );
        let Body::Complete(bytes) = response.read_body(LIMIT).await? else {
            anyhow::bail!("Client metadata exceeds 16 KB")
        };
        let value: Value = serde_json::from_slice(&bytes)?;
        Ok((value, cache_seconds))
    })
    .await?
}

fn parse_document(value: Value, cache_seconds: i64, client_id: &str) -> anyhow::Result<Document> {
    anyhow::ensure!(
        value["client_id"].as_str() == Some(client_id),
        "Client ID mismatch"
    );
    anyhow::ensure!(
        value["client_name"]
            .as_str()
            .is_some_and(|name| !name.trim().is_empty() && name.len() <= 100),
        "Client name required"
    );
    let redirect_uris: Vec<String> = serde_json::from_value(value["redirect_uris"].clone())?;
    anyhow::ensure!(
        !redirect_uris.is_empty() && redirect_uris.iter().all(|uri| redirect_url(uri).is_some()),
        "Invalid redirect URIs"
    );
    let methods = if let Some(array) = optional(&value, "token_endpoint_auth_methods_supported") {
        serde_json::from_value::<Vec<String>>(array.clone())?
    } else if let Some(method) = optional(&value, "token_endpoint_auth_method") {
        vec![
            method
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid auth method"))?
                .into(),
        ]
    } else {
        // Per draft-ietf-oauth-client-id-metadata-document §5, omitting
        // token_endpoint_auth_method defaults to `none` (public PKCE client),
        // even if the metadata also publishes `jwks` or `jwks_uri`.
        vec![AuthMethod::None.as_str().into()]
    };
    Ok(Document {
        value,
        redirect_uris,
        methods,
        cache_seconds,
    })
}

fn cache_seconds(header: Option<&str>) -> i64 {
    header
        .and_then(|header| {
            header.split(',').find_map(|part| {
                let (key, value) = part.trim().split_once('=')?;
                key.eq_ignore_ascii_case("max-age")
                    .then(|| value.trim_matches('"').parse::<i64>().ok())
                    .flatten()
            })
        })
        .unwrap_or(300)
        .clamp(300, 86400)
}

/// Finds a client by its id, fetching its metadata document when there is no fresh copy.
///
/// `may_fetch` spends the caller's fetch budget. Without budget, a copy up to [`STALE`] past its
/// refetch time still serves; `None` means there is none. A client seen for the first time is only
/// stored when `store` says so, and otherwise comes back with id 0.
pub async fn identify(
    app: &App,
    client_id: &str,
    store: bool,
    may_fetch: impl FnOnce() -> bool,
) -> campfire_kit::Result<Option<OAuthClient>> {
    use campfire_kit::Error;
    let id = client_id.to_string();
    let cached = app
        .db
        .read(move |conn| OAuthClient::find_by_client_id(conn, &id))
        .await
        .map_err(Error::internal)?;
    let fresh = |client: &OAuthClient, extra: jiff::SignedDuration| {
        client
            .refetch_after
            .is_some_and(|at| at.since(extra) > Timestamp::from_jiff(app.clock.now()))
            && !stale_default_method(client)
    };
    if let Some(client) = &cached {
        if client.blocked_at.is_some() {
            return Err(Error::NotFound);
        }
        if client.registration == "dcr" || fresh(client, jiff::SignedDuration::ZERO) {
            return Ok(cached);
        }
    }
    metadata_url(client_id).map_err(|_| Error::NotFound)?;
    if !may_fetch() {
        return Ok(cached.filter(|client| fresh(client, STALE)));
    }
    let document = fetch(&app.subscription_network, client_id)
        .await
        .map_err(|_| Error::NotFound)?;
    if cached.is_none() && !store {
        let now = Timestamp::from_jiff(app.clock.now());
        return Ok(Some(document.into_client(client_id, now)));
    }
    let id = client_id.to_string();
    app.db
        .write(move |tx| document.into_client(&id, tx.now()).save(tx))
        .await
        .map(Some)
        .map_err(Error::internal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use std::sync::Arc;

    struct StalledResolver;
    impl net::Resolver for StalledResolver {
        fn lookup<'a>(&'a self, _host: &'a str) -> net::BoxFuture<'a, io::Result<Vec<IpAddr>>> {
            Box::pin(std::future::pending())
        }
    }
    #[tokio::test(start_paused = true)]
    async fn oauth_cimd_total_deadline_includes_stalled_dns() {
        let network = Network {
            resolver: Arc::new(StalledResolver),
            ..Network::system()
        };
        let request = fetch(&network, "https://client.example/metadata.json");
        tokio::pin!(request);
        assert!(request.as_mut().now_or_never().is_none());
        tokio::time::advance(Duration::from_millis(4999)).await;
        assert!(request.as_mut().now_or_never().is_none());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(request.now_or_never().expect("5-second deadline").is_err());
    }
    #[test]
    fn oauth_loopback_redirects_include_localhost() {
        for uri in [
            "http://localhost/callback",
            "http://localhost:6274/oauth/callback",
            "http://LocalHost:8080/callback",
            "http://127.0.0.1/callback",
            "http://127.0.0.2:56789/callback",
            "http://[::1]:12345/callback",
        ] {
            let url = redirect_url(uri).unwrap_or_else(|| panic!("{uri} accepted"));
            assert!(loopback(&url), "{uri} is loopback");
        }
        for uri in [
            "http://client.example/callback",
            "http://192.168.1.1/callback",
            "http://localhost.example/callback",
            "http://localhost/callback#fragment",
            "http://user:secret@localhost/callback",
            "ftp://localhost/callback",
        ] {
            assert!(redirect_url(uri).is_none(), "{uri} refused");
        }
        let https = redirect_url("https://localhost/callback").unwrap();
        assert!(!loopback(&https), "https isn't a loopback redirect");
    }

    #[test]
    fn oauth_loopback_redirects_match_any_port_on_the_same_host_path_and_query() {
        for (registered, requested) in [
            ("http://localhost/callback", "http://localhost:6274/callback"),
            ("http://localhost:1/callback", "http://localhost:2/callback"),
            ("http://127.0.0.1/callback", "http://127.0.0.1:54123/callback"),
            ("http://[::1]/callback", "http://[::1]:54124/callback"),
            ("http://localhost/cb?x=1", "http://localhost:9/cb?x=1"),
        ] {
            assert!(redirect_matches(registered, requested), "{requested}");
        }
        for (registered, requested) in [
            ("http://localhost/callback", "http://127.0.0.1:6274/callback"),
            ("http://127.0.0.1/callback", "http://localhost:6274/callback"),
            ("http://[::1]/callback", "http://127.0.0.1/callback"),
            ("http://localhost/callback", "http://localhost:6274/other"),
            ("http://localhost/cb?x=1", "http://localhost:9/cb?x=2"),
            ("http://localhost/callback", "http://localhost:6274/a/../callback"),
            ("http://localhost/callback", "http://localhost:6274/%63allback"),
            ("http://localhost/callback", "http://LOCALHOST:6274/callback"),
            ("http://localhost/callback", "HTTP://localhost:6274/callback"),
            ("http://localhost/callback", "http://localhost:6274\\a\\../callback"),
            ("http://localhost/callback", "http://local\thost:6274/callback"),
            ("http://localhost", "http://localhost:6274/"),
            ("http://localhost", "http://localhost:6274 "),
            ("http://localhost:6274", "http://localhost:6274 "),
            ("https://client.example/callback", "https://client.example:444/callback"),
        ] {
            assert!(!redirect_matches(registered, requested), "{requested}");
        }
    }

    fn parse_extra(extra: Value) -> anyhow::Result<Document> {
        let mut value = serde_json::json!({
            "client_id": "https://client.example/metadata.json",
            "client_name": "Client",
            "redirect_uris": ["http://localhost/callback"],
        });
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        parse_document(value, 300, "https://client.example/metadata.json")
    }

    fn document(extra: Value) -> Document {
        parse_extra(extra).unwrap()
    }

    #[test]
    fn oauth_cimd_without_auth_method_defaults_to_none_even_with_keys() {
        assert_eq!(document(serde_json::json!({})).methods, ["none"]);
        assert_eq!(
            document(serde_json::json!({
                "token_endpoint_auth_method": null,
                "token_endpoint_auth_methods_supported": null,
                "jwks_uri": null,
                "jwks": null,
            }))
            .methods,
            ["none"]
        );
        assert_eq!(
            document(serde_json::json!({"jwks_uri":"https://client.example/jwks.json"})).methods,
            ["none"]
        );
        assert_eq!(
            document(serde_json::json!({"jwks":{"keys":[]}})).methods,
            ["none"]
        );
        assert_eq!(
            document(serde_json::json!({"jwks_uri":"https://other.example/jwks.json"})).methods,
            ["none"]
        );
        assert_eq!(
            document(serde_json::json!({
                "token_endpoint_auth_method":"private_key_jwt",
                "jwks_uri":"https://client.example/jwks.json",
            }))
            .methods,
            ["private_key_jwt"]
        );
        assert_eq!(
            document(serde_json::json!({"token_endpoint_auth_method":"client_secret_basic"}))
                .methods,
            ["client_secret_basic"]
        );
        assert_eq!(
            document(serde_json::json!({"token_endpoint_auth_methods_supported":["none"],"jwks_uri":"https://client.example/jwks.json"})).methods,
            ["none"]
        );
    }

    #[test]
    fn oauth_cimd_cache_lifetime_is_clamped() {
        assert_eq!(cache_seconds(None), 300);
        assert_eq!(cache_seconds(Some("public, max-age=1")), 300);
        assert_eq!(cache_seconds(Some("max-age=600")), 600);
        assert_eq!(cache_seconds(Some("max-age=999999999")), 86400);
    }
}
