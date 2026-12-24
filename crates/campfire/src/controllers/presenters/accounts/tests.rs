//! Request-level tests for the session, account and user controllers (controllers A), through the
//! whole stack (`crate::server::boot`, the Rails route table, kit) over a private copy of the reference-built
//! `default` parity seed. Missing seeds fail in CI and skip locally with a note
//! (`python3 parity/bin/frozen-seeds restore`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use tower::ServiceExt;

use crate::config::Config;
use crate::controllers::presenters::test_support::{
    SETUP_CODE, masked_session_token, seed_clock, seed_dir,
};
use crate::server::Booted;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const HOST: &str = "campfire.test";
const PASSWORD: &str = "secret123456";
const CHROME: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

#[path = "tests/agent_broadcasts.rs"]
mod agent_broadcasts;
#[path = "tests/agent_histories.rs"]
mod agent_histories;
#[path = "tests/approval_decisions.rs"]
mod approval_decisions;
#[path = "tests/bot_access.rs"]
mod bot_access;
#[path = "tests/github_connections.rs"]
mod github_connections;
#[path = "tests/navigation_inbox.rs"]
mod navigation_inbox;
#[path = "tests/page_read_boundaries.rs"]
mod page_read_boundaries;
#[path = "tests/webhook_secrets.rs"]
mod webhook_secrets;

#[test]
fn unicode_parity_sidebar_direct_names_use_ruby_sort_order() {
    let names = ["ΟΣ", "οςa"];
    let oracle: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../vectors/unicode_casing_parity.json"
    ))
    .unwrap();
    let expected = oracle["sigma_names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        super::sidebar_direct_label_for_names(None, &names),
        expected
    );
}

struct Test {
    booted: Booted,
    labels: serde_json::Value,
    _dir: tempfile::TempDir,
}

async fn boot_seed(name: &str) -> Option<Test> {
    boot_seed_with_clock(name, seed_clock()).await
}

async fn boot_seed_with_clock(name: &str, clock: campfire_kit::SharedClock) -> Option<Test> {
    boot_seed_with_network(name, clock, crate::net::Network::system()).await
}

