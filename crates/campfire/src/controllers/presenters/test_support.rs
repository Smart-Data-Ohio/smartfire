//! Request-level test support for these controllers: the whole app booted over a private copy of
//! the reference-built `default` parity seed, signed in with a Rails-issued session cookie
//! (`vectors/campfire_sessions.json`), with a tiny cookie jar and CSRF token handling.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use tower::ServiceExt;

use crate::config::Config;
use crate::server::{Booted, boot_with_services};

/// The pinned Rails `test/support/test_session_controller.rb` GET bridge. Only tests
/// mount it; credential verification, the verified session and cookies use real producers.
pub fn test_session_router(app: &crate::app::App) -> axum::Router {
    let kit = campfire_kit::Kit::new(
        campfire_kit::KitConfig::production(app.config.disable_ssl),
        std::sync::Arc::new(campfire_kit::RailsCrypto::new(app.secrets.clone())),
        app.clock.clone(),
        app.clone(),
    );
    axum::Router::new()
        .route(
            "/test_session",
            axum::routing::get(campfire_kit::action(create_test_session)),
        )
        .with_state(kit.clone())
        .layer(axum::middleware::from_fn_with_state(
            kit,
            campfire_kit::adapter::rails_middleware,
        ))
}

async fn create_test_session(c: &mut campfire_kit::Ctx) -> campfire_kit::Result {
    crate::concerns::before_actions(
        c,
        crate::concerns::Before::default().allow_unauthenticated_access(),
    )
    .await?;
    let email = c.param_str("email_address").unwrap_or_default().to_owned();
    let password = c.param_str("password").unwrap_or_default().to_owned();
    if let Some((user, _)) = crate::concerns::authenticate_by(c, email, password).await? {
        crate::concerns::start_new_verified_session_for(c, user).await?;
        // The fixture bridge supplies an existing session for tests of settings and step-up.
        crate::concerns::session_keys::clear_confirmations(c.session());
        let location = crate::concerns::post_authenticating_url(c).await?;
        c.redirect_to(&location)
    } else {
        Ok(c.render_as(StatusCode::UNAUTHORIZED, "text/plain", "Unauthorized"))
    }
}

/// `SessionTestHelper#sign_in`: GET with the fixture password and require the issued cookie.
pub async fn sign_in_for_tests(app: &crate::app::App, user_id: i64) -> String {
    let email = app
        .db
        .read(move |conn| Ok(campfire_db::User::find(conn, user_id)?.email_address))
        .await
        .unwrap()
        .unwrap();
    let path = format!(
        "/test_session?email_address={}&password=secret123456",
        encode(&email)
    );
    let response = test_session_router(app)
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri(path)
                .header(header::HOST, "example.org")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cookies = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap().split(';').next().unwrap())
        .collect::<Vec<_>>();
    assert!(cookies.iter().any(|cookie| {
        cookie
            .strip_prefix("session_token=")
            .is_some_and(|value| !value.is_empty())
    }));
    cookies.join("; ")
}

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// Failure artifacts are output, never fixture inputs. Create their parent and a private
/// directory even when neither TMPDIR nor any previous target directory exists.
pub fn rails_mismatch(actual: &str, expected: &str, label: &str) -> ! {
    let byte = actual
        .bytes()
        .zip(expected.bytes())
        .position(|(a, b)| a != b)
        .unwrap_or(actual.len().min(expected.len()));
    let parent = std::env::temp_dir().join("ws8bm-diffs");
    let directory = std::fs::create_dir_all(&parent).ok().and_then(|_| {
        tempfile::Builder::new()
            .prefix("difference-")
            .tempdir_in(&parent)
            .ok()
    });
    if let Some(directory) = directory {
        let path = directory.keep();
        let _ = std::fs::write(path.join("actual.txt"), actual);
        let _ = std::fs::write(path.join("expected.txt"), expected);
        panic!(
            "{label}: byte {byte}; actual {} bytes, Rails {} bytes; {}",
            actual.len(),
            expected.len(),
            path.display()
        );
    }
    panic!(
        "{label}: byte {byte}; actual {} bytes, Rails {} bytes",
        actual.len(),
        expected.len()
    );
}

/// Columns the Rust era added after the Rails app was frozen, as (table, column). Rails-recorded
/// row oracles never have them, so the tests comparing whole rows with those oracles leave them
/// out of the Rust side.
pub const RUST_ONLY_COLUMNS: &[(&str, &str)] = &[
    ("messages", "group_mentions_enabled"),
    ("messages", "sticker_id"),
    ("messages", "sticker_name"),
    ("channel_threads", "visibility"),
    ("rooms", "client_room_id"),
    ("rooms", "topic"),
    ("rooms", "announcement"),
    ("rooms", "voice_bitrate"),
    ("rooms", "voice_user_limit"),
    ("rooms", "workspace_category_id"),
    ("rooms", "workspace_position"),
    ("rooms", "posting_mode"),
    ("memberships", "closed_at"),
    ("thread_memberships", "last_read_message_id"),
    ("users", "appearance_preferences"),
    ("users", "pronouns"),
    ("users", "nickname"),
    ("users", "agent_ping_trust_mode"),
    ("agents", "chosen_capabilities"),
    ("agents", "wake_policy"),
    ("agents", "paused_at"),
    ("agents", "paused_by_id"),
    ("agents", "listen_to_everyone"),
    ("agents", "last_poll_at"),
    ("agents", "presence_listens_json"),
    ("agents", "presence_cursor"),
    ("agents", "presence_cursor_since"),
    ("agents", "presence_waiting"),
    ("agents", "presence_waiting_since"),
    ("agents", "runtime_json"),
    ("google_accounts", "google_subject"),
];

