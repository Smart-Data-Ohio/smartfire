//! Shared sidebar and app-icon badge counts.

use std::collections::HashMap;

use crate::{Connection, Result, Timestamp};

/// A room's counts for the viewer, from [`notification_counts`].
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct RoomCounts {
    /// Root messages in the room's unread range (`unreadCount`), as `room_unread::first_unread`
    /// counts them.
    pub unread: i64,
    /// Unread `mention` inbox items about messages in the room (`mentionCount`).
    pub mentions: i64,
    /// The red pill (`notificationCount`).
    pub notifications: i64,
    /// The part of `notifications` in threads (`threadNotificationCount`).
    pub thread_notifications: i64,
}

/// Inside the room's unread range, as `room_unread::first_unread` draws it, for a message `m`
/// against its membership's bounds `b`: the room is unread, and the message follows the last read
/// root message (or the moment it went unread, when there's no read position to go by). The
/// leading `created_at` bound follows from each case and lets SQLite seek
/// `index_messages_on_room_thread_created` instead of walking the room's whole timeline.
const IN_UNREAD_RANGE: &str = r#""b"."unread_at" IS NOT NULL AND "m"."created_at" >= COALESCE("b"."read_created_at", "b"."unread_at") AND CASE WHEN "b"."read_id" IS NULL THEN "m"."created_at" >= "b"."unread_at" WHEN "b"."read_created_at" IS NOT NULL THEN ("m"."created_at", "m"."id") > ("b"."read_created_at", "b"."read_id") ELSE ("m"."created_at", "m"."id") > ("b"."unread_at", "b"."read_id") END"#;

/// Each room's [`RoomCounts`] for the viewer, in one statement (so one read snapshot) over all
/// their rooms, or only `room_id`. Rooms with nothing to count are left out.
///
/// `unread` is every root message in the room's unread range, as the timeline's divider counts.
///
/// The red number is what classic would have pushed to the viewer and is still unread:
/// `Notifications::Policy#push` (`crates/db/src/models/notification_policy.rs`), leaving out
/// quiet hours and do-not-disturb, which only hold delivery back.
///
/// - root messages count while they're in the room's unread range, once per message, so reading
///   the room clears them: in an `everything` room every one but system notes and the viewer's
///   own; in a `mentions` room those with an unread mention or reply inbox item; in a `muted`
///   room those with an unread mention;
/// - in threads the unit is the unread inbox item, while the thread is unread for the viewer
///   (`thread_memberships.unread_at`) and posted after they last read it
///   (`thread_memberships.last_read_message_id`, so a reply that makes the thread unread again
///   doesn't bring back pings already read): classic reads a thread apart from its room, so
///   reading the room leaves them and reading the thread clears them. Keyword alerts and `nothing`
///   rooms aside, the recorder writes a thread's items exactly where the policy pushes (a
///   mention when the viewer follows the thread, every reply when they follow it with
///   `everything` in an `everything` or `mentions` room). Thread activity is grouped, one item per followed thread that moves to the
///   newest reply (`ActivityItem` recorder), so any number of ordinary replies in a thread
///   count 1; a mention or reply to you there is its own item and counts on its own. In a
///   `muted` room only mentions push;
/// - keyword alerts alone never push, so their items don't count; `nothing` and `invisible`
///   rooms never push, so they count none.
///
/// Reading the inbox item clears a ping too, since a ping counts only while it's unread both in
/// the inbox and where it was posted.
pub fn notification_counts(
    conn: &Connection,
    user_id: i64,
    room_id: Option<i64>,
    now: Timestamp,
) -> Result<HashMap<i64, RoomCounts>> {
    let mut statement = conn.prepare_cached(&notification_counts_sql(room_id.is_some(), false))?;
    let rows = match room_id {
        Some(room_id) => {
            statement.query_map(rusqlite::params![user_id, now, room_id], counts_row)?
        }
        None => statement.query_map(rusqlite::params![user_id, now], counts_row)?,
    };
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The same counts for one room, keyed by viewer instead of room.
pub fn counts_for_members(
    conn: &Connection,
    user_ids: &[i64],
    room_id: i64,
    now: Timestamp,
) -> Result<HashMap<i64, RoomCounts>> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut statement = conn.prepare_cached(&notification_counts_sql(true, true))?;
    let rows = statement.query_map(
        rusqlite::params![serde_json::json!(user_ids).to_string(), now, room_id],
        counts_row,
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn counts_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, RoomCounts)> {
    Ok((
        row.get(0)?,
        RoomCounts {
            unread: row.get(1)?,
            mentions: row.get(2)?,
            notifications: row.get(3)?,
            thread_notifications: row.get(4)?,
        },
    ))
}

/// Materialize the unread range and unread pings through their respective indexes.
/// Keep the viewer in both sets so a mention cannot match another viewer's unread root.
fn notification_counts_sql(one_room: bool, by_viewer: bool) -> String {
    let viewers = if by_viewer {
        "IN (SELECT value FROM json_each(?1))"
    } else {
        "= ?1"
    };
    let key = if by_viewer { "user_id" } else { "room_id" };
    let bounds_only = if one_room { "AND ms.room_id = ?3" } else { "" };
    let pinged_only = if one_room { "AND m.room_id = ?3" } else { "" };
    let visible = |viewer| {
        let author = super::ignore_policy::visible_sql(viewer, "m.creator_id");
        let thread = crate::channel_thread::readable_by_sql("m.thread_id", viewer);
        format!("({author}) AND (m.thread_id IS NULL OR {thread})")
    };
    let preferences = "viewer.inbox_preferences";
    let effective = super::notification_policy::involvement_sql("ms", preferences);
    let unmuted = super::notification_policy::unmuted_membership_sql("ms", preferences, "?2");
    format!(
        r#"WITH "bounds" AS (
            SELECT ms.user_id, ms.room_id, ({effective}) AS involvement, ms.unread_at,
                   ms.last_read_message_id AS read_id, read.created_at AS read_created_at
            FROM memberships ms JOIN users viewer ON viewer.id=ms.user_id
            LEFT JOIN messages read ON read.id = ms.last_read_message_id
                AND read.room_id = ms.room_id AND read.thread_id IS NULL
            WHERE ms.user_id {viewers} {bounds_only} AND ms.unread_at IS NOT NULL
                AND ({effective}) IN ('everything','mentions','muted','nothing') AND {unmuted}
        ), roots AS MATERIALIZED (
            SELECT b.user_id, m.room_id, m.id, b.involvement = 'everything'
                AND NOT m.system_note AND m.creator_id != b.user_id AS notifies
            FROM bounds b INNER JOIN messages m ON m.room_id = b.room_id AND m.thread_id IS NULL
            WHERE {IN_UNREAD_RANGE} AND {root_visible}
        ), pinged AS MATERIALIZED (
            SELECT activity_items.user_id, m.room_id, m.id, m.thread_id,
                activity_items.event_type = 'mention' AS mention
            FROM activity_items INNER JOIN messages m ON m.id = activity_items.source_id
            WHERE activity_items.user_id {viewers} AND activity_items.source_type = 'Message'
                AND activity_items.read_at IS NULL
                AND activity_items.event_type IN ('mention','reply','thread_activity')
                {pinged_only} AND {ping_visible}
        ), notifying AS (
            SELECT user_id, room_id, id, 0 AS thread FROM roots WHERE notifies
            UNION
            SELECT p.user_id, p.room_id, p.id, p.thread_id IS NOT NULL
            FROM pinged p INNER JOIN memberships ms ON ms.room_id=p.room_id AND ms.user_id=p.user_id
            JOIN users viewer ON viewer.id=p.user_id
            WHERE {unmuted} AND (({effective}) IN ('everything','mentions') OR (({effective})='muted' AND p.mention))
              AND CASE WHEN p.thread_id IS NULL THEN (p.user_id,p.id) IN (SELECT user_id,id FROM roots)
                  ELSE EXISTS (SELECT 1 FROM thread_memberships tm WHERE tm.thread_id=p.thread_id
                    AND tm.user_id=p.user_id AND tm.unread_at IS NOT NULL
                    AND (tm.last_read_message_id IS NULL OR p.id>tm.last_read_message_id)) END
        )
        SELECT {key}, SUM(unread), SUM(mentions), SUM(notifications), SUM(threads) FROM (
            SELECT {key}, 1 AS unread, 0 AS mentions, 0 AS notifications, 0 AS threads FROM roots
            UNION ALL SELECT {key}, 0, mention, 0, 0 FROM pinged
            UNION ALL SELECT {key}, 0, 0, 1, thread FROM notifying
        ) GROUP BY {key}"#,
        root_visible = visible("b.user_id"),
        ping_visible = visible("activity_items.user_id"),
    )
}

