//! ActivityItem.accessible_to and ActivityItemsController's ordered/filter/cursor query.
use std::collections::BTreeSet;
use std::sync::LazyLock;

use crate::database::Tx;
use crate::sql::{CachedStatements, query_all};
use crate::{ActivityItem, Connection, Result, Timestamp, User};
use rusqlite::types::Value;

use super::ActivityItemsRead;

/// Unfiltered is useful for counts and source lookups; the inbox defaults belong to its controller.
#[derive(Clone, Debug, Default)]
pub struct ActivityQuery<'a> {
    pub state: Option<&'a str>,
    pub type_filter: Option<&'a str>,
    pub before: Option<&'a str>,
    pub limit: Option<usize>,
}

/// The badge count and its per-user ordering token from one SQLite statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivityUnread {
    pub count: i64,
    pub revision: i64,
    pub evaluated_at: Timestamp,
}

/// The access queries are long and assembled from parts, so each is put together once.
fn authorized_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(build_authorized_sql);
    &SQL
}

fn event_types_sql() -> &'static str {
    static TYPES: LazyLock<String> =
        LazyLock::new(|| super::EVENT_TYPES.map(|kind| format!("'{kind}'")).join(","));
    &TYPES
}

fn build_authorized_sql() -> String {
    let mut sql = include_str!("access.sql").to_owned();
    for (marker, expression) in [
        ("MESSAGE_THREAD_ACCESS", "activity_messages.thread_id"),
        ("SAVED_THREAD_ACCESS", "activity_saved_messages.thread_id"),
        (
            "SCHEDULED_THREAD_ACCESS",
            "activity_scheduled_messages.thread_id",
        ),
    ] {
        let access =
            super::super::channel_thread::readable_by_sql(expression, "activity_items.user_id");
        sql = sql.replace(marker, &format!("({expression} IS NULL OR {access})"));
    }
    sql.push_str(&format!(
        " AND activity_items.event_type IN ({})",
        event_types_sql()
    ));
    sql
}

fn access_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let visible = crate::models::ignore_policy::visible_sql(
            "activity_items.user_id",
            activity_author_sql(),
        );
        format!(
            "{} AND (activity_items.source_type = 'SavedItem' OR {visible})",
            authorized_sql()
        )
    });
    &SQL
}

/// How many unread, unmuted items `?1` can see at `?2`.
fn unread_count_sql() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        let others = access_sql().replacen("SELECT activity_items.*", "SELECT COUNT(*)", 1)
            + " AND activity_items.source_type != 'Message'"
            + &unread_activity_sql()
            + &unmuted_activity_sql();
        format!("SELECT ({}) + ({others})", unread_messages_sql())
    });
    &SQL
}

/// The part of [`unread_count_sql`] about messages, by the same rules. Nearly every item is about
/// one, and the full query looks up every kind of source for each: this reads the viewer's
/// unmuted rooms once, then only each item's message.
fn unread_messages_sql() -> String {
    let unmuted = crate::models::notification_policy::unmuted_membership_sql(
        "memberships",
        "users.inbox_preferences",
        "?2",
    );
    let visible = crate::models::ignore_policy::visible_sql("?1", "messages.creator_id");
    let thread = super::super::channel_thread::readable_by_sql("messages.thread_id", "?1");
    let event_types = event_types_sql();
    format!(
        "WITH open_rooms AS MATERIALIZED (
            SELECT memberships.room_id FROM memberships JOIN users ON users.id=memberships.user_id
            WHERE memberships.user_id=?1 AND users.status=0 AND users.role!=2 AND {unmuted}
        )
        SELECT COUNT(*) FROM activity_items INDEXED BY index_activity_items_on_unread_message_pings
        CROSS JOIN messages ON messages.id=activity_items.source_id
        WHERE activity_items.user_id=?1 AND activity_items.source_type='Message'
            AND activity_items.event_type IN ({event_types})
            AND activity_items.read_at IS NULL AND activity_items.handled_at IS NULL
            AND messages.room_id IN (SELECT room_id FROM open_rooms) AND {visible}
            AND (messages.thread_id IS NULL OR {thread})"
    )
}