async fn boot_seed_with_network(
    name: &str,
    clock: campfire_kit::SharedClock,
    network: crate::net::Network,
) -> Option<Test> {
    let seed = seed_dir(name)?;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("db")).unwrap();
    std::fs::copy(
        seed.join("db/production.sqlite3"),
        dir.path().join("db/production.sqlite3"),
    )
    .unwrap();
    if seed.join("storage").exists() {
        copy_dir(&seed.join("storage"), &dir.path().join("files"));
    }
    let labels = std::fs::read_to_string(seed.join("labels.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let root = dir.path().to_string_lossy().into_owned();
    let secret = parity_env("SECRET_KEY_BASE").unwrap();
    let config = Config::from_lookup(|key| match key {
        "SECRET_KEY_BASE" => Some(secret.clone()),
        "DISABLE_SSL" => Some("true".into()),
        "APP_VERSION" | "GIT_REVISION" => Some("parity".into()),
        "CAMPFIRE_STORAGE_PATH" => Some(root.clone()),
        "SMARTFIRE_SETUP_CODE" => Some(SETUP_CODE.into()),
        _ => None,
    })
    .unwrap();
    // The classic pages, until they're deleted.
    Some(Test {
        booted: crate::server::boot_with_network(config, clock, network)
            .await
            .unwrap(),
        labels,
        _dir: dir,
    })
}

fn parity_env(name: &str) -> Option<String> {
    let env = std::fs::read_to_string(Path::new(ROOT).join("parity/.env.reference")).ok()?;
    env.lines()
        .find_map(|line| line.strip_prefix(&format!("{name}=")).map(str::to_string))
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target: PathBuf = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

impl Test {
    fn label(&self, key: &str) -> String {
        match &self.labels[key] {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }

    /// A browser: a cookie jar and a remote IP of its own (the sign-in rate limit is per IP).
    fn browser(&self, ip: &str) -> Browser<'_> {
        Browser {
            test: self,
            cookies: BTreeMap::new(),
            ip: ip.to_string(),
        }
    }
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn location(&self) -> &str {
        self.header("location").unwrap_or("")
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn set_cookies(&self) -> Vec<String> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect()
    }
}

struct Browser<'a> {
    test: &'a Test,
    cookies: BTreeMap<String, String>,
    ip: String,
}

impl Browser<'_> {
    async fn request(
        &mut self,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<(&str, String)>,
    ) -> Reply {
        // A page gives the session its authenticity token: the SPA's shell, or, signed out, its
        // sign-in page.
        for page in ["/app/", "/app/session/new"] {
            if method == Method::GET
                || self
                    .cookies
                    .get(campfire_kit::session::SESSION_KEY)
                    .and_then(|raw| masked_session_token(&self.test.booted.app.secrets, raw))
                    .is_some()
            {
                break;
            }
            Box::pin(self.get(page)).await;
        }
        let mut request = Request::builder()
            .method(method.clone())
            .uri(path)
            .header(header::HOST, HOST)
            .header("x-forwarded-for", &self.ip);
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
        {
            request = request.header(header::USER_AGENT, CHROME);
        }
        // What the page itself sends with the writes it makes (forms, fetches): the session's
        // authenticity token, once a page has given the session one.
        if method != Method::GET {
            let session = self.cookies.get(campfire_kit::session::SESSION_KEY);
            if let Some(token) =
                session.and_then(|raw| masked_session_token(&self.test.booted.app.secrets, raw))
            {
                request = request.header(campfire_kit::csrf::HEADER, token);
            }
        }
        if !self.cookies.is_empty() {
            let cookie = self
                .cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ");
            request = request.header(header::COOKIE, cookie);
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = match body {
            Some((content_type, body)) => request
                .header(header::CONTENT_TYPE, content_type)
                .body(Body::from(body))
                .unwrap(),
            None => request.body(Body::empty()).unwrap(),
        };
        let response = self
            .test
            .booted
            .router
            .clone()
            .oneshot(request)
            .await
            .unwrap();
        let reply = Reply {
            status: response.status(),
            headers: response.headers().clone(),
            body: axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        };
        for cookie in reply.set_cookies() {
            let pair = cookie.split(';').next().unwrap();
            let (name, value) = pair.split_once('=').unwrap();
            let deleted = cookie_tombstone(&cookie);
            if deleted || value.is_empty() {
                self.cookies.remove(name);
            } else {
                self.cookies.insert(name.to_string(), value.to_string());
            }
        }
        reply
    }

    async fn get(&mut self, path: &str) -> Reply {
        self.request(Method::GET, path, &[], None).await
    }

    async fn form(&mut self, method: &str, path: &str, fields: &[(&str, &str)]) -> Reply {
        let mut pairs = Vec::new();
        if method != "post" {
            pairs.push(("_method".into(), method.into()));
        }
        pairs.extend(fields.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let body = pairs
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        self.request(
            Method::POST,
            path,
            &[],
            Some(("application/x-www-form-urlencoded", body)),
        )
        .await
    }

    async fn grant_sudo_access(&mut self) {
        self.set_sudo_verified_at(self.test.booted.app.clock.now().as_second())
            .await;
    }

    // Preserve the browser's CSRF state and the signed session.
    async fn set_sudo_verified_at(&mut self, epoch: i64) {
        use campfire_kit::Crypto;
        let key = campfire_kit::session::SESSION_KEY;
        let crypto = campfire_kit::RailsCrypto::new(self.test.booted.app.secrets.clone());
        let raw = percent_encoding::percent_decode_str(self.cookies.get(key).unwrap())
            .decode_utf8()
            .unwrap();
        let now = self.test.booted.app.clock.now();
        let mut data = crypto.decrypt_cookie(key, &raw, now).unwrap();
        data["sudo_verified_at"] = epoch.into();
        if let Some(raw_token) = self.cookies.get("session_token") {
            let decoded = percent_encoding::percent_decode_str(raw_token)
                .decode_utf8()
                .unwrap();
            if let Some(token) = crypto.verify_signed_cookie("session_token", &decoded, now)
                && let Some(db_session) = self
                    .test
                    .booted
                    .app
                    .db
                    .read(move |conn| campfire_db::Session::find_by_token(conn, &token))
                    .await
                    .unwrap()
            {
                data["sudo_verified_session_id"] = db_session.id.into();
            }
        }
        let cookie = crypto.encrypt_cookie(key, &data, None);
        self.cookies
            .insert(key.into(), campfire_kit::cookies::escape(&cookie));
    }

    /// A JSON call as the SPA makes it.
    async fn json(&mut self, path: &str, body: serde_json::Value) -> Reply {
        self.request(
            Method::POST,
            path,
            &[("accept", "application/json")],
            Some(("application/json", body.to_string())),
        )
        .await
    }

    async fn sign_in(&mut self, email: &str) {
        let page = self.get("/app/session/new").await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text());
        let reply = self
            .json(
                "/api/v1/session",
                serde_json::json!({"emailAddress": email, "password": PASSWORD}),
            )
            .await;
        assert_eq!(
            reply.status,
            StatusCode::OK,
            "sign in as {email}: {}",
            reply.text()
        );
        if reply.text().contains("\"secondFactorRequired\"") {
            let completed = self.complete_challenge(email).await;
            assert_eq!(completed.status, StatusCode::OK, "{}", completed.text());
        }
    }
    async fn complete_challenge(&mut self, email: &str) -> Reply {
        let email = email.to_owned();
        let secrets = self.test.booted.app.secrets.clone();
        let now = self.test.booted.app.clock.now().as_second();
        let code = self
            .test
            .booted
            .app
            .db
            .read(move |conn| {
                let user = campfire_db::User::find_active_by_email_address(conn, &email)?
                    .expect("active member");
                let credential = campfire_db::TwoFactorCredential::for_user(conn, user.id)?
                    .expect("enrolled member");
                Ok(rails_compat::totp::at(
                    &credential
                        .secret(&rails_compat::ar_encryption::ArEncryption::new(&secrets))?,
                    now,
                )
                .unwrap())
            })
            .await
            .unwrap();
        self.json(
            "/api/v1/two_factor/challenge",
            serde_json::json!({"code": code, "rememberDevice": false}),
        )
        .await
    }

    /// Uses a sign-in transfer link as the SPA's transfer page does.
    async fn transfer(&mut self, id: &str) -> Reply {
        self.request(
            Method::PUT,
            &format!("/api/v1/session/transfers/{id}"),
            &[("accept", "application/json")],
            Some(("application/json", "{}".into())),
        )
        .await
    }
}

#[test]
fn browser_keeps_valid_signed_cookies_with_epoch_digits_in_the_signature() {
    use campfire_kit::Crypto;
    let secrets = std::sync::Arc::new(rails_compat::Secrets::new(
        &parity_env("SECRET_KEY_BASE").unwrap(),
    ));
    let crypto = campfire_kit::RailsCrypto::new(secrets);
    let (token, signed) = (0..20_000)
        .find_map(|i| {
            let token = format!("fixture-browser-session-{i}");
            let signed = crypto.sign_cookie("session_token", &token, None);
            signed.contains("1970").then_some((token, signed))
        })
        .expect("deterministic signed-cookie fixture contains epoch digits");
    assert_eq!(
        crypto.verify_signed_cookie("session_token", &signed, seed_clock().now()),
        Some(token)
    );
    let header = format!("session_token={signed}; Path=/; HttpOnly; SameSite=Lax");
    assert!(
        !cookie_tombstone(&header),
        "valid signature digits are not an expiry attribute"
    );
    assert!(!cookie_tombstone(
        "session_token=fixture; Path=/1970; Expires=Mon, 02 Mar 2046 16:00:00 GMT"
    ));
    assert!(cookie_tombstone("session_token=fixture; Max-Age=0; Path=/"));
    assert!(cookie_tombstone(
        "session_token=fixture; max-age=-1; Path=/"
    ));
    assert!(cookie_tombstone(
        "session_token=fixture; expires=Thu, 01 Jan 1970 00:00:00 GMT; Path=/"
    ));
}

fn encode(value: &str) -> String {
    campfire_presentation::helpers::url::cgi_escape(value)
}

/// A JSON reply's body.
fn json(reply: &Reply) -> serde_json::Value {
    serde_json::from_slice(&reply.body).unwrap_or_else(|error| panic!("{error}: {}", reply.text()))
}

fn assert_redirect(reply: &Reply, location: &str) {
    assert_eq!(
        (reply.status, reply.location()),
        (StatusCode::FOUND, location),
        "{}",
        reply.text()
    );
}

// --- Sessions ------------------------------------------------------------------------------------

#[tokio::test]
async fn signs_in_with_a_password_and_out_again() {
    let Some(test) = boot_seed("default").await else {
        return;
    };
    let mut browser = test.browser("198.51.100.1");

    // Unauthenticated requests remember where they were going.
    assert_redirect(
        &browser.get("/account/edit").await,
        "http://campfire.test/app/session/new",
    );

    // The retained page goes to the SPA's, which signs in through `POST /api/v1/session`.
    assert_redirect(
        &browser.get("/session/new").await,
        "http://campfire.test/app/session/new",
    );
    assert_eq!(browser.get("/app/session/new").await.status, StatusCode::OK);
    let signed_in = browser
        .json(
            "/api/v1/session",
            serde_json::json!({"emailAddress": test.label("emails.david"), "password": PASSWORD}),
        )
        .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.text());
    assert_eq!(json(&signed_in)["kind"], "secondFactorRequired");
    assert!(
        !signed_in
            .set_cookies()
            .iter()
            .any(|c| c.starts_with("session_token="))
    );
    let signed_in = browser
        .complete_challenge(&test.label("emails.david"))
        .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.text());
    assert_eq!(
        json(&signed_in),
        serde_json::json!({"kind": "signedIn", "location": "http://campfire.test/app/admin"})
    );
    let session_cookie = signed_in
        .set_cookies()
        .into_iter()
        .find(|c| c.starts_with("session_token="))
        .expect("session cookie");
    assert!(
        session_cookie.contains("httponly")
            && session_cookie.contains("samesite=lax")
            && session_cookie.contains("expires="),
        "{session_cookie}"
    );

    // Signed in: sign-in and join pages send you home.
    assert_redirect(
        &browser
            .get(&format!("/join/{}", test.label("join_codes.signal")))
            .await,
        "http://campfire.test/",
    );
    let root = browser.get("/").await;
    assert_eq!(root.status, StatusCode::FOUND);
    assert_eq!(root.location(), "http://campfire.test/app/");

    // Sign out from the profile page's form.
    assert_eq!(
        browser.get("/users/me/profile").await.status,
        StatusCode::FOUND
    );
    let signed_out = browser.form("delete", "/session", &[]).await;
    assert_redirect(&signed_out, "http://campfire.test/");
    assert!(
        signed_out
            .set_cookies()
            .iter()
            .any(|c| c.starts_with("session_token=;")),
        "{:?}",
        signed_out.set_cookies()
    );
    assert_redirect(
        &browser.get("/users/me/profile").await,
        "http://campfire.test/app/session/new",
    );
}

