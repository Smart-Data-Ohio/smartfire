//! Notifications::Policy: a pure decision over preloaded status/membership data.
use super::user_status_settings::UserStatusSettings;
use crate::sql::{placeholders, query_all, query_one};
use crate::{Involvement, Membership, Result, Room, ThreadInvolvement, Timestamp};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationKind {
    RoomMessage,
    ThreadMessage,
    Reminder,
    Huddle,
    HuddleJoin,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("Unknown notification kind: {0}")]
pub struct UnknownNotificationKind(pub String);

impl std::str::FromStr for NotificationKind {
    type Err = UnknownNotificationKind;
    fn from_str(kind: &str) -> std::result::Result<Self, Self::Err> {
        match kind {
            "room_message" => Ok(Self::RoomMessage),
            "thread_message" => Ok(Self::ThreadMessage),
            "reminder" => Ok(Self::Reminder),
            "huddle" => Ok(Self::Huddle),
            "huddle_join" => Ok(Self::HuddleJoin),
            other => Err(UnknownNotificationKind(other.into())),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationLevel {
    #[default]
    Everything,
    Mentions,
    Nothing,
}

impl NotificationLevel {
    pub fn involvement(self) -> Involvement {
        match self {
            Self::Everything => Involvement::Everything,
            Self::Mentions => Involvement::Mentions,
            Self::Nothing => Involvement::Nothing,
        }
    }
}

/// Category placement context for resolving whether a room inherits a category mute.
/// Matches sidebar placement: favorited rooms live in Favourites (never inheriting a category mute);
/// otherwise a personal `room_category_id` overrides any shared `workspace_category_id` (non-direct only).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoomMuteScope {
    pub favorited: bool,
    pub room_category_id: Option<i64>,
    pub workspace_category_id: Option<i64>,
}

impl RoomMuteScope {
    pub fn from_membership(membership: &Membership, room: &Room) -> Self {
        Self {
            favorited: membership.favorited(),
            room_category_id: membership.room_category_id,
            workspace_category_id: (!room.direct())
                .then_some(room.workspace_category_id)
                .flatten(),
        }
    }

    pub fn load(conn: &Connection, room_id: i64, user_id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            "SELECT m.favorite_position IS NOT NULL, m.room_category_id, \
                    CASE WHEN r.type != 'Rooms::Direct' THEN r.workspace_category_id ELSE NULL END \
             FROM memberships m \
             INNER JOIN rooms r ON r.id = m.room_id \
             WHERE m.room_id = ?1 AND m.user_id = ?2 \
             LIMIT 1",
            rusqlite::params![room_id, user_id],
            |row| {
                Ok(Self {
                    favorited: row.get(0)?,
                    room_category_id: row.get(1)?,
                    workspace_category_id: row.get(2)?,
                })
            },
        )
    }

    pub fn for_room_users(
        conn: &Connection,
        room_id: i64,
        user_ids: &[i64],
    ) -> Result<HashMap<i64, Self>> {
        if user_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut values = vec![room_id];
        values.extend(user_ids);
        let rows = query_all(
            conn,
            &format!(
                "SELECT m.user_id, m.favorite_position IS NOT NULL, m.room_category_id, \
                        CASE WHEN r.type != 'Rooms::Direct' THEN r.workspace_category_id ELSE NULL END \
                 FROM memberships m \
                 INNER JOIN rooms r ON r.id = m.room_id \
                 WHERE m.room_id = ? AND m.user_id IN ({})",
                placeholders(user_ids.len())
            ),
            rusqlite::params_from_iter(values),
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    Self {
                        favorited: row.get(1)?,
                        room_category_id: row.get(2)?,
                        workspace_category_id: row.get(3)?,
                    },
                ))
            },
        )?;
        Ok(rows.into_iter().collect())
    }
}

/// Existing memberships remain overrides until the person chooses to inherit.
/// A null mute deadline means muted until the person turns it back on.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationPreferences {
    #[serde(skip_serializing)]
    pub settings_revision: i64,
    pub default_notification_level: NotificationLevel,
    pub room_notification_levels: BTreeMap<i64, Option<NotificationLevel>>,
    pub room_mute_until: BTreeMap<i64, Option<jiff::Timestamp>>,
    pub room_category_mute_until: BTreeMap<i64, Option<jiff::Timestamp>>,
    pub workspace_category_mute_until: BTreeMap<i64, Option<jiff::Timestamp>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_sound: Option<bool>,
    /// The person's own `notification_sounds` row that replaces the chime; none plays the chime.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_sound_id: Option<i64>,
    /// How loud the built-in chime plays, 0–100 percent; full volume until set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_chime_volume: Option<i64>,
    #[serde(flatten)]
    pub legacy: BTreeMap<String, serde_json::Value>,
}