fn activity_author_sql() -> &'static str {
    // SavedItem remains accessible by choice. Session and
    // TwoFactorCredential are the recipient's own security events, with no external author.
    "COALESCE(activity_messages.creator_id, activity_saved_messages.creator_id, activity_huddle_grants.user_id, activity_events.organizer_id, activity_approval_agents.user_id, activity_budget_agents.user_id, activity_scheduled_messages.user_id)"
}

fn unread_activity_sql() -> String {
    let visible =
        crate::models::ignore_policy::visible_sql("activity_items.user_id", activity_author_sql());
    format!(
        " AND activity_items.read_at IS NULL AND activity_items.handled_at IS NULL AND {visible}"
    )
}

fn unmuted_activity_sql() -> String {
    let room = "COALESCE(activity_messages.room_id, activity_saved_messages.room_id, activity_huddle_grants.room_id, activity_events.room_id)";
    let favorite = "COALESCE(activity_message_memberships.favorite_position, activity_saved_memberships.favorite_position, activity_huddle_memberships.favorite_position, activity_event_memberships.favorite_position)";
    let room_category = "COALESCE(activity_message_memberships.room_category_id, activity_saved_memberships.room_category_id, activity_huddle_memberships.room_category_id, activity_event_memberships.room_category_id)";
    format!(
        " AND {}",
        crate::models::notification_policy::unmuted_scope_sql(
            room,
            favorite,
            room_category,
            "users.inbox_preferences",
            "?2",
        )
    )
}

impl ActivityItem {
    pub fn unread_snapshot(
        conn: &Connection,
        user_id: i64,
        now: Timestamp,
    ) -> Result<ActivityUnread> {
        static SQL: LazyLock<String> = LazyLock::new(|| {
            let count = unread_count_sql();
            format!("SELECT ({count}), activity_revision FROM users WHERE id = ?1")
        });
        Ok(
            crate::sql::query_one(conn, &SQL, rusqlite::params![user_id, now], |row| {
                Ok(ActivityUnread {
                    count: row.get(0)?,
                    revision: row.get(1)?,
                    evaluated_at: now,
                })
            })?
            .unwrap_or(ActivityUnread {
                count: 0,
                revision: 0,
                evaluated_at: now,
            }),
        )
    }

    pub fn accessible_to(conn: &Connection, user: &User) -> Result<Vec<Self>> {
        Self::query_accessible(conn, user, ActivityQuery::default())
    }

    pub fn find_accessible(conn: &Connection, user: &User, id: i64) -> Result<Option<Self>> {
        if !user.is_active() || user.is_bot() {
            return Ok(None);
        }
        let sql = format!("{} AND activity_items.id=?2", access_sql());
        crate::sql::query_one(conn, &sql, rusqlite::params![user.id, id], Self::from_row)
    }

    /// Source authorization without ignore filtering, for publication eligibility only.
    pub fn find_authorized(conn: &Connection, user: &User, id: i64) -> Result<Option<Self>> {
        if !user.is_active() || user.is_bot() {
            return Ok(None);
        }
        let sql = format!("{} AND activity_items.id=?2", authorized_sql());
        crate::sql::query_one(conn, &sql, rusqlite::params![user.id, id], Self::from_row)
    }

    pub fn unread_count(conn: &Connection, user: &User, now: Timestamp) -> Result<i64> {
        if !user.is_active() || user.is_bot() {
            return Ok(0);
        }
        Ok(
            conn.query_row_cached(unread_count_sql(), rusqlite::params![user.id, now], |row| {
                row.get(0)
            })?,
        )
    }

