//! Environment configuration: the env vars the reference reads in production, plus a few
//! `CAMPFIRE_*` knobs for things Rails gets from its directory layout.
//!
//! Reference sources:
//! - `SECRET_KEY_BASE`: Rails' `secret_key_base` (required in production; `SECRET_KEY_BASE_DUMMY`
//!   makes a throwaway one, as Rails does for asset precompilation).
//! - `VAPID_PUBLIC_KEY`, `VAPID_PRIVATE_KEY`: `config/initializers/vapid.rb`. Checked at boot:
//!   when either is missing or they aren't a matching P-256 key pair, Web Push is off (logged).
//! - Web Push identifies Smartfire as `mailto:support@smartdata.net`.
//! - `DISABLE_SSL`: `config/environments/production.rb` (`assume_ssl`/`force_ssl` unless present).
//! - `APP_VERSION`, `GIT_REVISION`: `config/initializers/version.rb` (`X-Version`, `X-Rev`).
//! - `RAILS_ENV`: names the database file (`storage/db/<env>.sqlite3`, `config/database.yml`).
//! - `RAILS_MAX_THREADS`: `config/database.yml` pool size, used for the reader pool.
//! - `JOB_CONCURRENCY`: Resque worker count (`config/puma.rb`), used for job concurrency.
//! - `RAILS_LOG_LEVEL`: `config/environments/production.rb` log level.
//! - Thruster's (`TLS_DOMAIN`, `HTTP_PORT`, `HTTP_*_TIMEOUT`, `TARGET_PORT`, ...): read by
//!   `campfire_kit::front::FrontConfig`, which does Thruster's job in this binary.
//! - `TRUSTED_PROXIES`: the addresses and networks whose `X-Forwarded-*` headers count, for the
//!   front server and the app both. By default any private or loopback address.
//! - `SMARTFIRE_SETUP_CODE`: the code the first account's form asks for (at least 12 characters);
//!   without one the server makes its own ([`crate::setup_code`]).
//! - Not applicable: `REDIS_URL` and `WEB_CONCURRENCY` (no Redis, one process), `PORT` (Puma's;
//!   the app listens on Thruster's `TARGET_PORT`), and `SENTRY_DSN` and `SKIP_TELEMETRY` (the app
//!   sends no telemetry).
//! - `SPA_ENABLED`, `SPA_DEFAULT`: no longer read. The React SPA (`crates/spa`) under `/app` is
//!   the only UI for signed-in people. Legacy deployments may still supply either variable.
//! - `KLIPY_API_KEY`: enables GIF search. Blank disables it. Only the server uses the key.
//!
//! Storage paths mirror `Rails.root.join("storage")`: the database under `db/`, blobs under
//! `files/` (`config/storage.yml`), backups under `backups/` (`script/admin/prepare-backup`).

use std::path::PathBuf;

use anyhow::{Context, bail};

#[derive(Debug, Clone)]
pub struct Config {
    pub agent_event_stream: crate::state::agent_streams::Timing,
    /// SMARTFIRE_MCP_OAUTH; on by default. Only 0, false, off, or no disable it.
    pub mcp_oauth: bool,
    pub secret_key_base: String,
    /// `GITHUB_WEBHOOK_SECRET`; blank disables inbound GitHub deliveries.
    pub github_webhook_secret: Option<String>,
    pub vapid_public_key: Option<String>,
    pub vapid_private_key: Option<String>,
    /// `VAPID_SUBJECT`, or a default (see the module docs).
    pub vapid_subject: String,
    /// `DISABLE_SSL` present: no `assume_ssl`, no `force_ssl`.
    pub disable_ssl: bool,
    /// `TRUSTED_PROXIES`; `None` for the default.
    pub trusted_proxies: Option<Vec<campfire_kit::request::IpNet>>,
    /// What the first account's form asks for.
    pub setup_code: crate::setup_code::SetupCode,
    /// `Rails.application.config.app_version`
    pub app_version: String,
    /// `Rails.application.config.git_revision`
    pub git_revision: Option<String>,
    pub environment: String,
    pub storage: StoragePaths,
    pub db_readers: usize,
    pub job_concurrency: usize,
    pub log_level: String,
    pub mail: campfire_mail::config::Config,
    /// `LIVEKIT_URL`, whose origin the Content Security Policy allows to connect.
    pub livekit_url: Option<String>,
    pub huddle: crate::huddle::Config,
    /// Slash-command launch availability, resolved by the WS13 configuration API.
    pub huddles_configured: bool,
    pub google_picker: Option<campfire_presentation::layouts::GooglePicker>,
    /// `config.x.admin_session_idle_timeout` (`config/initializers/session_lifetimes.rb`).
    pub admin_session_idle_timeout: jiff::SignedDuration,
    pub public_policy: crate::public_policy::PublicPolicy,
    /// WS14g display seam: normalized domains only when Google::SignIn.configured?. OAuth
    /// start/callback and provider adapters remain with WS14g; parsing reuses WS1's contract.
    pub sign_in_google_domains: Vec<String>,
    /// Shared provider configuration from the same injected environment lookup.
    pub google_client: crate::integrations::google::api::Config,
    /// `KLIPY_API_KEY`; blank disables the GIF picker. Server-side only.
    pub klipy_api_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StoragePaths {
    /// `storage/db/<env>.sqlite3`
    pub database: PathBuf,
    /// The `local` Disk service root, `storage/files`.
    pub files: PathBuf,
    /// `storage/backups`
    pub backups: PathBuf,
}

impl StoragePaths {
    pub fn new(root: impl Into<PathBuf>, environment: &str) -> Self {
        let root = root.into();
        Self {
            database: root.join("db").join(format!("{environment}.sqlite3")),
            files: root.join("files"),
            backups: root.join("backups"),
        }
    }

