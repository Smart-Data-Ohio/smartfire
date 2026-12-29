//! Bounded, authorized agent reader windows. REST and MCP use the same reads.
use crate::sql::{query_all, query_one};
use crate::{ChannelThread, Connection, Message, Result};
use rusqlite::params;

pub fn message_by_ids(conn: &Connection, ids: &[i64]) -> Result<Option<Message>> {
    if ids.is_empty() {
        return Ok(None);
    }
    query_one(
        conn,
        "SELECT * FROM messages WHERE id IN (SELECT value FROM json_each(?)) ORDER BY id LIMIT 1",
        [serde_json::json!(ids).to_string()],
        Message::from_row,
    )
}
pub fn thread_by_ids(conn: &Connection, ids: &[i64]) -> Result<Option<ChannelThread>> {
    if ids.is_empty() {
        return Ok(None);
    }
    query_one(
        conn,
        "SELECT * FROM channel_threads WHERE id IN (SELECT value FROM json_each(?)) ORDER BY id LIMIT 1",
        [serde_json::json!(ids).to_string()],
        ChannelThread::from_row,
    )
}

#[derive(Clone, Copy)]
pub struct Conversation {
    pub room_id: i64,
    pub thread_id: Option<i64>,
}

impl Conversation {
    pub fn room_id(self) -> i64 {
        self.room_id
    }

    fn scope(self) -> (&'static str, i64, Option<i64>) {
        match self.thread_id {
            None => ("room_id=?1 AND thread_id IS NULL", self.room_id, None),
            Some(thread) => ("room_id=?1 AND thread_id=?2", self.room_id, Some(thread)),
        }
    }

    /// Rails resolves cursor arrays inside the conversation before applying either window.
    pub fn anchor(self, conn: &Connection, ids: &[i64]) -> Result<Option<i64>> {
        let (scope, room, thread) = self.scope();
        query_one(
            conn,
            &format!(
                "SELECT id FROM messages WHERE {scope} AND id IN (SELECT value FROM json_each(?3)) ORDER BY id LIMIT 1"
            ),
            params![room, thread, serde_json::json!(ids).to_string()],
            |row| row.get(0),
        )
    }

    pub fn window(
        self,
        conn: &Connection,
        before: Option<i64>,
        after: Option<i64>,
        inclusive: bool,
        limit: i64,
    ) -> Result<Vec<Message>> {
        let (scope, room, thread) = self.scope();
        let comparison = if inclusive { "<=" } else { "<" };
        let mut records = query_all(
            conn,
            &format!(
                "SELECT * FROM messages WHERE {scope} AND (?3 IS NULL OR id{comparison}?3) AND (?4 IS NULL OR id>?4) ORDER BY id DESC LIMIT ?5"
            ),
            params![room, thread, before, after, limit],
            Message::from_row,
        )?;
        records.reverse();
        Ok(records)
    }

    pub fn more(self, conn: &Connection, page: &[Message]) -> Result<(bool, bool)> {
        let (Some(first), Some(last)) = (page.first(), page.last()) else {
            return Ok((false, false));
        };
        let (scope, room, thread) = self.scope();
        Ok(conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE {scope} AND id<?3),
                             EXISTS(SELECT 1 FROM messages WHERE {scope} AND id>?4)"
            ),
            params![room, thread, first.id, last.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_pages_use_the_room_index_for_roots_and_thread_index_for_replies() {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::schema::prepare(&mut conn, "production", &crate::SystemClock).unwrap();
        let member = |thread_id| Conversation {
            room_id: 7,
            thread_id,
        };
        for (conversation, index) in [
            (member(None), "index_messages_on_room_id"),
            (member(Some(9)), "index_messages_on_thread_id"),
        ] {
            let (scope, room, thread) = conversation.scope();
            for query in [
                format!(
                    "SELECT * FROM messages WHERE {scope} AND (?3 IS NULL OR id<?3) ORDER BY id DESC LIMIT 50"
                ),
                format!("SELECT EXISTS(SELECT 1 FROM messages WHERE {scope} AND id>?3)"),
            ] {
                let plan = query_all(
                    &conn,
                    &format!("EXPLAIN QUERY PLAN {query}"),
                    params![room, thread, 100],
                    |row| row.get::<_, String>(3),
                )
                .unwrap()
                .join("\n");
                assert!(plan.contains(index), "{plan}");
            }
        }
    }
}
