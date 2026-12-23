//! Shared sidebar and app-icon badge counts.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::sql::query_all;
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
    let mut statement = conn.prepare_cached(&notification_counts_sql(room_id.is_some()))?;
    let rows = match room_id {
        Some(room_id) => {
            statement.query_map(rusqlite::params![user_id, now, room_id], counts_row)?
        }
        None => statement.query_map(rusqlite::params![user_id, now], counts_row)?,
    };
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The same counts for one room, keyed by viewer instead of room. Everyone's unread ranges end at
/// the newest message, so they're all counted on one read of the longest.
pub fn counts_for_members(
    conn: &Connection,
    user_ids: &[i64],
    room_id: i64,
    now: Timestamp,
) -> Result<HashMap<i64, RoomCounts>> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let viewers = serde_json::json!(user_ids).to_string();
    let members = Member::load(conn, &viewers, room_id, now)?;
    let roots = Roots::load(
        conn,
        room_id,
        members.iter().filter_map(Member::range_floor),
    )?;
    let mut ignored = super::ignore_policy::ignored_authors_by_viewer(conn, user_ids)?;
    let mut pings = Ping::load(conn, &viewers, room_id)?;
    let mut counts = HashMap::new();
    for member in &members {
        let ignored = ignored.remove(&member.user_id).unwrap_or_default();
        let pings = pings.remove(&member.user_id).unwrap_or_default();
        let count = member.counts(&roots, &ignored, &pings);
        if count.unread > 0 || !pings.is_empty() {
            counts.insert(member.user_id, count);
        }
    }
    // Pings outlive a membership; they still count as mentions, as nothing else.
    for (user_id, pings) in pings {
        let mentions = pings.iter().filter(|ping| ping.mention).count() as i64;
        counts.insert(
            user_id,
            RoomCounts {
                mentions,
                ..Default::default()
            },
        );
    }
    Ok(counts)
}

/// A member of the room, as their counts depend on them.
struct Member {
    user_id: i64,
    /// Their effective involvement.
    involvement: Option<String>,
    unmuted: bool,
    /// The times stay as SQLite stores them, to compare as it compares them.
    unread_at: Option<String>,
    read_id: Option<i64>,
    read_created_at: Option<String>,
}

impl Member {
    fn load(conn: &Connection, viewers: &str, room_id: i64, now: Timestamp) -> Result<Vec<Self>> {
        let preferences = "viewer.inbox_preferences";
        let effective = super::notification_policy::involvement_sql("ms", preferences);
        let unmuted = super::notification_policy::unmuted_membership_sql("ms", preferences, "?2");
        query_all(
            conn,
            &format!(
                "SELECT ms.user_id, ({effective}), ({unmuted}), ms.unread_at,
                        ms.last_read_message_id, read.created_at
                 FROM memberships ms JOIN users viewer ON viewer.id=ms.user_id
                 LEFT JOIN messages read ON read.id = ms.last_read_message_id
                     AND read.room_id = ms.room_id AND read.thread_id IS NULL
                 WHERE ms.room_id=?3 AND ms.user_id IN (SELECT value FROM json_each(?1))"
            ),
            rusqlite::params![viewers, now, room_id],
            |row| {
                Ok(Self {
                    user_id: row.get(0)?,
                    involvement: row.get(1)?,
                    unmuted: row.get::<_, Option<bool>>(2)?.unwrap_or(false),
                    unread_at: row.get(3)?,
                    read_id: row.get(4)?,
                    read_created_at: row.get(5)?,
                })
            },
        )
    }

    fn involvement(&self) -> &str {
        self.involvement.as_deref().unwrap_or_default()
    }

    /// The earliest time in their unread range ([`IN_UNREAD_RANGE`]), if they have one.
    fn range_floor(&self) -> Option<&str> {
        let counts = self.unmuted
            && matches!(
                self.involvement(),
                "everything" | "mentions" | "muted" | "nothing"
            );
        let unread_at = self.unread_at.as_deref().filter(|_| counts)?;
        Some(self.read_created_at.as_deref().unwrap_or(unread_at))
    }

