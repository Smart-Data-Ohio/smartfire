//! Ports of `reference/test/models/**`, run against the reference fixtures.

mod account_test;
mod activity_item_test;
mod agent_access_model_test;
mod agent_approval_cases_test;
mod agent_approval_test;
mod agent_assignment_cases_test;
mod agent_bot_cases_test;
mod agent_budget_cases_test;
mod agent_cases_test;
mod agent_cleanup_test;
mod agent_context_test;
mod agent_credential_cases_test;
mod agent_delivery_cases_test;
mod agent_delivery_test;
mod agent_direct_messages_test;
mod agent_dispatcher_cases_test;
mod agent_event_access_test;
mod agent_event_cases_test;
mod agent_event_polling_test;
mod agent_grant_cases_test;
mod agent_lifecycle_test;
mod agent_next_cases_test;
mod agent_peer_callbacks_test;
mod agent_posting_test;
mod agent_presence_slash_cases_test;
mod agent_record_test;
mod agent_recorder_cost_test;
mod agent_security_lifecycle_cases_test;
mod agent_slash_command_test;
mod agent_step_cases_test;
mod agent_step_test;
mod agent_streaming_cases_test;
mod agent_streaming_test;
mod agent_ui_owner_test;
mod agent_user_removal_test;
mod agent_work_events_test;
mod agent_work_payload_cases_test;
mod agent_work_test;
mod agent_working_presence_test;
mod announcement_test;
mod assistant_controls_test;
mod audit_log_test;
mod board_automations_test;
mod board_catalog_test;
mod board_sla_nudge_test;
mod board_tag_assignment_test;
mod board_test;
mod bot_avatar_test;
mod bot_webhook_fanout_test;
mod calendar_dispatch_test;
mod calendar_event_test;
mod callbacks_test;
mod channel_thread_test;
mod channel_webhook_test;
mod differential_test;
mod direct_room_test;
mod first_run_test;
mod fixtures_test;
mod forwarder_test;
mod huddle_afk_test;
mod huddle_cutover_test;
mod huddle_domain_lifecycle_sequences_test;
mod huddle_grant_sequences_test;
mod huddle_grant_test;
mod huddle_invitation_job_test;
mod huddle_invitation_sequences_test;
mod huddle_invitations_test;
mod huddle_join_push_sequences_test;
mod huddle_membership_creation_test;
mod huddle_notices_test;
mod huddle_notifier_sequences_test;
mod huddle_observed_matrix_test;
mod huddle_query_assertions_test;
mod huddle_revocation_test;
mod huddle_ring_generations_test;
mod huddle_ring_policy_seam_test;
mod huddle_ring_revocation_test;
mod huddle_user_limit_test;
mod keyword_alert_test;
mod length_limits_test;
mod list_pages_test;
mod mail_merge_test;
mod membership_test;
mod message_activity_test;
mod message_edit_test;
mod message_limits_test;
mod message_mentions_test;
mod message_notified_test;
mod message_pin_test;
mod message_reference_test;
mod message_test;
mod named_calendar_status_test;
mod named_policy_test;
mod named_push_gating_test;
mod notification_policy_test;
mod notification_push_test;
mod oauth_test;
mod personal_agent_access_test;
mod personal_agent_review_test;
mod poll_test;
mod private_thread_test;
mod push_test;
mod retention_test;
mod revision_write_test;
mod rich_text_failure_test;
mod room_category_test;
mod room_creation_key_test;
mod room_delete_test;
mod room_test;
mod round2_test;
mod save_touches_test;
mod saved_item_test;
mod scheduled_message_test;
mod search_query_test;
mod session_test;
mod slack_import_test;
mod slack_test;
mod soundboard_test;
mod stage_audience_budget_test;
mod status_settings_write_test;
mod sticker_test;
mod two_factor_rollback_test;
mod two_factor_test;
mod unicode_casing_parity_test;
mod user_block_test;
mod user_device_test;
mod user_star_test;
mod user_test;
mod work_mutations_test;
mod work_read_test;
mod work_recorder_review_test;
mod work_thread_link_test;
mod workspace_invite_test;
mod workspace_presence_lease_test;
mod ws12_agent_named_test;
mod ws12_generic_recorder_test;
mod ws12_handoff_named_test;
mod ws12_recorder_race_test;
mod ws12_recorder_remaining_test;
mod ws17_case_guard_test;
mod ws17_endpoint_review_test;
mod ws17_review_test;