#[tokio::test]
async fn rejects_bad_passwords_and_rate_limits_sign_ins() {
    let Some(test) = boot_seed("default").await else {
        return;
    };
    let mut browser = test.browser("198.51.100.2");
    assert_redirect(
        &browser.get("/session/new").await,
        "http://campfire.test/app/session/new",
    );
    // The retained form signs nobody in and isn't counted.
    let retained = browser
        .form(
            "post",
            "/session",
            &[
                ("email_address", "david@37signals.com"),
                ("password", "wrong"),
            ],
        )
        .await;
    assert_eq!(
        (retained.status, retained.location()),
        (
            StatusCode::SEE_OTHER,
            "http://campfire.test/app/session/new"
        )
    );
    for attempt in 1..=11 {
        let reply = browser
            .json(
                "/api/v1/session",
                serde_json::json!({"emailAddress": "david@37signals.com", "password": "wrong"}),
            )
            .await;
        let expected = if attempt <= 10 {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::TOO_MANY_REQUESTS
        };
        assert_eq!(reply.status, expected, "attempt {attempt}");
        assert_eq!(
            json(&reply),
            serde_json::json!({"kind": "error", "fieldErrors": {"base": ["Too many requests or unauthorized."]}})
        );
    }
    // Deactivated users can't sign in.
    let mut other = test.browser("198.51.100.3");
    let reply = other
        .json(
            "/api/v1/session",
            serde_json::json!({"emailAddress": test.label("emails.rita"), "password": PASSWORD}),
        )
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_rails_issued_session_cookie_continues_on_rust() {
    let Some(test) = boot_seed("default").await else {
        return;
    };
    let vectors: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vectors/campfire_sessions.json"
    )))
    .unwrap();
    let cookie = vectors["sessions"][0]["cookie_header"].as_str().unwrap();
    let mut browser = test.browser("198.51.100.4");
    for pair in cookie.split("; ") {
        let (name, value) = pair.split_once('=').unwrap();
        browser.cookies.insert(name.into(), value.into());
    }
    let profile = browser.get("/users/me/profile").await;
    assert_eq!(profile.status, StatusCode::FOUND);
    assert_eq!(profile.location(), "http://campfire.test/app/settings");
}