#[cfg(test)]
mod tests {
    use super::{Timestamp, notification_counts_sql};

    /// The counts read the unread range and the viewer's unread pings through their indexes,
    /// for every room and for one: never a room's whole history by `room_id`, nor every inbox
    /// item the viewer ever had (SQLite's plan with no statistics, as production runs).
    #[test]
    fn the_counts_never_walk_a_rooms_history_or_the_whole_inbox() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::schema::prepare(&mut conn, "production", &crate::SystemClock).unwrap();
        for (one_room, by_viewer) in [(false, false), (true, false), (true, true)] {
            let sql = format!(
                "EXPLAIN QUERY PLAN {}",
                notification_counts_sql(one_room, by_viewer)
            );
            let mut statement = conn.prepare(&sql).unwrap();
            let now = Timestamp::parse_db("2035-01-01T12:00:00Z").unwrap();
            let mut params = vec![
                if by_viewer {
                    rusqlite::types::Value::Text("[1,3]".into())
                } else {
                    rusqlite::types::Value::Integer(1)
                },
                rusqlite::types::Value::Text(now.to_db()),
            ];
            if one_room {
                params.push(rusqlite::types::Value::Integer(2));
            }
            let plan: Vec<String> = statement
                .query_map(rusqlite::params_from_iter(params), |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let text = plan.join("\n");
            assert!(
                !text.contains("index_messages_on_room_id "),
                "one_room={one_room}:\n{text}"
            );
            assert!(!text.contains("SCAN m"), "one_room={one_room}:\n{text}");
            assert!(
                !text.contains("SCAN activity_items"),
                "one_room={one_room}:\n{text}"
            );
            assert!(
                text.contains(
                    "SEARCH activity_items USING INDEX index_activity_items_on_unread_message_pings"
                ),
                "one_room={one_room}:\n{text}"
            );
            assert!(
                text.contains("SEARCH m USING INDEX index_messages_on_room_thread_created")
                    || text.contains(
                        "SEARCH m USING COVERING INDEX index_messages_on_room_thread_created"
                    ),
                "one_room={one_room}:\n{text}"
            );
            let counts = if by_viewer {
                super::counts_for_members(&conn, &[1, 3], 2, now)
            } else {
                super::notification_counts(&conn, 1, one_room.then_some(2), now)
            };
            assert!(counts.unwrap().is_empty());
        }
    }
}