    /// The first of `roots` in their unread range.
    fn first_unread(&self, roots: &Roots) -> Option<usize> {
        let floor = self.range_floor()?;
        let read_id = self.read_id;
        Some(
            roots
                .messages
                .partition_point(|(at, id)| match at.as_str().cmp(floor) {
                    Ordering::Less => true,
                    Ordering::Equal => read_id.is_some_and(|read_id| *id <= read_id),
                    Ordering::Greater => false,
                }),
        )
    }

    /// `ignored` are the authors they ignore, and `pings` theirs in the room.
    fn counts(&self, roots: &Roots, ignored: &BTreeSet<i64>, pings: &[Ping]) -> RoomCounts {
        let first = self.first_unread(roots);
        let everything = self.involvement() == "everything";
        let mut counts = RoomCounts::default();
        if let Some(first) = first {
            let hidden = |authors: &HashMap<i64, Vec<usize>>| -> i64 {
                ignored.iter().map(|id| from(authors.get(id), first)).sum()
            };
            counts.unread = (roots.messages.len() - first) as i64 - hidden(&roots.by_author);
            if everything {
                let notes = from(Some(&roots.notes), first) - hidden(&roots.notes_by_author);
                let own = if ignored.contains(&self.user_id) {
                    0
                } else {
                    from(roots.by_author.get(&self.user_id), first)
                        - from(roots.notes_by_author.get(&self.user_id), first)
                };
                counts.notifications = counts.unread - notes - own;
            }
        }
        let mut notified = HashSet::new();
        for ping in pings {
            counts.mentions += i64::from(ping.mention);
            let pushes = match self.involvement() {
                "everything" | "mentions" => true,
                "muted" => ping.mention,
                _ => false,
            };
            if !self.unmuted || !pushes {
                continue;
            }
            if ping.in_thread {
                if ping.thread_unread && notified.insert(ping.message_id) {
                    counts.notifications += 1;
                    counts.thread_notifications += 1;
                }
            } else if let Some(at) = roots.position(ping)
                && first.is_some_and(|first| at >= first)
                && !(everything && roots.notifies(at, self.user_id))
                && notified.insert(ping.message_id)
            {
                counts.notifications += 1;
            }
        }
        counts
    }
}

/// The room's root messages since the earliest unread range began, oldest first, with the
/// positions of each author's and of the system notes, to count those from any point on.
#[derive(Default)]
struct Roots {
    messages: Vec<(String, i64)>,
    authors: Vec<i64>,
    by_author: HashMap<i64, Vec<usize>>,
    notes: Vec<usize>,
    notes_by_author: HashMap<i64, Vec<usize>>,
}

const ROOTS_SQL: &str = "SELECT m.created_at, m.id, m.creator_id, m.system_note FROM messages m
    WHERE m.room_id=?1 AND m.thread_id IS NULL AND m.created_at>=?2 ORDER BY m.created_at, m.id";

impl Roots {
    fn load<'a>(
        conn: &Connection,
        room_id: i64,
        floors: impl Iterator<Item = &'a str>,
    ) -> Result<Self> {
        let mut roots = Self::default();
        let Some(floor) = floors.min() else {
            return Ok(roots);
        };
        let mut statement = conn.prepare_cached(ROOTS_SQL)?;
        let mut rows = statement.query(rusqlite::params![room_id, floor])?;
        while let Some(row) = rows.next()? {
            let (at, author) = (roots.messages.len(), row.get(2)?);
            roots.messages.push((row.get(0)?, row.get(1)?));
            roots.authors.push(author);
            roots.by_author.entry(author).or_default().push(at);
            if row.get(3)? {
                roots.notes.push(at);
                roots.notes_by_author.entry(author).or_default().push(at);
            }
        }
        Ok(roots)
    }

    fn position(&self, ping: &Ping) -> Option<usize> {
        self.messages
            .binary_search_by(|(at, id)| {
                (at.as_str(), *id).cmp(&(ping.created_at.as_str(), ping.message_id))
            })
            .ok()
    }

    /// Whether the message notifies a viewer who hears about everything.
    fn notifies(&self, at: usize, viewer: i64) -> bool {
        self.authors[at] != viewer && self.notes.binary_search(&at).is_err()
    }
}

