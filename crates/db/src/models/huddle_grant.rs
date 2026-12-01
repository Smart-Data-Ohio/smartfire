//! Authorization and liveness from `app/models/huddle_grant.rb`.
//! Presence, invitations and leave/call-ended effects are described after commit.
use jiff::SignedDuration;
use rails_compat::unicode;
use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::models::huddle_cleanup::HuddleCleanup;
use crate::models::room_delete::HuddleConfig;
use crate::sql::query_all;
use crate::{CachedStatements, Connection, Errors, Event, Job, Result, Timestamp, Tx};

pub const IN_CALL_WINDOW: i64 = 20;
pub const SEEN_TOUCH_INTERVAL: i64 = 10;

#[derive(Clone, Copy)]
enum Admission {
    Regular,
    AfkMove,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HuddleGrant {
    pub id: i64,
    pub identity: String,
    pub room_name: String,
    pub session_id: i64,
    pub user_id: i64,
    pub membership_id: i64,
    pub room_id: i64,
    pub stage_role: Option<String>,
    pub server_muted: bool,
    pub last_issued_at: Option<Timestamp>,
    pub last_seen_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PresenceJob {
    pub grant_id: i64,
}
impl Job for PresenceJob {
    const CLASS: &'static str = "Huddle::BroadcastPresenceJob";
}
#[derive(Debug, Serialize, Deserialize)]
pub struct JoinNoticeJob {
    pub grant_id: i64,
}
impl Job for JoinNoticeJob {
    const CLASS: &'static str = "Huddle::JoinNoticeJob";
}

impl HuddleGrant {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get("id")?,
            identity: r.get("identity")?,
            room_name: r.get("room_name")?,
            session_id: r.get("session_id")?,
            user_id: r.get("user_id")?,
            membership_id: r.get("membership_id")?,
            room_id: r.get("room_id")?,
            stage_role: r.get("stage_role")?,
            server_muted: r.get("server_muted")?,
            last_issued_at: r.get("last_issued_at")?,
            last_seen_at: r.get("last_seen_at")?,
            revoked_at: r.get("revoked_at")?,
            created_at: r.get("created_at")?,
            updated_at: r.get("updated_at")?,
        })
    }
    /// Rows by id, for batch preloads (missing ids are skipped).
    pub fn for_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        query_all(
            conn,
            "SELECT * FROM huddle_grants WHERE id IN (SELECT value FROM json_each(?))",
            [serde_json::json!(ids).to_string()],
            Self::from_row,
        )
    }

    pub fn find_by_id(conn: &Connection, id: i64) -> Result<Option<Self>> {
        Ok(conn
            .query_row_cached(
                "SELECT * FROM huddle_grants WHERE id=?",
                [id],
                Self::from_row,
            )
            .optional()?)
    }
    pub fn find_by_coordinates(
        conn: &Connection,
        identity: &str,
        room_name: &str,
    ) -> Result<Option<Self>> {
        Ok(conn
            .query_row_cached(
                "SELECT * FROM huddle_grants WHERE identity=? AND room_name=? LIMIT 1",
                params![identity, room_name],
                Self::from_row,
            )
            .optional()?)
    }
    pub fn authorization_payload(&self) -> serde_json::Value {
        serde_json::json!({"grant_id": self.id, "room_name": self.room_name, "identity": self.identity})
    }
    pub fn revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
    pub fn in_call(&self, now: Timestamp) -> bool {
        self.last_seen_at
            .is_some_and(|at| at > now.ago(SignedDuration::from_secs(IN_CALL_WINDOW)))
    }
    fn validate(&self, conn: &Connection) -> Result<()> {
        let mut errors = Errors::default();
        if self.identity.chars().all(char::is_whitespace) {
            errors.add("identity", "can't be blank");
        }
        if self.room_name.chars().all(char::is_whitespace) {
            errors.add("room_name", "can't be blank");
        }
        if conn.query_row_cached(
            "SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE identity=? AND id!=?)",
            params![self.identity, self.id],
            |r| r.get::<_, bool>(0),
        )? {
            errors.add("identity", "has already been taken");
        }
        errors.into_result()
    }
    /// Re-read coordinates under SQLite's immediate transaction. Rails' issue!
    /// commits the grant before after_issued! creates or refreshes invitations.
    pub fn issue(
        tx: &mut Tx<'_>,
        session_id: i64,
        membership_id: i64,
        room_id: i64,
        config: &HuddleConfig,
    ) -> Result<Self> {
        Self::issue_with_admission(
            tx,
            session_id,
            membership_id,
            room_id,
            config,
            Admission::Regular,
        )
    }

    fn issue_with_admission(
        tx: &mut Tx<'_>,
        session_id: i64,
        membership_id: i64,
        room_id: i64,
        config: &HuddleConfig,
        admission: Admission,
    ) -> Result<Self> {
        for attempt in 0..3 {
            let result = tx.savepoint(|tx| {
                Self::issue_once(tx, session_id, membership_id, room_id, config, admission)
            });
            if result
                .as_ref()
                .is_err_and(|error| error.is_record_not_unique())
                && attempt < 2
            {
                continue;
            }
            let (grant, previous_issue) = result?;
            let issued = grant.clone();
            tx.after_commit(move |tx| {
                crate::models::huddle_invitations::after_issued(tx, &issued, previous_issue)?;
                crate::models::huddle_effects::broadcast_presence(tx, issued.room_id);
                Ok(())
            });
            return Ok(grant);
        }
        unreachable!()
    }

    fn issue_once(
        tx: &mut Tx<'_>,
        session_id: i64,
        membership_id: i64,
        expected_room_id: i64,
        config: &HuddleConfig,
        admission: Admission,
    ) -> Result<(Self, Option<Timestamp>)> {
        let candidate: Option<(i64, i64, Option<String>, bool)> = tx.conn().query_row_cached(
            "SELECT u.id,r.id,CASE WHEN r.type='Rooms::Stage' THEN m.stage_role END,m.server_muted_at IS NOT NULL FROM sessions s JOIN users u ON u.id=s.user_id AND u.status=0 AND u.role!=2 JOIN memberships m ON m.id=? AND m.room_id=? AND m.user_id=u.id JOIN rooms r ON r.id=m.room_id AND r.deleted_at IS NULL WHERE s.id=?",
            params![membership_id, expected_room_id, session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).optional()?;
        let Some((user_id, room_id, stage_role, server_muted)) = candidate else {
            return Err(crate::Error::Other("HuddleGrant::Ineligible".into()));
        };
        if matches!(admission, Admission::Regular) {
            Self::check_capacity(tx, room_id, user_id)?;
        }
        let grants = query_all(
            tx.conn(),
            "SELECT * FROM huddle_grants WHERE session_id=? AND revoked_at IS NULL AND ((room_id=? AND membership_id!=?) OR (room_id!=? AND last_seen_at>?)) ORDER BY id",
            params![
                session_id,
                room_id,
                membership_id,
                room_id,
                tx.now().ago(SignedDuration::from_secs(IN_CALL_WINDOW))
            ],
            Self::from_row,
        )?;
        for mut grant in grants {
            grant.revoke(tx, true, config)?;
        }
        let existing = tx.conn().query_row_cached("SELECT * FROM huddle_grants WHERE session_id=? AND membership_id=? AND revoked_at IS NULL LIMIT 1", params![session_id, membership_id], Self::from_row).optional()?;
        if let Some(mut grant) = existing {
            if grant.stage_role == stage_role && grant.server_muted == server_muted {
                grant.validate(tx.conn())?;
                let now = tx.now();
                tx.conn().execute_cached(
                    "UPDATE huddle_grants SET last_issued_at=?,updated_at=? WHERE id=?",
                    params![now, now, grant.id],
                )?;
                return Ok((
                    Self::find_by_id(tx.conn(), grant.id)?.unwrap(),
                    grant.last_issued_at,
                ));
            }
            grant.revoke(tx, true, config)?;
        }
        let secret = config
            .api_secret
            .as_deref()
            .ok_or_else(|| crate::Error::Other("LIVEKIT_API_SECRET is missing".into()))?;
        let identity = Self::new_identity();
        let room_name = rails_compat::jwt::livekit::room_name(secret, room_id);
        let now = tx.now();
        let id = tx.conn().query_row_cached("INSERT INTO huddle_grants(identity,room_name,session_id,user_id,membership_id,room_id,stage_role,server_muted,last_issued_at,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?) RETURNING id", params![identity, room_name, session_id, user_id, membership_id, room_id, stage_role, server_muted, now, now, now], |r| r.get(0))?;
        Ok((Self::find_by_id(tx.conn(), id)?.unwrap(), None))
    }

    fn new_identity() -> String {
        let bytes: [u8; 32] = rand::random();
        format!(
            "campfire-participant-{}",
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        )
    }

    /// Replace role-bound grants atomically, retaining admitted users' slots for reconnect.
    pub(crate) fn replace_for_membership(
        tx: &mut Tx<'_>,
        id: i64,
        config: &HuddleConfig,
    ) -> Result<()> {
        let member = crate::Membership::find(tx.conn(), id)?;
        let mut grants = query_all(
            tx.conn(),
            "SELECT * FROM huddle_grants WHERE membership_id=? AND revoked_at IS NULL ORDER BY id",
            [id],
            Self::from_row,
        )?;
        let now = tx.now();
        let since = now.ago(SignedDuration::from_secs(IN_CALL_WINDOW));
        for grant in &mut grants {
            grant.revoke(tx, true, config)?;
        }
        for grant in grants
            .into_iter()
            .filter(|grant| grant.in_call(now) || grant.last_issued_at.is_some_and(|at| at > since))
        {
            tx.conn().execute_cached(
                "INSERT INTO huddle_grants(identity,room_name,session_id,user_id,membership_id,room_id,stage_role,server_muted,last_issued_at,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                params![Self::new_identity(), grant.room_name, grant.session_id, grant.user_id, member.id, member.room_id, member.stage_role, member.server_muted_at.is_some(), now, now, now],
            )?;
        }
        Ok(())
    }

    /// The existing presence poll releases expired stage slots in rooms the viewer can see.
    pub fn expire_stage_reservations(tx: &mut Tx<'_>, viewer_id: i64) -> Result<()> {
        let since = tx.now().ago(SignedDuration::from_secs(IN_CALL_WINDOW));
        let grants = query_all(
            tx.conn(),
            "SELECT g.* FROM huddle_grants g JOIN rooms r ON r.id=g.room_id WHERE r.type='Rooms::Stage' AND r.deleted_at IS NULL AND g.revoked_at IS NULL AND (g.last_issued_at IS NOT NULL OR g.last_seen_at IS NOT NULL) AND (g.last_issued_at IS NULL OR g.last_issued_at<=?) AND (g.last_seen_at IS NULL OR g.last_seen_at<=?) AND EXISTS(SELECT 1 FROM memberships m WHERE m.room_id=r.id AND m.user_id=?) ORDER BY g.id",
            params![since, since, viewer_id],
            Self::from_row,
        )?;
        for mut grant in grants {
            grant.mark_out_of_call(tx, Some(since))?;
        }
        Ok(())
    }

    fn check_capacity(tx: &Tx<'_>, room_id: i64, user_id: i64) -> Result<()> {
        let room = crate::Room::find(tx.conn(), room_id)?;
        if let Some(limit) = room.voice_user_limit
            && !room.stage()
            && !crate::User::find(tx.conn(), user_id)?.can_administer(Some(room.creator_id), false)
        {
            // Presence and live reservations hold one slot per user, including other devices.
            // Issuance and gateway admission both check under the immediate write transaction.
            let since = tx.now().ago(SignedDuration::from_secs(IN_CALL_WINDOW));
            let (count, rejoining): (i64, bool) = tx.conn().query_row_cached(
                "SELECT COUNT(DISTINCT user_id),COALESCE(MAX(user_id=?),0) FROM huddle_grants WHERE room_id=? AND revoked_at IS NULL AND (last_seen_at>? OR last_issued_at>?)",
                params![user_id, room_id, since, since],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if count >= limit && !rejoining {
                return Err(crate::Error::HuddleRoomFull);
            }
        }
        if room.stage() {
            let exempt: bool = tx.conn().query_row_cached(
                "SELECT EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.room_id=? AND m.user_id=? AND (m.stage_role IN ('host','speaker') OR u.role=1 OR u.id=?))",
                params![room_id, user_id, room.creator_id], |row| row.get(0),
            )?;
            if !exempt {
                let (_, occupied, rejoining) =
                    Self::stage_audience_usage(tx.conn(), room_id, user_id, tx.now())?;
                if occupied >= Self::stage_audience_budget(tx.conn())? && !rejoining {
                    return Err(crate::Error::StageAudienceFull);
                }
            }
        }
        Ok(())
    }

    pub fn stage_audience_budget(conn: &Connection) -> Result<i64> {
        Ok(crate::Account::first(conn)?
            .map_or(super::account::DEFAULT_STAGE_AUDIENCE_BUDGET, |account| {
                account.settings().stage_audience_budget()
            }))
    }

    /// Distinct listeners present, occupying a slot, and whether this user already has a slot.
    /// Pending tokens reserve a slot for the same window as voice room admission.
    pub fn stage_audience_usage(
        conn: &Connection,
        room_id: i64,
        user_id: i64,
        now: Timestamp,
    ) -> Result<(i64, i64, bool)> {
        let since = now.ago(SignedDuration::from_secs(IN_CALL_WINDOW));
        Ok(conn.query_row_cached(
            "SELECT COUNT(DISTINCT CASE WHEN g.last_seen_at>? THEN g.user_id END),COUNT(DISTINCT g.user_id),COALESCE(MAX(g.user_id=?),0) FROM huddle_grants g JOIN memberships m ON m.id=g.membership_id AND m.room_id=g.room_id AND m.user_id=g.user_id JOIN users u ON u.id=g.user_id JOIN rooms r ON r.id=g.room_id WHERE g.room_id=? AND m.stage_role='listener' AND u.role!=1 AND u.id!=r.creator_id AND g.revoked_at IS NULL AND (g.last_seen_at>? OR g.last_issued_at>?)",
            params![since, user_id, room_id, since, since],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    }

    pub fn authorized(&self, conn: &Connection) -> Result<bool> {
        if self.revoked() {
            return Ok(false);
        }
        Ok(conn.query_row_cached(
            "SELECT EXISTS(SELECT 1 FROM users u JOIN sessions s ON s.user_id=u.id AND s.id=? JOIN memberships m ON m.user_id=u.id AND m.id=? AND m.room_id=? JOIN rooms r ON r.id=m.room_id AND r.deleted_at IS NULL WHERE u.id=? AND u.status=0 AND u.role!=2 AND (r.type!='Rooms::Stage' OR m.stage_role IS ?) AND (m.server_muted_at IS NOT NULL)=?)",
            params![self.session_id, self.membership_id, self.room_id, self.user_id, self.stage_role, self.server_muted], |r| r.get(0),
        )?)
    }
    /// Fast reads belong to the caller; re-read here before any write, as Rails' with_lock does.
    pub fn authorize_or_revoke(
        tx: &mut Tx<'_>,
        id: i64,
        config: &HuddleConfig,
    ) -> Result<Option<Self>> {
        let Some(mut grant) = Self::find_by_id(tx.conn(), id)? else {
            return Ok(None);
        };
        if grant.authorized(tx.conn())? {
            return Ok(Some(grant));
        }
        grant.revoke(tx, true, config)?;
        Ok(None)
    }
    pub fn revoke(
        &mut self,
        tx: &mut Tx<'_>,
        create_cleanup: bool,
        config: &HuddleConfig,
    ) -> Result<()> {
        // Re-read for idempotence even if the caller retained a stale object.
        let Some(current) = Self::find_by_id(tx.conn(), self.id)? else {
            return Ok(());
        };
        *self = current;
        if self.revoked() {
            return Ok(());
        }
        self.validate(tx.conn())?;
        let now = tx.now();
        tx.conn().execute_cached(
            "UPDATE huddle_grants SET revoked_at=?,updated_at=? WHERE id=?",
            params![now, now, self.id],
        )?;
        self.revoked_at = Some(now);
        self.updated_at = now;
        if create_cleanup {
            HuddleCleanup::create_participant_removal(
                tx,
                self.id,
                &self.room_name,
                &self.identity,
                config.admin_configured,
            )?;
        }
        // Stage's last-grant callback runs synchronously inside this revocation transaction.
        let last_stage_grant: bool = tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM rooms r WHERE r.id=? AND r.type='Rooms::Stage' AND r.deleted_at IS NULL AND NOT EXISTS(SELECT 1 FROM huddle_grants g WHERE g.room_id=r.id AND g.membership_id=? AND g.revoked_at IS NULL))", params![self.room_id, self.membership_id], |r| r.get(0))?;
        if last_stage_grant {
            Self::end_streams_for_membership(tx, self.room_id, self.membership_id)?;
        }
        crate::models::huddle_effects::broadcast_presence(tx, self.room_id);
        let id = self.id;
        tx.after_commit(move |tx| {
            if let Some(grant) =
                Self::find_by_id(tx.conn(), id)?.filter(|grant| grant.in_call(tx.now()))
            {
                crate::models::huddle_notices::call_ended(tx, &grant)?;
                crate::models::huddle_notices::notify_leave(tx, &grant)?;
            }
            Ok(())
        });
        Ok(())
    }
    pub(crate) fn end_streams_for_membership(
        tx: &mut Tx<'_>,
        room_id: i64,
        membership_id: i64,
    ) -> Result<()> {
        super::stream::Stream::end_for_membership(tx, room_id, membership_id)
    }

    fn revoke_scope(
        tx: &mut Tx<'_>,
        column: &str,
        id: i64,
        create_cleanup: bool,
        config: &HuddleConfig,
    ) -> Result<()> {
        // Column names are constants from the four public scoped operations below.
        let grants = query_all(
            tx.conn(),
            &format!(
                "SELECT * FROM huddle_grants WHERE {column}=? AND revoked_at IS NULL ORDER BY id"
            ),
            [id],
            Self::from_row,
        )?;
        for mut grant in grants {
            grant.revoke(tx, create_cleanup, config)?;
        }
        Ok(())
    }
    pub fn revoke_for_membership(tx: &mut Tx<'_>, id: i64, config: &HuddleConfig) -> Result<()> {
        Self::revoke_scope(tx, "membership_id", id, true, config)
    }
    pub fn revoke_for_session(tx: &mut Tx<'_>, id: i64, config: &HuddleConfig) -> Result<()> {
        Self::revoke_scope(tx, "session_id", id, true, config)
    }
    pub fn revoke_for_user(tx: &mut Tx<'_>, id: i64, config: &HuddleConfig) -> Result<()> {
        Self::revoke_scope(tx, "user_id", id, true, config)
    }
    pub(crate) fn stored_room_names(conn: &Connection, id: i64) -> Result<Vec<String>> {
        let mut names: Vec<String> = query_all(
            conn,
            "SELECT DISTINCT room_name FROM huddle_grants WHERE room_id=? ORDER BY id",
            [id],
            |row| row.get(0),
        )?;
        names.retain(|name| !name.chars().all(char::is_whitespace));
        Ok(names)
    }

    pub fn revoke_for_room(tx: &mut Tx<'_>, id: i64, config: &HuddleConfig) -> Result<()> {
        let mut names = Self::stored_room_names(tx.conn(), id)?;
        if let Some(name) = config
            .api_secret
            .as_deref()
            .map(|secret| rails_compat::jwt::livekit::room_name(secret, id))
            && !names.contains(&name)
        {
            names.push(name);
        }
        Self::revoke_scope(tx, "room_id", id, false, config)?;
        for name in names {
            HuddleCleanup::create_room_deletion(tx, &name, config.admin_configured)?;
        }
        Ok(())
    }
    pub fn record_seen(&mut self, tx: &mut Tx<'_>) -> Result<bool> {
        Self::check_capacity(tx, self.room_id, self.user_id)?;
        let now = tx.now();
        if self
            .last_seen_at
            .is_some_and(|at| at > now.ago(SignedDuration::from_secs(SEEN_TOUCH_INTERVAL)))
        {
            return Ok(false);
        }
        let first_seen = !self.in_call(now);
        tx.conn().execute_cached(
            "UPDATE huddle_grants SET last_seen_at=? WHERE id=?",
            params![now, self.id],
        )?;
        self.last_seen_at = Some(now);
        let banner_invitations = tx.env().huddle_banner_invitations.clone();
        let room_id = self.room_id;
        let user_id = self.user_id;
        tx.on_commit_success(move || {
            banner_invitations.mark_joined(room_id, user_id);
        });
        if first_seen {
            if crate::Account::first(tx.conn())?
                .is_some_and(|account| account.settings().afk_policy().room_id.is_some())
            {
                self.record_activity(tx)?;
            }
            tx.emit_after_commit(Event::job(&PresenceJob { grant_id: self.id }));
            let another: bool = tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE id!=? AND room_id=? AND user_id=? AND revoked_at IS NULL AND last_seen_at>?)", params![self.id, self.room_id, self.user_id, now.ago(SignedDuration::from_secs(IN_CALL_WINDOW))], |r| r.get(0))?;
            if !another {
                tx.emit_after_commit(Event::job(&JoinNoticeJob { grant_id: self.id }));
            }
        }
        Ok(true)
    }

    /// `updated_at` is the activity clock of a live grant. Issuance starts a new baseline;
    /// gateway sightings only change `last_seen_at`. No microphone state enters this decision.
    pub fn record_activity(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        let now = tx.now();
        if self.updated_at <= now.ago(SignedDuration::from_secs(SEEN_TOUCH_INTERVAL)) {
            tx.conn().execute_cached(
                "UPDATE huddle_grants SET updated_at=? WHERE id=?",
                params![now, self.id],
            )?;
            self.updated_at = now;
        }
        Ok(())
    }

    pub fn move_if_idle(&mut self, tx: &mut Tx<'_>, config: &HuddleConfig) -> Result<bool> {
        let Some(account) = crate::Account::first(tx.conn())? else {
            return Ok(false);
        };
        let policy = account.settings().afk_policy();
        let Some(room_id) = policy.room_id else {
            return Ok(false);
        };
        if self.revoked()
            || !self.in_call(tx.now())
            || self.room_id == room_id
            || self.stage_role.as_deref() == Some("listener")
            || self.updated_at
                > tx.now()
                    .ago(SignedDuration::from_secs(policy.timeout_minutes * 60))
            || !self.authorized(tx.conn())?
        {
            return Ok(false);
        }
        let source = crate::Room::find(tx.conn(), self.room_id)?;
        if !source.voice() && !source.stage() {
            return Ok(false);
        }
        if source.stage() && !matches!(self.stage_role.as_deref(), Some("speaker" | "host")) {
            return Ok(false);
        }
        let Some(room) = crate::Room::find_by_id(tx.conn(), room_id)?
            .filter(|room| room.voice() && !room.deleted())
        else {
            return Ok(false);
        };
        let Some(member) =
            crate::Membership::find_by_room_and_user(tx.conn(), room_id, self.user_id)?
        else {
            return Ok(false);
        };
        self.revoke(tx, true, config)?;
        // Reserve this session's destination before notifying it. Ordinary issuance and the
        // gateway can reuse the slot for IN_CALL_WINDOW seconds, then capacity applies again.
        Self::issue_with_admission(
            tx,
            self.session_id,
            member.id,
            room_id,
            config,
            Admission::AfkMove,
        )?;
        tx.emit_after_commit(Event::broadcast(&super::huddle_effects::AfkMoved {
            user_id: self.user_id,
            identity: self.identity.clone(),
            source_room_id: self.room_id,
            room_id,
            room_name: room.name.unwrap_or_default(),
            timeout_minutes: policy.timeout_minutes,
        }));
        Ok(true)
    }
    pub fn mark_out_of_call(
        &mut self,
        tx: &mut Tx<'_>,
        seen_after: Option<Timestamp>,
    ) -> Result<bool> {
        if self
            .last_seen_at
            .is_some_and(|seen| seen_after.is_some_and(|floor| seen > floor))
        {
            return Ok(false);
        }
        // An explicit leave also releases an issued slot before the first sighting.
        let released = tx.conn().execute_cached(
            "UPDATE huddle_grants SET last_issued_at=NULL WHERE id=? AND last_issued_at IS NOT NULL AND (? IS NULL OR last_issued_at<=?) AND room_id IN (SELECT id FROM rooms WHERE voice_user_limit IS NOT NULL OR type='Rooms::Stage')",
            params![self.id, seen_after, seen_after],
        )? > 0;
        if released {
            self.last_issued_at = None;
        }
        if self.last_seen_at.is_none() {
            if released {
                crate::models::huddle_effects::broadcast_presence(tx, self.room_id);
            }
            // Explicit leave (`seen_after.is_none()`) before the gateway's first sighting still
            // resolves any DM invitation emitted on grant issuance, without toasting insiders.
            if seen_after.is_none() {
                let id = self.id;
                tx.after_commit(move |tx| {
                    if let Some(grant) = Self::find_by_id(tx.conn(), id)? {
                        crate::models::huddle_notices::call_ended_for_grant(tx, &grant)?;
                    }
                    Ok(())
                });
            }
            return Ok(false);
        }
        let was_in_call = self.in_call(tx.now());
        tx.conn().execute_cached(
            "UPDATE huddle_grants SET last_seen_at=NULL WHERE id=?",
            [self.id],
        )?;
        self.last_seen_at = None;
        crate::models::huddle_effects::broadcast_presence(tx, self.room_id);
        let id = self.id;
        if was_in_call {
            tx.after_commit(move |tx| {
                if let Some(grant) = Self::find_by_id(tx.conn(), id)? {
                    crate::models::huddle_notices::call_ended(tx, &grant)?;
                    if !grant.revoked() {
                        crate::models::huddle_notices::notify_leave(tx, &grant)?;
                    }
                }
                Ok(())
            });
        }
        Ok(true)
    }
    pub fn participants_for(
        conn: &Connection,
        room_id: i64,
        now: Timestamp,
    ) -> Result<Vec<crate::User>> {
        query_all(conn, "SELECT DISTINCT u.* FROM users u JOIN huddle_grants g ON g.user_id=u.id WHERE g.room_id=? AND g.revoked_at IS NULL AND g.last_seen_at>?", params![room_id, now.ago(SignedDuration::from_secs(IN_CALL_WINDOW))], crate::models::user::User::from_row).map(|mut users| { users.sort_by_key(|u| unicode::downcase(&u.name)); users })
    }
    /// Rails direct_huddle_recipients: other active humans whose current DM
    /// membership is neither muted nor invisible. No inbox preference shortcut.
    pub fn activity_recipient_ids(&self, conn: &Connection) -> Result<Vec<i64>> {
        query_all(conn,
            "SELECT DISTINCT u.id FROM users u JOIN memberships m ON m.user_id=u.id
             JOIN rooms r ON r.id=m.room_id WHERE r.id=? AND r.type='Rooms::Direct'
             AND u.id!=? AND u.status=0 AND u.role!=2
             AND (m.involvement IS NULL OR m.involvement NOT IN ('nothing','invisible')) ORDER BY u.id",
            params![self.room_id,self.user_id], |row| row.get(0))
    }

    pub fn participant_identities_for(
        conn: &Connection,
        room_id: i64,
        now: Timestamp,
    ) -> Result<std::collections::BTreeMap<i64, Vec<String>>> {
        let rows: Vec<(i64, String)> = query_all(
            conn,
            "SELECT user_id,identity FROM huddle_grants WHERE room_id=? AND revoked_at IS NULL AND last_seen_at>? ORDER BY id",
            params![room_id, now.ago(SignedDuration::from_secs(IN_CALL_WINDOW))],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut result = std::collections::BTreeMap::new();
        for (id, identity) in rows {
            result.entry(id).or_insert_with(Vec::new).push(identity);
        }
        Ok(result)
    }
}
