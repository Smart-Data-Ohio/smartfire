//! A person's Tasks inbox: the questions and decisions agents put to them, and what they did.
//!
//! An inbox belongs to one person. Every lookup here takes the owner and answers
//! `RecordNotFound` for anyone else's item, administrators included. Agents write through
//! [`proposal`]; [`notice`] tells the owner about what arrived.
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef};
use rusqlite::{Row, ToSql, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};

use crate::models::{agent_posting, bot_webhook_fanout, channel_thread, ignore_policy};
use crate::sql::{count, query_all, query_one};
use crate::{
    Agent, AgentKind, ChannelThread, Connection, Errors, Event, Message, NewChannelThread,
    NewMessage, Result, Room, ThreadMembership, Timestamp, Tx, User,
};

pub mod notice;
pub mod proposal;

/// The most ids one read acknowledges.
pub const READ_LIMIT: usize = 200;
/// The most closed items a list carries: the latest closed. Open items are always all listed.
pub const ARCHIVE_LIMIT: i64 = 500;

/// An enum stored (and sent) as a lowercase word.
macro_rules! word {
    ($(#[$doc:meta])* $name:ident { $($variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "lowercase")]
        pub enum $name { $($variant),+ }
        impl $name {
            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => $word),+ }
            }
            pub fn parse(word: &str) -> Option<Self> {
                match word { $($word => Some(Self::$variant),)+ _ => None }
            }
        }
        impl ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                Ok(self.name().into())
            }
        }
        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                Self::parse(value.as_str()?).ok_or(FromSqlError::InvalidType)
            }
        }
    };
}

word!(TaskState { Open = "open", Closed = "closed" });
word!(ClosureReason { Answered = "answered", Done = "done", Dismissed = "dismissed" });
word!(
    /// Where an answer goes: the agent's DM with the owner, a room's timeline, or the thread of
    /// the item's anchor message.
    DestinationKind { Dm = "dm", Room = "room", Thread = "thread" }
);
word!(TaskSort { Manual = "manual", Latest = "latest", Channel = "channel", Agent = "agent" });
word!(ActionKind { Answer = "answer", Done = "done", Dismiss = "dismiss", Restore = "restore" });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum TaskBlock {
    Text { text: String },
    Quote { message_id: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskOption {
    pub id: String,
    pub label: String,
}

/// Serializable because a receipt keeps the item as an action left it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskItem {
    pub id: i64,
    pub owner_id: i64,
    pub agent_id: i64,
    pub stable_key: String,
    pub title: String,
    pub description: Option<String>,
    pub blocks: Vec<TaskBlock>,
    /// Every message the item cites, in order: the blocks' quotes, then the others.
    pub sources: Vec<i64>,
    pub destination: DestinationKind,
    pub room_id: Option<i64>,
    pub anchor_message_id: Option<i64>,
    pub anchor_thread_id: Option<i64>,
    pub options: Vec<TaskOption>,
    pub multiple: bool,
    pub state: TaskState,
    pub closure_reason: Option<ClosureReason>,
    pub answer_option_ids: Vec<String>,
    pub answer_body: Option<String>,
    pub answer_message_id: Option<i64>,
    pub version: i64,
    pub rank: i64,
    pub unread: bool,
    pub content_fingerprint: String,
    #[serde(with = "stored_time")]
    pub closed_at: Option<Timestamp>,
    #[serde(with = "stored_time")]
    pub created_at: Timestamp,
    #[serde(with = "stored_time")]
    pub updated_at: Timestamp,
}

/// Timestamps in a receipt, as the database writes them.
mod stored_time {
    use crate::Timestamp;
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub trait Stored: Sized {
        fn text(&self) -> Option<String>;
        fn parse(text: Option<String>) -> Option<Self>;
    }
    impl Stored for Timestamp {
        fn text(&self) -> Option<String> {
            Some(self.to_db())
        }
        fn parse(text: Option<String>) -> Option<Self> {
            Self::parse_db(&text?)
        }
    }
    impl Stored for Option<Timestamp> {
        fn text(&self) -> Option<String> {
            self.map(Timestamp::to_db)
        }
        fn parse(text: Option<String>) -> Option<Self> {
            match text {
                Some(text) => Timestamp::parse_db(&text).map(Some),
                None => Some(None),
            }
        }
    }

    pub fn serialize<T: Stored, S: Serializer>(time: &T, to: S) -> Result<S::Ok, S::Error> {
        time.text().serialize(to)
    }
    pub fn deserialize<'de, T: Stored, D: Deserializer<'de>>(from: D) -> Result<T, D::Error> {
        T::parse(Option::deserialize(from)?).ok_or_else(|| D::Error::custom("not a stored time"))
    }
}

/// On the owner's `user` topic: something in their Tasks changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskChange {
    pub owner_id: i64,
}
impl crate::events::Broadcast for TaskChange {
    const KIND: &'static str = "TaskItem#changed";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskCounts {
    /// Open items the owner hasn't seen.
    pub unread: i64,
    pub open: i64,
    pub archived: i64,
}