impl NotificationPreferences {
    pub fn load(conn: &Connection, user_id: i64) -> Result<Self> {
        let (raw, revision): (Option<String>, i64) = conn.query_row(
            "SELECT inbox_preferences,activity_revision FROM users WHERE id=?",
            [user_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut preferences = Self::parse(raw.as_deref());
        preferences.settings_revision = revision;
        Ok(preferences)
    }

    pub fn parse(raw: Option<&str>) -> Self {
        raw.and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default()
    }

    pub fn plays_message_sound(&self) -> bool {
        self.message_sound.unwrap_or(true)
    }

    pub fn chime_volume(&self) -> i64 {
        self.message_chime_volume.unwrap_or(100).clamp(0, 100)
    }

    fn deadline_active(
        map: &BTreeMap<i64, Option<jiff::Timestamp>>,
        id: i64,
        now: Timestamp,
    ) -> bool {
        map.get(&id)
            .is_some_and(|until| until.is_none_or(|until| until > now.jiff()))
    }

    pub fn muted(&self, room_id: i64, now: Timestamp) -> bool {
        Self::deadline_active(&self.room_mute_until, room_id, now)
    }

    pub fn room_category_muted(&self, category_id: i64, now: Timestamp) -> bool {
        Self::deadline_active(&self.room_category_mute_until, category_id, now)
    }

    pub fn workspace_category_muted(&self, category_id: i64, now: Timestamp) -> bool {
        Self::deadline_active(&self.workspace_category_mute_until, category_id, now)
    }

    /// Whether `room_id` is muted directly or via its effective sidebar category (`scope`).
    /// Favorited rooms never inherit a category mute; personal categories override shared ones.
    pub fn muted_in_scope(
        &self,
        room_id: i64,
        scope: Option<RoomMuteScope>,
        now: Timestamp,
    ) -> bool {
        if self.muted(room_id, now) {
            return true;
        }
        let Some(scope) = scope else {
            return false;
        };
        if scope.favorited {
            return false;
        }
        if let Some(category_id) = scope.room_category_id {
            return self.room_category_muted(category_id, now);
        }
        if let Some(category_id) = scope.workspace_category_id {
            return self.workspace_category_muted(category_id, now);
        }
        false
    }

    pub fn muted_for_room(&self, membership: &Membership, room: &Room, now: Timestamp) -> bool {
        self.muted_in_scope(
            room.id,
            Some(RoomMuteScope::from_membership(membership, room)),
            now,
        )
    }

    pub fn involvement(&self, room_id: i64, stored: Option<Involvement>) -> Option<Involvement> {
        self.room_notification_levels
            .get(&room_id)
            .map(|level| {
                level
                    .unwrap_or(self.default_notification_level)
                    .involvement()
            })
            .or(stored)
    }
}

pub const NOTIFICATION_PREFERENCE_KEYS: &[&str] = &[
    "default_notification_level",
    "room_notification_levels",
    "room_mute_until",
    "room_category_mute_until",
    "workspace_category_mute_until",
    "message_sound",
    "message_sound_id",
    "message_chime_volume",
];

pub fn valid_preference(key: &str, value: &serde_json::Value) -> bool {
    match key {
        "default_notification_level" => {
            serde_json::from_value::<NotificationLevel>(value.clone()).is_ok()
        }
        "room_notification_levels" => {
            serde_json::from_value::<BTreeMap<i64, Option<NotificationLevel>>>(value.clone())
                .is_ok_and(|levels| levels.keys().all(|id| *id > 0))
        }
        "room_mute_until" | "room_category_mute_until" | "workspace_category_mute_until" => {
            serde_json::from_value::<BTreeMap<i64, Option<jiff::Timestamp>>>(value.clone())
                .is_ok_and(|mutes| mutes.keys().all(|id| *id > 0))
        }
        "message_sound" => value.is_boolean(),
        "message_sound_id" => value.is_null() || value.as_i64().is_some_and(|id| id > 0),
        "message_chime_volume" => value
            .as_i64()
            .is_some_and(|volume| (0..=100).contains(&volume)),
        _ => false,
    }
}

/// These expressions read the same JSON policy in the aggregate badge queries.
pub fn involvement_sql(membership: &str, preferences: &str) -> String {
    let path = format!("'$.room_notification_levels.\"' || {membership}.room_id || '\"'");
    format!(
        "CASE json_type({preferences}, {path}) WHEN 'null' THEN COALESCE(json_extract({preferences}, '$.default_notification_level'), 'everything') WHEN 'text' THEN json_extract({preferences}, {path}) ELSE {membership}.involvement END"
    )
}

fn unmuted_map_entry_sql(map_key: &str, id_expr: &str, preferences: &str, now: &str) -> String {
    let path = format!("'$.{map_key}.\"' || ({id_expr}) || '\"'");
    format!(
        "(({id_expr}) IS NULL OR (COALESCE(json_type({preferences}, {path}), '') != 'null' AND (json_type({preferences}, {path}) IS NULL OR julianday(json_extract({preferences}, {path})) <= julianday({now}))))"
    )
}

pub fn unmuted_sql(room: &str, preferences: &str, now: &str) -> String {
    unmuted_map_entry_sql("room_mute_until", room, preferences, now)
}

pub fn unmuted_scope_sql(
    room_expr: &str,
    favorite_position_expr: &str,
    room_category_expr: &str,
    preferences: &str,
    now: &str,
) -> String {
    let direct = unmuted_map_entry_sql("room_mute_until", room_expr, preferences, now);
    let personal = unmuted_map_entry_sql(
        "room_category_mute_until",
        room_category_expr,
        preferences,
        now,
    );
    let ws_cat_expr = format!(
        "(SELECT CASE WHEN _mute_r.type != 'Rooms::Direct' THEN _mute_r.workspace_category_id ELSE NULL END FROM rooms _mute_r WHERE _mute_r.id = ({room_expr}))"
    );
    let shared = unmuted_map_entry_sql(
        "workspace_category_mute_until",
        &ws_cat_expr,
        preferences,
        now,
    );
    format!(
        "({direct} AND (({favorite_position_expr}) IS NOT NULL OR CASE WHEN ({room_category_expr}) IS NOT NULL THEN {personal} ELSE {shared} END))"
    )
}

pub fn unmuted_membership_sql(membership: &str, preferences: &str, now: &str) -> String {
    unmuted_scope_sql(
        &format!("{membership}.room_id"),
        &format!("{membership}.favorite_position"),
        &format!("{membership}.room_category_id"),
        preferences,
        now,
    )
}

/// `Some(None)` represents an existing membership whose involvement is SQL NULL.
pub struct NotificationPolicy<'a> {
    pub room_id: Option<i64>,
    pub room_mute_scope: Option<RoomMuteScope>,
    pub recipient: Option<&'a UserStatusSettings>,
    pub kind: NotificationKind,
    pub room_involvement: Option<Option<Involvement>>,
    pub thread_involvement: Option<ThreadInvolvement>,
    pub mentioned: bool,
    pub reply_to_recipient: bool,
    pub keyword_matched: bool,
    /// The actual sender's DndAllowedUser exception; no exception for a senderless reminder.
    pub dnd_exception: bool,
    pub now: Timestamp,
}

impl NotificationPolicy<'_> {
    fn room_involvement(&self) -> Option<Option<Involvement>> {
        self.room_involvement
            .map(|stored| match (self.recipient, self.room_id) {
                (Some(user), Some(room)) => user.notification_preferences.involvement(room, stored),
                _ => stored,
            })
    }
    fn muted(&self) -> bool {
        self.recipient
            .zip(self.room_id)
            .is_some_and(|(user, room)| {
                user.notification_preferences
                    .muted_in_scope(room, self.room_mute_scope, self.now)
            })
    }