/// Whether `table.column` is in [`RUST_ONLY_COLUMNS`].
pub fn rust_only_column(table: &str, column: &str) -> bool {
    RUST_ONLY_COLUMNS.contains(&(table, column))
}

/// Whether `table.column` is one of the API's per-attempt creation keys among
/// [`RUST_ONLY_COLUMNS`], which classic paths and Slack imports never set.
pub fn api_creation_key_column(table: &str, column: &str) -> bool {
    matches!((table, column), ("rooms", "client_room_id"))
}

pub const DAVID: i64 = 127326141;
pub const JASON: i64 = 149087659;
pub const KEVIN: i64 = 712064548;
pub const BENDER: i64 = 394959859;
/// Bender's key as our Rails accepts it: the seed keeps the fixture's `bot_token_digest`
/// (`User.digest_bot_token("BenderToken1")`); the plaintext `bot_token` column is legacy and
/// no longer authenticates (`User::Bot.authenticate_bot`).
pub const BENDER_KEY: &str = "394959859-BenderToken1";
/// Rooms::Closed "All Talk" (David, Jason, Bender): 131 messages.
pub const ALL_TALK: i64 = 486777696;
/// Rooms::Open "HQ" (David can't see messages; no messages).
pub const HQ: i64 = 201306877;
/// Rooms::Closed "Quiet Corner", created by Kevin, David a member.
pub const QUIET_CORNER: i64 = 699448326;
/// A Rooms::Direct between David and Jason.
pub const DIRECT_DAVID_JASON: i64 = 186869642;
/// Kevin and Bender's direct room: David isn't in it.
pub const DIRECT_KEVIN_BENDER: i64 = 340026324;

/// `NOW` in the parity seeds (`parity/seeds/README.md`): the reference serves a seed with its
/// clock started there (`reference up --time 2026-03-02T16:00:00Z`).
pub const SEED_NOW: &str = "2026-03-02T16:00:00Z";

/// The setup code a test app's first run takes.
pub const SETUP_CODE: &str = "test-setup-code";

/// The clock a seeded app runs on: [`SEED_NOW`] when the app boots, then ticking, as the
/// reference's libfaketime clock does. (On the real clock, the seed's administrator sessions,
/// last active that afternoon, are long past `ADMIN_SESSION_IDLE_TIMEOUT_DAYS`.)
pub fn seed_clock() -> campfire_kit::SharedClock {
    #[derive(Debug)]
    struct SeedClock {
        start: jiff::Timestamp,
        booted: std::time::Instant,
    }
    impl campfire_kit::Clock for SeedClock {
        fn now(&self) -> jiff::Timestamp {
            let elapsed = jiff::SignedDuration::try_from(self.booted.elapsed()).unwrap();
            self.start.checked_add(elapsed).unwrap()
        }
    }
    std::sync::Arc::new(SeedClock {
        start: SEED_NOW.parse().unwrap(),
        booted: std::time::Instant::now(),
    })
}

pub fn seed_dir(name: &str) -> Option<PathBuf> {
    find_seed(Path::new(ROOT), name, std::env::var_os("CI").is_some())
}

fn find_seed(root: &Path, name: &str, ci: bool) -> Option<PathBuf> {
    let dir = root.join("parity/.seed").join(name);
    if dir.join("db/production.sqlite3").is_file() {
        return Some(dir);
    }
    assert!(
        !ci,
        "CI requires parity/.seed/{name}; run python3 parity/bin/frozen-seeds restore before the tests"
    );
    eprintln!(
        "skipping locally: parity/.seed/{name} isn't restored (python3 parity/bin/frozen-seeds restore)"
    );
    None
}

#[test]
#[should_panic(expected = "CI requires parity/.seed/default")]
fn missing_seed_fails_in_ci() {
    let root = tempfile::tempdir().unwrap();
    find_seed(root.path(), "default", true);
}

#[test]
fn missing_seed_may_skip_locally() {
    let root = tempfile::tempdir().unwrap();
    assert!(find_seed(root.path(), "default", false).is_none());
}