    /// `config/initializers/storage_paths.rb`: `storage/{db,files}` exist after boot.
    pub fn create_dirs(&self) -> std::io::Result<()> {
        if let Some(db_dir) = self.database.parent() {
            std::fs::create_dir_all(db_dir)?;
        }
        std::fs::create_dir_all(&self.files)
    }

    /// Where `prepare-backup` writes the snapshot: `storage/backups/<database file name>`.
    pub fn backup_file(&self) -> PathBuf {
        self.backups.join(
            self.database
                .file_name()
                .unwrap_or_else(|| "production.sqlite3".as_ref()),
        )
    }
}

impl Config {
    /// OAuth's issuer comes only from a configured origin, never a request header.
    pub fn oauth_issuer(&self) -> Option<String> {
        if !self.mcp_oauth {
            return None;
        }
        let origin = self.mail.validated_app_url()?;
        let url = url::Url::parse(&origin).ok()?;
        (url.scheme() == "https"
            || (self.environment == "development"
                && url.scheme() == "http"
                && url.host_str() == Some("localhost")))
        .then_some(origin)
    }

    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Builds the config from any variable lookup (tests pass a map).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let present = |name: &str| get(name).filter(|v| !v.trim().is_empty());

        let secret_key_base = match present("SECRET_KEY_BASE") {
            Some(secret) => secret,
            None if present("SECRET_KEY_BASE_DUMMY").is_some() => dummy_secret(),
            None => {
                bail!("Missing `secret_key_base` for 'production' environment, set SECRET_KEY_BASE")
            }
        };
        let environment = present("RAILS_ENV").unwrap_or_else(|| "production".into());

        let storage_root = present("CAMPFIRE_STORAGE_PATH")
            .or_else(|| present("CAMPFIRE_STORAGE"))
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("storage"));
        let mut storage = StoragePaths::new(storage_root, &environment);
        if let Some(database) = present("CAMPFIRE_DATABASE_PATH") {
            storage.database = database.into();
        }
        if let Some(files) = present("CAMPFIRE_FILES_PATH") {
            storage.files = files.into();
        }
        if let Some(backups) = present("CAMPFIRE_BACKUPS_PATH") {
            storage.backups = backups.into();
        }

        let number = |name: &str, default: usize| -> anyhow::Result<usize> {
            match present(name) {
                Some(value) => value
                    .trim()
                    .parse()
                    .with_context(|| format!("{name}={value:?} is not a number")),
                None => Ok(default),
            }
        };

        let google_client_configured = ["GOOGLE_CLIENT_ID", "GOOGLE_CLIENT_SECRET"]
            .iter()
            .all(|key| get(key).is_some_and(|value| !campfire_richtext::ruby::is_blank(&value)));
        let sign_in_google_domains = if google_client_configured {
            rails_compat::jwt::google::allowed_domains(get("GOOGLE_SIGN_IN_DOMAINS").as_deref())
        } else {
            Vec::new()
        };

