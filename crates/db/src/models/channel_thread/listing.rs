//! The thread lists' pages: a room's threads, the work list and the forward picker. Each filters
//! and orders in SQL, reads one page after a keyset cursor, and leaves out the result's text,
//! which no list shows.
use super::*;

/// Threads one page of the room's list or the work list holds.
pub const THREADS_PER_PAGE: i64 = 200;

/// A thread's columns without `result_markdown`, which reads as `None` in a listed thread.
const LISTED_COLUMNS: &str = "channel_threads.id,channel_threads.room_id,channel_threads.creator_id,channel_threads.parent_message_id,channel_threads.name,channel_threads.visibility,channel_threads.auto_archive_after_minutes,channel_threads.closed_at,channel_threads.locked_at,channel_threads.last_activity_at,channel_threads.messages_count,NULL AS result_markdown,channel_threads.result_updated_at,channel_threads.result_updated_by_id,channel_threads.run_url,channel_threads.work_owner_id,channel_threads.work_status,channel_threads.work_status_changed_at,channel_threads.created_at,channel_threads.updated_at";

/// The sort key of a page's last thread: its `last_activity_at` or `updated_at`, and its id.
pub type ThreadCursor = (Timestamp, i64);

/// One page of a list, without its threads' results.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadPage {
    pub threads: Vec<ChannelThread>,
    /// Where the next page starts; `None` on the last one.
    pub next: Option<ThreadCursor>,
}

impl ThreadPage {
    /// `rows` holds up to one thread past `limit`, which only says that another page follows.
    pub fn new(
        mut rows: Vec<ChannelThread>,
        limit: i64,
        key: impl Fn(&ChannelThread) -> Timestamp,
    ) -> Self {
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next = rows
            .last()
            .filter(|_| more)
            .map(|last| (key(last), last.id));
        Self {
            threads: rows,
            next,
        }
    }
}

/// Which of a room's threads a list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomThreads {
    /// Neither closed (or stale) nor locked.
    Active,
    /// Closed (locked ones too), or stale outside boards.
    Closed,
    Locked,
    All,
    /// The viewer's `everything` memberships.
    Following,
    /// Tracked, and not done.
    Working,
    Done,
}

/// Without a cursor, a key that sorts after every stored time.
fn upper_bound(cursor: Option<ThreadCursor>) -> (String, i64) {
    cursor.map_or_else(|| ("~".to_owned(), i64::MAX), |(at, id)| (at.to_db(), id))
}

impl ChannelThread {
    /// A page of the threads in `room_id` that `viewer_id` can read, most recently active first.
    pub fn page_for_room(
        conn: &Connection,
        room_id: i64,
        viewer_id: i64,
        shown: RoomThreads,
        now: Timestamp,
        cursor: Option<ThreadCursor>,
    ) -> Result<ThreadPage> {
        let stale = STALE_SQL.replace('?', "?5");
        let closed = format!(
            "(closed_at IS NOT NULL OR (locked_at IS NULL AND room_id NOT IN (SELECT id FROM rooms WHERE type='Rooms::Board') AND {stale}))"
        );
        let predicate = match shown {
            RoomThreads::Active => format!("locked_at IS NULL AND NOT {closed}"),
            RoomThreads::Closed => closed,
            RoomThreads::Locked => "locked_at IS NOT NULL".into(),
            RoomThreads::All => "1".into(),
            RoomThreads::Following => "EXISTS (SELECT 1 FROM thread_memberships WHERE thread_id=channel_threads.id AND user_id=?2 AND involvement='everything')".into(),
            RoomThreads::Working => "work_status IS NOT NULL AND work_status!='done'".into(),
            RoomThreads::Done => "work_status='done'".into(),
        };
        let (at, id) = upper_bound(cursor);
        let rows = query_all(
            conn,
            &format!(
                "SELECT {LISTED_COLUMNS} FROM channel_threads WHERE room_id=?1 AND last_activity_at<=?3 AND (last_activity_at<?3 OR id<?4) AND {predicate} AND {} ORDER BY last_activity_at DESC,id DESC LIMIT ?6",
                readable_by_sql("channel_threads.id", "?2")
            ),
            params![
                room_id,
                viewer_id,
                at,
                id,
                now.to_db(),
                THREADS_PER_PAGE + 1
            ],
            Self::from_row,
        )?;
        Ok(ThreadPage::new(rows, THREADS_PER_PAGE, |thread| {
            thread.last_activity_at
        }))
    }