#[test]
fn built_seed_is_found_in_ci() {
    let root = tempfile::tempdir().unwrap();
    let seed = root.path().join("parity/.seed/default");
    std::fs::create_dir_all(seed.join("db")).unwrap();
    std::fs::write(seed.join("db/production.sqlite3"), []).unwrap();
    assert_eq!(find_seed(root.path(), "default", true), Some(seed));
}

fn parity_env(name: &str) -> Option<String> {
    let env = std::fs::read_to_string(Path::new(ROOT).join("parity/.env.reference")).ok()?;
    env.lines()
        .find_map(|line| line.strip_prefix(&format!("{name}=")).map(str::to_string))
}

/// David's Rails-issued `session_token` cookie header.
pub fn david_cookie() -> String {
    let vectors: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vectors/campfire_sessions.json"
    )))
    .unwrap();
    vectors["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["user_name"] == "David")
        .unwrap()["cookie_header"]
        .as_str()
        .unwrap()
        .to_string()
}

pub struct TestApp {
    pub booted: Booted,
    publications: std::sync::OnceLock<campfire_cable::pubsub::PublicationCapture>,
    _dir: tempfile::TempDir,
}

impl TestApp {
    /// Start only when an ordered producer assertion is needed. Nothing is recorded by default.
    pub fn publications(&self) -> &campfire_cable::pubsub::PublicationCapture {
        self.publications
            .get_or_init(|| self.booted.app.cable.capture_publications())
    }

    pub async fn boot_with_settings(
        huddle: crate::huddle::Config,
        clock: campfire_kit::SharedClock,
        settings: &[(&str, &str)],
    ) -> Option<TestApp> {
        Self::boot_with_huddle_services(clock, crate::net::Network::system(), settings, huddle)
            .await
    }
    /// Stop and join job workers before arranging assertions about committed enqueues.
    /// HTTP routes and the durable queue sink stay active. Tests of job execution should
    /// keep the default runner instead.
    pub async fn without_job_runner(mut self) -> Self {
        self.booted
            .jobs
            .stop(std::time::Duration::from_secs(1))
            .await;
        self
    }

    pub async fn boot_with_fizzy(
        clock: campfire_kit::SharedClock,
        fizzy: crate::integrations::fizzy::State,
    ) -> Option<TestApp> {
        Self::boot_seed_with_integrations(
            "default",
            clock,
            crate::net::Network::system(),
            &[],
            crate::huddle::Config::default(),
            (None, None),
            (Some(fizzy), None),
        )
        .await
    }

    pub async fn boot_with_klipy(
        clock: campfire_kit::SharedClock,
        klipy: crate::integrations::klipy::State,
        extra: &[(&str, &str)],
    ) -> Option<TestApp> {
        Self::boot_seed_with_integrations(
            "default",
            clock,
            crate::net::Network::system(),
            extra,
            crate::huddle::Config::default(),
            (None, None),
            (None, Some(klipy)),
        )
        .await
    }
    /// `None` (and a note) locally when the seed hasn't been built; fails in CI.
    pub async fn boot() -> Option<TestApp> {
        Self::boot_with_clock(seed_clock()).await
    }

    pub async fn boot_with_huddle(huddle: crate::huddle::Config) -> Option<TestApp> {
        Self::boot_with_huddle_and_clock(huddle, seed_clock()).await
    }

    pub async fn boot_with_huddle_and_clock(
        huddle: crate::huddle::Config,
        clock: campfire_kit::SharedClock,
    ) -> Option<TestApp> {
        Self::boot_with_huddle_services(clock, crate::net::Network::system(), &[], huddle).await
    }

    /// Byte goldens generated with the reference's --freeze clock.
    pub async fn boot_frozen() -> Option<TestApp> {
        Self::boot_with_clock(std::sync::Arc::new(campfire_kit::FrozenClock::new(
            SEED_NOW.parse().unwrap(),
        )))
        .await
    }