    pub fn query_accessible(
        conn: &Connection,
        user: &User,
        query: ActivityQuery<'_>,
    ) -> Result<Vec<Self>> {
        if !user.is_active() || user.is_bot() {
            return Ok(Vec::new());
        }
        let key = match query
            .before
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|before| before.parse().ok())
        {
            Some(id) => Self::find_accessible(conn, user, id)?.map(|row| (row.updated_at, row.id)),
            None => None,
        };
        Self::query_keyed(conn, user, &query, key)
    }

    /// The single-page app's page: [`Self::query_accessible`] with `query.before` ignored, starting
    /// strictly after the sort key `after` (`updated_at`, `id`) in `updated_at DESC, id DESC`
    /// order, whether or not that row still exists.
    pub fn query_accessible_after(
        conn: &Connection,
        user: &User,
        query: ActivityQuery<'_>,
        after: Option<(crate::Timestamp, i64)>,
    ) -> Result<Vec<Self>> {
        if !user.is_active() || user.is_bot() {
            return Ok(Vec::new());
        }
        Self::query_keyed(conn, user, &query, after)
    }

    fn query_keyed(
        conn: &Connection,
        user: &User,
        query: &ActivityQuery<'_>,
        key: Option<(crate::Timestamp, i64)>,
    ) -> Result<Vec<Self>> {
        let mut sql = access_sql().to_owned();
        let mut values = vec![Value::Integer(user.id)];
        if let Some((updated_at, id)) = key {
            sql.push_str(" AND (activity_items.updated_at < ? OR (activity_items.updated_at = ? AND activity_items.id < ?))");
            values.extend([
                Value::Text(updated_at.to_db()),
                Value::Text(updated_at.to_db()),
                Value::Integer(id),
            ]);
        }
        match query.state {
            Some("unread") => sql.push_str(
                " AND activity_items.read_at IS NULL AND activity_items.handled_at IS NULL",
            ),
            Some("read") => sql.push_str(
                " AND activity_items.read_at IS NOT NULL AND activity_items.handled_at IS NULL",
            ),
            Some("handled") => sql.push_str(" AND activity_items.handled_at IS NOT NULL"),
            _ => (),
        }
        let types: &[&str] = match query.type_filter {
            Some("mentions") => &["mention", "reply", "keyword_alert"],
            Some("threads") => &["thread_activity"],
            Some("events") => &[
                "event_invitation",
                "event_update",
                "event_cancelled",
                "event_reminder",
            ],
            Some("agents") => &["agent_approval_request", "agent_budget_exceeded"],
            Some("github") => &["pr_review_request"],
            Some("huddles") => &["huddle_started", "huddle_missed"],
            Some("reminders") => &["message_reminder"],
            Some("security") => &["new_sign_in", "two_factor_lockout"],
            _ => &[],
        };
        if !types.is_empty() {
            sql.push_str(&format!(
                " AND activity_items.event_type IN ({})",
                crate::sql::placeholders(types.len())
            ));
            values.extend(types.iter().map(|value| Value::Text((*value).to_string())));
        }
        sql.push_str(" ORDER BY activity_items.updated_at DESC,activity_items.id DESC");
        if let Some(limit) = query.limit {
            sql.push_str(" LIMIT ?");
            values.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        }
        query_all(
            conn,
            &sql,
            rusqlite::params_from_iter(values),
            Self::from_row,
        )
    }

    /// Marks every accessible unread inbox item for `user` read in one transaction (including
    /// items from muted rooms, so both the badge and the Unread inbox view clear completely, while
    /// preserving `unread_activity_sql()` ignore filtering so ignored-author saved-message
    /// reminders remain untouched).
    ///
    /// Publication slots (`activity.read`, sidebar refreshes, and huddle ring dismissals) are
    /// allocated from unfiltered state so they never leak the reader's ignore list (I1).
    pub fn mark_all_read(tx: &mut Tx<'_>, user: &User) -> Result<ActivityUnread> {
        let now = tx.now();
        if !user.is_active() || user.is_bot() {
            return Self::unread_snapshot(tx.conn(), user.id, now);
        }
        // Unfiltered authorized active `huddle_started` items (independent of `read_at` so
        // repeated mark-all-read calls allocate identical global ring slots whether the caller is
        // ignored or not, since ignored rows keep `read_at IS NULL` in SQLite).
        let huddle_sql = authorized_sql().to_owned()
            + " AND activity_items.source_type = 'HuddleGrant' \
               AND activity_items.event_type = 'huddle_started' \
               AND activity_items.handled_at IS NULL \
               ORDER BY activity_items.id";
        let active_huddles = query_all(tx.conn(), &huddle_sql, [user.id], Self::from_row)?;

        let sql = access_sql().replacen("SELECT activity_items.*", "SELECT activity_items.id", 1)
            + &unread_activity_sql();
        let ids: Vec<i64> = query_all(tx.conn(), &sql, [user.id], |row| row.get(0))?;
        let marked_ids: BTreeSet<i64> = ids.iter().copied().collect();
        if !ids.is_empty() {
            tx.conn().execute(
                "UPDATE activity_items SET read_at = ?1, updated_at = ?1 WHERE id IN (SELECT value FROM json_each(?2))",
                rusqlite::params![now, serde_json::json!(ids).to_string()],
            )?;
        }
        for huddle in active_huddles {
            let item = if marked_ids.contains(&huddle.id) {
                Self::find(tx.conn(), huddle.id)?
            } else if huddle.read_at.is_some() {
                // Already read on an earlier pass: re-emitting `state: "read"` is an idempotent
                // dismissal that preserves identical slot counts across ignored/non-ignored runs.
                huddle
            } else {
                // Ignored caller: keep DB untouched while preserving the ring dismissal slot
                // (`publish_current_ring` stamps `unchanged: true, silent: true`).
                Self {
                    read_at: Some(now),
                    updated_at: now,
                    ..huddle
                }
            };
            crate::models::huddle_invitations::enqueue_item_ring(tx, &item)?;
        }
        let snapshot = Self::unread_snapshot(tx.conn(), user.id, now)?;
        // Refresh every non-invisible room for this user (including closed DMs, which emit one
        // hidden `sidebar.row.removed` slot matching an open DM's `sidebar.row.upserted` slot)
        // so sidebar publication slots never depend on ignore-driven DM reopening (I1).
        let room_ids: Vec<i64> = query_all(
            tx.conn(),
            "SELECT m.room_id \
             FROM memberships m \
             INNER JOIN rooms r ON r.id = m.room_id \
             WHERE m.user_id = ?1 \
               AND r.deleted_at IS NULL \
               AND m.involvement != 'invisible' \
             ORDER BY m.room_id",
            [user.id],
            |row| row.get(0),
        )?;
        tx.emit_after_commit(crate::Event::broadcast(&ActivityItemsRead {
            user_id: user.id,
            item_ids: None,
            read_at: now.to_wire(),
            write_revision: snapshot.revision,
            room_ids,
        }));
        Ok(snapshot)
    }

    /// Marks unread root-message inbox items for `user_id` in `room_id` up to `up_to_message_id`
    /// as read, keeping the Activity inbox in sync when reading a room or DM.
    pub(crate) fn mark_room_messages_read(
        tx: &mut Tx<'_>,
        user_id: i64,
        room_id: i64,
        up_to_message_id: Option<i64>,
    ) -> Result<Vec<i64>> {
        let Some(up_to) = up_to_message_id else {
            return Ok(Vec::new());
        };
        let visible = crate::models::ignore_policy::visible_sql("ai.user_id", "m.creator_id");
        let event_types = event_types_sql();
        let sql = format!(
            "SELECT ai.id
             FROM activity_items ai
             INNER JOIN messages m ON m.id = ai.source_id
             LEFT JOIN messages read_msg ON read_msg.id = ?3
             WHERE ai.user_id = ?1
               AND ai.source_type = 'Message'
               AND ai.event_type IN ({event_types})
               AND ai.read_at IS NULL
               AND ai.handled_at IS NULL
               AND m.room_id = ?2
               AND m.thread_id IS NULL
               AND ((read_msg.id IS NOT NULL AND (m.created_at, m.id) <= (read_msg.created_at, read_msg.id))
                    OR (read_msg.id IS NULL AND m.id <= ?3))
               AND {visible}"
        );
        let ids: Vec<i64> = query_all(
            tx.conn(),
            &sql,
            rusqlite::params![user_id, room_id, up_to],
            |row| row.get(0),
        )?;
        Self::mark_message_ids_read(tx, user_id, ids)
    }

    /// Marks unread thread-message inbox items for `user_id` in `thread_id` up to
    /// `up_to_message_id` as read, keeping the Activity inbox in sync when reading a thread.
    pub(crate) fn mark_thread_messages_read(
        tx: &mut Tx<'_>,
        user_id: i64,
        thread_id: i64,
        up_to_message_id: Option<i64>,
    ) -> Result<Vec<i64>> {
        let Some(up_to) = up_to_message_id else {
            return Ok(Vec::new());
        };
        let visible = crate::models::ignore_policy::visible_sql("ai.user_id", "m.creator_id");
        let event_types = event_types_sql();
        let sql = format!(
            "SELECT ai.id
             FROM activity_items ai
             INNER JOIN messages m ON m.id = ai.source_id
             WHERE ai.user_id = ?1
               AND ai.source_type = 'Message'
               AND ai.event_type IN ({event_types})
               AND ai.read_at IS NULL
               AND ai.handled_at IS NULL
               AND m.thread_id = ?2
               AND m.id <= ?3
               AND {visible}"
        );
        let ids: Vec<i64> = query_all(
            tx.conn(),
            &sql,
            rusqlite::params![user_id, thread_id, up_to],
            |row| row.get(0),
        )?;
        Self::mark_message_ids_read(tx, user_id, ids)
    }

    /// Marks all readable unread message inbox items (root and thread) across `room_ids` read in
    /// one batch, for explicit "Mark as read" on one or more rooms/categories.
    pub fn mark_rooms_messages_read(
        tx: &mut Tx<'_>,
        user_id: i64,
        room_ids: &[i64],
    ) -> Result<Vec<i64>> {
        if room_ids.is_empty() {
            return Ok(Vec::new());
        }
        let visible = crate::models::ignore_policy::visible_sql("ai.user_id", "m.creator_id");
        let readable = super::super::channel_thread::readable_by_sql("m.thread_id", "ai.user_id");
        let event_types = event_types_sql();
        let sql = format!(
            "SELECT ai.id
             FROM activity_items ai
             INNER JOIN messages m ON m.id = ai.source_id
             WHERE ai.user_id = ?1
               AND ai.source_type = 'Message'
               AND ai.event_type IN ({event_types})
               AND ai.read_at IS NULL
               AND ai.handled_at IS NULL
               AND m.room_id IN (SELECT value FROM json_each(?2))
               AND (m.thread_id IS NULL OR ({readable}))
               AND {visible}"
        );
        let ids: Vec<i64> = query_all(
            tx.conn(),
            &sql,
            rusqlite::params![user_id, serde_json::json!(room_ids).to_string()],
            |row| row.get(0),
        )?;
        Self::mark_message_ids_read(tx, user_id, ids)
    }

    fn mark_message_ids_read(tx: &mut Tx<'_>, user_id: i64, ids: Vec<i64>) -> Result<Vec<i64>> {
        let now = tx.now();
        if !ids.is_empty() {
            tx.conn().execute(
                "UPDATE activity_items SET read_at = ?1, updated_at = ?1 WHERE id IN (SELECT value FROM json_each(?2))",
                rusqlite::params![now, serde_json::json!(ids).to_string()],
            )?;
        }
        let write_revision: i64 = crate::sql::query_one(
            tx.conn(),
            "SELECT activity_revision FROM users WHERE id = ?1",
            [user_id],
            |row| row.get(0),
        )?
        .unwrap_or(0);
        // Always emit one `activity.read` publication slot per read operation (even when `ids` is
        // empty) so global sequence slots never depend on the reader's ignore list (I1).
        tx.emit_after_commit(crate::Event::broadcast(&ActivityItemsRead {
            user_id,
            item_ids: Some(ids.clone()),
            read_at: now.to_wire(),
            write_revision,
            room_ids: Vec::new(),
        }));
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The split count against the full query it replaces, over random inboxes: rooms left,
    /// deleted and muted each way, private and public threads, ignored authors, handled and read
    /// items, saved items, and people who can't have an inbox.
    #[test]
    fn unread_messages_counted_apart_match_the_full_query() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::prepare(&mut conn, "production", &crate::SystemClock).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        conn.pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        let now = Timestamp::parse_db("2026-01-01 12:00:00").unwrap();
        let full = access_sql().replacen("SELECT activity_items.*", "SELECT COUNT(*)", 1)
            + &unread_activity_sql()
            + &unmuted_activity_sql();
        let mut seed = 11u64;
        let mut pick = move |n: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let run = |sql: &str, values: &[&dyn rusqlite::ToSql]| {
            conn.execute(sql, values).unwrap();
        };
        let (mut counted, mut differed_by_room) = (0, 0);
        for round in 0..80 {
            for table in [
                "users",
                "rooms",
                "memberships",
                "messages",
                "channel_threads",
                "thread_access_memberships",
                "activity_items",
                "saved_items",
                "user_blocks",
                "agents",
            ] {
                run(&format!("DELETE FROM {table}"), &[]);
            }
            for user in 1..=6i64 {
                let preferences = [
                    "{}",
                    "{}",
                    r#"{"room_mute_until":{"2":null,"3":"2026-01-01T13:00:00Z"}}"#,
                    r#"{"room_mute_until":{"2":"2026-01-01T11:00:00Z"}}"#,
                    r#"{"room_category_mute_until":{"7":null}}"#,
                    r#"{"workspace_category_mute_until":{"8":"2026-01-02T00:00:00Z"}}"#,
                ][pick(6) as usize];
                let role = [0, 0, 0, 1, 2, 3][pick(6) as usize];
                run(
                    "INSERT INTO users(id,name,role,status,inbox_preferences,created_at,updated_at) VALUES (?1,'u',?2,?3,?4,'x','x')",
                    &[&user, &role, &i64::from(pick(8) == 0), &preferences],
                );
                if pick(3) == 0 {
                    run(
                        "INSERT INTO user_blocks(blocker_id,blocked_id,created_at) VALUES (?,?,'x')",
                        &[&user, &(user % 6 + 1)],
                    );
                }
            }
            for room in 1..=5i64 {
                let kind = if room == 5 {
                    "Rooms::Direct"
                } else {
                    "Rooms::Open"
                };
                run(
                    "INSERT INTO rooms(id,name,type,creator_id,workspace_category_id,deleted_at,created_at,updated_at) VALUES (?,'r',?,1,?,?,'x','x')",
                    &[
                        &room,
                        &kind,
                        &(pick(2) == 0).then_some(8),
                        &(pick(8) == 0).then_some("x"),
                    ],
                );
                let visibility = if pick(2) == 0 { "private" } else { "public" };
                run(
                    "INSERT INTO channel_threads(id,room_id,creator_id,name,visibility,last_activity_at,created_at,updated_at) VALUES (?1,?1,1,'t',?2,'x','x','x')",
                    &[&room, &visibility],
                );
                for user in 1..=6i64 {
                    if pick(5) > 0 {
                        run(
                            "INSERT INTO memberships(room_id,user_id,favorite_position,room_category_id,created_at,updated_at) VALUES (?,?,?,?,'x','x')",
                            &[
                                &room,
                                &user,
                                &(pick(4) == 0).then_some(1),
                                &(pick(3) == 0).then_some(7),
                            ],
                        );
                    }
                    if pick(2) == 0 {
                        run(
                            "INSERT INTO thread_access_memberships(thread_id,user_id,created_at) VALUES (?,?,'x')",
                            &[&room, &user],
                        );
                    }
                }
            }
            for message in 1..=30i64 {
                let room = 1 + pick(5) as i64;
                run(
                    "INSERT INTO messages(id,client_message_id,room_id,thread_id,creator_id,created_at,updated_at) VALUES (?1,?1,?2,?3,?4,'x','x')",
                    &[
                        &message,
                        &room,
                        &(pick(3) == 0).then_some(room),
                        &(1 + pick(6) as i64),
                    ],
                );
            }
            for user in 1..=6i64 {
                for source in 1..=32i64 {
                    let kind = if pick(6) == 0 { "SavedItem" } else { "Message" };
                    if kind == "SavedItem" {
                        run(
                            "INSERT OR IGNORE INTO saved_items(id,user_id,message_id,created_at,updated_at) VALUES (?,?,?,'x','x')",
                            &[&source, &user, &(1 + pick(30) as i64)],
                        );
                    }
                    run(
                        "INSERT INTO activity_items(user_id,source_type,source_id,event_type,read_at,handled_at,created_at,updated_at) VALUES (?,?,?,'mention',?,?,'x','x')",
                        &[
                            &user,
                            &kind,
                            &source,
                            &(pick(4) == 0).then_some("x"),
                            &(pick(6) == 0).then_some("x"),
                        ],
                    );
                }
                let count = |sql: &str| -> i64 {
                    conn.query_row(sql, rusqlite::params![user, now], |row| row.get(0))
                        .unwrap()
                };
                let expected = count(&full);
                assert_eq!(
                    count(unread_count_sql()),
                    expected,
                    "round {round}, user {user}"
                );
                counted += expected;
                differed_by_room += i64::from(expected > 0 && expected < 20);
            }
        }
        assert!(
            counted > 2000 && differed_by_room > 100,
            "{counted} {differed_by_room}"
        );
    }
}