    /// A page of the tracked threads in the viewer's rooms, most recently updated first.
    pub fn visible_work_threads(
        conn: &Connection,
        viewer: &User,
        state: &str,
        cursor: Option<ThreadCursor>,
    ) -> Result<ThreadPage> {
        if !viewer.is_active() || viewer.is_bot() {
            return Ok(ThreadPage {
                threads: Vec::new(),
                next: None,
            });
        }
        let predicate = match state {
            "all" => "",
            "done" => " AND work_status='done'",
            "agents" => " AND work_owner_id IN (SELECT user_id FROM agents)",
            "boards" => " AND room_id IN (SELECT id FROM rooms WHERE type='Rooms::Board')",
            _ => " AND work_status!='done'",
        };
        let (at, id) = upper_bound(cursor);
        let rows = query_all(
            conn,
            &format!(
                "SELECT {LISTED_COLUMNS} FROM channel_threads WHERE work_status IS NOT NULL AND room_id IN (SELECT room_id FROM memberships WHERE user_id=?1) AND updated_at<=?2 AND (updated_at<?2 OR id<?3){predicate} AND {} ORDER BY updated_at DESC,id DESC LIMIT ?4",
                readable_by_sql("channel_threads.id", "?1")
            ),
            params![viewer.id, at, id, THREADS_PER_PAGE + 1],
            Self::from_row,
        )?;
        Ok(ThreadPage::new(rows, THREADS_PER_PAGE, |thread| {
            thread.updated_at
        }))
    }

    /// The forward picker's threads: of each room, up to `limit` unlocked ones that `viewer_id`
    /// can read, most recently active first. With `query` (lowercased), only those whose name
    /// contains it.
    pub fn forwardable_for_rooms(
        conn: &Connection,
        room_ids: &[i64],
        viewer_id: i64,
        query: Option<&str>,
        cursor: Option<ThreadCursor>,
        limit: i64,
    ) -> Result<HashMap<i64, ThreadPage>> {
        if room_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let named = if query.is_some() {
            register_name_contains(conn)?;
            "thread_name_contains(name,?5)"
        } else {
            "1"
        };
        let (at, id) = upper_bound(cursor);
        let rows = query_all(
            conn,
            &format!(
                "SELECT {LISTED_COLUMNS} FROM json_each(?1) room CROSS JOIN channel_threads WHERE channel_threads.id IN (SELECT id FROM channel_threads WHERE room_id=room.value AND locked_at IS NULL AND last_activity_at<=?3 AND (last_activity_at<?3 OR id<?4) AND {named} AND {} ORDER BY last_activity_at DESC,id DESC LIMIT ?6) ORDER BY channel_threads.last_activity_at DESC,channel_threads.id DESC",
                readable_by_sql("channel_threads.id", "?2")
            ),
            params![
                serde_json::json!(room_ids).to_string(),
                viewer_id,
                at,
                id,
                query,
                limit + 1
            ],
            Self::from_row,
        )?;
        let mut rooms: HashMap<i64, Vec<Self>> = HashMap::new();
        for thread in rows {
            rooms.entry(thread.room_id).or_default().push(thread);
        }
        Ok(rooms
            .into_iter()
            .map(|(room, threads)| {
                let page = ThreadPage::new(threads, limit, |thread| thread.last_activity_at);
                (room, page)
            })
            .collect())
    }
}

/// SQLite's `LOWER` folds ASCII only; the picker matches names in any script.
fn register_name_contains(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        "thread_name_contains",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let (name, query) = (ctx.get::<String>(0)?, ctx.get::<String>(1)?);
            Ok(name.to_lowercase().contains(&query))
        },
    )?;
    Ok(())
}