        Ok(Self {
            mcp_oauth: present("SMARTFIRE_MCP_OAUTH").is_none_or(|v| {
                !matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "off" | "no"
                )
            }),
            mail: campfire_mail::config::Config::from_map(
                &[
                    "SMTP_ADDRESS",
                    "SMTP_PORT",
                    "SMTP_DOMAIN",
                    "SMTP_USER_NAME",
                    "SMTP_PASSWORD",
                    "SMTP_AUTHENTICATION",
                    "SMTP_ENABLE_STARTTLS",
                    "MAILER_FROM",
                    "APP_URL",
                    "INBOUND_EMAIL_DOMAIN",
                    "INBOUND_EMAIL_AUTHSERV_ID",
                    "RAILS_INBOUND_EMAIL_PASSWORD",
                ]
                .into_iter()
                .filter_map(|name| get(name).map(|value| (name.to_owned(), value)))
                .collect(),
            )?,
            secret_key_base,
            github_webhook_secret: present("GITHUB_WEBHOOK_SECRET"),
            vapid_public_key: present("VAPID_PUBLIC_KEY"),
            vapid_private_key: present("VAPID_PRIVATE_KEY"),
            vapid_subject: "mailto:support@smartdata.net".into(),
            disable_ssl: present("DISABLE_SSL").is_some(),
            trusted_proxies: match present("TRUSTED_PROXIES") {
                Some(value) => campfire_kit::request::parse_trusted_proxies(&value)
                    .map_err(|error| anyhow::anyhow!("TRUSTED_PROXIES: {error}"))?,
                None => None,
            },
            setup_code: crate::setup_code::SetupCode::new(
                present("SMARTFIRE_SETUP_CODE").as_deref(),
            ),
            app_version: present("APP_VERSION")
                .or_else(|| present("GIT_REVISION"))
                .unwrap_or_else(|| "0".into()),
            git_revision: get("GIT_REVISION"),
            db_readers: number(
                "RAILS_MAX_THREADS",
                if environment == "production" { 16 } else { 5 },
            )?
            .max(1),
            environment,
            storage,
            job_concurrency: number("JOB_CONCURRENCY", 2)?.max(1),
            log_level: present("RAILS_LOG_LEVEL").unwrap_or_else(|| "info".into()),
            livekit_url: get("LIVEKIT_URL"),
            huddle: crate::huddle::Config::from_lookup(&get),
            agent_event_stream: crate::state::agent_streams::Timing::from_lookup(&get),
            huddles_configured: crate::huddle_readiness::huddles_configured(&get),
            google_picker: crate::picker_configuration::picker(&get),
            admin_session_idle_timeout: admin_session_idle_timeout(get(
                "ADMIN_SESSION_IDLE_TIMEOUT_DAYS",
            )),
            public_policy: crate::public_policy::PublicPolicy::from_lookup(&get),
            sign_in_google_domains,
            google_client: crate::integrations::google::api::Config {
                client_id: get("GOOGLE_CLIENT_ID").unwrap_or_default(),
                client_secret: get("GOOGLE_CLIENT_SECRET").unwrap_or_default(),
                webhook_url: present("GOOGLE_CALENDAR_WEBHOOK_URL"),
            },
            klipy_api_key: present("KLIPY_API_KEY"),
        })
    }
}

/// `ENV.fetch("ADMIN_SESSION_IDLE_TIMEOUT_DAYS", "7").to_i` days, and 7 for anything under one.
pub fn admin_session_idle_timeout(days: Option<String>) -> jiff::SignedDuration {
    let days = crate::ruby::ruby_to_i(days.as_deref().unwrap_or("7"));
    let days = if days < 1 { 7 } else { days };
    jiff::SignedDuration::from_hours(days.saturating_mul(24))
}