/// How many of the ascending `positions` are `first` or later.
fn from(positions: Option<&Vec<usize>>, first: usize) -> i64 {
    positions.map_or(0, |all| all.len() - all.partition_point(|at| *at < first)) as i64
}

/// An unread mention, reply or thread item about a message the viewer can see.
struct Ping {
    message_id: i64,
    created_at: String,
    mention: bool,
    in_thread: bool,
    /// The thread is unread for them, from before this message.
    thread_unread: bool,
}

impl Ping {
    fn load(conn: &Connection, viewers: &str, room_id: i64) -> Result<HashMap<i64, Vec<Self>>> {
        let mut pings = HashMap::<i64, Vec<Self>>::new();
        for (viewer, ping) in query_all(
            conn,
            &format!(
                "SELECT activity_items.user_id, m.id, activity_items.event_type = 'mention',
                        m.thread_id IS NOT NULL,
                        EXISTS (SELECT 1 FROM thread_memberships tm WHERE tm.thread_id=m.thread_id
                            AND tm.user_id=activity_items.user_id AND tm.unread_at IS NOT NULL
                            AND (tm.last_read_message_id IS NULL OR m.id>tm.last_read_message_id)),
                        m.created_at
                 {}",
                pinged_sql("IN (SELECT value FROM json_each(?1))", "AND m.room_id = ?2")
            ),
            rusqlite::params![viewers, room_id],
            |row| {
                Ok((
                    row.get(0)?,
                    Self {
                        message_id: row.get(1)?,
                        mention: row.get(2)?,
                        in_thread: row.get(3)?,
                        thread_unread: row.get(4)?,
                        created_at: row.get(5)?,
                    },
                ))
            },
        )? {
            pings.entry(viewer).or_default().push(ping);
        }
        Ok(pings)
    }
}

/// `FROM` the viewers' unread pings and the messages `m` they're about, those they can see.
fn pinged_sql(viewers: &str, rooms: &str) -> String {
    let visible = visible_sql("activity_items.user_id");
    format!(
        "FROM activity_items INNER JOIN messages m ON m.id = activity_items.source_id
         WHERE activity_items.user_id {viewers} AND activity_items.source_type = 'Message'
             AND activity_items.read_at IS NULL
             AND activity_items.event_type IN ('mention','reply','thread_activity')
             {rooms} AND {visible}"
    )
}

/// Whether `viewer` can see the message `m`.
fn visible_sql(viewer: &str) -> String {
    let author = super::ignore_policy::visible_sql(viewer, "m.creator_id");
    let thread = crate::channel_thread::readable_by_sql("m.thread_id", viewer);
    format!("({author}) AND (m.thread_id IS NULL OR {thread})")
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
fn notification_counts_sql(one_room: bool) -> String {
    let bounds_only = if one_room { "AND ms.room_id = ?3" } else { "" };
    let pinged_only = if one_room { "AND m.room_id = ?3" } else { "" };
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
            WHERE ms.user_id = ?1 {bounds_only} AND ms.unread_at IS NOT NULL
                AND ({effective}) IN ('everything','mentions','muted','nothing') AND {unmuted}
        ), roots AS MATERIALIZED (
            SELECT b.user_id, m.room_id, m.id, b.involvement = 'everything'
                AND NOT m.system_note AND m.creator_id != b.user_id AS notifies
            FROM bounds b INNER JOIN messages m ON m.room_id = b.room_id AND m.thread_id IS NULL
            WHERE {IN_UNREAD_RANGE} AND {root_visible}
        ), pinged AS MATERIALIZED (
            SELECT activity_items.user_id, m.room_id, m.id, m.thread_id,
                activity_items.event_type = 'mention' AS mention
            {pinged}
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
        SELECT room_id, SUM(unread), SUM(mentions), SUM(notifications), SUM(threads) FROM (
            SELECT room_id, 1 AS unread, 0 AS mentions, 0 AS notifications, 0 AS threads FROM roots
            UNION ALL SELECT room_id, 0, mention, 0, 0 FROM pinged
            UNION ALL SELECT room_id, 0, 0, 1, thread FROM notifying
        ) GROUP BY room_id"#,
        root_visible = visible_sql("b.user_id"),
        pinged = pinged_sql("= ?1", pinged_only),
    )
}

