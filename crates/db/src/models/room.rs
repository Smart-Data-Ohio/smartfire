//! `reference/app/models/room.rb`, `rooms/*.rb` and `room/message_pusher.rb`'s queries.
//!
//! Soft-deleted rooms (`deleted_at` set, see `Room#begin_destroy!`) grant nothing: `user.rooms`
//! and everything read through it (`reachable_messages`, the open-room grants) are `alive`.

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, Row, params};
use sha2::{Digest, Sha256};

use crate::database::Tx;
use crate::error::{Errors, OptionalExt, Result};
use crate::events::Event;
use crate::models::{Agent, Membership, Message, StageRole, User};
use crate::sql::{self, CachedStatements, field, placeholders, query_all, query_one};
use crate::time::Timestamp;

/// The STI `type` column: `app/models/rooms/{open,closed,direct,voice,stage}.rb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum RoomType {
    Open,
    Closed,
    Direct,
    /// A standing voice huddle; membership works like a closed room.
    Voice,
    /// A standing stage huddle with per-member stage roles; the creator is the first host.
    Stage,
}

impl RoomType {
    pub fn class_name(self) -> &'static str {
        match self {
            RoomType::Open => "Rooms::Open",
            RoomType::Closed => "Rooms::Closed",
            RoomType::Direct => "Rooms::Direct",
            RoomType::Voice => "Rooms::Voice",
            RoomType::Stage => "Rooms::Stage",
        }
    }

    pub fn from_class_name(name: &str) -> Option<Self> {
        match name {
            "Rooms::Open" => Some(RoomType::Open),
            "Rooms::Closed" => Some(RoomType::Closed),
            "Rooms::Direct" => Some(RoomType::Direct),
            "Rooms::Voice" => Some(RoomType::Voice),
            "Rooms::Stage" => Some(RoomType::Stage),
            _ => None,
        }
    }

    /// `default_involvement`: "everything" in direct rooms (`Rooms::Direct`), "mentions" in
    /// every other type (`Room`).
    pub fn default_involvement(self) -> &'static str {
        match self {
            RoomType::Direct => "everything",
            _ => "mentions",
        }
    }
}

impl ToSql for RoomType {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.class_name()))
    }
}

impl FromSql for RoomType {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let name = value.as_str()?;
        RoomType::from_class_name(name)
            .ok_or_else(|| FromSqlError::Other(format!("unknown room type {name:?}").into()))
    }
}

/// Who may post in a room. Direct messages always behave as [`PostingMode::Normal`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PostingMode {
    /// Everyone with access to the room.
    #[default]
    Normal,
    /// People only: no agents or bots.
    HumanOnly,
    /// Agents and bots only, workspace administrators included.
    AgentOnly,
    /// Workspace administrators only, not their personal agents.
    AdminOnly,
}

impl PostingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::HumanOnly => "human_only",
            Self::AgentOnly => "agent_only",
            Self::AdminOnly => "admin_only",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "normal" => Some(Self::Normal),
            "human_only" => Some(Self::HumanOnly),
            "agent_only" => Some(Self::AgentOnly),
            "admin_only" => Some(Self::AdminOnly),
            _ => None,
        }
    }

    /// What a refused poster is told.
    pub fn refusal(self) -> &'static str {
        match self {
            Self::Normal => "You can't post in this channel",
            Self::HumanOnly => "Only people can post in this channel",
            Self::AgentOnly => "Only agents can post in this channel",
            Self::AdminOnly => "Only administrators can post in this channel",
        }
    }
}

impl ToSql for PostingMode {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.as_str()))
    }
}

impl FromSql for PostingMode {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let name = value.as_str()?;
        Self::from_name(name)
            .ok_or_else(|| FromSqlError::Other(format!("unknown posting mode {name:?}").into()))
    }
}

/// How an open room grants initial memberships on creation or conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenRoomGrants {
    /// Grant every active non-personal-agent user after commit (`Rooms::Open`'s Rails callback).
    AfterCommit,
    /// Grant every active non-personal-agent user inside the caller's transaction.
    InTransaction,
    /// Grant only explicitly supplied `user_ids`; no automatic workspace-wide grant.
    Explicit,
}

/// Parameters for [`Room::create_with_icon`].
pub struct CreateRoomOptions<'a> {
    pub room_type: RoomType,
    pub name: Option<&'a str>,
    pub icon_name: Option<&'a str>,
    pub creator_id: i64,
    pub user_ids: &'a [i64],
    pub open_grants: OpenRoomGrants,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    pub id: i64,
    pub name: Option<String>,
    pub room_type: RoomType,
    pub creator_id: i64,
    /// Set by `begin_destroy!`; the room is gone for everyone from then on.
    pub deleted_at: Option<Timestamp>,
    pub destroy_enqueued_at: Option<Timestamp>,
    /// Direct rooms only: the hash of the exact member set (`Rooms::Direct.member_key_for`),
    /// unique among alive rooms.
    pub direct_member_key: Option<String>,
    pub icon_name: Option<String>,
    pub inbound_email_token: Option<String>,
    pub pins_changed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub topic: Option<String>,
    pub announcement: bool,
    pub voice_bitrate: Option<i64>,
    pub voice_user_limit: Option<i64>,
    pub workspace_category_id: Option<i64>,
    pub posting_mode: PostingMode,
}

/// `user.rooms`: `has_many :rooms, -> { alive }, through: :memberships` (`app/models/user.rb`).
const SELECT_FOR_USER: &str = r#"SELECT "rooms".* FROM "rooms" INNER JOIN "memberships" ON "rooms"."id" = "memberships"."room_id" WHERE "rooms"."deleted_at" IS NULL AND "memberships"."user_id" = ?"#;

/// `Rooms::Direct::MAX_MEMBERS`: ad hoc group DMs hold at most this many members.
pub const DIRECT_MAX_MEMBERS: usize = 10;

/// The longest name a write may store. Everyone's sidebar loads the names of its rooms.
pub const NAME_LIMIT: usize = 100;

/// Audio targets in bits per second: the existing 48 kbps preset plus Discord tiers.
/// These are room policy, not a promise of codec or device support.
pub const VOICE_BITRATES: [i64; 6] = [48_000, 64_000, 96_000, 128_000, 256_000, 384_000];

/// The huddle client's LiveKit AudioPresets.music target. NULL keeps this default.
pub const DEFAULT_VOICE_BITRATE: i64 = 48_000;