fn dummy_secret() -> String {
    use rand::Rng;
    let bytes: [u8; 64] = rand::rng().random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn config(vars: &[(&str, &str)]) -> anyhow::Result<Config> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|name| vars.get(name).cloned())
    }

    #[test]
    fn requires_a_secret_key_base() {
        assert!(config(&[]).is_err());
        assert_eq!(
            config(&[("SECRET_KEY_BASE_DUMMY", "1")])
                .unwrap()
                .secret_key_base
                .len(),
            128
        );
    }

    #[test]
    fn klipy_key_is_optional_and_blank_disables_gifs() {
        for value in [None, Some(""), Some("  ")] {
            let mut vars = vec![("SECRET_KEY_BASE", "abc")];
            if let Some(value) = value {
                vars.push(("KLIPY_API_KEY", value));
            }
            assert!(config(&vars).unwrap().klipy_api_key.is_none());
        }
        assert_eq!(
            config(&[("SECRET_KEY_BASE", "abc"), ("KLIPY_API_KEY", "test-key")])
                .unwrap()
                .klipy_api_key
                .as_deref(),
            Some("test-key")
        );
    }

    #[test]
    fn production_defaults() {
        assert_eq!(
            config(&[("SECRET_KEY_BASE", "abc"), ("RAILS_MAX_THREADS", "3")])
                .unwrap()
                .db_readers,
            3
        );
        let config = config(&[("SECRET_KEY_BASE", "abc")]).unwrap();
        assert_eq!(config.db_readers, 16);
        assert!(config.mcp_oauth);
        assert!(!config.disable_ssl);
        assert_eq!(config.app_version, "0");
        assert_eq!(config.git_revision, None);
        assert_eq!(
            config.storage.database,
            PathBuf::from("storage/db/production.sqlite3")
        );
        assert_eq!(config.storage.files, PathBuf::from("storage/files"));
        assert_eq!(
            config.storage.backup_file(),
            PathBuf::from("storage/backups/production.sqlite3")
        );
    }

    #[test]
    fn storage_alias_and_explicit_paths_have_one_precedence() {
        let alias = config(&[
            ("SECRET_KEY_BASE", "fixture"),
            ("CAMPFIRE_STORAGE", "/custom"),
        ])
        .unwrap();
        assert_eq!(
            alias.storage.database,
            PathBuf::from("/custom/db/production.sqlite3")
        );
        assert_eq!(
            alias.storage.backup_file(),
            PathBuf::from("/custom/backups/production.sqlite3")
        );
        let explicit = config(&[
            ("SECRET_KEY_BASE", "fixture"),
            ("CAMPFIRE_STORAGE", "/ignored"),
            ("CAMPFIRE_STORAGE_PATH", "/root"),
            ("CAMPFIRE_DATABASE_PATH", "/db/renamed.sqlite3"),
            ("CAMPFIRE_FILES_PATH", "/files"),
            ("CAMPFIRE_BACKUPS_PATH", "/snapshots"),
        ])
        .unwrap();
        assert_eq!(
            explicit.storage.database,
            PathBuf::from("/db/renamed.sqlite3")
        );
        assert_eq!(explicit.storage.files, PathBuf::from("/files"));
        assert_eq!(
            explicit.storage.backup_file(),
            PathBuf::from("/snapshots/renamed.sqlite3")
        );
    }

    #[test]
    fn admin_session_idle_timeout_matches_the_reference() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../../../vectors/kit_security.json")).unwrap();
        for case in vectors["admin_idle_timeout"].as_array().unwrap() {
            let env = case["env"].as_str();
            let mut vars = vec![("SECRET_KEY_BASE", "abc")];
            if let Some(env) = env {
                vars.push(("ADMIN_SESSION_IDLE_TIMEOUT_DAYS", env));
            }
            let timeout = config(&vars).unwrap().admin_session_idle_timeout;
            assert_eq!(
                timeout.as_secs(),
                case["seconds"].as_i64().unwrap(),
                "{env:?}"
            );
        }
    }

    #[test]
    fn version_falls_back_to_the_revision() {
        let config = config(&[
            ("SECRET_KEY_BASE", "abc"),
            ("APP_VERSION", ""),
            ("GIT_REVISION", "abc123"),
        ])
        .unwrap();
        assert_eq!(config.app_version, "abc123");
        assert_eq!(config.git_revision.as_deref(), Some("abc123"));
    }

    #[test]
    fn disable_ssl_is_any_non_blank_value() {
        assert!(
            config(&[("SECRET_KEY_BASE", "abc"), ("DISABLE_SSL", "false")])
                .unwrap()
                .disable_ssl
        );
        assert!(
            !config(&[("SECRET_KEY_BASE", "abc"), ("DISABLE_SSL", " ")])
                .unwrap()
                .disable_ssl
        );
    }

    #[test]
    fn trusted_proxies_are_named_or_left_to_the_default() {
        let proxies = |value: &str| {
            config(&[("SECRET_KEY_BASE", "abc"), ("TRUSTED_PROXIES", value)])
                .map(|config| config.trusted_proxies.map(|nets| nets.len()))
        };
        assert_eq!(proxies(" ").unwrap(), None);
        assert_eq!(proxies("10.0.0.2, 10.1.0.0/16").unwrap(), Some(2));
        assert!(proxies("proxy.internal").is_err());
    }

    #[test]
    fn the_spa_is_on_whatever_the_old_switches_say() {
        let accepts =
            |vars: &[(&str, &str)]| config(&[&[("SECRET_KEY_BASE", "abc")], vars].concat()).is_ok();
        assert!(accepts(&[]));
        for value in ["0", "false", "off", "", "1", "garbage"] {
            for default in ["classic", "next", "", "garbage"] {
                assert!(
                    accepts(&[("SPA_ENABLED", value), ("SPA_DEFAULT", default)]),
                    "{value:?}/{default:?}"
                );
            }
        }
    }

    #[test]
    fn vapid_keys_must_not_be_blank() {
        let config = config(&[
            ("SECRET_KEY_BASE", "abc"),
            ("VAPID_PUBLIC_KEY", ""),
            ("VAPID_PRIVATE_KEY", " "),
        ])
        .unwrap();
        assert_eq!(
            (config.vapid_public_key, config.vapid_private_key),
            (None, None)
        );
    }

    #[test]
    fn vapid_subject_matches_smartfire() {
        let subject = |vars: &[(&str, &str)]| {
            config(&[&[("SECRET_KEY_BASE", "abc")], vars].concat())
                .unwrap()
                .vapid_subject
        };
        assert_eq!(
            subject(&[
                ("VAPID_SUBJECT", "mailto:ops@example.com"),
                ("TLS_DOMAIN", "chat.example.com")
            ]),
            "mailto:support@smartdata.net"
        );
        assert_eq!(
            subject(&[("TLS_DOMAIN", " , chat.example.com,other.example.com")]),
            "mailto:support@smartdata.net"
        );
        assert_eq!(
            subject(&[("VAPID_SUBJECT", " ")]),
            "mailto:support@smartdata.net"
        );
    }

    #[test]
    fn storage_overrides() {
        let config = config(&[
            ("SECRET_KEY_BASE", "abc"),
            ("CAMPFIRE_STORAGE_PATH", "/rails/storage"),
            ("CAMPFIRE_FILES_PATH", "/seed/storage"),
        ])
        .unwrap();
        assert_eq!(
            config.storage.database,
            PathBuf::from("/rails/storage/db/production.sqlite3")
        );
        assert_eq!(config.storage.files, PathBuf::from("/seed/storage"));
    }
}