#[cfg(test)]
mod tests {
    use super::{ROOTS_SQL, Timestamp, notification_counts_sql};

    /// The counts read the unread range and the viewer's unread pings through their indexes,
    /// for every room and for one: never a room's whole history by `room_id`, nor every inbox
    /// item the viewer ever had (SQLite's plan with no statistics, as production runs).
    #[test]
    fn the_counts_never_walk_a_rooms_history_or_the_whole_inbox() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::schema::prepare(&mut conn, "production", &crate::SystemClock).unwrap();
        for one_room in [false, true] {
            let sql = format!("EXPLAIN QUERY PLAN {}", notification_counts_sql(one_room));
            let mut statement = conn.prepare(&sql).unwrap();
            let now = Timestamp::parse_db("2035-01-01T12:00:00Z").unwrap();
            let mut params = vec![
                rusqlite::types::Value::Integer(1),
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
            let counts = super::notification_counts(&conn, 1, one_room.then_some(2), now);
            assert!(counts.unwrap().is_empty());
        }
    }
    /// Every member counted at once, against the query for one viewer, over random rooms: ranges
    /// with and without a read message, ties, ignored authors and their agents, system notes, levels, mutes,
    /// pings in the room and in threads, and pings left behind by a membership.
    #[test]
    fn members_counted_together_match_each_viewers_own_query() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::schema::prepare(&mut conn, "production", &crate::SystemClock).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        conn.pragma_update(None, "ignore_check_constraints", true)
            .unwrap();
        conn.execute("INSERT INTO rooms(id,name,type,creator_id,created_at,updated_at) VALUES (2,'r','Rooms::Open',1,'x','x')", [])
            .unwrap();
        let now = Timestamp::parse_db("2026-01-01 12:00:00").unwrap();
        let mut seed = 7u64;
        let mut pick = move |n: u64| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let at = |n: u64| format!("2026-01-01 10:00:{:02}", n);
        let (mut seen, mut notified, mut threaded) = (0, 0, 0);
        for round in 0..60 {
            for table in [
                "users",
                "memberships",
                "messages",
                "channel_threads",
                "thread_memberships",
                "activity_items",
                "user_blocks",
                "agents",
            ] {
                conn.execute(&format!("DELETE FROM {table}"), []).unwrap();
            }
            let users: Vec<i64> = (1..=8).collect();
            for user in &users {
                let preferences = match pick(9) {
                    0 => r#"{"room_notification_levels":{"2":"muted"}}"#,
                    1 => {
                        r#"{"room_notification_levels":{"2":null},"default_notification_level":"mentions"}"#
                    }
                    2 => r#"{"room_mute_until":{"2":"2026-01-01T13:00:00Z"}}"#,
                    3 => r#"{"room_mute_until":{"2":"2026-01-01T11:00:00Z"}}"#,
                    4 => r#"{"room_notification_levels":{"2":"nothing"}}"#,
                    _ => "{}",
                };
                conn.execute(
                    "INSERT INTO users(id,name,inbox_preferences,created_at,updated_at) VALUES (?1,'u'||?1,?2,'x','x')",
                    (user, preferences),
                )
                .unwrap();
                for other in &users {
                    if user != other && pick(6) == 0 {
                        conn.execute("INSERT INTO user_blocks(blocker_id,blocked_id,created_at) VALUES (?,?,'x')", (user, other)).unwrap();
                    }
                }
            }
            for agent in [7, 8] {
                let kind = ["personal", "personal", "team"][pick(3) as usize];
                conn.execute(
                    "INSERT INTO agents(user_id,owner_id,kind,created_at,updated_at) VALUES (?,?,?,'x','x')",
                    (agent, 1 + pick(6) as i64, kind),
                )
                .unwrap();
            }
            let visibility = if round % 6 == 0 { "private" } else { "public" };
            conn.execute("INSERT INTO channel_threads(id,room_id,creator_id,name,visibility,last_activity_at,created_at,updated_at) VALUES (5,2,1,'t',?,'x','x','x')", [visibility])
                .unwrap();
            for message in 1..=40i64 {
                let room = if pick(8) == 0 { 3 } else { 2 };
                let thread = (room == 2 && pick(4) == 0).then_some(5);
                conn.execute(
                    "INSERT INTO messages(id,client_message_id,room_id,thread_id,creator_id,system_note,created_at,updated_at) VALUES (?1,?1,?2,?3,?4,?5,?6,'x')",
                    (message, room, thread, 1 + pick(8) as i64, pick(7) == 0, at(pick(20))),
                )
                .unwrap();
            }
            for user in &users {
                if pick(8) > 0 {
                    let involvement = [
                        "everything",
                        "everything",
                        "mentions",
                        "muted",
                        "nothing",
                        "invisible",
                    ][pick(6) as usize];
                    let read = (pick(3) > 0).then(|| 1 + pick(44) as i64);
                    let unread = (pick(6) > 0).then(|| at(pick(20)));
                    conn.execute(
                        "INSERT INTO memberships(room_id,user_id,involvement,unread_at,last_read_message_id,created_at,updated_at) VALUES (2,?,?,?,?,'x','x')",
                        (user, involvement, unread, read),
                    )
                    .unwrap();
                }
                if pick(3) > 0 {
                    conn.execute(
                        "INSERT INTO thread_memberships(thread_id,user_id,unread_at,last_read_message_id,joined_at,created_at,updated_at) VALUES (5,?,?,?,'x','x','x')",
                        (user, (pick(3) > 0).then_some("x"), (pick(2) == 0).then(|| pick(40) as i64)),
                    )
                    .unwrap();
                }
                for _ in 0..pick(12) {
                    let event =
                        ["mention", "reply", "thread_activity", "keyword"][pick(4) as usize];
                    conn.execute(
                        "INSERT OR IGNORE INTO activity_items(user_id,source_type,source_id,event_type,read_at,created_at,updated_at) VALUES (?,'Message',?,?,?,'x','x')",
                        (user, 1 + pick(40) as i64, event, (pick(5) == 0).then_some("x")),
                    )
                    .unwrap();
                }
            }
            let together = super::counts_for_members(&conn, &users, 2, now).unwrap();
            for user in &users {
                let alone = super::notification_counts(&conn, *user, Some(2), now).unwrap();
                assert_eq!(
                    together.get(user),
                    alone.get(&2),
                    "round {round}, viewer {user}"
                );
            }
            seen += together.values().map(|counts| counts.unread).sum::<i64>();
            notified += together
                .values()
                .map(|counts| counts.notifications)
                .sum::<i64>();
            threaded += together
                .values()
                .map(|counts| counts.thread_notifications)
                .sum::<i64>();
        }
        assert!(
            seen > 1000 && notified > 500 && threaded > 20,
            "{seen} {notified} {threaded}"
        );
    }

    /// The room is read back from the earliest unread range only, through the timeline's index.
    #[test]
    fn counting_every_member_never_walks_the_rooms_history() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::schema::prepare(&mut conn, "production", &crate::SystemClock).unwrap();
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {ROOTS_SQL}"))
            .unwrap()
            .query_map((2, "2026-01-01"), |row| row.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            plan[0],
            "SEARCH m USING INDEX index_messages_on_room_thread_created (room_id=? AND thread_id=? AND created_at>?)"
        );
    }
}