    fn invisible(&self) -> bool {
        self.room_involvement() == Some(Some(Involvement::Invisible))
    }
    fn room_replies(&self) -> bool {
        matches!(
            self.room_involvement(),
            Some(Some(Involvement::Everything | Involvement::Mentions))
        )
    }
    fn room_mentions(&self) -> bool {
        self.room_replies() || self.room_involvement() == Some(Some(Involvement::Muted))
    }
    fn thread_mentions(&self) -> bool {
        matches!(
            self.thread_involvement,
            Some(ThreadInvolvement::Everything | ThreadInvolvement::Mentions)
        )
    }
    pub fn inbox_event_type(&self) -> Option<&'static str> {
        if self
            .recipient
            .zip(self.room_id)
            .is_some_and(|(user, room)| {
                user.notification_preferences
                    .room_notification_levels
                    .contains_key(&room)
                    && user.notification_preferences.involvement(room, None)
                        == Some(Involvement::Nothing)
            })
        {
            return None;
        }
        if !self.recipient.is_some_and(UserStatusSettings::active_human)
            || self.invisible()
            || self.muted()
        {
            return None;
        }
        match self.kind {
            NotificationKind::RoomMessage => {
                self.room_involvement()?;
                if self.mentioned {
                    Some("mention")
                } else if self.reply_to_recipient && self.room_replies() {
                    Some("reply")
                } else if self.keyword_matched {
                    Some("keyword_alert")
                } else {
                    None
                }
            }
            NotificationKind::ThreadMessage => {
                if self.thread_involvement? == ThreadInvolvement::Nothing {
                    return None;
                }
                self.room_involvement()?;
                if self.mentioned && self.thread_mentions() {
                    Some("mention")
                } else if self.thread_involvement == Some(ThreadInvolvement::Everything)
                    && self.room_replies()
                {
                    Some(if self.reply_to_recipient {
                        "reply"
                    } else {
                        "thread_activity"
                    })
                } else if self.keyword_matched {
                    Some("keyword_alert")
                } else {
                    None
                }
            }
            _ => None,
        }
    }
    pub fn push(&self) -> bool {
        self.recipient.is_some_and(|recipient| {
            !self.muted()
                && self.base_push()
                && (!recipient.quiet_for_push(self.now) || self.dnd_exception)
        })
    }
    pub fn sound(&self) -> bool {
        self.push()
    }
    fn base_push(&self) -> bool {
        use NotificationKind::*;
        match self.kind {
            Reminder | Huddle => true,
            HuddleJoin => {
                self.room_involvement().is_some()
                    && !matches!(
                        self.room_involvement(),
                        Some(Some(
                            Involvement::Invisible | Involvement::Nothing | Involvement::Muted
                        ))
                    )
            }
            RoomMessage => {
                self.room_involvement().is_some()
                    && !self.invisible()
                    && self.room_involvement() != Some(Some(Involvement::Nothing))
                    && (self.room_involvement() == Some(Some(Involvement::Everything))
                        || (self.mentioned && self.room_mentions())
                        || (self.reply_to_recipient && self.room_replies()))
            }
            ThreadMessage => {
                if self.room_involvement().is_none()
                    || self.invisible()
                    || self.room_involvement() == Some(Some(Involvement::Nothing))
                    || self.thread_involvement.is_none()
                    || self.thread_involvement == Some(ThreadInvolvement::Nothing)
                {
                    return false;
                }
                if self.room_involvement() == Some(Some(Involvement::Muted)) {
                    return self.mentioned && self.thread_mentions();
                }
                self.thread_involvement == Some(ThreadInvolvement::Everything)
                    || (self.mentioned && self.thread_mentions())
            }
        }
    }
}

/// One exception lookup for a delivery batch. Stars alone grant no exception in Rails.
pub fn dnd_exceptions_for(
    conn: &Connection,
    ids: &[i64],
    sender_id: Option<i64>,
) -> Result<HashSet<i64>> {
    let Some(sender_id) = sender_id.filter(|_| !ids.is_empty()) else {
        return Ok(HashSet::new());
    };
    let sql = format!(
        "SELECT user_id FROM dnd_allowed_users WHERE allowed_user_id=? AND user_id IN ({})",
        placeholders(ids.len())
    );
    let values: Vec<i64> = std::iter::once(sender_id)
        .chain(ids.iter().copied())
        .collect();
    Ok(
        query_all(conn, &sql, rusqlite::params_from_iter(values), |row| {
            row.get(0)
        })?
        .into_iter()
        .collect(),
    )
}
