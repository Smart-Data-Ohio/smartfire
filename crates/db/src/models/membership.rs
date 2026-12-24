//! `reference/app/models/membership.rb` and `membership/connectable.rb`.

use jiff::SignedDuration;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, Row, params};

use serde::{Deserialize, Serialize};

use crate::database::Tx;
use crate::error::{OptionalExt, Result};
use crate::events::{Broadcast, Event};
use crate::models::notification_policy::NotificationPreferences;
use crate::models::{Room, User, WorkspaceCategory};
use crate::sql::{self, CachedStatements, field, query_all, query_one};
use crate::time::Timestamp;

/// The person read the room by being present in it in the classic app (`PresenceChannel#present`,
/// which reads the membership). The cable sink then publishes the single-page app's
/// `sidebar.row.upserted` for their row, read after the commit, so a row read before the read
/// can't leave a cleared badge up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresentRead {
    pub user_id: i64,
    pub room_id: i64,
}

impl Broadcast for PresentRead {
    const KIND: &'static str = "Membership#sync_present_read";
}

impl PresentRead {
    /// Publishes the row after `tx` commits.
    pub fn emit(self, tx: &mut Tx<'_>) {
        tx.emit_after_commit(Event::broadcast(&self));
    }
}

/// `enum :involvement, %w[ invisible nothing muted mentions everything ].index_by(&:itself)`
/// (`app/models/membership.rb`). A muted room goes unread only when the member is mentioned
/// (`Room#unread_memberships`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Involvement {
    Invisible,
    Nothing,
    Muted,
    Mentions,
    Everything,
}

impl Involvement {
    pub fn name(self) -> &'static str {
        match self {
            Involvement::Invisible => "invisible",
            Involvement::Nothing => "nothing",
            Involvement::Muted => "muted",
            Involvement::Mentions => "mentions",
            Involvement::Everything => "everything",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "invisible" => Some(Involvement::Invisible),
            "nothing" => Some(Involvement::Nothing),
            "muted" => Some(Involvement::Muted),
            "mentions" => Some(Involvement::Mentions),
            "everything" => Some(Involvement::Everything),
            _ => None,
        }
    }
}

impl ToSql for Involvement {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.name()))
    }
}

impl FromSql for Involvement {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let name = value.as_str()?;
        Involvement::from_name(name)
            .ok_or_else(|| FromSqlError::Other(format!("unknown involvement {name:?}").into()))
    }
}

/// `enum :stage_role, %w[ listener speaker host ].index_by(&:itself)`: set on stage-room
/// memberships only, nil everywhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StageRole {
    Listener,
    Speaker,
    Host,
}

impl StageRole {
    pub fn name(self) -> &'static str {
        match self {
            StageRole::Listener => "listener",
            StageRole::Speaker => "speaker",
            StageRole::Host => "host",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "listener" => Some(StageRole::Listener),
            "speaker" => Some(StageRole::Speaker),
            "host" => Some(StageRole::Host),
            _ => None,
        }
    }
}

impl ToSql for StageRole {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::from(self.name()))
    }
}

impl FromSql for StageRole {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let name = value.as_str()?;
        StageRole::from_name(name)
            .ok_or_else(|| FromSqlError::Other(format!("unknown stage role {name:?}").into()))
    }
}