    /// Test-local configuration; no process environment changes or pre-existing input files.
    pub async fn boot_frozen_with_env(values: &[(&str, &str)]) -> Option<TestApp> {
        Self::boot_with_clock_and_env(
            std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap())),
            values,
        )
        .await
    }

    /// WS16 fixture seam: real Google/Slack HTTP with a shared frozen clock/config.
    pub async fn boot_with_network_clock_and_env(
        network: crate::net::Network,
        clock: campfire_kit::SharedClock,
        extra: &[(&str, &str)],
    ) -> Option<TestApp> {
        Self::boot_with_clients("default", clock, network, extra, None).await
    }

    pub async fn boot_with_network(network: crate::net::Network) -> Option<TestApp> {
        Self::boot_with_clients("default", seed_clock(), network, &[], None).await
    }

    /// A caller-owned clock for exact request/row differentials; normal seeded tests keep ticking.
    pub async fn boot_with_test_clock(clock: campfire_kit::SharedClock) -> Option<TestApp> {
        Self::boot_with_clock(clock).await
    }

    pub async fn boot_with_clock(clock: campfire_kit::SharedClock) -> Option<TestApp> {
        Self::boot_with_clock_and_env(clock, &[]).await
    }

    pub async fn boot_with_clock_and_env(
        clock: campfire_kit::SharedClock,
        extra: &[(&str, &str)],
    ) -> Option<TestApp> {
        Self::boot_with_clients("default", clock, crate::net::Network::system(), extra, None).await
    }

    /// All seeded service fixtures omit periodic sweeps; durable workers keep their normal concurrency.
    pub async fn boot_without_periodic() -> Option<TestApp> {
        Self::boot().await
    }

    pub async fn boot_without_periodic_with_clock(
        clock: campfire_kit::SharedClock,
    ) -> Option<TestApp> {
        Self::boot_with_clock(clock).await
    }

    pub async fn boot_with_github_network(network: crate::net::Network) -> Option<TestApp> {
        Self::boot_with_clients(
            "default",
            std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap())),
            network,
            &[],
            Some(crate::integrations::github::client::AppClient::new(
                None, None,
            )),
        )
        .await
    }

    /// A seeded SPA with the same caller-owned GitHub network as the classic HTTP tests.
    pub async fn boot_with_github_network_and_env(
        network: crate::net::Network,
        extra: &[(&str, &str)],
    ) -> Option<TestApp> {
        Self::boot_with_clients(
            "default",
            std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap())),
            network.clone(),
            extra,
            Some(
                crate::integrations::github::client::AppClient::with_network(
                    Some("fixture-client".into()),
                    Some("fixture-secret".into()),
                    network,
                ),
            ),
        )
        .await
    }

    /// Real durable GitHub fetch jobs with the owner's HTTP client over a caller-owned network.
    pub async fn boot_with_github_reader(
        reader: crate::integrations::github::client::ReadClient,
    ) -> Option<TestApp> {
        Self::boot_seed_with_huddle_services(
            "default",
            std::sync::Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap())),
            crate::net::Network::system(),
            &[],
            crate::huddle::Config::default(),
            Some(crate::integrations::github::client::AppClient::new(
                None, None,
            )),
            Some(reader),
        )
        .await
    }

    pub async fn boot_seed(name: &str) -> Option<TestApp> {
        Self::boot_with_clients(name, seed_clock(), crate::net::Network::system(), &[], None).await
    }

    pub async fn boot_seed_with_env(
        name: &str,
        clock: campfire_kit::SharedClock,
        vars: &[(&str, &str)],
    ) -> Option<TestApp> {
        Self::boot_with_clients(name, clock, crate::net::Network::system(), vars, None).await
    }
    async fn boot_with_clients(
        name: &str,
        clock: campfire_kit::SharedClock,
        network: crate::net::Network,
        extra: &[(&str, &str)],
        github_app: Option<crate::integrations::github::client::AppClient>,
    ) -> Option<TestApp> {
        Self::boot_seed_with_huddle_services(
            name,
            clock,
            network,
            extra,
            crate::huddle::Config::default(),
            github_app,
            None,
        )
        .await
    }

    async fn boot_with_huddle_services(
        clock: campfire_kit::SharedClock,
        network: crate::net::Network,
        extra: &[(&str, &str)],
        huddle: crate::huddle::Config,
    ) -> Option<TestApp> {
        Self::boot_seed_with_huddle_services("default", clock, network, extra, huddle, None, None)
            .await
    }

    async fn boot_seed_with_huddle_services(
        name: &str,
        clock: campfire_kit::SharedClock,
        network: crate::net::Network,
        extra: &[(&str, &str)],
        huddle: crate::huddle::Config,
        github_app: Option<crate::integrations::github::client::AppClient>,
        github_read: Option<crate::integrations::github::client::ReadClient>,
    ) -> Option<TestApp> {
        Self::boot_seed_with_integrations(
            name,
            clock,
            network,
            extra,
            huddle,
            (github_app, github_read),
            (None, None),
        )
        .await
    }

    async fn boot_seed_with_integrations(
        name: &str,
        clock: campfire_kit::SharedClock,
        network: crate::net::Network,
        extra: &[(&str, &str)],
        huddle: crate::huddle::Config,
        (github_app, github_read): (
            Option<crate::integrations::github::client::AppClient>,
            Option<crate::integrations::github::client::ReadClient>,
        ),
        (fizzy, klipy): (
            Option<crate::integrations::fizzy::State>,
            Option<crate::integrations::klipy::State>,
        ),
    ) -> Option<TestApp> {
        let seed = seed_dir(name)?;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("db")).unwrap();
        std::fs::copy(
            seed.join("db/production.sqlite3"),
            dir.path().join("db/production.sqlite3"),
        )
        .unwrap();
        copy_dir(&seed.join("storage"), &dir.path().join("files"));
        let mut config = Self::config_for(&dir, extra);
        config.huddle = huddle;
        let intervals = crate::jobs::periodic::Intervals {
            periodic: None,
            huddle: None,
        };
        let booted = if fizzy.is_some() || klipy.is_some() {
            crate::server::boot_with_integrations(
                config,
                clock,
                crate::server::BootIntegrations {
                    github_read: crate::integrations::github::client::ReadClient::from_env(),
                    github_app: crate::integrations::github::client::AppClient::new(None, None),
                    github_network: crate::net::Network::system(),
                    subscription_network: network,
                    fizzy: fizzy.unwrap_or_else(crate::integrations::fizzy::State::system),
                    klipy: klipy.unwrap_or_else(crate::integrations::klipy::State::system),
                },
                intervals,
            )
            .await
            .unwrap()
        } else {
            match github_app {
                Some(client) => crate::server::boot_with_all_services(
                    config,
                    clock,
                    github_read
                        .unwrap_or_else(crate::integrations::github::client::ReadClient::from_env),
                    client,
                    network.clone(),
                    network,
                    intervals,
                )
                .await
                .unwrap(),
                None => boot_with_services(config, clock, network, intervals)
                    .await
                    .unwrap(),
            }
        };
        Some(TestApp {
            booted,
            _dir: dir,
            publications: Default::default(),
        })
    }

    fn config_for(dir: &tempfile::TempDir, extra: &[(&str, &str)]) -> Config {
        let mut config = Self::production_config_for(dir, extra);
        if !extra.iter().any(|(key, _)| *key == "RAILS_MAX_THREADS") {
            config.db_readers = 5;
        }
        config
    }

    /// Boots a seed on the config production parsing gives `vars`, with nothing overwritten
    /// afterwards.
    pub async fn boot_seed_with_production_env(
        name: &str,
        clock: campfire_kit::SharedClock,
        vars: &[(&str, &str)],
    ) -> Option<TestApp> {
        let seed = seed_dir(name)?;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("db")).unwrap();
        std::fs::copy(
            seed.join("db/production.sqlite3"),
            dir.path().join("db/production.sqlite3"),
        )
        .unwrap();
        copy_dir(&seed.join("storage"), &dir.path().join("files"));
        let config = Self::production_config_for(&dir, vars);
        let intervals = crate::jobs::periodic::Intervals {
            periodic: None,
            huddle: None,
        };
        let booted = boot_with_services(config, clock, crate::net::Network::system(), intervals)
            .await
            .unwrap();
        Some(TestApp {
            booted,
            _dir: dir,
            publications: Default::default(),
        })
    }

    /// `Config::from_lookup` over `extra` and the seed's fixed values, pointed at this copy.
    fn production_config_for(dir: &tempfile::TempDir, extra: &[(&str, &str)]) -> Config {
        let root = dir.path().to_string_lossy().into_owned();
        let secret = parity_env("SECRET_KEY_BASE").unwrap();
        let mut config = Config::from_lookup(|name| match name {
            "SECRET_KEY_BASE" => Some(secret.clone()),
            "DISABLE_SSL" => Some("true".into()),
            "APP_VERSION" | "GIT_REVISION" => Some("parity".into()),
            "CAMPFIRE_STORAGE_PATH" => Some(root.clone()),
            _ => extra
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).into())
                .or_else(|| (name == "SMARTFIRE_SETUP_CODE").then(|| SETUP_CODE.into())),
        })
        .unwrap();
        // Every environment uses this private seed copy, not an empty environment-named database.
        config.storage.database = dir.path().join("db/production.sqlite3");
        config
    }

    /// Boots a new app on this one's database and files, as a restart does: nothing the old
    /// process held in memory carries over.
    pub async fn restart(
        self,
        clock: campfire_kit::SharedClock,
        extra: &[(&str, &str)],
    ) -> TestApp {
        self.restart_with_network(clock, crate::net::Network::system(), extra)
            .await
    }

    pub async fn restart_with_network(
        self,
        clock: campfire_kit::SharedClock,
        network: crate::net::Network,
        extra: &[(&str, &str)],
    ) -> TestApp {
        let (app, dir) = self.stop_jobs().await;
        drop(app);
        let intervals = crate::jobs::periodic::Intervals {
            periodic: None,
            huddle: None,
        };
        let booted = boot_with_services(Self::config_for(&dir, extra), clock, network, intervals)
            .await
            .unwrap();
        TestApp {
            booted,
            _dir: dir,
            publications: Default::default(),
        }
    }

    pub async fn stop_jobs(self) -> (crate::app::App, tempfile::TempDir) {
        let Self { booted, _dir, .. } = self;
        let app = booted.app.clone();
        booted
            .jobs
            .shutdown(std::time::Duration::from_secs(5))
            .await;
        (app, _dir)
    }

    pub fn db(&self) -> &campfire_db::Database {
        &self.booted.app.db
    }

    /// A browser signed in as David.
    pub fn david(&self) -> Browser<'_> {
        let mut browser = Browser {
            app: self,
            cookies: BTreeMap::new(),
        };
        browser.absorb_cookie_header(&david_cookie());
        browser
    }

    pub fn anonymous(&self) -> Browser<'_> {
        Browser {
            app: self,
            cookies: BTreeMap::new(),
        }
    }

    pub async fn sign_in_for_tests(&self, user_id: i64) -> Browser<'_> {
        let cookie = sign_in_for_tests(&self.booted.app, user_id).await;
        let mut browser = self.anonymous();
        browser.absorb_cookie_header(&cookie);
        browser
    }

    /// The token of a sign-in link `user_id` made for their own account at `now`.
    pub async fn sign_in_link(&self, user_id: i64, now: campfire_db::Timestamp) -> String {
        let secrets = self.booted.app.secrets.clone();
        self.db()
            .read(move |conn| {
                let user = campfire_db::User::find(conn, user_id)?;
                campfire_runtime::transfer_links::generate(conn, &secrets, &user, &user, now)
            })
            .await
            .unwrap()
    }

    /// A browser signed in as `user_id` with a new session of its own (two-factor verified, as
    /// the seed's are), for anyone the session vectors don't cover.
    pub async fn sign_in(&self, user_id: i64) -> Browser<'_> {
        use campfire_kit::Crypto;

        let attributes = campfire_db::NewSession {
            user_agent: None,
            ip_address: Some("127.0.0.1"),
            device_id: None,
            two_factor_verified: true,
        };
        let session = self
            .db()
            .write(move |tx| campfire_db::Session::start_with(tx, user_id, attributes))
            .await
            .unwrap();
        let signed = campfire_kit::RailsCrypto::new(self.booted.app.secrets.clone()).sign_cookie(
            "session_token",
            &session.token,
            None,
        );
        let mut browser = self.anonymous();
        browser.cookies.insert(
            "session_token".into(),
            campfire_kit::cookies::escape(&signed),
        );
        browser
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[derive(Debug)]
pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.text()))
    }

    pub fn location(&self) -> Option<&str> {
        self.header("location")
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }
}