#[tokio::test]
async fn direct_upload_metadata_is_not_limited_by_the_buffered_body_cap() {
    let Some(test) = boot_seed("default").await else {
        return;
    };
    let mut browser = test.browser("198.51.100.10");
    browser.sign_in("david@37signals.com").await;
    let create = |byte_size: usize| {
        format!(
            r#"{{"blob":{{"filename":"a.bin","byte_size":{byte_size},"checksum":"1B2M2Y8AsgTpgAmY7PhCfg==","content_type":"application/octet-stream"}}}}"#
        )
    };
    let small = browser
        .request(
            Method::POST,
            "/rails/active_storage/direct_uploads",
            &[],
            Some(("application/json", create(5))),
        )
        .await;
    assert_eq!(small.status, StatusCode::OK, "{}", small.text());
    assert!(
        small.text().contains("/rails/active_storage/disk/"),
        "{}",
        small.text()
    );
    let large = browser
        .request(
            Method::POST,
            "/rails/active_storage/direct_uploads",
            &[],
            Some((
                "application/json",
                create(campfire_kit::body::MAX_BUFFERED_BODY + 1),
            )),
        )
        .await;
    assert_eq!(large.status, StatusCode::OK, "{}", large.text());
}

#[tokio::test]
async fn transfers_sign_in_on_another_device() {
    let Some(test) = boot_seed("default").await else {
        return;
    };
    let mut admin = test.browser("198.51.100.5");
    admin.sign_in(&test.label("emails.david")).await;
    let kevin_id = test.label("users.kevin");
    let confirmed = admin
        .json(
            "/api/v1/sudo",
            serde_json::json!({"kind": "password", "password": PASSWORD}),
        )
        .await;
    assert_eq!(confirmed.status, StatusCode::OK, "{}", confirmed.text());
    let link = admin
        .json(
            &format!("/api/v1/people/{kevin_id}/sign_in_link"),
            serde_json::json!({}),
        )
        .await;
    assert_eq!(link.status, StatusCode::OK, "{}", link.text());
    let link = json(&link);
    let transfer_url = link["transferUrl"]
        .as_str()
        .expect("administrator's transfer link");
    let transfer_id = transfer_url.rsplit('/').next().unwrap().to_owned();

    let mut phone = test.browser("198.51.100.6");
    let path = format!("/session/transfers/{transfer_id}");
    let spa_page = format!("http://campfire.test/app/session/transfers/{transfer_id}");
    assert_redirect(&phone.get(&path).await, &spa_page);
    // The retained form goes to the SPA's page without using the link.
    let retained = phone.form("put", &path, &[]).await;
    assert_eq!(
        (retained.status, retained.location()),
        (StatusCode::SEE_OTHER, spa_page.as_str())
    );
    let transferred = phone.transfer(&transfer_id).await;
    assert_eq!(transferred.status, StatusCode::OK, "{}", transferred.text());
    assert_eq!(json(&transferred)["kind"], "secondFactorRequired");
    let completed = phone.complete_challenge(&test.label("emails.kevin")).await;
    assert_eq!(
        json(&completed),
        serde_json::json!({"kind": "signedIn", "location": "http://campfire.test/app/"})
    );
    assert_redirect(
        &phone.get("/users/me/profile").await,
        "http://campfire.test/app/settings",
    );

    let mut stranger = test.browser("198.51.100.7");
    assert_redirect(
        &stranger.get("/session/transfers/bogus").await,
        "http://campfire.test/app/session/transfers/bogus",
    );
    assert_eq!(
        stranger.transfer("bogus").await.status,
        StatusCode::BAD_REQUEST
    );
}