impl Room {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: field(row, "id")?,
            name: field(row, "name")?,
            room_type: field(row, "type")?,
            creator_id: field(row, "creator_id")?,
            deleted_at: field(row, "deleted_at")?,
            destroy_enqueued_at: field(row, "destroy_enqueued_at")?,
            direct_member_key: field(row, "direct_member_key")?,
            icon_name: field(row, "icon_name")?,
            inbound_email_token: field(row, "inbound_email_token")?,
            pins_changed_at: field(row, "pins_changed_at")?,
            created_at: field(row, "created_at")?,
            updated_at: field(row, "updated_at")?,
            topic: field(row, "topic")?,
            announcement: field(row, "announcement")?,
            voice_bitrate: field(row, "voice_bitrate")?,
            voice_user_limit: field(row, "voice_user_limit")?,
            workspace_category_id: field(row, "workspace_category_id")?,
            posting_mode: field(row, "posting_mode")?,
        })
    }

    /// The room's columns as `r_<column>`, for a join that reads its rows with
    /// [`Room::from_prefixed_row`].
    pub(crate) const PREFIXED_COLUMNS: &str = r#""rooms"."id" AS r_id, "rooms"."created_at" AS r_created_at, "rooms"."creator_id" AS r_creator_id, "rooms"."deleted_at" AS r_deleted_at, "rooms"."destroy_enqueued_at" AS r_destroy_enqueued_at, "rooms"."direct_member_key" AS r_direct_member_key, "rooms"."icon_name" AS r_icon_name, "rooms"."inbound_email_token" AS r_inbound_email_token, "rooms"."name" AS r_name, "rooms"."pins_changed_at" AS r_pins_changed_at, "rooms"."type" AS r_type, "rooms"."updated_at" AS r_updated_at, "rooms"."topic" AS r_topic, "rooms"."announcement" AS r_announcement, "rooms"."voice_bitrate" AS r_voice_bitrate, "rooms"."voice_user_limit" AS r_voice_user_limit, "rooms"."workspace_category_id" AS r_workspace_category_id, "rooms"."posting_mode" AS r_posting_mode"#;

    pub(crate) fn from_prefixed_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: field(row, "r_id")?,
            name: field(row, "r_name")?,
            room_type: field(row, "r_type")?,
            creator_id: field(row, "r_creator_id")?,
            deleted_at: field(row, "r_deleted_at")?,
            destroy_enqueued_at: field(row, "r_destroy_enqueued_at")?,
            direct_member_key: field(row, "r_direct_member_key")?,
            icon_name: field(row, "r_icon_name")?,
            inbound_email_token: field(row, "r_inbound_email_token")?,
            pins_changed_at: field(row, "r_pins_changed_at")?,
            created_at: field(row, "r_created_at")?,
            updated_at: field(row, "r_updated_at")?,
            topic: field(row, "r_topic")?,
            announcement: field(row, "r_announcement")?,
            voice_bitrate: field(row, "r_voice_bitrate")?,
            voice_user_limit: field(row, "r_voice_user_limit")?,
            workspace_category_id: field(row, "r_workspace_category_id")?,
            posting_mode: field(row, "r_posting_mode")?,
        })
    }

    /// Unscoped association/maintenance lookup, like Room.find. Access checks use find_for_user.
    pub fn find(conn: &Connection, id: i64) -> Result<Self> {
        Self::find_by_id(conn, id)?.or_not_found("Room")
    }

    pub fn find_by_id(conn: &Connection, id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            r#"SELECT * FROM "rooms" WHERE "rooms"."id" = ? LIMIT 1"#,
            [id],
            Self::from_row,
        )
    }

    /// Unscoped association preload, preserving the same rows as `find_by_id`.
    pub fn for_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        query_all(
            conn,
            r#"SELECT * FROM "rooms" WHERE id IN (SELECT value FROM json_each(?))"#,
            [serde_json::json!(ids).to_string()],
            Self::from_row,
        )
    }

    pub fn all(conn: &Connection) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT * FROM "rooms" WHERE "deleted_at" IS NULL"#,
            [],
            Self::from_row,
        )
    }

    /// Rooms an administrator can select when adding a workspace agent.
    pub fn workspace_agent_choices(
        conn: &Connection,
        admin_id: i64,
        ids: Option<&[i64]>,
    ) -> Result<Vec<Self>> {
        let mut sql = String::from("SELECT * FROM rooms WHERE deleted_at IS NULL AND type != 'Rooms::Direct'
            AND (type = 'Rooms::Open' OR EXISTS (SELECT 1 FROM memberships WHERE room_id = rooms.id AND user_id = ?1))");
        if let Some(ids) = ids {
            sql.push_str(" AND id IN (SELECT value FROM json_each(?2))");
            query_all(
                conn,
                &sql,
                params![admin_id, serde_json::json!(ids).to_string()],
                Self::from_row,
            )
        } else {
            query_all(conn, &sql, [admin_id], Self::from_row)
        }
    }

    /// `Room.opens` / `closeds` / `directs` / `voices` (and `where(type:)` for stages)
    pub fn of_type(conn: &Connection, room_type: RoomType) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT * FROM "rooms" WHERE "rooms"."deleted_at" IS NULL AND "rooms"."type" = ?"#,
            [room_type],
            Self::from_row,
        )
    }

    pub fn count_of_type(conn: &Connection, room_type: RoomType) -> Result<i64> {
        sql::count(
            conn,
            r#"SELECT COUNT(*) FROM "rooms" WHERE "rooms"."deleted_at" IS NULL AND "rooms"."type" = ?"#,
            [room_type],
        )
    }

    /// `Room.original`: the oldest room.
    pub fn original(conn: &Connection) -> Result<Option<Self>> {
        query_one(
            conn,
            r#"SELECT * FROM "rooms" WHERE "rooms"."deleted_at" IS NULL ORDER BY "rooms"."created_at" ASC LIMIT 1"#,
            [],
            Self::from_row,
        )
    }

    // `Current.user.rooms` and its scopes

    /// `user.rooms`
    pub fn for_user(conn: &Connection, user_id: i64) -> Result<Vec<Self>> {
        query_all(conn, SELECT_FOR_USER, [user_id], Self::from_row)
    }

    /// `user.rooms.find_by(id:)`
    pub fn find_for_user(conn: &Connection, user_id: i64, room_id: i64) -> Result<Option<Self>> {
        let sql = format!(r#"{SELECT_FOR_USER} AND "rooms"."id" = ? LIMIT 1"#);
        query_one(conn, &sql, [user_id, room_id], Self::from_row)
    }

    pub fn find_with_unclosed_membership(
        conn: &Connection,
        user_id: i64,
        room_id: i64,
    ) -> Result<Option<Self>> {
        let sql = format!(
            r#"{SELECT_FOR_USER} AND "rooms"."id" = ? AND "memberships"."closed_at" IS NULL LIMIT 1"#
        );
        query_one(conn, &sql, [user_id, room_id], Self::from_row)
    }

    /// `user.rooms.directs` / `.opens` / `.closeds`
    pub fn for_user_of_type(
        conn: &Connection,
        user_id: i64,
        room_type: RoomType,
    ) -> Result<Vec<Self>> {
        let sql = format!(r#"{SELECT_FOR_USER} AND "rooms"."type" = ?"#);
        query_all(conn, &sql, params![user_id, room_type], Self::from_row)
    }

    /// `user.rooms.without_directs`
    pub fn for_user_without_directs(conn: &Connection, user_id: i64) -> Result<Vec<Self>> {
        let sql = format!(r#"{SELECT_FOR_USER} AND "rooms"."type" != ?"#);
        query_all(
            conn,
            &sql,
            params![user_id, RoomType::Direct],
            Self::from_row,
        )
    }

    /// The user's oldest room with an unclosed membership.
    pub fn original_for_user(conn: &Connection, user_id: i64) -> Result<Option<Self>> {
        let sql = format!(
            r#"{SELECT_FOR_USER} AND "memberships"."closed_at" IS NULL ORDER BY "rooms"."created_at" ASC LIMIT 1"#
        );
        query_one(conn, &sql, [user_id], Self::from_row)
    }

    /// `user.rooms.last`
    pub fn last_for_user(conn: &Connection, user_id: i64) -> Result<Option<Self>> {
        let sql = format!(r#"{SELECT_FOR_USER} ORDER BY "rooms"."id" DESC LIMIT 1"#);
        query_one(conn, &sql, [user_id], Self::from_row)
    }

    // Creating

    /// The room created by this viewer's API operation, including soft-deleted rooms.
    pub fn find_by_creation_key(
        conn: &Connection,
        creator_id: i64,
        key: &str,
    ) -> Result<Option<Self>> {
        // Physical destruction removes the key, so a later retry creates another room.
        // Accepted: keys live for one dialog opening, and destruction runs long after realistic retries.
        query_one(
            conn,
            "SELECT rooms.* FROM rooms WHERE creator_id=? AND client_room_id=? LIMIT 1",
            params![creator_id, key],
            Self::from_row,
        )
    }

    /// `Rooms::<Type>.create!(name:, creator:)`. An open room grants itself to every active
    /// user after commit (`Rooms::Open#grant_access_to_all_users`).
    pub fn create(
        tx: &mut Tx<'_>,
        room_type: RoomType,
        name: Option<&str>,
        creator_id: i64,
    ) -> Result<Self> {
        Self::insert(
            tx,
            room_type,
            name,
            creator_id,
            None,
            OpenRoomGrants::AfterCommit,
        )
    }

    /// Checks a name being written over `stored`. Callers run this before they take the writer;
    /// saving the room checks again.
    pub fn validate_name(name: Option<&str>, stored: Option<&str>) -> Result<()> {
        let mut errors = Errors::default();
        errors.limit_length("name", name, Some(stored.unwrap_or("")), NAME_LIMIT);
        errors.into_result()
    }

    fn insert(
        tx: &mut Tx<'_>,
        room_type: RoomType,
        name: Option<&str>,
        creator_id: i64,
        direct_member_key: Option<&str>,
        grants: OpenRoomGrants,
    ) -> Result<Self> {
        Self::validate_name(name, None)?;
        let now = tx.now();
        let id: i64 = tx.conn().query_row_cached(
            r#"INSERT INTO "rooms" ("created_at", "creator_id", "direct_member_key", "name", "type", "updated_at") VALUES (?, ?, ?, ?, ?, ?) RETURNING "id""#,
            params![now, creator_id, direct_member_key, name, room_type, now],
            |r| r.get(0),
        )?;
        if room_type == RoomType::Open {
            match grants {
                OpenRoomGrants::AfterCommit => {
                    tx.after_commit(move |tx| grant_to_active_users(tx, id))
                }
                OpenRoomGrants::InTransaction => grant_to_active_users(tx, id)?,
                OpenRoomGrants::Explicit => {}
            }
        }
        Self::find(tx.conn(), id)
    }

    /// `Room.create_for(attributes, users:)`, and its overrides: a direct room is created with
    /// its member key (`Rooms::Direct.create_for`), and a stage makes every member a listener
    /// and the creator its host (`Rooms::Stage.create_for`).
    pub fn create_for(
        tx: &mut Tx<'_>,
        room_type: RoomType,
        name: Option<&str>,
        creator_id: i64,
        user_ids: &[i64],
    ) -> Result<Self> {
        Self::create_for_with_grants(
            tx,
            room_type,
            name,
            creator_id,
            user_ids,
            OpenRoomGrants::AfterCommit,
        )
    }

    /// Bulk structure creation keeps default open-room grants in the caller's transaction.
    pub fn create_for_atomically(
        tx: &mut Tx<'_>,
        room_type: RoomType,
        name: Option<&str>,
        creator_id: i64,
        user_ids: &[i64],
    ) -> Result<Self> {
        Self::create_for_with_grants(
            tx,
            room_type,
            name,
            creator_id,
            user_ids,
            OpenRoomGrants::InTransaction,
        )
    }

    pub fn create_for_with_grants(
        tx: &mut Tx<'_>,
        room_type: RoomType,
        name: Option<&str>,
        creator_id: i64,
        user_ids: &[i64],
        grants: OpenRoomGrants,
    ) -> Result<Self> {
        if room_type == RoomType::Direct {
            super::agent_access::check_direct_members(tx.conn(), user_ids)?;
            super::ignore_policy::require_contact(tx.conn(), creator_id, user_ids)?;
        }
        let key = (room_type == RoomType::Direct).then(|| Self::direct_member_key_for(user_ids));
        let insert_grants = match grants {
            OpenRoomGrants::InTransaction => OpenRoomGrants::Explicit,
            other => other,
        };
        let mut room = Self::insert(
            tx,
            room_type,
            name,
            creator_id,
            key.as_deref(),
            insert_grants,
        )?;
        room.grant_to(tx, user_ids)?;
        if room_type == RoomType::Open && grants == OpenRoomGrants::InTransaction {
            grant_to_active_users(tx, room.id)?;
        }
        if room_type == RoomType::Stage {
            room.make_creator_the_host(tx)?;
        }
        room.reload(tx.conn())?;
        Ok(room)
    }

    /// Room HTTP's narrow icon seam. Resolve through the application's existing icon
    /// catalog on this connection, before insert/grants or any after-commit callback.
    pub fn create_for_with_icon(
        tx: &mut Tx<'_>,
        room_type: RoomType,
        name: Option<&str>,
        icon_name: Option<&str>,
        creator_id: i64,
        user_ids: &[i64],
        resolves: impl FnOnce(&Connection, &str) -> Result<bool>,
    ) -> Result<Self> {
        Self::create_with_icon(
            tx,
            CreateRoomOptions {
                room_type,
                name,
                icon_name,
                creator_id,
                user_ids,
                open_grants: OpenRoomGrants::AfterCommit,
            },
            resolves,
        )
    }

    /// [`Self::create_for_with_icon`] with an explicit [`OpenRoomGrants`] policy.
    pub fn create_with_icon(
        tx: &mut Tx<'_>,
        options: CreateRoomOptions<'_>,
        resolves: impl FnOnce(&Connection, &str) -> Result<bool>,
    ) -> Result<Self> {
        let icon_name = Self::normalize_icon_name(options.icon_name);
        validate_icon(tx.conn(), icon_name.as_deref(), resolves)?;
        let mut room = Self::create_for_with_grants(
            tx,
            options.room_type,
            options.name,
            options.creator_id,
            options.user_ids,
            options.open_grants,
        )?;
        if icon_name.is_some() {
            tx.conn().execute_cached(
                "UPDATE rooms SET icon_name=? WHERE id=?",
                params![icon_name, room.id],
            )?;
            room.icon_name = icon_name;
        }
        Ok(room)
    }

    /// `Icons.normalize_name`: Ruby String#strip, edge colons, strip again, downcase,
    /// then Active Support presence. Unicode whitespace is blank but is not stripped.
    pub fn normalize_icon_name(name: Option<&str>) -> Option<String> {
        fn strip(c: char) -> bool {
            matches!(c, '\0' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ')
        }
        let name = name
            .unwrap_or_default()
            .trim_matches(strip)
            .trim_matches(':')
            .trim_matches(strip)
            .to_lowercase();
        (!name.chars().all(char::is_whitespace)).then_some(name)
    }

    /// The rest of `Rooms::Stage.create_for`: `memberships.where(stage_role: nil)
    /// .update_all(stage_role: :listener)`, then the creator's membership (created if the
    /// creator wasn't among the users) is updated to host.
    fn make_creator_the_host(&self, tx: &mut Tx<'_>) -> Result<()> {
        tx.conn().execute_cached(
            r#"UPDATE "memberships" SET "stage_role" = ? WHERE "memberships"."room_id" = ? AND "memberships"."stage_role" IS NULL"#,
            params![StageRole::Listener, self.id],
        )?;
        let now = tx.now();
        match Membership::find_by_room_and_user(tx.conn(), self.id, self.creator_id)? {
            Some(membership) if membership.stage_role == Some(StageRole::Host) => {}
            Some(membership) => {
                tx.conn().execute_cached(
                    r#"UPDATE "memberships" SET "stage_role" = ?, "updated_at" = ? WHERE "memberships"."id" = ?"#,
                    params![StageRole::Host, now, membership.id],
                )?;
            }
            // `find_or_create_by!` (a listener by `default_stage_role`), then `update!` to host.
            None => {
                let id: i64 = tx.conn().query_row_cached(
                    r#"INSERT INTO "memberships" ("created_at", "room_id", "stage_role", "updated_at", "user_id") VALUES (?, ?, ?, ?, ?) RETURNING "id""#,
                    params![now, self.id, StageRole::Listener, now, self.creator_id],
                    |r| r.get(0),
                )?;
                tx.conn().execute_cached(
                    r#"UPDATE "memberships" SET "stage_role" = ?, "updated_at" = ? WHERE "memberships"."id" = ?"#,
                    params![StageRole::Host, tx.now(), id],
                )?;
            }
        }
        Ok(())
    }

    /// `Rooms::Direct.find_or_create_for(users)`: the direct room whose members are exactly
    /// `user_ids`, created (by `creator_id`, i.e. `Current.user`) if there isn't one. A create
    /// that loses the member key to a concurrent one (`RecordNotUnique`) reuses that room.
    pub fn find_or_create_direct_for(
        tx: &mut Tx<'_>,
        user_ids: &[i64],
        creator_id: i64,
    ) -> Result<Self> {
        super::agent_access::check_direct_members(tx.conn(), user_ids)?;
        if let Some(room) = Self::find_direct_for(tx.conn(), user_ids)? {
            return Ok(room);
        }
        match Self::create_for(tx, RoomType::Direct, None, creator_id, user_ids) {
            Err(e) if e.is_record_not_unique() => match Self::find_direct_for(tx.conn(), user_ids)?
            {
                Some(room) => Ok(room),
                None => Err(e),
            },
            result => result,
        }
    }

    pub fn create_named_direct_for(
        tx: &mut Tx<'_>,
        name: &str,
        creator_id: i64,
        user_ids: &[i64],
    ) -> Result<Self> {
        super::agent_access::check_direct_members(tx.conn(), user_ids)?;
        super::ignore_policy::require_contact(tx.conn(), creator_id, user_ids)?;
        let mut room = Self::create(tx, RoomType::Direct, Some(name), creator_id)?;
        let key = format!("group:{}", room.id);
        set_direct_member_key(tx, room.id, &key)?;
        room.direct_member_key = Some(key);
        insert_memberships(tx, room.id, room.room_type.default_involvement(), user_ids)?;
        Ok(room)
    }

    /// The person's note-to-self: the direct room `find_or_create_direct_for(&[user_id])` opens,
    /// found by the canonical key for just them. A group whose other members all left keeps its
    /// own (room-suffixed or named) key and is never mistaken for it.
    pub fn note_to_self_for(conn: &Connection, user_id: i64) -> Result<Option<Self>> {
        Self::find_direct_for(conn, &[user_id])
    }

    /// Whether `room_id` is the person's note-to-self ([`Self::note_to_self_for`]).
    pub fn is_note_to_self_of(conn: &Connection, room_id: i64, user_id: i64) -> Result<bool> {
        Ok(Self::note_to_self_for(conn, user_id)?.is_some_and(|room| room.id == room_id))
    }

    /// `Rooms::Direct.find_for(users)`: the alive direct room keyed by the exact member set, else
    /// (`find_unkeyed_for`) an alive direct room with no key whose members are exactly those.
    pub fn find_direct_for(conn: &Connection, user_ids: &[i64]) -> Result<Option<Self>> {
        let keyed = query_one(
            conn,
            r#"SELECT "rooms".* FROM "rooms" WHERE "rooms"."deleted_at" IS NULL AND "rooms"."type" = ? AND "rooms"."direct_member_key" = ? LIMIT 1"#,
            params![RoomType::Direct, Self::direct_member_key_for(user_ids)],
            Self::from_row,
        )?;
        if keyed.is_some() {
            return Ok(keyed);
        }
        Self::find_unkeyed_direct_for(conn, user_ids)
    }

    /// `Rooms::Direct.find_unkeyed_for(ids)`: rooms created before the member key, in id order.
    fn find_unkeyed_direct_for(conn: &Connection, user_ids: &[i64]) -> Result<Option<Self>> {
        let mut wanted = user_ids.to_vec();
        wanted.sort_unstable();
        let candidates = query_all(
            conn,
            r#"SELECT "rooms".* FROM "rooms" WHERE "rooms"."deleted_at" IS NULL AND "rooms"."type" = ? AND "rooms"."direct_member_key" IS NULL"#,
            [RoomType::Direct],
            Self::from_row,
        )?;
        for room in candidates {
            // A named group with one or two members is separate from a pair or notes.
            if wanted.len() <= 2
                && room
                    .name
                    .as_deref()
                    .is_some_and(|name| !name.trim().is_empty())
            {
                continue;
            }
            let mut members = room.user_ids(conn)?;
            members.sort_unstable();
            if members == wanted {
                return Ok(Some(room));
            }
        }
        Ok(None)
    }

    /// `Rooms::Direct.member_key_for(user_ids)`: `"dm:"` and the SHA-256 hex of the sorted ids
    /// joined by commas. The migration that backfilled keys computes the same in SQL.
    pub fn direct_member_key_for(user_ids: &[i64]) -> String {
        let mut ids = user_ids.to_vec();
        ids.sort_unstable();
        let joined = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        format!("dm:{}", hex::encode(Sha256::digest(joined.as_bytes())))
    }

    /// `refresh_direct_member_key!` (`app/models/rooms/direct.rb`), after members change. A room
    /// that's been deleted keeps no key. A named room that shrank to a pair (or fewer) takes a
    /// room-suffixed key, so the pair's "Message" opens a fresh one-to-one room; so does a room
    /// whose new member set collides with another alive room's key: membership changes never
    /// merge two rooms. Written with `update_column`, so `updated_at` stays.
    pub fn refresh_direct_member_key(&self, tx: &mut Tx<'_>) -> Result<()> {
        let Some(room) = Self::find_by_id(tx.conn(), self.id)? else {
            return Ok(());
        };
        if room.deleted_at.is_some()
            || room
                .direct_member_key
                .as_deref()
                .is_some_and(|key| key.starts_with("group:"))
        {
            return Ok(());
        }
        let user_ids: Vec<i64> = query_all(
            tx.conn(),
            r#"SELECT "memberships"."user_id" FROM "memberships" WHERE "memberships"."room_id" = ?"#,
            [room.id],
            |r| r.get(0),
        )?;
        let mut candidate = Self::direct_member_key_for(&user_ids);
        let squats_pair_key =
            user_ids.len() <= 2 && room.name.as_deref().is_some_and(|n| !n.trim().is_empty());
        let taken = sql::exists(
            tx.conn(),
            r#"SELECT 1 AS one FROM "rooms" WHERE "rooms"."deleted_at" IS NULL AND "rooms"."type" = ? AND "rooms"."id" != ? AND "rooms"."direct_member_key" = ? LIMIT 1"#,
            params![RoomType::Direct, room.id, candidate],
        )?;
        if squats_pair_key || taken {
            candidate = format!("{candidate}#{}", room.id);
        }
        if room.direct_member_key.as_deref() == Some(candidate.as_str()) {
            return Ok(());
        }
        match set_direct_member_key(tx, room.id, &candidate) {
            Err(e) if e.is_record_not_unique() => {
                set_direct_member_key(tx, room.id, &format!("{candidate}#{}", room.id))
            }
            result => result,
        }
    }

    // Updating

    /// `room.update!(name:, type:)`. A direct room can't change type
    /// (`direct_rooms_keep_their_type`). Becoming open grants every active user after commit.
    pub fn update(
        &mut self,
        tx: &mut Tx<'_>,
        name: Option<Option<&str>>,
        room_type: Option<RoomType>,
    ) -> Result<()> {
        self.update_with_grants(tx, name, room_type, OpenRoomGrants::AfterCommit)
    }

    /// [`Self::update`] with an explicit [`OpenRoomGrants`] policy when converting to `Open`.
    pub fn update_with_grants(
        &mut self,
        tx: &mut Tx<'_>,
        name: Option<Option<&str>>,
        room_type: Option<RoomType>,
        grants: OpenRoomGrants,
    ) -> Result<()> {
        let name = name
            .map(|n| n.map(str::to_string))
            .filter(|n| *n != self.name);
        let room_type = room_type.filter(|t| *t != self.room_type);

        if room_type.is_some() && self.room_type == RoomType::Direct {
            let mut errors = Errors::default();
            errors.add("type", "can't be changed for a direct room");
            return errors.into_result();
        }
        if let Some(name) = &name {
            Self::validate_name(name.as_deref(), self.name.as_deref())?;
        }
        if name.is_none() && room_type.is_none() {
            return Ok(());
        }

        let now = tx.now();
        if let Some(name) = &name {
            self.name = name.clone();
        }
        if let Some(room_type) = room_type {
            self.room_type = room_type;
        }
        self.updated_at = now;
        tx.conn().execute_cached(
            r#"UPDATE "rooms" SET "name" = ?, "type" = ?, "updated_at" = ? WHERE "rooms"."id" = ?"#,
            params![self.name, self.room_type, now, self.id],
        )?;
        if room_type == Some(RoomType::Open) && self.deleted_at.is_none() {
            let id = self.id;
            match grants {
                OpenRoomGrants::AfterCommit => {
                    tx.after_commit(move |tx| grant_to_active_users(tx, id));
                }
                OpenRoomGrants::InTransaction => grant_to_active_users(tx, id)?,
                OpenRoomGrants::Explicit => {}
            }
        }
        Ok(())
    }

    /// `icon_name_changed?` validation precedes name/type conversion. Unchanged legacy
    /// unknown names remain writable; omitted icons and normalized no-ops stay untouched.
    pub fn update_with_icon(
        &mut self,
        tx: &mut Tx<'_>,
        name: Option<Option<&str>>,
        room_type: Option<RoomType>,
        icon_name: Option<Option<&str>>,
        resolves: impl FnOnce(&Connection, &str) -> Result<bool>,
    ) -> Result<()> {
        self.update_with_icon_and_grants(
            tx,
            name,
            room_type,
            icon_name,
            OpenRoomGrants::AfterCommit,
            resolves,
        )
    }

    /// [`Self::update_with_icon`] with an explicit [`OpenRoomGrants`] policy.
    pub fn update_with_icon_and_grants(
        &mut self,
        tx: &mut Tx<'_>,
        name: Option<Option<&str>>,
        room_type: Option<RoomType>,
        icon_name: Option<Option<&str>>,
        grants: OpenRoomGrants,
        resolves: impl FnOnce(&Connection, &str) -> Result<bool>,
    ) -> Result<()> {
        let icon_name = icon_name
            .map(Self::normalize_icon_name)
            .filter(|name| *name != self.icon_name);
        if let Some(icon_name) = &icon_name {
            validate_icon(tx.conn(), icon_name.as_deref(), resolves)?;
        }
        self.update_with_grants(tx, name, room_type, grants)?;
        if let Some(icon_name) = icon_name {
            self.updated_at = tx.now();
            tx.conn().execute_cached(
                "UPDATE rooms SET icon_name=?,updated_at=? WHERE id=?",
                params![icon_name, self.updated_at, self.id],
            )?;
            self.icon_name = icon_name;
        }
        Ok(())
    }

    pub fn normalize_topic(topic: Option<&str>) -> Result<Option<String>> {
        let topic = topic.unwrap_or_default().trim();
        if topic.chars().count() > 1024 {
            let mut errors = Errors::default();
            errors.add("topic", "is too long (maximum is 1024 characters)");
            return Err(crate::Error::RecordInvalid(errors));
        }
        Ok((!topic.is_empty()).then(|| topic.to_string()))
    }

    pub fn update_topic(&mut self, tx: &mut Tx<'_>, topic: Option<&str>) -> Result<()> {
        let topic = Self::normalize_topic(topic)?;
        if topic == self.topic {
            return Ok(());
        }
        self.updated_at = tx.now();
        tx.conn().execute_cached(
            "UPDATE rooms SET topic=?,updated_at=? WHERE id=?",
            params![topic, self.updated_at, self.id],
        )?;
        self.topic = topic;
        Ok(())
    }

    /// The one authority on who may post here. `bot` is true for agents and legacy bots.
    pub fn can_post(&self, user: &User, bot: bool) -> bool {
        if self.direct() || self.posting_mode == PostingMode::Normal {
            return true;
        }
        if bot {
            // Channel webhook authors are stored deactivated so they stay out of user lists.
            let active = if user.role == crate::Role::WebhookAuthor {
                !user.is_banned()
            } else {
                user.status == crate::Status::Active
            };
            return active && self.allows_active_bot();
        }
        if !user.is_active() {
            return false;
        }
        self.posting_mode == PostingMode::HumanOnly
            || (self.posting_mode == PostingMode::AdminOnly && user.is_administrator())
    }

    /// Also used before creating the inbound email bot.
    pub fn allows_active_bot(&self) -> bool {
        self.direct()
            || matches!(
                self.posting_mode,
                PostingMode::Normal | PostingMode::AgentOnly
            )
    }

    /// [`Self::can_post`] for `user_id`.
    pub fn allows_poster(&self, conn: &Connection, user_id: i64) -> Result<bool> {
        if self.direct() || self.posting_mode == PostingMode::Normal {
            return Ok(true);
        }
        let user = User::find(conn, user_id)?;
        let bot = user.is_bot() || Agent::for_user(conn, user_id)?.is_some();
        Ok(self.can_post(&user, bot))
    }

    /// Refuses a post by `user_id` that the posting mode doesn't allow.
    pub fn check_poster(&self, conn: &Connection, user_id: i64) -> Result<()> {
        if self.allows_poster(conn, user_id)? {
            Ok(())
        } else {
            Err(crate::Error::PostingRestricted(self.posting_mode))
        }
    }

    pub fn update_posting_mode(&mut self, tx: &mut Tx<'_>, mode: PostingMode) -> Result<()> {
        if mode == self.posting_mode {
            return Ok(());
        }
        if self.direct() {
            let mut errors = Errors::default();
            errors.add("posting_mode", "can't be set on a direct message");
            return errors.into_result();
        }
        self.updated_at = tx.now();
        tx.conn().execute_cached(
            "UPDATE rooms SET posting_mode=?,updated_at=? WHERE id=?",
            params![mode, self.updated_at, self.id],
        )?;
        self.posting_mode = mode;
        Ok(())
    }

    pub fn audio_bitrate_target(&self) -> i64 {
        self.voice_bitrate.unwrap_or(DEFAULT_VOICE_BITRATE)
    }

    pub fn validate_voice_user_limit(limit: Option<i64>) -> Result<()> {
        let mut errors = Errors::default();
        if limit.is_some_and(|value| !(1..=99).contains(&value)) {
            errors.add("voice_user_limit", "must be between 1 and 99");
        }
        errors.into_result()
    }

    pub fn update_voice_user_limit(&mut self, tx: &mut Tx<'_>, limit: Option<i64>) -> Result<()> {
        Self::validate_voice_user_limit(limit)?;
        if limit == self.voice_user_limit {
            return Ok(());
        }
        let now = tx.now();
        tx.conn().execute_cached(
            "UPDATE rooms SET voice_user_limit=?,updated_at=? WHERE id=?",
            params![limit, now, self.id],
        )?;
        self.voice_user_limit = limit;
        self.updated_at = now;
        Ok(())
    }

    pub fn validate_voice_bitrate(bitrate: Option<i64>) -> Result<()> {
        if bitrate.is_some_and(|value| !VOICE_BITRATES.contains(&value)) {
            let mut errors = Errors::default();
            errors.add("voice_bitrate", "is not included in the list");
            return Err(crate::Error::RecordInvalid(errors));
        }
        Ok(())
    }

    pub fn update_voice_bitrate(&mut self, tx: &mut Tx<'_>, bitrate: Option<i64>) -> Result<()> {
        Self::validate_voice_bitrate(bitrate)?;
        if bitrate == self.voice_bitrate {
            return Ok(());
        }
        self.updated_at = tx.now();
        tx.conn().execute_cached(
            "UPDATE rooms SET voice_bitrate=?,updated_at=? WHERE id=?",
            params![bitrate, self.updated_at, self.id],
        )?;
        self.voice_bitrate = bitrate;
        Ok(())
    }

    /// `touch`: `belongs_to :room, touch: true` on messages.
    pub fn touch(tx: &Tx<'_>, room_id: i64) -> Result<()> {
        tx.conn().execute_cached(
            r#"UPDATE "rooms" SET "updated_at" = ? WHERE "rooms"."id" = ?"#,
            params![tx.now(), room_id],
        )?;
        Ok(())
    }

    /// Room#destroy with its dependent callbacks; asynchronous deletion uses room_delete::perform.
    pub fn destroy(&self, tx: &mut Tx<'_>) -> Result<()> {
        crate::models::room_delete::destroy(tx, self, false)
    }

    /// [`Self::destroy`] for a Slack import's undo: its messages and threads go as imported
    /// ones, so nothing is broadcast.
    pub fn destroy_imported(&self, tx: &mut Tx<'_>) -> Result<()> {
        crate::models::room_delete::destroy(tx, self, true)
    }

    /// Immediately revoke access and atomically request asynchronous destruction.
    pub fn begin_destroy(&self, tx: &mut Tx<'_>) -> Result<()> {
        crate::models::room_delete::begin_destroy(
            tx,
            self,
            &crate::models::room_delete::HuddleConfig::from_env(),
        )
    }

    // Memberships

    pub fn memberships(&self, conn: &Connection) -> Result<Vec<Membership>> {
        Membership::for_room(conn, self.id)
    }

    /// `memberships.grant_to(users)`: `Membership.insert_all` with the room's default
    /// involvement, skipping existing members. `insert_all` skips the membership callbacks, so a
    /// direct room refreshes its member key here, and enrolls the people in its threads.
    pub fn grant_to(&self, tx: &mut Tx<'_>, user_ids: &[i64]) -> Result<()> {
        let added =
            insert_memberships(tx, self.id, self.room_type.default_involvement(), user_ids)?;
        if self.direct() {
            self.refresh_direct_member_key(tx)?;
            super::channel_thread::ChannelThread::involve_new_direct_members(tx, self, &added)?;
        }
        Ok(())
    }

    /// `memberships.revoke_from(users)`: each removed membership is destroyed, so its member is
    /// disconnected (with reconnect) after commit. Stage hosts go last.
    pub fn revoke_from(&self, tx: &mut Tx<'_>, user_ids: &[i64]) -> Result<()> {
        let sql = format!(
            r#"SELECT "memberships".* FROM "memberships" WHERE "memberships"."room_id" = ? AND "memberships"."user_id" IN ({})"#,
            placeholders(user_ids.len())
        );
        let values: Vec<i64> = std::iter::once(self.id)
            .chain(user_ids.iter().copied())
            .collect();
        let mut memberships = query_all(
            tx.conn(),
            &sql,
            rusqlite::params_from_iter(values),
            Membership::from_row,
        )?;
        memberships.sort_by_key(|m| m.stage_role == Some(StageRole::Host));
        for membership in memberships {
            membership.destroy(tx)?;
        }
        Ok(())
    }

    /// `memberships.revise(granted:, revoked:)`
    pub fn revise(&self, tx: &mut Tx<'_>, granted: &[i64], revoked: &[i64]) -> Result<()> {
        if !granted.is_empty() {
            self.grant_to(tx, granted)?;
        }
        if !revoked.is_empty() {
            self.revoke_from(tx, revoked)?;
        }
        Ok(())
    }

    /// `room.users`
    pub fn users(&self, conn: &Connection) -> Result<Vec<User>> {
        query_all(
            conn,
            r#"SELECT "users".* FROM "users" INNER JOIN "memberships" ON "users"."id" = "memberships"."user_id" WHERE "memberships"."room_id" = ?"#,
            [self.id],
            User::from_row,
        )
    }

    /// `room.user_ids`
    pub fn user_ids(&self, conn: &Connection) -> Result<Vec<i64>> {
        query_all(
            conn,
            r#"SELECT "users"."id" FROM "users" INNER JOIN "memberships" ON "users"."id" = "memberships"."user_id" WHERE "memberships"."room_id" = ?"#,
            [self.id],
            |r| r.get(0),
        )
    }

    /// `room.users.active_bots`
    pub fn active_bots(&self, conn: &Connection) -> Result<Vec<User>> {
        query_all(
            conn,
            r#"SELECT "users".* FROM "users" INNER JOIN "memberships" ON "users"."id" = "memberships"."user_id" WHERE "memberships"."room_id" = ? AND "users"."status" = 0 AND "users"."role" = 2"#,
            [self.id],
            User::from_row,
        )
    }

    /// `room.receive(message)`, in the message's transaction: marks members
    /// unread. A system note doesn't. Returns the exact timestamp used for connection-cutoff
    /// checks so `ActivityItem::record_message_at` shares the same cutoff. Its `push_later` is
    /// [`Room::push_later`], called in the message's transaction.
    pub(crate) fn receive(tx: &mut Tx<'_>, room_id: i64, message: &Message) -> Result<Timestamp> {
        if message.system_note {
            return Ok(tx.now());
        }
        let reopened =
            Membership::reopen_closed_direct_for_message(tx, room_id, message.creator_id, None)?;
        // A newer root can suppress the preview refresh. Reopening still changes the sidebar.
        super::room_category::SidebarOrganized::emit_memberships(tx, reopened);
        Self::unread_memberships(tx, room_id, message)
    }

    /// `push_later(message)`, the rest of `room.receive(message)`: `Room::PushMessageJob`. Rails
    /// enqueues it after commit; here its row is written in the message's transaction, so the
    /// message and its push commit (or roll back) together, and the runner is woken after
    /// commit. A system note isn't pushed.
    pub(crate) fn push_later(tx: &mut Tx<'_>, room_id: i64, message: &Message) {
        if !message.system_note {
            tx.emit_after_commit(Event::PushMessage {
                room_id,
                message_id: message.id,
            });
        }
    }

    /// `unread_memberships(message)` (`app/models/room.rb`): visible, disconnected members other
    /// than the author go unread, legacy muted ones only when mentioned. Resolve inherited
    /// levels and active room mutes from the notification policy. Members watching live, and
    /// the author, have their read pointer advanced unless they're already unread.
    fn unread_memberships(tx: &Tx<'_>, room_id: i64, message: &Message) -> Result<Timestamp> {
        let now = tx.now();
        let cutoff = Membership::connection_cutoff(now);
        let preferences = "(SELECT inbox_preferences FROM users WHERE id=memberships.user_id)";
        let involvement = super::notification_policy::involvement_sql("memberships", preferences);
        let unmuted =
            super::notification_policy::unmuted_membership_sql("memberships", preferences, "?2");
        let visible = super::ignore_policy::visible_sql("memberships.user_id", "?5");
        tx.conn().execute_cached(
            &format!(r#"UPDATE "memberships" SET "unread_at" = ?1, "updated_at" = ?2 WHERE "memberships"."room_id" = ?3 AND ({involvement}) != 'invisible' AND {unmuted} AND {visible} AND ("memberships"."connected_at" IS NULL OR "memberships"."connected_at" < ?4) AND "memberships"."user_id" != ?5 AND ({involvement}) != 'muted'"#),
            params![message.created_at, now, room_id, cutoff, message.creator_id],
        )?;

        // Only a room with muted recipients needs the message's mentions.
        let unmuted_recipients =
            super::notification_policy::unmuted_membership_sql("memberships", preferences, "?4");
        let muted_recipients = sql::exists(
            tx.conn(),
            &format!(
                r#"SELECT 1 AS one FROM "memberships" WHERE "memberships"."room_id" = ?1 AND ({involvement}) = 'muted' AND {unmuted_recipients} AND ("memberships"."connected_at" IS NULL OR "memberships"."connected_at" < ?2) AND "memberships"."user_id" != ?3 LIMIT 1"#
            ),
            params![room_id, cutoff, message.creator_id, now],
        )?;
        let mentionee_ids: Vec<i64> = if muted_recipients {
            message
                .mentionees(tx.conn(), tx.rich_text())?
                .into_iter()
                .map(|user| user.id)
                .collect()
        } else {
            Vec::new()
        };
        if !mentionee_ids.is_empty() {
            let sql = format!(
                r#"UPDATE "memberships" SET "unread_at" = ?1, "updated_at" = ?2 WHERE "memberships"."room_id" = ?3 AND ({involvement}) = 'muted' AND {unmuted} AND {visible} AND ("memberships"."connected_at" IS NULL OR "memberships"."connected_at" < ?4) AND "memberships"."user_id" != ?5 AND "memberships"."user_id" IN ({})"#,
                placeholders(mentionee_ids.len())
            );
            let mut values: Vec<rusqlite::types::Value> = vec![
                message.created_at.to_db().into(),
                now.to_db().into(),
                room_id.into(),
                cutoff.to_db().into(),
                message.creator_id.into(),
            ];
            values.extend(mentionee_ids.into_iter().map(rusqlite::types::Value::from));
            tx.conn()
                .execute(&sql, rusqlite::params_from_iter(values))?;
        }

        tx.conn().execute_cached(
            &format!(r#"UPDATE "memberships" SET "last_read_message_id" = ?, "updated_at" = ? WHERE "memberships"."room_id" = ? AND ({involvement}) != 'invisible' AND "memberships"."unread_at" IS NULL AND (memberships.connected_at >= ? OR memberships.user_id = ?)"#),
            params![message.id, now, room_id, cutoff, message.creator_id],
        )?;
        Ok(now)
    }

    /// app/models/room.rb: token rotation is independent of whether inbound email is configured.
    pub fn regenerate_inbound_email_token(&mut self, tx: &Tx<'_>) -> Result<String> {
        // `update!` validates the existing direct name too; rotation changes neither type nor icon.
        if self.direct() {
            Self::validate_name(self.name.as_deref(), None)?;
        }
        loop {
            let token = hex::encode(rand::random::<[u8; 16]>());
            match tx.conn().execute_cached(
                "UPDATE rooms SET inbound_email_token = ?, updated_at = ? WHERE id = ?",
                params![token, tx.now(), self.id],
            ) {
                Ok(_) => {
                    self.inbound_email_token = Some(token.clone());
                    self.updated_at = tx.now();
                    return Ok(token);
                }
                Err(rusqlite::Error::SqliteFailure(error, _))
                    if error.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub fn emailable(&self) -> bool {
        !self.direct()
    }

    pub fn open(&self) -> bool {
        self.room_type == RoomType::Open
    }

    pub fn closed(&self) -> bool {
        self.room_type == RoomType::Closed
    }

    pub fn direct(&self) -> bool {
        self.room_type == RoomType::Direct
    }

    pub fn voice(&self) -> bool {
        self.room_type == RoomType::Voice
    }

    pub fn stage(&self) -> bool {
        self.room_type == RoomType::Stage
    }

    /// `deleted?`
    pub fn deleted(&self) -> bool {
        self.deleted_at.is_some()
    }

    pub fn default_involvement(&self) -> &'static str {
        self.room_type.default_involvement()
    }

    /// Active users granted access to workspace-wide open rooms: `User.active` excluding
    /// personal agents (`Rooms::Open#grant_access_to_all_users`).
    pub fn active_open_room_user_ids(conn: &Connection) -> Result<Vec<i64>> {
        query_all(
            conn,
            r#"SELECT "users"."id" FROM "users" WHERE "users"."status" = ? AND NOT EXISTS (SELECT 1 FROM agents WHERE agents.user_id=users.id AND agents.kind='personal')"#,
            [0],
            |r| r.get(0),
        )
    }

    /// Active non-personal-agent users among `user_ids` eligible for explicit open-room grants.
    pub fn filter_active_open_room_user_ids(
        conn: &Connection,
        user_ids: &[i64],
    ) -> Result<Vec<i64>> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }
        query_all(
            conn,
            r#"SELECT "users"."id" FROM "users" WHERE "users"."status" = ? AND "users"."role" != ? AND "users"."id" IN (SELECT value FROM json_each(?)) AND NOT EXISTS (SELECT 1 FROM agents WHERE agents.user_id=users.id AND agents.kind='personal')"#,
            params![
                crate::Status::Active,
                crate::Role::WebhookAuthor,
                serde_json::json!(user_ids).to_string()
            ],
            |r| r.get(0),
        )
    }

    pub fn reload(&mut self, conn: &Connection) -> Result<()> {
        *self = Self::find(conn, self.id)?;
        Ok(())
    }
}

/// `Membership.insert_all(... { room_id:, user_id:, involvement: })`. Returns the people it
/// added, leaving out existing members.
fn insert_memberships(
    tx: &Tx<'_>,
    room_id: i64,
    involvement: &str,
    user_ids: &[i64],
) -> Result<Vec<i64>> {
    let mut added = Vec::new();
    // In batches: SQLite binds at most 32,766 variables per statement, 3 per row here.
    let sqlite_now = tx.env().sqlite_now_sql();
    for user_ids in user_ids.chunks(MEMBERSHIP_INSERT_BATCH) {
        let rows: Vec<String> = user_ids
            .iter()
            .map(|_| format!("({sqlite_now}, ?, ?, {sqlite_now}, ?)"))
            .collect();
        let sql = format!(
            r#"INSERT INTO "memberships" ("created_at","involvement","room_id","updated_at","user_id") VALUES {} ON CONFLICT  DO NOTHING RETURNING "user_id""#,
            rows.join(", ")
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        for user_id in user_ids {
            values.push(involvement.to_string().into());
            values.push(room_id.into());
            values.push((*user_id).into());
        }
        let mut stmt = tx.conn().prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            added.push(row.get(0)?);
        }
    }
    Ok(added)
}

/// Rows per `INSERT` of memberships, well under SQLite's bound-variable limit.
pub(crate) const MEMBERSHIP_INSERT_BATCH: usize = 1_000;

/// `update_column(:direct_member_key, key)`: no `updated_at`.
pub(super) fn set_direct_member_key(tx: &Tx<'_>, room_id: i64, key: &str) -> Result<()> {
    tx.conn().execute_cached(
        r#"UPDATE "rooms" SET "direct_member_key" = ? WHERE "rooms"."id" = ?"#,
        params![key, room_id],
    )?;
    Ok(())
}

fn validate_icon(
    conn: &Connection,
    name: Option<&str>,
    resolves: impl FnOnce(&Connection, &str) -> Result<bool>,
) -> Result<()> {
    let mut errors = Errors::default();
    if let Some(name) = name
        && !resolves(conn, name)?
    {
        errors.add("icon_name", "is not a known icon");
    }
    errors.into_result()
}

/// `memberships.grant_to(User.active)`, from `Rooms::Open`'s `after_save_commit`, unless the
/// room was deleted meanwhile.
fn grant_to_active_users(tx: &mut Tx<'_>, room_id: i64) -> Result<()> {
    let user_ids = Room::active_open_room_user_ids(tx.conn())?;
    let room = Room::find(tx.conn(), room_id)?;
    if room.deleted() {
        return Ok(());
    }
    insert_memberships(tx, room_id, room.default_involvement(), &user_ids)?;
    Ok(())
}