/// A client that keeps cookies between requests.
pub struct Browser<'a> {
    app: &'a TestApp,
    cookies: BTreeMap<String, String>,
}

#[derive(Clone)]
pub struct Req {
    pub method: Method,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Req {
    pub fn new(method: Method, path: &str) -> Self {
        Req {
            method,
            path: path.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn form(mut self, pairs: &[(&str, &str)]) -> Self {
        let body: Vec<String> = pairs
            .iter()
            .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
            .collect();
        self.body = body.join("&").into_bytes();
        self.header("content-type", "application/x-www-form-urlencoded")
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// A JSON body asking for JSON, as the SPA sends its API calls.
    pub fn json_body(self, body: &serde_json::Value) -> Self {
        self.header("accept", "application/json")
            .header("content-type", "application/json")
            .body(serde_json::to_vec(body).unwrap())
    }

    /// A multipart body with text fields and one file field.
    pub fn multipart(mut self, fields: &[(&str, &str)], file: (&str, &str, &str, &[u8])) -> Self {
        let boundary = "----campfiretestboundary";
        let mut body = Vec::new();
        for (name, value) in fields {
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
        }
        let (name, filename, content_type, data) = file;
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        self.body = body;
        self.header(
            "content-type",
            &format!("multipart/form-data; boundary={boundary}"),
        )
    }
}

/// The retained sign-in, two-step, sudo and first-run pages, and the SPA page each now redirects
/// to (crates/runtime/src/concerns.rs `redirect_to_signed_out_spa` and the gates).
pub const SPA_AUTH_PAGES: [(&str, &str); 5] = [
    ("/session/new", "/app/session/new"),
    ("/sudo/new", "/app/sudo/new"),
    ("/two_factor_challenge", "/app/two_factor/challenge"),
    ("/two_factor_setup", "/app/two_factor/setup?required=true"),
    ("/first_run", "/app/first_run"),
];

/// A pinned Rails location (absolute or a path, with or without a query) with its retained auth
/// page swapped for the SPA page the server now sends people to; anything else is unchanged.
pub fn spa_auth_location(location: &str) -> String {
    let path_start = location
        .find("://")
        .map(|scheme| {
            location[scheme + 3..]
                .find('/')
                .map_or(location.len(), |p| scheme + 3 + p)
        })
        .unwrap_or(0);
    let (origin, rest) = location.split_at(path_start);
    let (path, query) = rest
        .split_once('?')
        .map_or((rest, None), |(p, q)| (p, Some(q)));
    match SPA_AUTH_PAGES
        .iter()
        .find(|(retained, _)| *retained == path)
    {
        Some((_, spa)) => match query {
            Some(query) if spa.contains('?') => format!("{origin}{spa}&{query}"),
            Some(query) => format!("{origin}{spa}?{query}"),
            None => format!("{origin}{spa}"),
        },
        None => location.to_string(),
    }
}

/// Every string in a pinned Rails observation passed through [`spa_auth_location`].
pub fn spa_auth_locations(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => *text = spa_auth_location(text),
        serde_json::Value::Array(items) => items.iter_mut().for_each(spa_auth_locations),
        serde_json::Value::Object(fields) => fields.values_mut().for_each(spa_auth_locations),
        _ => {}
    }
}

/// An agent webhook body without `suggested_responder`, which the pinned Rails payloads predate.
pub fn without_suggested_responder(body: &str) -> String {
    let payload: serde_json::Value = serde_json::from_str(body).unwrap();
    let hint = payload["suggested_responder"]
        .as_bool()
        .expect("a boolean suggested_responder");
    let fields = body
        .strip_suffix(&format!(r#","suggested_responder":{hint}}}"#))
        .expect("suggested_responder is the last field");
    format!("{fields}}}")
}

pub fn encode(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

pub use campfire_runtime::request_secrets::with_fixed_render_secrets;

impl Browser<'_> {
    /// The seeded app for parity assertions after a request.
    pub(crate) fn app(&self) -> &TestApp {
        self.app
    }

    /// Rails-compatible sudo session for controller tests; no confirmation endpoint shortcut.
    pub(crate) async fn grant_sudo(&mut self) {
        use campfire_kit::Crypto;
        self.authenticity_token().await;
        let key = campfire_kit::session::SESSION_KEY;
        let crypto = campfire_kit::RailsCrypto::new(self.app.booted.app.secrets.clone());
        let raw = percent_encoding::percent_decode_str(self.cookies.get(key).unwrap())
            .decode_utf8()
            .unwrap();
        let mut session = crypto
            .decrypt_cookie(key, &raw, jiff::Timestamp::now())
            .unwrap();
        session["sudo_verified_at"] =
            serde_json::json!(self.app.booted.app.clock.now().as_second());
        if let Some(raw_token) = self.cookies.get("session_token") {
            let decoded = percent_encoding::percent_decode_str(raw_token)
                .decode_utf8()
                .unwrap();
            if let Some(token) = crypto.verify_signed_cookie(
                "session_token",
                &decoded,
                self.app.booted.app.clock.now(),
            ) && let Some(db_session) = self
                .app
                .db()
                .read(move |conn| campfire_db::Session::find_by_token(conn, &token))
                .await
                .unwrap()
            {
                session["sudo_verified_session_id"] = serde_json::json!(db_session.id);
            }
        }
        let encrypted = crypto.encrypt_cookie(key, &session, None);
        self.cookies
            .insert(key.into(), campfire_kit::cookies::escape(&encrypted));
    }

    pub async fn boot_flash(&mut self) -> serde_json::Value {
        let page = self.get("/app/").await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.text());
        let pattern = regex::Regex::new(
            r#"(?s)<script type="application/json" id="boot"[^>]*>(.*?)</script>"#,
        )
        .unwrap();
        let boot: serde_json::Value =
            serde_json::from_str(&pattern.captures(&page.text()).expect("SPA boot JSON")[1])
                .unwrap();
        boot["flash"].clone()
    }

    /// The classic flash without following its redirect (which would run more presenters).
    pub fn flash(&self) -> serde_json::Value {
        use campfire_kit::Crypto;
        let key = campfire_kit::session::SESSION_KEY;
        let crypto = campfire_kit::RailsCrypto::new(self.app.booted.app.secrets.clone());
        let raw = rails_compat::cookies::unescape(self.cookies.get(key).unwrap());
        let session = crypto
            .decrypt_cookie(key, &raw, self.app.booted.app.clock.now())
            .unwrap();
        session["flash"]["flashes"].clone()
    }

    pub fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    pub fn absorb_cookie_header(&mut self, header: &str) {
        for pair in header.split(';') {
            if let Some((name, value)) = pair.trim().split_once('=') {
                self.cookies.insert(name.to_string(), value.to_string());
            }
        }
    }

    fn absorb_set_cookies(&mut self, headers: &HeaderMap) {
        for value in headers.get_all(header::SET_COOKIE) {
            let value = value.to_str().unwrap();
            let pair = value.split(';').next().unwrap();
            if let Some((name, value)) = pair.split_once('=') {
                if value.is_empty() {
                    self.cookies.remove(name);
                } else {
                    self.cookies.insert(name.to_string(), value.to_string());
                }
            }
        }
    }

    pub async fn send(&mut self, req: Req) -> Reply {
        let mut request = Request::builder().method(req.method.clone()).uri(&req.path);
        if !req
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("host"))
        {
            request = request.header(header::HOST, "campfire.test");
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
        let has_accept = req
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("accept"));
        if !has_accept {
            request = request.header(header::ACCEPT, "text/html,application/xhtml+xml");
        }
        for (name, value) in &req.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        let request = request.body(Body::from(req.body)).unwrap();
        let response = self
            .app
            .booted
            .router
            .clone()
            .oneshot(request)
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec();
        self.absorb_set_cookies(&headers);
        Reply {
            status,
            headers,
            body,
        }
    }

    pub async fn get(&mut self, path: &str) -> Reply {
        self.send(Req::new(Method::GET, path)).await
    }

    /// Exercise the compatibility alias's authorization gate as a fragment request.
    pub async fn classic_page(&mut self, path: &str) -> Reply {
        self.send(
            Req::new(Method::GET, path)
                .header("accept", "*/*")
                .header("x-requested-with", "XMLHttpRequest"),
        )
        .await
    }

    /// A write as the app's own pages make it: with the session's authenticity token in
    /// `X-CSRF-Token`, as Turbo sends it from the `csrf-token` meta tag.
    pub async fn write(&mut self, req: Req) -> Reply {
        let token = self.authenticity_token().await;
        self.send(req.header(campfire_kit::csrf::HEADER, &token))
            .await
    }

    /// Signs in with a password as the SPA's sign-in page does (`POST /api/v1/session`).
    pub async fn password_sign_in(&mut self, email_address: &str, password: &str) -> Reply {
        let body = serde_json::json!({"emailAddress": email_address, "password": password});
        self.write(Req::new(Method::POST, "/api/v1/session").json_body(&body))
            .await
    }

    /// Answers a pending second factor as the SPA's challenge page does
    /// (`POST /api/v1/two_factor/challenge`).
    pub async fn answer_challenge(&mut self, code: &str, remember_device: bool) -> Reply {
        let body = serde_json::json!({"code": code, "rememberDevice": remember_device});
        self.write(Req::new(Method::POST, "/api/v1/two_factor/challenge").json_body(&body))
            .await
    }

    /// Confirms it's you with a password as the SPA's sudo page does (`POST /api/v1/sudo`).
    pub async fn confirm_sudo(&mut self, password: &str) -> Reply {
        let body = serde_json::json!({"kind": "password", "password": password});
        self.write(Req::new(Method::POST, "/api/v1/sudo").json_body(&body))
            .await
    }

    /// A masked global token for this browser's session, as `csrf_meta_tags` renders it. A
    /// session without one yet gets one from a page first.
    pub async fn authenticity_token(&mut self) -> String {
        if let Some(token) = self.session_token() {
            return token;
        }
        let mut path = "/".to_string();
        for _ in 0..3 {
            match self.get(&path).await.location() {
                Some(location) => path = location.to_string(),
                None => break,
            }
        }
        self.session_token()
            .expect("the session has an authenticity token after a page")
    }

    fn session_token(&self) -> Option<String> {
        masked_session_token(
            &self.app.booted.app.secrets,
            self.cookies.get(campfire_kit::session::SESSION_KEY)?,
        )
    }

    /// The real (unmasked) authenticity token in this browser's session, which every token its
    /// pages carry must verify against, or `None` before a page has given it one.
    pub fn real_authenticity_token(&self) -> Option<campfire_kit::csrf::RealToken> {
        use campfire_kit::Crypto;

        let raw = self.cookies.get(campfire_kit::session::SESSION_KEY)?;
        let raw = percent_encoding::percent_decode_str(raw).decode_utf8_lossy();
        let crypto = campfire_kit::RailsCrypto::new(self.app.booted.app.secrets.clone());
        let session = crypto.decrypt_cookie(
            campfire_kit::session::SESSION_KEY,
            &raw,
            jiff::Timestamp::now(),
        )?;
        campfire_kit::csrf::RealToken::decode(
            session.get(campfire_kit::csrf::SESSION_KEY)?.as_str()?,
        )
    }
}

/// A masked global authenticity token for the session in the `_campfire_session` cookie value
/// `raw` (as sent, still escaped), or `None` when the session hasn't been given one.
pub fn masked_session_token(
    secrets: &std::sync::Arc<rails_compat::Secrets>,
    raw: &str,
) -> Option<String> {
    use campfire_kit::Crypto;

    let raw = percent_encoding::percent_decode_str(raw).decode_utf8_lossy();
    let crypto = campfire_kit::RailsCrypto::new(secrets.clone());
    let session = crypto.decrypt_cookie(
        campfire_kit::session::SESSION_KEY,
        &raw,
        jiff::Timestamp::now(),
    )?;
    let real = session.get(campfire_kit::csrf::SESSION_KEY)?.as_str()?;
    Some(campfire_kit::csrf::RealToken::decode(real)?.masked(None))
}

/// Cached runtime byte reader for large test fixtures relative to the repository root.
pub(crate) fn repo_bytes(rel: &'static str) -> &'static [u8] {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<&'static str, &'static [u8]>>,
    > = std::sync::OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(&bytes) = cache.get(rel) {
        return bytes;
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel);
    let bytes =
        std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let leaked: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    cache.insert(rel, leaked);
    leaked
}

/// Cached runtime JSON reader for large test vectors relative to the repository root.
pub(crate) fn repo_json(rel: &'static str) -> &'static serde_json::Value {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<&'static str, &'static serde_json::Value>>,
    > = std::sync::OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(&value) = cache.get(rel) {
        return value;
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(rel);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let parsed: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
    let leaked: &'static serde_json::Value = Box::leak(Box::new(parsed));
    cache.insert(rel, leaked);
    leaked
}