use std::sync::Arc;

use crate::fixtures::{self, identify};
use crate::rich_text::BasicRichText;
use crate::{Config, Connection, Database, Env, Event, RecordingSink, Result, TestClock, Tx};

/// A database loaded with the fixtures, a recording event sink and a controllable clock
/// (`fixtures :all` plus `ActiveSupport::Testing::TimeHelpers`).
pub struct TestDb {
    pub db: Database,
    pub sink: RecordingSink,
    pub clock: TestClock,
    _dir: tempfile::TempDir,
}

impl TestDb {
    pub fn new() -> Self {
        Self::with_clock(TestClock::new(), 4)
    }

    /// Fixtures loaded with `clock` and BCrypt cost `bcrypt_cost` for their password digests.
    pub fn with_clock(clock: TestClock, bcrypt_cost: u32) -> Self {
        Self::with_clock_and_origin(clock, bcrypt_cost, "http://example.com")
    }

    pub fn with_clock_and_origin(clock: TestClock, bcrypt_cost: u32, origin: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let sink = RecordingSink::new();
        let env = Env {
            clock: Arc::new(clock.clone()),
            sink: Arc::new(sink.clone()),
            rich_text: Arc::new(BasicRichText),
            bcrypt_cost: 4,
            default_url_origin: origin.into(),
            ..Default::default()
        };
        let mut config = Config::new(dir.path().join("test.sqlite3"));
        config.readers = 2;
        config.environment = "test".into();
        let db = Database::open(config, env).unwrap();
        db.write_blocking(move |tx| {
            let options = fixtures::Options {
                now: tx.now(),
                bcrypt_cost,
            };
            fixtures::load(tx.conn(), &fixtures::reference_dir(), &options)
        })
        .unwrap();
        Self {
            db,
            sink,
            clock,
            _dir: dir,
        }
    }

    pub fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T> + Send + 'static,
    ) -> T {
        self.db.write_blocking(f).unwrap()
    }

    pub fn try_write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.db.write_blocking(f)
    }

    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> T {
        self.db.read_blocking(f).unwrap()
    }

    pub fn configure_writer<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection, &Env) -> Result<T> + Send + 'static,
    ) -> T {
        self.db.configure_writer_blocking(f).unwrap()
    }

    pub fn read_with_connection<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> T {
        self.db.read_with_connection_blocking(f).unwrap()
    }

    pub fn now(&self) -> crate::Timestamp {
        crate::Clock::now(&self.clock)
    }

    pub fn events(&self) -> Vec<Event> {
        self.sink.events()
    }

    /// Another handle on the same database file, with its own writer connection, as a second
    /// process (another Puma worker, the periodic runner) would have: for claims that must hold
    /// across processes. It shares this one's clock and event sink.
    pub fn another_process(&self) -> Database {
        let env = Env {
            clock: Arc::new(self.clock.clone()),
            sink: Arc::new(self.sink.clone()),
            rich_text: Arc::new(BasicRichText),
            bcrypt_cost: 4,
            ..Env::default()
        };
        let mut config = Config::new(self.db.path());
        config.readers = 1;
        config.prepare = false;
        Database::open(config, env).unwrap()
    }

    /// `travel_to Membership::Connectable::CONNECTION_TTL.from_now + 1`
    pub fn travel(&self, seconds: i64) {
        self.clock.travel(jiff::SignedDuration::from_secs(seconds));
    }
}

/// Golden vectors from our Rails (`bin/rails runner` in the reference image):
/// `User.digest_bot_token("BenderToken1")`, the bender fixture's `bot_token_digest`.
pub const BENDER_TOKEN_DIGEST: &str =
    "eca7c1486ccaf098cc637f7f8e48cad465ac9f14a4da3b2287e0f5addc62a4c2";

/// A fixture's id, by label.
pub fn id(label: &str) -> i64 {
    identify(label)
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
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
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

mod slash_commands_test;

mod agent_next2_cases_test;
mod board_automation_review_casts_test;
mod board_automation_review_races_test;

mod agent_budget_notice_reader_test;

mod agent_capability_batch_test;

mod agent_event_clock_test;
mod cutover_drive_attachment_test;

mod workspace_category_test;

mod message_group_mentions_test;