/// What a person did to one of their items.
#[derive(Debug, Clone)]
pub struct TaskAction {
    pub kind: ActionKind,
    /// The item version the person was looking at.
    pub version: i64,
    pub option_ids: Vec<String>,
    pub body: Option<String>,
}

#[derive(Debug)]
pub enum ActionOutcome {
    Committed {
        item: Box<TaskItem>,
        /// The answer, for as long as it exists.
        message_id: Option<i64>,
        /// Only the request that started the thread announces it.
        created_thread_id: Option<i64>,
    },
    Refused(Refusal),
}

/// Why nothing was written.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    Conflict(String),
    Invalid(Errors),
}
impl Refusal {
    fn conflict(message: &str) -> Self {
        Self::Conflict(message.into())
    }
    fn invalid(attribute: &'static str, message: &str) -> Self {
        let mut errors = Errors::default();
        errors.add(attribute, message);
        Self::Invalid(errors)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskPosition {
    Before(i64),
    After(i64),
    End,
}

/// What a receipt keeps: enough to answer a retry as the first request was answered. Previews
/// aren't in it, so a replay checks access again.
#[derive(Serialize, Deserialize)]
struct Committed {
    item: TaskItem,
    message_id: Option<i64>,
}

struct PostedAnswer {
    message: Message,
    created_thread_id: Option<i64>,
}

/// An item's destination, once the owner is known to reach it.
#[derive(Debug)]
pub enum Place {
    /// The DM with the agent's user, if one is open.
    Dm(Option<Room>, User),
    Room(Room),
    Thread(Room, Box<Message>, Option<ChannelThread>),
}

fn stored_json<T: DeserializeOwned>(row: &Row<'_>, name: &str) -> rusqlite::Result<T> {
    let index = row.as_ref().column_index(name)?;
    let text: Option<String> = row.get(index)?;
    serde_json::from_str(text.as_deref().unwrap_or("[]")).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

pub(crate) fn fingerprint(value: &serde_json::Value) -> String {
    hex::encode(Sha256::digest(value.to_string()))
}

impl TaskItem {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            owner_id: row.get("owner_id")?,
            agent_id: row.get("agent_id")?,
            stable_key: row.get("stable_key")?,
            title: row.get("title")?,
            description: row.get("description")?,
            blocks: stored_json(row, "blocks_json")?,
            sources: stored_json(row, "sources_json")?,
            destination: row.get("destination")?,
            room_id: row.get("room_id")?,
            anchor_message_id: row.get("anchor_message_id")?,
            anchor_thread_id: row.get("anchor_thread_id")?,
            options: stored_json(row, "options_json")?,
            multiple: row.get("multiple")?,
            state: row.get("state")?,
            closure_reason: row.get("closure_reason")?,
            answer_option_ids: stored_json(row, "answer_option_ids_json")?,
            answer_body: row.get("answer_body")?,
            answer_message_id: row.get("answer_message_id")?,
            version: row.get("version")?,
            rank: row.get("rank")?,
            unread: row.get("unread")?,
            content_fingerprint: row.get("content_fingerprint")?,
            closed_at: row.get("closed_at")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    /// Whether the item is closed by an answer. A reopened item keeps the old answer's columns.
    pub fn answered(&self) -> bool {
        self.closure_reason == Some(ClosureReason::Answered)
    }

    /// The owner's item, or `RecordNotFound` whoever else asks.
    pub fn find_owned(conn: &Connection, owner_id: i64, id: i64) -> Result<Self> {
        query_one(
            conn,
            "SELECT * FROM task_items WHERE id=? AND owner_id=?",
            [id, owner_id],
            Self::from_row,
        )?
        .ok_or(crate::Error::RecordNotFound("TaskItem"))
    }

    pub fn list(
        conn: &Connection,
        owner_id: i64,
        state: TaskState,
        sort: TaskSort,
        descending: bool,
    ) -> Result<Vec<Self>> {
        let direction = if descending { "DESC" } else { "ASC" };
        let key = match sort {
            TaskSort::Manual => format!("t.rank {direction}"),
            TaskSort::Latest => format!("t.updated_at {direction}"),
            // Items for a DM, or a channel the owner can't see now, come after the named ones.
            TaskSort::Channel => {
                format!("room.name IS NULL, room.name COLLATE NOCASE {direction}")
            }
            TaskSort::Agent => format!("bot.name COLLATE NOCASE {direction}"),
        };
        query_all(
            conn,
            &format!(
                "SELECT t.* FROM task_items t JOIN agents a ON a.id=t.agent_id JOIN users bot ON bot.id=a.user_id
                 LEFT JOIN rooms room ON room.id=t.room_id AND room.deleted_at IS NULL
                   AND EXISTS (SELECT 1 FROM memberships m WHERE m.room_id=room.id AND m.user_id=t.owner_id)
                 WHERE t.owner_id=?1 AND t.state=?2 AND (?2='open' OR t.id IN (
                   SELECT id FROM task_items WHERE owner_id=?1 AND state='closed' ORDER BY closed_at DESC,id DESC LIMIT ?3))
                 ORDER BY {key},t.rank,t.id"
            ),
            params![owner_id, state, ARCHIVE_LIMIT],
            Self::from_row,
        )
    }

    pub fn counts(conn: &Connection, owner_id: i64) -> Result<TaskCounts> {
        let of = |condition: &str| {
            count(
                conn,
                &format!("SELECT COUNT(*) FROM task_items WHERE owner_id=? AND {condition}"),
                [owner_id],
            )
        };
        Ok(TaskCounts {
            unread: of("unread=1 AND state='open'")?,
            open: of("state='open'")?,
            archived: of("state='closed'")?,
        })
    }

    /// The revision of the owner's own order. It starts at 1 and only a move changes it.
    pub fn order_version(conn: &Connection, owner_id: i64) -> Result<i64> {
        Ok(query_one(
            conn,
            "SELECT version FROM task_orders WHERE owner_id=?",
            [owner_id],
            |row| row.get(0),
        )?
        .unwrap_or(1))
    }

    /// The messages the items cite that `viewer_id` may read now, by id. One that was deleted, or
    /// that they can't reach, or whose author they ignore, is simply absent.
    pub fn readable_sources(
        conn: &Connection,
        viewer_id: i64,
        items: &[Self],
    ) -> Result<HashMap<i64, Message>> {
        let ids: Vec<_> = items.iter().map(|item| item.id).collect();
        let thread = channel_thread::readable_by_sql("m.thread_id", "?1");
        let author = ignore_policy::visible_sql("?1", "m.creator_id");
        Ok(query_all(
            conn,
            &format!(
                "SELECT m.* FROM messages m JOIN rooms r ON r.id=m.room_id AND r.deleted_at IS NULL
                 WHERE m.id IN (SELECT message_id FROM task_sources WHERE task_item_id IN (SELECT value FROM json_each(?2)))
                 AND EXISTS (SELECT 1 FROM memberships member WHERE member.room_id=m.room_id AND member.user_id=?1)
                 AND (m.thread_id IS NULL OR ({thread})) AND {author}"
            ),
            params![viewer_id, json!(ids).to_string()],
            Message::from_row,
        )?
        .into_iter()
        .map(|message| (message.id, message))
        .collect())
    }

    /// Where an answer would go. `None` once the thread or room the agent named is gone or the
    /// owner can't reach it: an answer then fails rather than going somewhere else.
    pub fn place(&self, conn: &Connection) -> Result<Option<Place>> {
        match self.destination {
            DestinationKind::Dm => {
                let Some(agent) = Agent::find(conn, self.agent_id)? else {
                    return Ok(None);
                };
                if agent.kind == AgentKind::Personal && agent.owner_id != Some(self.owner_id) {
                    return Ok(None);
                }
                let user = User::find(conn, agent.user_id)?;
                let room = Room::find_direct_for(conn, &[user.id, self.owner_id])?;
                Ok((room.is_some() || user.is_active()).then_some(Place::Dm(room, user)))
            }
            DestinationKind::Room => Ok(match self.room_id {
                Some(id) => Room::find_for_user(conn, self.owner_id, id)?.map(Place::Room),
                None => None,
            }),
            DestinationKind::Thread => {
                let anchor = match self.anchor_message_id {
                    Some(id) => Message::find_by_id(conn, id)?,
                    None => None,
                };
                let Some(anchor) = anchor else {
                    return Ok(None);
                };
                if self.room_id != Some(anchor.room_id) {
                    return Ok(None);
                }
                let Some(room) = Room::find_for_user(conn, self.owner_id, anchor.room_id)? else {
                    return Ok(None);
                };
                let thread = anchor_thread(conn, &anchor)?;
                if let Some(expected) = self.anchor_thread_id
                    && thread.as_ref().map(|t| t.id) != Some(expected)
                {
                    return Ok(None);
                }
                if let Some(thread) = &thread
                    && (thread.room_id != room.id || !thread.readable_by(conn, self.owner_id)?)
                {
                    return Ok(None);
                }
                Ok(Some(Place::Thread(room, Box::new(anchor), thread)))
            }
        }
    }

    /// Clears `unread` on the owner's items among `ids`. Seeing an item isn't handling it, so
    /// its version and state stay.
    pub fn mark_read(tx: &mut Tx<'_>, owner_id: i64, ids: &[i64]) -> Result<()> {
        let changed = tx.conn().execute(
            "UPDATE task_items SET unread=0 WHERE owner_id=?1 AND unread=1 AND id IN (SELECT value FROM json_each(?2))",
            params![owner_id, json!(ids).to_string()],
        )?;
        if changed > 0 {
            publish_change(tx, owner_id);
        }
        Ok(())
    }

    /// Moves one item in the owner's own order, and answers the order's next version, or `None`
    /// when `order_version` is stale. No item's version changes, so an answer being written
    /// stays good.
    pub fn move_to(
        tx: &mut Tx<'_>,
        owner_id: i64,
        id: i64,
        order_version: i64,
        position: TaskPosition,
    ) -> Result<Option<i64>> {
        let conn = tx.conn();
        Self::find_owned(conn, owner_id, id)?;
        let rank_of = |target| Self::find_owned(conn, owner_id, target).map(|item| item.rank);
        let rank = match position {
            TaskPosition::Before(target) => rank_of(target)?,
            TaskPosition::After(target) => rank_of(target)? + 1,
            TaskPosition::End => next_rank(conn, owner_id)?,
        };
        if Self::order_version(conn, owner_id)? != order_version {
            return Ok(None);
        }
        conn.execute(
            "UPDATE task_items SET rank=rank+1 WHERE owner_id=? AND rank>=?",
            [owner_id, rank],
        )?;
        conn.execute("UPDATE task_items SET rank=? WHERE id=?", [rank, id])?;
        let next = order_version + 1;
        conn.execute(
            "INSERT INTO task_orders(owner_id,version,updated_at) VALUES (?1,?2,?3)
             ON CONFLICT(owner_id) DO UPDATE SET version=?2,updated_at=?3",
            params![owner_id, next, tx.now()],
        )?;
        publish_change(tx, owner_id);
        Ok(Some(next))
    }

    /// Answers, closes or reopens the owner's item. The answer, the item and the receipt for
    /// `key` commit together or not at all: a refusal comes before any write, and a failure while
    /// posting rolls the transaction back.
    pub fn act(
        tx: &mut Tx<'_>,
        owner_id: i64,
        id: i64,
        key: &str,
        action: &TaskAction,
    ) -> Result<ActionOutcome> {
        let item = Self::find_owned(tx.conn(), owner_id, id)?;
        let chosen: BTreeSet<&str> = action.option_ids.iter().map(String::as_str).collect();
        let body = action.body.as_deref().map(str::trim);
        let body = body.filter(|body| !body.is_empty());
        let payload = fingerprint(&json!([id, action.kind, action.version, chosen, body]));
        let refused = |refusal| Ok(ActionOutcome::Refused(refusal));

        let receipt = query_one(
            tx.conn(),
            "SELECT payload_fingerprint,response_json FROM task_receipts WHERE owner_id=? AND idempotency_key=?",
            params![owner_id, key],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        if let Some((earlier, response)) = receipt {
            if earlier != payload {
                return refused(Refusal::conflict(
                    "Idempotency-Key was already used for a different action",
                ));
            }
            let Committed { item, message_id } = serde_json::from_str(&response)
                .map_err(|error| crate::Error::Other(error.to_string()))?;
            return Ok(ActionOutcome::Committed {
                item: Box::new(item),
                message_id,
                created_thread_id: None,
            });
        }
        if action.version != item.version {
            return refused(Refusal::conflict("This task has changed"));
        }
        let wanted = match action.kind {
            ActionKind::Restore => TaskState::Closed,
            _ => TaskState::Open,
        };
        if item.state != wanted {
            return refused(Refusal::Conflict(format!(
                "This task is already {}",
                item.state.name()
            )));
        }

        let selected: Vec<_> = item
            .options
            .iter()
            .filter(|option| chosen.contains(option.id.as_str()))
            .collect();
        let posted = if action.kind == ActionKind::Answer {
            if selected.len() != chosen.len() {
                return refused(Refusal::invalid("option_ids", "includes an unknown option"));
            }
            match item.answer(tx, &selected, body)? {
                Ok(answer) => Some(answer),
                Err(refusal) => return refused(refusal),
            }
        } else {
            None
        };
        let reason = match action.kind {
            ActionKind::Answer => Some(ClosureReason::Answered),
            ActionKind::Done => Some(ClosureReason::Done),
            ActionKind::Dismiss => Some(ClosureReason::Dismissed),
            ActionKind::Restore => None,
        };
        let now = tx.now();
        let state = match reason {
            Some(_) => TaskState::Closed,
            None => TaskState::Open,
        };
        tx.conn().execute(
            "UPDATE task_items SET state=?1,closure_reason=?2,closed_at=?3,unread=0,version=version+1,updated_at=?4 WHERE id=?5",
            params![state, reason, reason.map(|_| now), now, id],
        )?;
        if let Some(answer) = &posted {
            let option_ids: Vec<_> = selected.iter().map(|option| &option.id).collect();
            tx.conn().execute(
                "UPDATE task_items SET answer_option_ids_json=?,answer_body=?,answer_message_id=?,anchor_thread_id=? WHERE id=?",
                params![json!(option_ids).to_string(), body, answer.message.id, answer.message.thread_id, id],
            )?;
        }
        let committed = Committed {
            item: Self::find_owned(tx.conn(), owner_id, id)?,
            message_id: posted.as_ref().map(|answer| answer.message.id),
        };
        tx.conn().execute(
            "INSERT INTO task_receipts(owner_id,idempotency_key,task_item_id,action,payload_fingerprint,response_json,created_at) VALUES (?,?,?,?,?,?,?)",
            params![
                owner_id,
                key,
                id,
                action.kind,
                payload,
                json!(committed).to_string(),
                now
            ],
        )?;
        publish_change(tx, owner_id);
        Ok(ActionOutcome::Committed {
            item: Box::new(committed.item),
            message_id: committed.message_id,
            created_thread_id: posted.and_then(|answer| answer.created_thread_id),
        })
    }

    /// Checks an answer, then posts it as the owner.
    fn answer(
        &self,
        tx: &mut Tx<'_>,
        chosen: &[&TaskOption],
        body: Option<&str>,
    ) -> Result<std::result::Result<PostedAnswer, Refusal>> {
        if !self.multiple && chosen.len() > 1 {
            return Ok(Err(Refusal::invalid(
                "option_ids",
                "can hold only one option",
            )));
        }
        if chosen.is_empty() && body.is_none() {
            return Ok(Err(Refusal::invalid("body", "can't be blank")));
        }
        let Some(place) = self.place(tx.conn())? else {
            return Ok(Err(Refusal::conflict(
                "The place this answer goes to is no longer available",
            )));
        };
        if let Place::Thread(_, _, Some(thread)) = &place
            && thread.locked_at.is_some()
        {
            return Ok(Err(Refusal::conflict(channel_thread::LOCKED_MESSAGE)));
        }
        let attributes = self.answer_message(chosen, body);
        let posted = self.post(tx, place, attributes)?;
        agent_posting::broadcast_create(tx, &posted.message)?;
        bot_webhook_fanout::deliver(tx, &posted.message)?;
        Ok(Ok(posted))
    }

    fn answer_message(&self, chosen: &[&TaskOption], body: Option<&str>) -> NewMessage {
        let mut source = String::new();
        for option in chosen {
            if !source.is_empty() {
                source.push('\n');
            }
            if chosen.len() > 1 {
                source.push_str("- ");
            }
            // Escape only Markdown, mention and autolink syntax in the agent's option label.
            escape_option_label(option.label.trim(), &mut source);
        }
        if let Some(body) = body {
            if !source.is_empty() {
                source.push_str("\n\n");
            }
            source.push_str(body);
        }
        NewMessage {
            creator_id: self.owner_id,
            markdown_source: Some(source),
            ..Default::default()
        }
    }

    fn post(&self, tx: &mut Tx<'_>, place: Place, attributes: NewMessage) -> Result<PostedAnswer> {
        let room_id = match place {
            Place::Room(room) => room.id,
            Place::Dm(Some(room), _) => room.id,
            Place::Dm(None, user) => {
                let members = [user.id, self.owner_id];
                let room = Room::find_or_create_direct_for(tx, &members, self.owner_id)?;
                for membership in room.memberships(tx.conn())? {
                    tx.emit_after_commit(Event::broadcast(
                        &crate::broadcasts::Broadcast::MembershipChanged {
                            membership_id: membership.id,
                        },
                    ));
                }
                room.id
            }
            Place::Thread(room, anchor, thread) => {
                // Before a thread is started for an answer the room won't take.
                room.check_poster(tx.conn(), self.owner_id)?;
                let (mut thread, created_thread_id) = match thread {
                    Some(thread) => (thread, None),
                    None => {
                        let thread = ChannelThread::create(
                            tx,
                            NewChannelThread {
                                room_id: room.id,
                                creator_id: self.owner_id,
                                parent_message_id: Some(anchor.id),
                                ..Default::default()
                            },
                        )?;
                        ThreadMembership::join(tx, thread.id, self.owner_id)?;
                        let id = thread.id;
                        (thread, Some(id))
                    }
                };
                return Ok(PostedAnswer {
                    message: thread.post_message(tx, self.owner_id, attributes)?,
                    created_thread_id,
                });
            }
        };
        Ok(PostedAnswer {
            message: Message::create(
                tx,
                NewMessage {
                    room_id,
                    ..attributes
                },
            )?,
            created_thread_id: None,
        })
    }
}

/// The thread a reply to `anchor` belongs in: the one it's in, or the one it started.
fn anchor_thread(conn: &Connection, anchor: &Message) -> Result<Option<ChannelThread>> {
    match anchor.thread_id {
        Some(id) => ChannelThread::find_by_id(conn, id),
        None => ChannelThread::find_by_parent_message(conn, anchor.id),
    }
}

fn next_rank(conn: &Connection, owner_id: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(rank),0)+1 FROM task_items WHERE owner_id=?",
        [owner_id],
        |row| row.get(0),
    )?)
}

fn escape_option_label(label: &str, out: &mut String) {
    let mut leading_digits = true;
    let mut chars = label.chars().enumerate().peekable();
    while let Some((index, ch)) = chars.next() {
        let next = chars.peek().map(|(_, c)| *c);
        let escape = matches!(
            ch,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '~' | '!' | '|' | '@' | '&' | ':'
        ) || (index == 0 && matches!(ch, '#' | '-' | '+' | '='))
            || (ch == '.'
                && ((index > 0 && leading_digits)
                    || next.is_some_and(|c| c.is_ascii_alphabetic())))
            || (ch == ')' && index > 0 && leading_digits);
        if escape {
            out.push('\\');
        }
        out.push(ch);
        if !ch.is_ascii_digit() {
            leading_digits = false;
        }
    }
}

fn publish_change(tx: &mut Tx<'_>, owner_id: i64) {
    tx.broadcast_after_commit_once(&TaskChange { owner_id });
}