/// `Membership::Connectable::CONNECTION_TTL`
pub const CONNECTION_TTL: SignedDuration = SignedDuration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub struct Membership {
    pub id: i64,
    pub room_id: i64,
    pub user_id: i64,
    /// Nullable in the schema (default "mentions").
    pub involvement: Option<Involvement>,
    pub unread_at: Option<Timestamp>,
    pub connected_at: Option<Timestamp>,
    pub connections: i64,
    /// The newest root message the member has seen; the unread divider starts after it.
    pub last_read_message_id: Option<i64>,
    pub stage_role: Option<StageRole>,
    pub hand_raised_at: Option<Timestamp>,
    pub server_muted_at: Option<Timestamp>,
    pub last_huddle_join_push_at: Option<Timestamp>,
    pub room_category_id: Option<i64>,
    pub favorite_position: Option<i64>,
    pub closed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Membership {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: field(row, "id")?,
            room_id: field(row, "room_id")?,
            user_id: field(row, "user_id")?,
            involvement: field(row, "involvement")?,
            unread_at: field(row, "unread_at")?,
            connected_at: field(row, "connected_at")?,
            connections: field(row, "connections")?,
            last_read_message_id: field(row, "last_read_message_id")?,
            stage_role: field(row, "stage_role")?,
            hand_raised_at: field(row, "hand_raised_at")?,
            server_muted_at: field(row, "server_muted_at")?,
            last_huddle_join_push_at: field(row, "last_huddle_join_push_at")?,
            room_category_id: field(row, "room_category_id")?,
            favorite_position: field(row, "favorite_position")?,
            closed_at: field(row, "closed_at")?,
            created_at: field(row, "created_at")?,
            updated_at: field(row, "updated_at")?,
        })
    }

    pub fn find(conn: &Connection, id: i64) -> Result<Self> {
        query_one(
            conn,
            &(Self::policy_select() + " WHERE memberships.id=? LIMIT 1"),
            [id],
            Self::from_policy_row,
        )?
        .or_not_found("Membership")
    }

    /// Persisted state for write decisions and publication eligibility, before personal filtering.
    pub fn find_stored(conn: &Connection, id: i64) -> Result<Self> {
        query_one(
            conn,
            "SELECT * FROM memberships WHERE id=?",
            [id],
            Self::from_row,
        )?
        .or_not_found("Membership")
    }

    fn policy_columns() -> String {
        let unread = super::ignore_policy::room_unread_sql();
        format!(
            "memberships.*, CASE WHEN {unread} THEN memberships.unread_at END AS visible_unread_at"
        )
    }

    fn policy_select() -> String {
        format!("SELECT {} FROM memberships", Self::policy_columns())
    }

    fn from_policy_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let mut membership = Self::from_row(row)?;
        membership.unread_at = field(row, "visible_unread_at")?;
        Ok(membership)
    }

    /// `room.memberships.create!(user:)`, with the schema's default involvement.
    /// Unlike Room#grant_to's insert_all, this runs the single-row creation
    /// defaults and association validations. Rails declares the same callback
    /// method for create then destroy; the latter replaces the former, so
    /// creation does not refresh a direct-room member key at this pin.
    pub fn create_default(tx: &mut Tx<'_>, room_id: i64, user_id: i64) -> Result<Self> {
        let room = Room::find_by_id(tx.conn(), room_id)?;
        let mut errors = crate::Errors::default();
        if room.is_none() {
            errors.add("room", "must exist");
        }
        if User::find_by_id(tx.conn(), user_id)?.is_none() {
            errors.add("user", "must exist");
        }
        errors.into_result()?; // Single-membership creation validates both associations.
        let stage_role = room
            .as_ref()
            .filter(|room| room.stage())
            .map(|_| StageRole::Listener);
        let id = tx.conn().query_row_cached(
            "INSERT INTO memberships(room_id,user_id,stage_role,created_at,updated_at) VALUES(?,?,?,?,?) RETURNING id",
            params![room_id, user_id, stage_role, tx.now(), tx.now()],
            |row| row.get(0),
        )?;
        Self::find(tx.conn(), id)
    }

    pub fn count(conn: &Connection) -> Result<i64> {
        sql::count(conn, r#"SELECT COUNT(*) FROM "memberships""#, [])
    }

    pub fn for_user(conn: &Connection, user_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            &(Self::policy_select() + " WHERE memberships.user_id=?"),
            [user_id],
            Self::from_policy_row,
        )
    }

    pub fn for_room(conn: &Connection, room_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT * FROM "memberships" WHERE "memberships"."room_id" = ?"#,
            [room_id],
            Self::from_row,
        )
    }

    /// [`Self::for_room`], each with its member's notification preferences.
    pub fn for_room_with_preferences(
        conn: &Connection,
        room_id: i64,
    ) -> Result<Vec<(Self, NotificationPreferences)>> {
        query_all(
            conn,
            "SELECT m.*, u.inbox_preferences AS member_preferences FROM memberships m \
             LEFT JOIN users u ON u.id=m.user_id WHERE m.room_id=?",
            [room_id],
            |row| {
                let preferences: Option<String> = field(row, "member_preferences")?;
                Ok((
                    Self::from_row(row)?,
                    NotificationPreferences::parse(preferences.as_deref()),
                ))
            },
        )
    }

    /// `room.memberships.includes(:user)`: retain membership order and missing-user rows.
    pub fn for_room_with_users(
        conn: &Connection,
        room_id: i64,
    ) -> Result<Vec<(Self, Option<User>)>> {
        let memberships = Self::for_room(conn, room_id)?;
        if memberships.is_empty() {
            return Ok(Vec::new());
        }
        let ids = memberships
            .iter()
            .map(|member| member.user_id)
            .collect::<Vec<_>>();
        let mut users = User::where_ids(conn, &ids)?
            .into_iter()
            .map(|user| (user.id, user))
            .collect::<std::collections::HashMap<_, _>>();
        Ok(memberships
            .into_iter()
            .map(|member| {
                let user = users.remove(&member.user_id);
                (member, user)
            })
            .collect())
    }

    pub fn for_rooms(conn: &Connection, ids: &[i64]) -> Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        query_all(
            conn,
            "SELECT * FROM memberships WHERE room_id IN (SELECT value FROM json_each(?))",
            [serde_json::json!(ids).to_string()],
            Self::from_row,
        )
    }
    /// `room.memberships.find_by(user:)` / `user.memberships.find_by(room_id:)`
    pub fn find_by_room_and_user(
        conn: &Connection,
        room_id: i64,
        user_id: i64,
    ) -> Result<Option<Self>> {
        query_one(
            conn,
            &(Self::policy_select()
                + " WHERE memberships.room_id=? AND memberships.user_id=? LIMIT 1"),
            [room_id, user_id],
            Self::from_policy_row,
        )
    }

    /// WS8b's open-room rejoin seam. A normal create uses the transaction clock, unlike
    /// `Room#grant_to`'s bulk inserts. Open memberships have no stage defaults or direct-key
    /// callback; the writer serializes double submits before this fresh existence check.
    pub fn join_open(tx: &mut Tx<'_>, room_id: i64, user_id: i64) -> Result<(Self, bool)> {
        let room = Room::find(tx.conn(), room_id)?;
        if room.room_type != crate::RoomType::Open || room.deleted_at.is_some() {
            return Err(crate::Error::RecordNotFound("Room"));
        }
        User::find(tx.conn(), user_id)?;
        if let Some(membership) = Self::find_by_room_and_user(tx.conn(), room_id, user_id)? {
            return Ok((membership, false));
        }
        let id = tx.conn().query_row_cached(
            "INSERT INTO memberships (room_id,user_id,involvement,created_at,updated_at) VALUES (?,?,?,?,?) RETURNING id",
            params![room_id,user_id,room.default_involvement(),tx.now(),tx.now()], |row| row.get(0))?;
        Ok((Self::find(tx.conn(), id)?, true))
    }

    /// `user.memberships.visible.with_ordered_room`, each with its room.
    pub fn visible_with_ordered_room(conn: &Connection, user_id: i64) -> Result<Vec<(Self, Room)>> {
        Self::visible_ordered_rooms(conn, user_id, r#"AND "memberships"."closed_at" IS NULL"#)
    }

    /// The switcher also finds closed direct rooms.
    pub fn switcher_with_ordered_room(
        conn: &Connection,
        user_id: i64,
    ) -> Result<Vec<(Self, Room)>> {
        Self::visible_ordered_rooms(conn, user_id, "")
    }

    fn visible_ordered_rooms(
        conn: &Connection,
        user_id: i64,
        closed_filter: &str,
    ) -> Result<Vec<(Self, Room)>> {
        query_all(
            conn,
            &format!(
                r#"SELECT {}, {} FROM "memberships" INNER JOIN "rooms" ON "rooms"."id" = "memberships"."room_id" WHERE "rooms"."deleted_at" IS NULL AND "memberships"."user_id" = ? AND "memberships"."involvement" != 'invisible' {closed_filter} ORDER BY LOWER(rooms.name)"#,
                Self::policy_columns(),
                Room::PREFIXED_COLUMNS
            ),
            [user_id],
            |row| Ok((Self::from_policy_row(row)?, Room::from_prefixed_row(row)?)),
        )
    }

    /// `user.memberships.with_ordered_room` (invisible included).
    pub fn with_ordered_room(conn: &Connection, user_id: i64) -> Result<Vec<(Self, Room)>> {
        query_all(
            conn,
            &format!(
                r#"SELECT {}, {} FROM "memberships" INNER JOIN "rooms" ON "rooms"."id" = "memberships"."room_id" WHERE "rooms"."deleted_at" IS NULL AND "memberships"."user_id" = ? ORDER BY LOWER(rooms.name)"#,
                Self::policy_columns(),
                Room::PREFIXED_COLUMNS
            ),
            [user_id],
            |row| Ok((Self::from_policy_row(row)?, Room::from_prefixed_row(row)?)),
        )
    }

    /// `user.memberships.without_direct_rooms.count`
    pub fn count_without_direct_rooms(conn: &Connection, user_id: i64) -> Result<i64> {
        sql::count(
            conn,
            r#"SELECT COUNT(*) FROM "memberships" INNER JOIN "rooms" "room" ON "room"."id" = "memberships"."room_id" WHERE "room"."deleted_at" IS NULL AND "memberships"."user_id" = ? AND "room"."type" != 'Rooms::Direct'"#,
            [user_id],
        )
    }

    /// `user.memberships.unread.count`: the push badge. Restricted to the SPA's visible
    /// sidebar rows, including a read room with unread thread notifications (`rowUnread`).
    pub fn unread_count(conn: &Connection, user_id: i64, now: Timestamp) -> Result<i64> {
        let preferences = NotificationPreferences::load(conn, user_id)?;
        let counts = super::room_counts::notification_counts(conn, user_id, None, now)?;
        Ok(Self::visible_with_ordered_room(conn, user_id)?
            .into_iter()
            .filter(|(membership, room)| {
                !preferences.muted_for_room(membership, room, now)
                    && (membership.unread()
                        || counts
                            .get(&room.id)
                            .is_some_and(|counts| counts.notifications > 0))
            })
            .count() as i64)
    }

    /// `Membership.connected.exists?(id)`
    pub fn connected_exists(conn: &Connection, id: i64, now: Timestamp) -> Result<bool> {
        sql::exists(
            conn,
            r#"SELECT 1 FROM "memberships" WHERE "memberships"."connected_at" >= ? AND "memberships"."id" = ? LIMIT 1"#,
            params![Self::connection_cutoff(now), id],
        )
    }

    /// `Membership.disconnected.exists?(id)`
    pub fn disconnected_exists(conn: &Connection, id: i64, now: Timestamp) -> Result<bool> {
        sql::exists(
            conn,
            r#"SELECT 1 FROM "memberships" WHERE ("memberships"."connected_at" IS NULL OR "memberships"."connected_at" < ?) AND "memberships"."id" = ? LIMIT 1"#,
            params![Self::connection_cutoff(now), id],
        )
    }

    /// `CONNECTION_TTL.ago`
    pub fn connection_cutoff(now: Timestamp) -> Timestamp {
        now.ago(CONNECTION_TTL)
    }

    pub fn room(&self, conn: &Connection) -> Result<Room> {
        Room::find(conn, self.room_id)
    }

    pub fn user(&self, conn: &Connection) -> Result<User> {
        User::find(conn, self.user_id)
    }

    // Involvement and read state

    // Sidebar organization (`Membership#room_category_belongs_to_user` and favorites).

    fn validate_organization(&self, conn: &Connection, category_id: Option<i64>) -> Result<()> {
        let mut errors = crate::Errors::default();
        if Room::find_by_id(conn, self.room_id)?.is_none() {
            errors.add("room", "must exist");
        }
        if User::find_by_id(conn, self.user_id)?.is_none() {
            errors.add("user", "must exist");
        }
        if let Some(category) = category_id
            .map(|id| crate::RoomCategory::find_by_id(conn, id))
            .transpose()?
            .flatten()
            && category.user_id != self.user_id
        {
            errors.add("room_category", "must belong to the member");
        }
        errors.into_result()
    }

    /// Assign/unassign any conversation to one of the viewer's personal categories; ownership
    /// scoping belongs to the HTTP layer. Rails' model permits an assignment on any room type.
    ///
    /// Each organising write re-reads the row first, so a change another tab committed since
    /// this copy was read isn't undone.
    pub fn update_category(&mut self, tx: &mut Tx<'_>, category_id: Option<i64>) -> Result<()> {
        self.update_category_and_favorite(tx, category_id, false)
    }

    /// Assign/unassign a personal category and, when `unfavorite` is true, clear
    /// `favorite_position` in a single atomic write and single `SidebarOrganized` event.
    pub fn update_category_and_favorite(
        &mut self,
        tx: &mut Tx<'_>,
        category_id: Option<i64>,
        unfavorite: bool,
    ) -> Result<()> {
        self.reload(tx.conn())?;
        self.validate_organization(tx.conn(), category_id)?;
        let previous = self.room_category_id;
        let previous_favorited = self.favorited();
        let next_favorite = if unfavorite {
            None
        } else {
            self.favorite_position
        };
        if self.room_category_id != category_id || self.favorite_position != next_favorite {
            tx.conn().execute_cached(
                "UPDATE memberships SET room_category_id = ?, favorite_position = ?, updated_at = ? WHERE id = ?",
                params![category_id, next_favorite, tx.now(), self.id],
            )?;
            self.reload(tx.conn())?;
            let favorite_toggled = previous_favorited != self.favorited();
            let refresh_activity =
                self.category_mute_may_change(tx.conn(), previous, category_id)?
                    || (favorite_toggled && self.inherits_configured_category_mute(tx.conn())?);
            if refresh_activity {
                super::user::profile_settings::bump_revision(tx, self.user_id)?;
            }
            self.emit_organized_with_activity(tx, vec![self.id], refresh_activity);
        }
        Ok(())
    }

    fn category_mute_may_change(
        &self,
        conn: &Connection,
        old_personal: Option<i64>,
        new_personal: Option<i64>,
    ) -> Result<bool> {
        let preferences = NotificationPreferences::load(conn, self.user_id)?;
        if old_personal
            .into_iter()
            .chain(new_personal)
            .any(|id| preferences.room_category_mute_until.contains_key(&id))
        {
            return Ok(true);
        }
        if !self.favorited() && !preferences.workspace_category_mute_until.is_empty() {
            let ws_cat = Room::find_by_id(conn, self.room_id)?
                .filter(|room| !room.direct())
                .and_then(|room| room.workspace_category_id);
            if ws_cat.is_some_and(|id| preferences.workspace_category_mute_until.contains_key(&id))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `sidebar.row.upserted` for these memberships of this person, after commit.
    fn emit_organized(&self, tx: &mut Tx<'_>, membership_ids: Vec<i64>) {
        self.emit_organized_with_activity(tx, membership_ids, false);
    }

    fn emit_organized_with_activity(
        &self,
        tx: &mut Tx<'_>,
        membership_ids: Vec<i64>,
        refresh_activity: bool,
    ) {
        crate::models::room_category::SidebarOrganized {
            user_id: self.user_id,
            membership_ids,
            refresh_activity,
            ..Default::default()
        }
        .emit(tx);
    }

    pub fn favorited(&self) -> bool {
        self.favorite_position.is_some()
    }

    pub fn favorites_for_user(conn: &Connection, user_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            "SELECT * FROM memberships WHERE user_id = ? AND favorite_position IS NOT NULL ORDER BY favorite_position, id",
            [user_id],
            Self::from_row,
        )
    }

    pub fn favorite(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.reload(tx.conn())?;
        if self.favorited() {
            return Ok(());
        }
        let position = tx.conn().query_row_cached("SELECT COALESCE(MAX(favorite_position), -1) + 1 FROM memberships WHERE user_id = ? AND favorite_position IS NOT NULL", [self.user_id], |r| r.get::<_, i64>(0))?;
        self.set_favorite_position(tx, Some(position))
    }

    pub fn unfavorite(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.reload(tx.conn())?;
        self.set_favorite_position(tx, None)
    }

    fn set_favorite_position(&mut self, tx: &mut Tx<'_>, position: Option<i64>) -> Result<()> {
        self.validate_organization(tx.conn(), self.room_category_id)?;
        if self.favorite_position != position {
            let favorite_toggled = self.favorite_position.is_some() != position.is_some();
            tx.conn().execute_cached(
                "UPDATE memberships SET favorite_position = ?, updated_at = ? WHERE id = ?",
                params![position, tx.now(), self.id],
            )?;
            self.reload(tx.conn())?;
            let refresh_activity =
                favorite_toggled && self.inherits_configured_category_mute(tx.conn())?;
            if refresh_activity {
                super::user::profile_settings::bump_revision(tx, self.user_id)?;
            }
            self.emit_organized_with_activity(tx, vec![self.id], refresh_activity);
        }
        Ok(())
    }

    fn inherits_configured_category_mute(&self, conn: &Connection) -> Result<bool> {
        let preferences = NotificationPreferences::load(conn, self.user_id)?;
        if let Some(category_id) = self.room_category_id {
            return Ok(preferences
                .room_category_mute_until
                .contains_key(&category_id));
        }
        if !preferences.workspace_category_mute_until.is_empty() {
            let ws_cat = Room::find_by_id(conn, self.room_id)?
                .filter(|room| !room.direct())
                .and_then(|room| room.workspace_category_id);
            if ws_cat.is_some_and(|id| preferences.workspace_category_mute_until.contains_key(&id))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `move_favorite_to`, with `position` counting the favourites the sidebar shows (as both
    /// the classic drag and the single-page app count them), not hidden (`invisible`) ones or
    /// ones in deleted rooms. The
    /// room lands just before the shown favourite now at `position` (clamped at 0), or after
    /// every favourite past the end; hidden ones keep their places. Every favourite is then
    /// numbered 0, 1, …, and bulk updates stamp every favorite's updated_at and bypass
    /// callbacks, exactly like Rails' update_all.
    ///
    /// New: Rails inserts `position` among all favourites, hidden ones included, so a drop
    /// with a hidden favourite ahead of it lands a place off. A classic bug fix.
    pub fn move_favorite_to(&mut self, tx: &mut Tx<'_>, position: i64) -> Result<()> {
        self.reload(tx.conn())?;
        if !self.favorited() {
            return Ok(());
        }
        let favorites = Self::favorites_for_user(tx.conn(), self.user_id)?;
        let mut ids: Vec<_> = favorites
            .iter()
            .map(|m| m.id)
            .filter(|id| *id != self.id)
            .collect();
        // Use the same visibility filters as `visible_with_ordered_room`.
        let shown: Vec<i64> = query_all(
            tx.conn(),
            r#"SELECT "memberships"."id" FROM "memberships" INNER JOIN "rooms" ON "rooms"."id" = "memberships"."room_id" WHERE "rooms"."deleted_at" IS NULL AND "memberships"."user_id" = ? AND "memberships"."favorite_position" IS NOT NULL AND "memberships"."involvement" != 'invisible' AND "memberships"."closed_at" IS NULL AND "memberships"."id" != ? ORDER BY "memberships"."favorite_position", "memberships"."id""#,
            params![self.user_id, self.id],
            |row| row.get(0),
        )?;
        let at = usize::try_from(position.max(0)).unwrap_or(usize::MAX);
        let index = match shown.get(at) {
            Some(before) => ids.iter().position(|id| id == before).unwrap_or(ids.len()),
            None => ids.len(),
        };
        ids.insert(index, self.id);
        self.renumber_favorites(tx, &favorites, ids)
    }

    /// Numbers the favourites `ids` 0, 1, … (stamping each, like Rails' update_all), and
    /// publishes the rows whose place changed.
    fn renumber_favorites(
        &mut self,
        tx: &mut Tx<'_>,
        before: &[Self],
        ids: Vec<i64>,
    ) -> Result<()> {
        let mut moved = Vec::new();
        for (position, id) in ids.into_iter().enumerate() {
            let position = position as i64;
            tx.conn().execute_cached(
                "UPDATE memberships SET favorite_position = ?, updated_at = ? WHERE id = ?",
                params![position, tx.now(), id],
            )?;
            if before
                .iter()
                .any(|m| m.id == id && m.favorite_position != Some(position))
            {
                moved.push(id);
            }
        }
        self.emit_organized(tx, moved);
        self.reload(tx.conn())
    }

    pub fn involved_in(&self, involvement: Involvement) -> bool {
        self.involvement == Some(involvement)
    }

    /// `update!(involvement:)`
    pub fn update_involvement(
        &mut self,
        tx: &mut Tx<'_>,
        involvement: impl Into<Option<Involvement>>,
    ) -> Result<()> {
        let involvement = involvement.into();
        let path = format!("$.room_notification_levels.\"{}\"", self.room_id);
        let removed = tx.conn().execute(
            "UPDATE users SET inbox_preferences=json_remove(inbox_preferences, ?) WHERE id=? AND json_type(inbox_preferences, ?) IS NOT NULL",
            params![path, self.user_id, path],
        )?;
        if self.involvement == involvement {
            if removed != 0 {
                super::user::profile_settings::bump_revision(tx, self.user_id)?;
            }
            return Ok(());
        }
        let visible =
            |level: Option<Involvement>| level.is_some_and(|level| level != Involvement::Invisible);
        if visible(self.involvement) != visible(involvement)
            && WorkspaceCategory::room_is_placed(tx.conn(), self.room_id)?
        {
            tx.emit_after_commit(Event::broadcast(
                &super::workspace_category::WorkspaceOrganized::default(),
            ));
        }
        self.store_involvement(tx, involvement)
    }

    /// Restore the involvement of a legacy invisible DM while retaining its notification override.
    pub fn restore_legacy_invisible_direct(&mut self, tx: &Tx<'_>) -> Result<()> {
        self.store_involvement(tx, Some(Involvement::Everything))
    }

    fn store_involvement(&mut self, tx: &Tx<'_>, involvement: Option<Involvement>) -> Result<()> {
        let now = tx.now();
        tx.conn().execute_cached(
            r#"UPDATE "memberships" SET "involvement" = ?, "updated_at" = ? WHERE "memberships"."id" = ?"#,
            params![involvement, now, self.id],
        )?;
        self.involvement = involvement;
        self.updated_at = now;
        super::user::profile_settings::bump_revision(tx, self.user_id)
    }

    pub fn closed(&self) -> bool {
        self.closed_at.is_some()
    }

    /// Close a direct conversation: it and its threads are read, Activity included. Returns the
    /// readable threads, whose `thread.read` the caller publishes.
    pub fn close_direct(&mut self, tx: &mut Tx<'_>) -> Result<Vec<i64>> {
        self.reload(tx.conn())?;
        if !self.closed() {
            tx.conn().execute_cached(
                "UPDATE memberships SET closed_at = ?1, updated_at = ?1 WHERE id = ?2",
                params![tx.now(), self.id],
            )?;
        }
        self.read_without_activity(tx)?;
        let threads = super::ThreadMembership::read_all_in_room(tx, self.room_id, self.user_id)?;
        crate::ActivityItem::mark_rooms_messages_read(tx, self.user_id, &[self.room_id])?;
        self.reload(tx.conn())?;
        Ok(threads)
    }

    pub fn reopen_direct(&mut self, tx: &Tx<'_>) -> Result<()> {
        self.reload(tx.conn())?;
        if self.closed() {
            tx.conn().execute_cached(
                "UPDATE memberships SET closed_at = NULL, updated_at = ? WHERE id = ?",
                params![tx.now(), self.id],
            )?;
            self.reload(tx.conn())?;
        }
        Ok(())
    }

    pub fn reopen_closed_direct_for_message(
        tx: &Tx<'_>,
        room_id: i64,
        creator_id: i64,
        thread_id: Option<i64>,
    ) -> Result<Vec<(i64, i64)>> {
        if !sql::exists(
            tx.conn(),
            "SELECT 1 FROM rooms WHERE id = ? AND type = 'Rooms::Direct'",
            [room_id],
        )? {
            return Ok(Vec::new());
        }
        let visible = super::ignore_policy::visible_sql("memberships.user_id", "?3");
        let readable = super::channel_thread::readable_by_sql("?4", "memberships.user_id");
        query_all(
            tx.conn(),
            &format!(
                "UPDATE memberships SET closed_at = NULL, updated_at = ?1
                 WHERE room_id = ?2 AND closed_at IS NOT NULL
                   AND (user_id = ?3 OR {visible})
                   AND (?4 IS NULL OR ({readable}))
                 RETURNING id, user_id"
            ),
            params![tx.now(), room_id, creator_id, thread_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
    }

    /// `read`: `update!(unread_at: nil, last_read_message_id: latest_root_message_id)`, which
    /// writes nothing when neither changes, and marks unread root-message inbox items up to that
    /// message read so the Activity inbox stays in sync.
    pub fn read(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.read_room(tx)?;
        crate::ActivityItem::mark_room_messages_read(
            tx,
            self.user_id,
            self.room_id,
            self.last_read_message_id,
        )?;
        Ok(())
    }

    /// Updates the membership read pointer without clearing Activity items (used by bulk room
    /// read, which marks all rooms' message activity items in one batch, and by mute-involvement
    /// transitions).
    pub fn read_without_activity(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.read_room(tx)
    }

    fn read_room(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.validate_organization(tx.conn(), self.room_category_id)?;
        let last_read_message_id = self.latest_root_message_id(tx.conn())?;
        let stored = query_one(
            tx.conn(),
            "SELECT * FROM memberships WHERE id=?",
            [self.id],
            Self::from_row,
        )?
        .or_not_found("Membership")?;
        if stored.unread_at.is_none() && stored.last_read_message_id == last_read_message_id {
            *self = stored;
            return Ok(());
        }
        let now = tx.now();
        tx.conn().execute_cached(
            r#"UPDATE "memberships" SET "unread_at" = ?, "last_read_message_id" = ?, "updated_at" = ? WHERE "memberships"."id" = ?"#,
            params![None::<Timestamp>, last_read_message_id, now, self.id],
        )?;
        self.unread_at = None;
        self.last_read_message_id = last_read_message_id;
        self.updated_at = now;
        Ok(())
    }

    /// WS8b HTTP seam for `Membership#mark_unread_before`: order roots by timestamp and id,
    /// and retain a null pointer when the target is the first root. No callbacks broadcast
    /// this update; the read controller publishes only after the transaction succeeds.
    pub fn mark_unread_before(&mut self, tx: &mut Tx<'_>, message: &crate::Message) -> Result<()> {
        if message.room_id != self.room_id || message.thread_id.is_some() {
            return Err(crate::Error::RecordNotFound("Message"));
        }
        self.validate_organization(tx.conn(), self.room_category_id)?;
        let previous_id = query_one(
            tx.conn(),
            "SELECT id FROM messages WHERE room_id=? AND thread_id IS NULL AND (created_at,id)<(?,?) ORDER BY created_at DESC,id DESC LIMIT 1",
            params![self.room_id, message.created_at, message.id],
            |row| row.get::<_, i64>(0),
        )?;
        if self.unread_at == Some(message.created_at) && self.last_read_message_id == previous_id {
            return Ok(());
        }
        tx.conn().execute_cached(
            "UPDATE memberships SET unread_at=?,last_read_message_id=?,updated_at=? WHERE id=?",
            params![message.created_at, previous_id, tx.now(), self.id],
        )?;
        self.reload(tx.conn())
    }

    /// `latest_root_message_id`: the room's newest root (non-thread) message.
    pub fn latest_root_message_id(&self, conn: &Connection) -> Result<Option<i64>> {
        latest_root_message_id(conn, self.room_id)
    }

    pub fn unread(&self) -> bool {
        self.unread_at.is_some()
    }

    /// `destroy`: after commit the room leaves the member's sidebar
    /// (`broadcast_room_removal_to_user`), then the user's sockets reconnect, so their
    /// subscriptions to this room are dropped, and a direct room recomputes its member key
    /// (`after_destroy_commit :refresh_direct_member_key`), in the order the callbacks are
    /// declared. Huddle revocation, stream endings and last-host succession run synchronously.
    /// Agent revocation and calendar syncs belong to their owning workstreams.
    pub fn destroy(&self, tx: &mut Tx<'_>) -> Result<()> {
        crate::models::huddle_grant::HuddleGrant::revoke_for_membership(
            tx,
            self.id,
            &crate::models::room_delete::HuddleConfig::from_env(),
        )?;
        crate::models::huddle_grant::HuddleGrant::end_streams_for_membership(
            tx,
            self.room_id,
            self.id,
        )?;
        crate::models::AgentGrant::revoke_for_membership(tx, self.user_id, self.room_id)?;
        crate::ActivityItem::emit_hidden_in_room(tx, self.room_id, Some(self.user_id))?;
        crate::ScheduledMessage::emit_pending_in_room(tx, self.room_id, Some(self.user_id))?;
        tx.conn().execute_cached(
            r#"DELETE FROM "memberships" WHERE "memberships"."id" = ?"#,
            [self.id],
        )?;
        crate::models::slack_import::forget_left_out(tx.conn(), self.room_id, self.user_id)?;
        if self.stage_role == Some(StageRole::Host) {
            super::stage::host_departed(
                tx,
                self.room_id,
                self.user_id,
                &super::room_delete::HuddleConfig::from_env(),
            )?;
        }
        let (user_id, room_id) = (self.user_id, self.room_id);
        // Membership#sync_removed_room_calendar_entries reads the final committed
        // entries. Prepare durable intents from that same final state so an
        // enqueue rejection rolls back the removal (the WS17 queue contract).
        tx.before_commit_record_latest("membership_calendar_removal", self.id, move |tx| {
            let event_ids = query_all(
                tx.conn(),
                "SELECT c.event_id FROM event_calendar_entries c JOIN events e ON e.id=c.event_id WHERE c.user_id=? AND e.room_id=? ORDER BY c.id",
                [user_id, room_id],
                |row| row.get::<_, i64>(0),
            )?;
            for event_id in event_ids {
                tx.emit_after_commit(Event::job(&crate::models::calendar_event::SyncEntryJob {
                    event_id,
                    user_id,
                }));
            }
            Ok(())
        })?;
        tx.after_commit(move |tx| {
            // `dom_id(room, :list)` raises for a room that's gone, which the callback rescues.
            if let Some(room) = Room::find_by_id(tx.conn(), room_id)? {
                let broadcast = RoomRemovalBroadcast {
                    user_id,
                    room_id,
                    room_class: room.room_type.class_name().to_string(),
                };
                tx.emit_after_commit(Event::broadcast(&broadcast));
            }
            User::find(tx.conn(), user_id)?.reset_remote_connections(tx);
            // `remove_thread_membership` (WS8)
            crate::models::ThreadMembership::delete_for_room_member(tx, room_id, user_id)?;
            if let Some(room) = Room::find_by_id(tx.conn(), room_id)?.filter(Room::direct) {
                room.refresh_direct_member_key(tx)?;
            }
            Ok(())
        });
        Ok(())
    }

    // Membership::Connectable

    /// `raise_hand!`: a repeat keeps its original timestamp and skips validation/write.
    pub fn raise_hand(&mut self, tx: &mut Tx<'_>) -> Result<bool> {
        if self.hand_raised_at.is_some() {
            return Ok(false);
        }
        self.validate_call_attributes(
            tx.conn(),
            self.stage_role,
            Some(tx.now()),
            self.server_muted_at,
        )?;
        tx.conn().execute_cached(
            "UPDATE memberships SET hand_raised_at=?,updated_at=? WHERE id=?",
            params![tx.now(), tx.now(), self.id],
        )?;
        self.reload(tx.conn())?;
        Ok(true)
    }

    /// `lower_hand!`: Rails' update! succeeds even when nothing was raised, and does not
    /// touch updated_at for that no-op. Controllers still broadcast the roster on success.
    pub fn lower_hand(&mut self, tx: &mut Tx<'_>) -> Result<bool> {
        self.validate_call_attributes(tx.conn(), self.stage_role, None, self.server_muted_at)?;
        if self.hand_raised_at.is_some() {
            tx.conn().execute_cached(
                "UPDATE memberships SET hand_raised_at=NULL,updated_at=? WHERE id=?",
                params![tx.now(), self.id],
            )?;
            self.reload(tx.conn())?;
        }
        Ok(true)
    }

    /// Rails' stage/mute validations run before either revocation callback. The immediate
    /// transaction serializes the last-host guard with concurrent role changes.
    fn validate_call_attributes(
        &self,
        conn: &Connection,
        role: Option<StageRole>,
        hand: Option<Timestamp>,
        muted: Option<Timestamp>,
    ) -> Result<()> {
        let room = Room::find(conn, self.room_id)?;
        let mut errors = crate::Errors::default();
        if !room.stage() {
            if role.is_some() {
                errors.add("stage_role", "only exists on stage rooms");
            }
            if hand.is_some() {
                errors.add("hand_raised_at", "only exists on stage rooms");
            }
        }
        if hand.is_some() && role != Some(StageRole::Listener) {
            errors.add("hand_raised_at", "can only be raised by a listener");
        }
        if !room.stage() && !room.voice() && muted.is_some() {
            errors.add("server_muted_at", "only exists on stage and voice rooms");
        }
        if self.stage_role == Some(StageRole::Host)
            && role != self.stage_role
            && !sql::exists(
                conn,
                "SELECT 1 FROM memberships WHERE room_id=? AND stage_role='host' AND id!=? LIMIT 1",
                params![self.room_id, self.id],
            )?
        {
            errors.add("stage_role", "can't demote the last host");
        }
        self.validate_organization(conn, self.room_category_id)?;
        errors.into_result()
    }

    pub fn change_stage_role(&mut self, tx: &mut Tx<'_>, role: StageRole) -> Result<()> {
        self.change_stage_role_with_config(tx, role, &super::room_delete::HuddleConfig::from_env())
    }
    pub fn change_stage_role_with_config(
        &mut self,
        tx: &mut Tx<'_>,
        role: StageRole,
        config: &super::room_delete::HuddleConfig,
    ) -> Result<()> {
        self.validate_call_attributes(tx.conn(), Some(role), None, self.server_muted_at)?;
        if self.stage_role == Some(role) && self.hand_raised_at.is_none() {
            return Ok(());
        }
        let replace_grants = self.stage_role != Some(role)
            && (self.stage_role == Some(StageRole::Listener)) != (role == StageRole::Listener);
        if self.stage_role != Some(role) && !replace_grants {
            tx.conn().execute_cached("UPDATE huddle_grants SET stage_role=? WHERE membership_id=? AND revoked_at IS NULL", params![role, self.id])?;
        }
        tx.conn().execute_cached(
            "UPDATE memberships SET stage_role=?,hand_raised_at=NULL,updated_at=? WHERE id=?",
            params![role, tx.now(), self.id],
        )?;
        if replace_grants {
            crate::models::huddle_grant::HuddleGrant::replace_for_membership(tx, self.id, config)?;
        }
        self.reload(tx.conn())
    }

    pub fn server_mute(&mut self, tx: &mut Tx<'_>) -> Result<bool> {
        self.set_server_muted(tx, true, &super::room_delete::HuddleConfig::from_env())
    }
    pub fn server_unmute(&mut self, tx: &mut Tx<'_>) -> Result<bool> {
        self.set_server_muted(tx, false, &super::room_delete::HuddleConfig::from_env())
    }
    pub fn set_server_muted(
        &mut self,
        tx: &mut Tx<'_>,
        muted: bool,
        config: &super::room_delete::HuddleConfig,
    ) -> Result<bool> {
        if self.server_muted_at.is_some() == muted {
            return Ok(false);
        }
        let at = muted.then(|| tx.now());
        self.validate_call_attributes(tx.conn(), self.stage_role, self.hand_raised_at, at)?;
        crate::models::huddle_grant::HuddleGrant::revoke_for_membership(tx, self.id, config)?;
        tx.conn().execute_cached(
            "UPDATE memberships SET server_muted_at=?,updated_at=? WHERE id=?",
            params![at, tx.now(), self.id],
        )?;
        self.reload(tx.conn())?;
        Ok(true)
    }

    /// `Membership.disconnect_all`
    pub fn disconnect_all(tx: &mut Tx<'_>) -> Result<usize> {
        let now = tx.now();
        Ok(tx.conn().execute_cached(
            r#"UPDATE "memberships" SET "connected_at" = ?, "connections" = ?, "updated_at" = ? WHERE "memberships"."connected_at" >= ?"#,
            params![None::<Timestamp>, 0, now, Self::connection_cutoff(now)],
        )?)
    }

    /// `Membership.connect(membership, connections)`: no `updated_at`. The member now sees the
    /// room, so the read pointer moves to its newest root message and unread root-message inbox
    /// items up to that message are marked read.
    pub fn connect(tx: &mut Tx<'_>, membership: &Membership, connections: i64) -> Result<()> {
        let last_read_message_id = membership.latest_root_message_id(tx.conn())?;
        tx.conn().execute_cached(
            r#"UPDATE "memberships" SET "connections" = ?, "connected_at" = ?, "unread_at" = ?, "last_read_message_id" = ? WHERE "memberships"."id" = ?"#,
            params![connections, tx.now(), None::<Timestamp>, last_read_message_id, membership.id],
        )?;
        crate::ActivityItem::mark_room_messages_read(
            tx,
            membership.user_id,
            membership.room_id,
            last_read_message_id,
        )?;
        Ok(())
    }

    /// `connected?`
    pub fn is_connected(&self, now: Timestamp) -> bool {
        self.connected_at
            .is_some_and(|at| at >= Self::connection_cutoff(now))
    }

    /// `present`
    pub fn present(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        let connections = if self.is_connected(tx.now()) {
            self.connections + 1
        } else {
            1
        };
        Self::connect(tx, self, connections)
    }

    /// `connected`
    pub fn connected(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.increment_connections(tx)?;
        self.touch_connected_at(tx)
    }

    /// `disconnected`
    pub fn disconnected(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.decrement_connections(tx)?;
        if self.connections < 1 && self.connected_at.is_some() {
            let now = tx.now();
            tx.conn().execute_cached(
                r#"UPDATE "memberships" SET "connected_at" = ?, "updated_at" = ? WHERE "memberships"."id" = ?"#,
                params![None::<Timestamp>, now, self.id],
            )?;
            self.connected_at = None;
            self.updated_at = now;
        }
        Ok(())
    }

    /// `refresh_connection`
    pub fn refresh_connection(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        if !self.is_connected(tx.now()) {
            self.increment_connections(tx)?;
        }
        self.touch_connected_at(tx)
    }

    fn increment_connections(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        if self.is_connected(tx.now()) {
            self.update_counter(tx, 1)
        } else {
            self.update_connections(tx, 1)
        }
    }

    fn decrement_connections(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        if self.is_connected(tx.now()) {
            self.update_counter(tx, -1)
        } else {
            self.update_connections(tx, 0)
        }
    }

    /// `increment!(:connections, touch: true)` / `decrement!`
    fn update_counter(&mut self, tx: &mut Tx<'_>, by: i64) -> Result<()> {
        let now = tx.now();
        let sql = if by >= 0 {
            r#"UPDATE "memberships" SET "connections" = COALESCE("memberships"."connections", 0) + ?, "updated_at" = ? WHERE "memberships"."id" = ?"#
        } else {
            r#"UPDATE "memberships" SET "connections" = COALESCE("memberships"."connections", 0) - ?, "updated_at" = ? WHERE "memberships"."id" = ?"#
        };
        tx.conn()
            .execute_cached(sql, params![by.abs(), now, self.id])?;
        self.connections += by;
        self.updated_at = now;
        Ok(())
    }

    /// `update!(connections:)`, a no-op when unchanged.
    fn update_connections(&mut self, tx: &mut Tx<'_>, connections: i64) -> Result<()> {
        if self.connections == connections {
            return Ok(());
        }
        let now = tx.now();
        tx.conn().execute_cached(
            r#"UPDATE "memberships" SET "connections" = ?, "updated_at" = ? WHERE "memberships"."id" = ?"#,
            params![connections, now, self.id],
        )?;
        self.connections = connections;
        self.updated_at = now;
        Ok(())
    }

    /// `touch :connected_at`
    fn touch_connected_at(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        let now = tx.now();
        tx.conn().execute_cached(
            r#"UPDATE "memberships" SET "updated_at" = ?, "connected_at" = ? WHERE "memberships"."id" = ?"#,
            params![now, now, self.id],
        )?;
        self.connected_at = Some(now);
        self.updated_at = now;
        Ok(())
    }

    pub fn reload(&mut self, conn: &Connection) -> Result<()> {
        *self = Self::find(conn, self.id)?;
        Ok(())
    }
}

/// `Message.where(room_id:, thread_id: nil).order(created_at: :desc, id: :desc).pick(:id)`
pub(crate) fn latest_root_message_id(conn: &Connection, room_id: i64) -> Result<Option<i64>> {
    query_one(
        conn,
        r#"SELECT "messages"."id" FROM "messages" WHERE "messages"."room_id" = ? AND "messages"."thread_id" IS NULL ORDER BY "messages"."created_at" DESC, "messages"."id" DESC LIMIT 1"#,
        [room_id],
        |r| r.get(0),
    )
}

/// `Membership#broadcast_room_removal_to_user` (`after_destroy_commit`): the room leaves the
/// former member's sidebar, `broadcast_remove_to user, :rooms, target: [ room, :list ]`, preceded
/// by `[ room, :header_voice_participants ]` when huddles are configured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomRemovalBroadcast {
    pub user_id: i64,
    pub room_id: i64,
    /// The room's STI class (`Rooms::Open`), which its `dom_id` names.
    pub room_class: String,
}

impl Broadcast for RoomRemovalBroadcast {
    const KIND: &'static str = "Membership#broadcast_room_removal_to_user";
}