#[cfg(test)]
mod oauth_tests {
    use super::*;
    #[test]
    fn oauth_availability_requires_switch_and_configured_https_or_development_localhost() {
        let config = |url: Option<&str>, switch: Option<&str>, environment: &str| {
            Config::from_lookup(|key| match key {
                "SECRET_KEY_BASE" => Some("fixture".into()),
                "APP_URL" => url.map(str::to_owned),
                "SMARTFIRE_MCP_OAUTH" => switch.map(str::to_owned),
                "RAILS_ENV" => Some(environment.into()),
                _ => None,
            })
            .unwrap()
        };
        assert!(
            config(None, Some("1"), "production")
                .oauth_issuer()
                .is_none()
        );
        for switch in [
            Some("0"),
            Some("off"),
            Some("false"),
            Some("no"),
            Some(" FALSE "),
            Some(" Off "),
            Some(" NO "),
            Some(" 0 "),
        ] {
            assert!(
                config(Some("https://smartfire.example"), switch, "production")
                    .oauth_issuer()
                    .is_none()
            );
        }
        for switch in [
            None,
            Some(""),
            Some(" "),
            Some("1"),
            Some("true"),
            Some("on"),
            Some("yes"),
            Some("unknown"),
        ] {
            assert_eq!(
                config(Some("https://smartfire.example"), switch, "production")
                    .oauth_issuer()
                    .as_deref(),
                Some("https://smartfire.example")
            );
        }
        assert_eq!(
            config(Some("https://smartfire.example/"), Some("1"), "production")
                .oauth_issuer()
                .as_deref(),
            Some("https://smartfire.example")
        );
        assert!(
            config(Some("http://smartfire.example"), Some("1"), "development")
                .oauth_issuer()
                .is_none()
        );
        assert!(
            config(Some("http://localhost:4305"), Some("1"), "production")
                .oauth_issuer()
                .is_none()
        );
        assert_eq!(
            config(Some("http://localhost:4305"), Some("1"), "development")
                .oauth_issuer()
                .as_deref(),
            Some("http://localhost:4305")
        );
    }
}