// --- Joining and first run -------------------------------------------------------------------------

#[tokio::test]
async fn joins_with_the_join_code() {
    let Some(test) = boot_seed("default").await else {
        return;
    };
    let mut browser = test.browser("198.51.100.8");
    // The retained URL goes to the SPA's join page, which checks the code.
    assert_redirect(
        &browser.get("/join/nope").await,
        "http://campfire.test/app/join/nope",
    );
    assert_eq!(
        browser
            .request(
                Method::GET,
                "/api/v1/join/nope",
                &[("accept", "application/json")],
                None
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let code = test.label("join_codes.signal");
    let path = format!("/join/{code}");
    assert_redirect(
        &browser.get(&path).await,
        &format!("http://campfire.test/app/join/{code}"),
    );
    let api = format!("/api/v1/join/{code}");
    let page = browser
        .request(Method::GET, &api, &[("accept", "application/json")], None)
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    assert_eq!(json(&page)["kind"], "join");
    // The retained form makes no account.
    let fields = [
        ("user[name]", "New Person"),
        ("user[email_address]", "new@example.com"),
        ("user[password]", PASSWORD),
    ];
    let retained = browser.form("post", &path, &fields).await;
    assert_eq!(
        (retained.status, retained.location()),
        (
            StatusCode::SEE_OTHER,
            format!("http://campfire.test/app/join/{code}").as_str()
        )
    );
    let joined = browser
        .json(
            &api,
            serde_json::json!({"name": "New Person", "emailAddress": "new@example.com", "password": PASSWORD}),
        )
        .await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.text());
    assert_eq!(
        json(&joined),
        serde_json::json!({"kind": "signedIn", "location": "http://campfire.test/"})
    );
    assert_redirect(
        &browser.get("/users/me/profile").await,
        "http://campfire.test/app/two_factor/setup?required=true",
    );
    assert_redirect(
        &browser.get("/two_factor_setup").await,
        "http://campfire.test/app/two_factor/setup",
    );

    // A taken email address goes to sign in instead.
    let mut other = test.browser("198.51.100.9");
    let taken = other
        .json(
            &api,
            serde_json::json!({"name": "Imposter", "emailAddress": "new@example.com", "password": PASSWORD}),
        )
        .await;
    assert_eq!(
        json(&taken)["location"],
        "http://campfire.test/app/session/new?email_address=new%40example.com"
    );
}

#[tokio::test]
async fn first_run_sets_up_the_account() {
    let Some(test) = boot_seed("first_run").await else {
        return;
    };
    let mut browser = test.browser("198.51.100.10");
    assert_redirect(
        &browser.get("/session/new").await,
        "http://campfire.test/app/first_run",
    );
    assert_redirect(
        &browser.get("/first_run").await,
        "http://campfire.test/app/first_run",
    );
    let page = browser
        .request(
            Method::GET,
            "/api/v1/first_run",
            &[("accept", "application/json")],
            None,
        )
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    assert_eq!(json(&page)["kind"], "pending");
    // The retained form sets nothing up.
    let fields = [
        ("user[name]", "Owner"),
        ("user[email_address]", "owner@example.com"),
        ("user[password]", PASSWORD),
    ];
    let retained = browser.form("post", "/first_run", &fields).await;
    assert_eq!(
        (retained.status, retained.location()),
        (StatusCode::SEE_OTHER, "http://campfire.test/app/first_run")
    );
    let set_up = browser
        .json(
            "/api/v1/first_run",
            serde_json::json!({"name": "Owner", "emailAddress": "owner@example.com", "password": PASSWORD, "setupCode": SETUP_CODE}),
        )
        .await;
    assert_eq!(set_up.status, StatusCode::OK, "{}", set_up.text());
    assert_eq!(json(&set_up)["kind"], "signedIn");
    assert_redirect(&browser.get("/first_run").await, "http://campfire.test/");
    assert_redirect(
        &browser.get("/").await,
        "http://campfire.test/app/two_factor/setup?required=true",
    );
    assert_redirect(
        &browser.get("/two_factor_setup").await,
        "http://campfire.test/app/two_factor/setup",
    );
}

// --- Account ---------------------------------------------------------------------------------------

#[tokio::test]
async fn serves_the_account_logo_and_avatars() {
    let Some(test) = boot_seed("default").await else {
        return;
    };
    let mut browser = test.browser("198.51.100.14");
    let logo = browser.get("/account/logo?size=small").await;
    assert_eq!(logo.status, StatusCode::OK);
    assert_eq!(logo.header("content-type"), Some("image/png"));
    assert_eq!(
        logo.header("cache-control"),
        Some("max-age=300, public, stale-while-revalidate=604800")
    );
    let etag = logo.header("etag").unwrap().to_string();
    let again = browser
        .request(
            Method::GET,
            "/account/logo?size=small",
            &[("if-none-match", &etag)],
            None,
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);

    // Avatars need a session.
    let david_token = test.label("avatar_tokens.david");
    assert_eq!(
        browser
            .get(&format!("/users/{david_token}/avatar"))
            .await
            .status,
        StatusCode::FOUND
    );
    browser.sign_in(&test.label("emails.kevin")).await;
    let avatar = browser.get(&format!("/users/{david_token}/avatar")).await;
    assert_eq!(avatar.status, StatusCode::OK);
    assert_eq!(
        avatar.header("content-type"),
        Some("image/svg+xml; charset=utf-8")
    );
    assert!(
        avatar.text().contains("\n      D\n    </text>"),
        "{}",
        avatar.text()
    );
    assert_eq!(
        avatar.header("cache-control"),
        Some("max-age=1800, private, stale-while-revalidate=604800")
    );
    let jason = browser
        .get(&format!(
            "/users/{}/avatar",
            test.label("avatar_tokens.jason")
        ))
        .await;
    assert_eq!(
        (jason.status, jason.header("content-type")),
        (StatusCode::OK, Some("image/webp"))
    );
    let bad = browser.get("/users/bogus/avatar").await;
    assert_eq!((bad.status, bad.body.len()), (StatusCode::NOT_FOUND, 0));
}

// --- Users -----------------------------------------------------------------------------------------

#[tokio::test]
async fn qr_codes_and_the_pwa() {
    let Some(test) = boot_seed("default").await else {
        return;
    };
    let mut browser = test.browser("198.51.100.18");
    let qr = browser.get("/qr_code/aHR0cDovL2NhbXBmaXJlLnRlc3Q").await;
    assert_eq!(
        (qr.status, qr.header("content-type")),
        (StatusCode::OK, Some("image/svg+xml; charset=utf-8"))
    );
    assert_eq!(qr.header("cache-control"), Some("max-age=31556952, public"));
    assert!(
        qr.text()
            .starts_with("<?xml version=\"1.0\" standalone=\"yes\"?><svg")
    );

    let manifest = browser.get("/webmanifest.json").await;
    assert_eq!(
        (manifest.status, manifest.header("content-type")),
        (StatusCode::OK, Some("application/json; charset=utf-8"))
    );
    let worker = browser.get("/service-worker.js").await;
    assert_eq!(
        (worker.status, worker.header("content-type")),
        (StatusCode::OK, Some("text/javascript; charset=utf-8"))
    );
}

#[tokio::test]
async fn agent_directory_rejects_credentials_bots_and_unsigned_visitors() {
    let Some(test) = boot_seed("default").await else {
        return;
    };
    let mut browser = test.browser("198.51.100.94");
    assert_redirect(
        &browser.get("/agents").await,
        "http://campfire.test/app/session/new",
    );
    let secret = test
        .booted
        .app
        .db
        .write(|tx| {
            let id = tx
                .conn()
                .query_row("SELECT id FROM agents LIMIT 1", [], |r| r.get(0))?;
            Ok(
                campfire_db::models::agent_credential::AgentCredential::create_with_secret(
                    tx,
                    id,
                    "directory-denial",
                    127326141,
                    None,
                )?
                .1,
            )
        })
        .await
        .unwrap();
    let authorization = format!("{} {}", "Bearer", secret);
    let response = browser
        .request(
            Method::GET,
            "/agents",
            &[("authorization", &authorization)],
            None,
        )
        .await;
    assert_eq!(
        response.status,
        StatusCode::FORBIDDEN,
        "directory credentials must be forbidden"
    );
    let path = format!("/agents?bot_key={}", encode(&test.label("bot_keys.bender")));
    assert_eq!(browser.get(&path).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn agent_directory_bot_session_is_forbidden() {
    let Some(app) = crate::controllers::presenters::test_support::TestApp::boot().await else {
        return;
    };
    let mut bot = app
        .sign_in(crate::controllers::presenters::test_support::BENDER)
        .await;
    assert_eq!(
        bot.get("/agents").await.status,
        StatusCode::FORBIDDEN,
        "directory bot sessions must be forbidden"
    );
}

// Set-Cookie values are opaque; only attributes determine deletion.
fn cookie_tombstone(cookie: &str) -> bool {
    cookie.split(';').skip(1).any(|attribute| {
        let Some((name, value)) = attribute.trim().split_once('=') else {
            return false;
        };
        (name.eq_ignore_ascii_case("max-age")
            && value
                .trim()
                .parse::<i64>()
                .is_ok_and(|seconds| seconds <= 0))
            || (name.eq_ignore_ascii_case("expires")
                && value
                    .trim()
                    .eq_ignore_ascii_case("Thu, 01 Jan 1970 00:00:00 GMT"))
    })
}

#[tokio::test]
async fn browser_cookie_value_1970_is_not_an_expiry_attribute() {
    let mut test = boot_seed("default").await.expect("pinned seed required");
    test.booted.router = axum::Router::new().route("/cookie-probe", axum::routing::get(|| async {
        ([(header::SET_COOKIE, "session_token=signed1970value; path=/; expires=Tue, 02 Mar 2027 16:00:00 GMT; httponly")], StatusCode::NO_CONTENT)
    }));
    let mut browser = test.browser("198.51.100.14");
    browser.get("/cookie-probe").await;
    assert_eq!(
        browser.cookies.get("session_token").map(String::as_str),
        Some("signed1970value")
    );
}

#[test]
fn browser_cookie_deletion_requires_real_attribute() {
    assert!(!cookie_tombstone(
        "session_token=opaque1970value; expires=Tue, 02 Mar 2027 16:00:00 GMT"
    ));
    assert!(!cookie_tombstone("session_token=signed; max-age=01"));
    assert!(cookie_tombstone("session_token=signed; Max-Age=0"));
    assert!(cookie_tombstone(
        "session_token=; expires=Thu, 01 Jan 1970 00:00:00 GMT"
    ));
}
