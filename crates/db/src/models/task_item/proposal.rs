//! What an agent may put in a person's Tasks, and what it sees of its own items. REST and MCP
//! pass the request object through unread and share these answers.
use rusqlite::params;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::{DestinationKind, TaskBlock, TaskItem, TaskOption, TaskState};
use super::{anchor_thread, fingerprint, next_rank, notice, publish_change};
use crate::models::agent_access::{
    capability_for_agent, find_room, has_capability_anywhere, thread_readable,
};
use crate::models::agent_payloads::json_time;
use crate::models::agent_service::{ServiceResult, invalid};
use crate::models::ignore_policy;
use crate::sql::{count, query_all, query_one};
use crate::{Agent, AgentKind, Connection, Errors, Message, Result, Room, Timestamp, Tx, User};

pub const KEY_LIMIT: usize = 128;
pub const TITLE_LIMIT: usize = 200;
pub const BLOCK_LIMIT: usize = 40;
pub const SOURCE_LIMIT: usize = 20;
/// Characters across the description and every text block.
pub const TEXT_LIMIT: usize = 16_000;
pub const OPTION_LIMIT: usize = 20;
/// The longest option id or label.
pub const OPTION_TEXT_LIMIT: usize = 200;
/// The most items one agent listing carries.
pub const LIST_LIMIT: i64 = 100;
const OPEN_LIMIT: i64 = 200;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    title: String,
    description: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    blocks: Vec<TaskBlock>,
    #[serde(default, deserialize_with = "or_default")]
    sources: Vec<i64>,
    #[serde(default, deserialize_with = "or_default")]
    options: Vec<TaskOption>,
    #[serde(default, deserialize_with = "or_default")]
    multiple: bool,
    room_id: Option<i64>,
    anchor_id: Option<i64>,
    target_user_id: Option<i64>,
    base_version: Option<i64>,
    notify: Option<bool>,
}

/// An explicit `null` reads as the field left out.
fn or_default<'de, T: Default + Deserialize<'de>, D: Deserializer<'de>>(
    from: D,
) -> std::result::Result<T, D::Error> {
    Ok(Option::deserialize(from)?.unwrap_or_default())
}

/// The resolved half of a destination: what the request named, checked against today's rows.
#[derive(Default)]
struct Destination {
    room_id: Option<i64>,
    thread_id: Option<i64>,
}

type Checked<T> = std::result::Result<T, ServiceResult>;

fn refuse<T>(message: &str, status: u16) -> Result<Checked<T>> {
    Ok(Err(ServiceResult::fail(message, status)))
}

/// Unwraps a [`Checked`], answering the caller's request with its refusal.
macro_rules! check {
    ($checked:expr) => {
        match $checked {
            Ok(value) => value,
            Err(refusal) => return Ok(refusal),
        }
    };
}

impl Proposal {
    fn errors(&self, key: &str) -> Errors {
        let mut errors = Errors::default();
        let length = |text: &str| text.chars().count();
        if key.is_empty()
            || length(key) > KEY_LIMIT
            || key.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            errors.add("key", "must be 1 to 128 printable characters, no spaces");
        }
        if self.title.is_empty()
            || length(&self.title) > TITLE_LIMIT
            || self.title.chars().any(char::is_control)
        {
            errors.add("title", "must be 1 to 200 characters on one line");
        }
        if self.blocks.len() > BLOCK_LIMIT {
            errors.add("blocks", "has too many blocks (maximum is 40)");
        }
        let texts = self.blocks.iter().filter_map(|block| match block {
            TaskBlock::Text { text } => Some(text.as_str()),
            TaskBlock::Quote { .. } => None,
        });
        if texts.clone().any(|text| text.trim().is_empty()) {
            errors.add("blocks", "can't hold a blank text block");
        }
        let description = self.description.as_deref().unwrap_or_default();
        if length(description) + texts.map(length).sum::<usize>() > TEXT_LIMIT {
            errors.add(
                "blocks",
                "and description are too long together (maximum is 16000 characters)",
            );
        }
        if self.cited().len() > SOURCE_LIMIT {
            errors.add("sources", "has too many messages (maximum is 20)");
        }
        if self.options.len() > OPTION_LIMIT {
            errors.add("options", "has too many options (maximum is 20)");
        }
        let fits = |text: &str| {
            !text.trim().is_empty()
                && length(text) <= OPTION_TEXT_LIMIT
                && !text.chars().any(char::is_control)
        };
        if !self.options.iter().all(|o| fits(&o.id) && fits(&o.label)) {
            errors.add(
                "options",
                "need an id and a label of 1 to 200 characters each",
            );
        }
        let ids: BTreeSet<_> = self.options.iter().map(|option| &option.id).collect();
        let labels: BTreeSet<_> = self.options.iter().map(|option| &option.label).collect();
        if ids.len() < self.options.len() || labels.len() < self.options.len() {
            errors.add("options", "must have unique ids and labels");
        }
        errors
    }

    /// The quotes in block order, then the other sources, each once.
    fn cited(&self) -> Vec<i64> {
        let quotes = self.blocks.iter().filter_map(|block| match block {
            TaskBlock::Quote { message_id } => Some(message_id),
            TaskBlock::Text { .. } => None,
        });
        let mut seen = BTreeSet::new();
        quotes
            .chain(&self.sources)
            .copied()
            .filter(|id| seen.insert(*id))
            .collect()
    }

    fn destination(&self) -> DestinationKind {
        match (self.anchor_id, self.room_id) {
            (Some(_), _) => DestinationKind::Thread,
            (None, Some(_)) => DestinationKind::Room,
            (None, None) => DestinationKind::Dm,
        }
    }

    /// Names the content alone, from the request, so a retry matches even once a message it
    /// cites is gone. An anchor's room is the anchor's to say.
    fn fingerprint(&self) -> String {
        let room = self.room_id.filter(|_| self.anchor_id.is_none());
        fingerprint(&json!([
            self.title,
            self.description,
            self.blocks,
            self.cited(),
            self.options,
            self.multiple,
            [self.anchor_id, room],
        ]))
    }
}

/// `PUT /agents/tasks/by-key/:key` and `put_task`: creates the item the key names for the person,
/// or replaces its content.
pub fn put(tx: &mut Tx<'_>, agent_id: i64, key: &str, request: Value) -> Result<ServiceResult> {
    let mut proposal: Proposal = match serde_json::from_value(request) {
        Ok(proposal) => proposal,
        Err(error) => return Ok(ServiceResult::fail(format!("Invalid task: {error}"), 422)),
    };
    proposal.title = proposal.title.trim().to_owned();
    proposal.description = proposal.description.filter(|text| !text.trim().is_empty());
    let errors = proposal.errors(key);
    if !errors.is_empty() {
        return Ok(invalid(errors));
    }
    let agent = Agent::find(tx.conn(), agent_id)?.ok_or(crate::Error::RecordNotFound("Agent"))?;
    if agent.paused() || !agent.active(tx.conn())? {
        return Ok(ServiceResult::fail("Forbidden: agent is paused", 403));
    }
    let owner_id = check!(target(tx.conn(), &agent, proposal.target_user_id)?);

    let existing = query_one(
        tx.conn(),
        &format!("{OWN_ITEMS} AND t.owner_id=?2 AND t.stable_key=?3"),
        params![agent_id, owner_id, key],
        TaskItem::from_row,
    )?;
    let content = proposal.fingerprint();
    if let Some(item) = &existing {
        if item.content_fingerprint == content {
            return Ok(ServiceResult::ok(payload(tx.conn(), &agent, item)?, 200));
        }
        if proposal.base_version != Some(item.version) {
            return Ok(conflict(
                &format!(
                    "base_version must be the task's current version, {}",
                    item.version
                ),
                Some(item.version),
            ));
        }
    } else if proposal.base_version.is_some() {
        return Ok(conflict(
            "No task has this key: leave out base_version",
            None,
        ));
    } else if count(
        tx.conn(),
        "SELECT COUNT(*) FROM task_items WHERE owner_id=? AND agent_id=? AND state='open'",
        [owner_id, agent_id],
    )? >= OPEN_LIMIT
    {
        return Ok(ServiceResult::fail(
            format!("You already have {OPEN_LIMIT} open tasks for this person"),
            422,
        ));
    }
    let mut destination = check!(resolve(tx.conn(), &agent, owner_id, &proposal)?);
    // Editing the same anchor must not redirect a reply to a replacement thread.
    if let Some(item) = &existing
        && proposal.anchor_id.is_some()
        && proposal.anchor_id == item.anchor_message_id
    {
        destination.thread_id = item.anchor_thread_id.or(destination.thread_id);
    }
    // A message the item already cites may since be gone: keeping it isn't citing it anew.
    let kept = existing.as_ref().map_or(&[][..], |item| &item.sources);
    let cited = proposal.cited();
    for id in cited.iter().filter(|id| !kept.contains(id)) {
        if readable_message(tx.conn(), &agent, *id)?.is_none() {
            return Ok(ServiceResult::fail(format!("Message {id} not found"), 404));
        }
    }
    let created = existing.is_none();
    let id = write(tx, owner_id, &agent, key, existing, &proposal, &destination)?;
    save_sources(tx, id, &cited)?;
    let item = find(tx.conn(), agent_id, id)?.ok_or(crate::Error::RecordNotFound("TaskItem"))?;
    if proposal.notify != Some(false) {
        notice::record(tx, &item, created)?;
    }
    publish_change(tx, owner_id);
    let status = if created { 201 } else { 200 };
    Ok(ServiceResult::ok(payload(tx.conn(), &agent, &item)?, status))
}

fn conflict(message: &str, version: Option<i64>) -> ServiceResult {
    ServiceResult {
        payload: Some(json!({"error": message, "version": version})),
        ..ServiceResult::fail(message, 409)
    }
}

fn write(
    tx: &Tx<'_>,
    owner_id: i64,
    agent: &Agent,
    key: &str,
    existing: Option<TaskItem>,
    proposal: &Proposal,
    destination: &Destination,
) -> Result<i64> {
    let (conn, now) = (tx.conn(), tx.now());
    let id = match existing {
        Some(item) => {
            conn.execute(
                "UPDATE task_items SET version=version+1 WHERE id=?",
                [item.id],
            )?;
            item.id
        }
        None => conn.query_row(
            "INSERT INTO task_items(owner_id,agent_id,stable_key,title,rank,content_fingerprint,created_at,updated_at)
             VALUES (?1,?2,?3,'',?4,'',?5,?5) RETURNING id",
            params![owner_id, agent.id, key, next_rank(conn, owner_id)?, now],
            |row| row.get(0),
        )?,
    };
    conn.execute(
        "UPDATE task_items SET title=?,description=?,blocks_json=?,sources_json=?,options_json=?,multiple=?,
           destination=?,room_id=?,anchor_message_id=?,anchor_thread_id=?,content_fingerprint=?,updated_at=? WHERE id=?",
        params![
            proposal.title,
            proposal.description,
            json!(proposal.blocks).to_string(),
            json!(proposal.cited()).to_string(),
            json!(proposal.options).to_string(),
            proposal.multiple,
            proposal.destination(),
            destination.room_id,
            proposal.anchor_id,
            destination.thread_id,
            proposal.fingerprint(),
            now,
            id
        ],
    )?;
    Ok(id)
}

/// Links the cited messages that still exist.
fn save_sources(tx: &Tx<'_>, id: i64, cited: &[i64]) -> Result<()> {
    tx.conn()
        .execute("DELETE FROM task_sources WHERE task_item_id=?", [id])?;
    tx.conn().execute(
        "INSERT INTO task_sources(task_item_id,message_id,position)
         SELECT ?1,cited.value,cited.key FROM json_each(?2) cited JOIN messages m ON m.id=cited.value",
        params![id, json!(cited).to_string()],
    )?;
    Ok(())
}

/// Whose inbox this is: a personal agent's owner and nobody else, or the active person a
/// workspace agent names.
fn target(conn: &Connection, agent: &Agent, named: Option<i64>) -> Result<Checked<i64>> {
    let id = match agent.kind {
        AgentKind::Personal => {
            if named.is_some() && named != agent.owner_id {
                return refuse("Personal agents may only propose tasks to their owner", 403);
            }
            agent.owner_id
        }
        AgentKind::Workspace => named,
    };
    let Some(id) = id else {
        return refuse("target_user_id is required", 422);
    };
    let person = User::find_by_id(conn, id)?.filter(|user| user.is_active() && !user.is_bot());
    // Someone ignoring the agent reads as absent, as a refused DM does.
    if person.is_none() || ignore_policy::ignored(conn, id, agent.user_id)? {
        return refuse("User not found", 404);
    }
    Ok(Ok(id))
}

fn resolve(
    conn: &Connection,
    agent: &Agent,
    owner_id: i64,
    proposal: &Proposal,
) -> Result<Checked<Destination>> {
    if let Some(anchor_id) = proposal.anchor_id {
        let Some(anchor) = readable_message(conn, agent, anchor_id)? else {
            return refuse("Anchor message not found", 404);
        };
        if proposal.room_id.is_some_and(|id| id != anchor.room_id) {
            return refuse("anchor_id isn't in room_id", 422);
        }
        if let Err(refusal) = shared_room(conn, agent, owner_id, anchor.room_id)? {
            return Ok(Err(refusal));
        }
        let thread = anchor_thread(conn, &anchor)?;
        if let Some(thread) = &thread
            && !(thread_readable(conn, agent, thread)? && thread.readable_by(conn, owner_id)?)
        {
            return refuse("Anchor message not found", 404);
        }
        return Ok(Ok(Destination {
            room_id: Some(anchor.room_id),
            thread_id: thread.map(|thread| thread.id),
        }));
    }
    if let Some(room_id) = proposal.room_id {
        return Ok(
            shared_room(conn, agent, owner_id, room_id)?.map(|()| Destination {
                room_id: Some(room_id),
                thread_id: None,
            }),
        );
    }
    if agent.kind == AgentKind::Workspace && !may_dm(conn, agent, owner_id)? {
        return refuse(
            "Forbidden: without the dm_anyone capability, give a room_id or anchor_id, or have an open DM with this person",
            403,
        );
    }
    Ok(Ok(Destination::default()))
}

/// The agent and the person both belong to the room, and the agent may take part there.
fn shared_room(
    conn: &Connection,
    agent: &Agent,
    owner_id: i64,
    room_id: i64,
) -> Result<Checked<()>> {
    if find_room(conn, agent, room_id)?.is_none() {
        return refuse("Room not found", 404);
    }
    let needed: &[&str] = match agent.kind {
        AgentKind::Personal => &["read_messages"],
        AgentKind::Workspace => &["read_messages", "post_messages"],
    };
    for capability in needed {
        if !capability_for_agent(conn, agent.id, capability, Some(room_id))? {
            return refuse(
                &format!("Forbidden: agent lacks {capability} capability"),
                403,
            );
        }
    }
    if Room::find_for_user(conn, owner_id, room_id)?.is_none() {
        return refuse("target_user_id isn't a member of this room", 422);
    }
    Ok(Ok(()))
}

fn may_dm(conn: &Connection, agent: &Agent, owner_id: i64) -> Result<bool> {
    if let Some(room) = Room::find_direct_for(conn, &[agent.user_id, owner_id])?
        && capability_for_agent(conn, agent.id, "post_messages", Some(room.id))?
    {
        return Ok(true);
    }
    Ok(capability_for_agent(conn, agent.id, "dm_anyone", None)?
        && has_capability_anywhere(conn, agent.id, "post_messages")?)
}

fn readable_message(conn: &Connection, agent: &Agent, id: i64) -> Result<Option<Message>> {
    let Some(message) = Message::find_by_id(conn, id)? else {
        return Ok(None);
    };
    if find_room(conn, agent, message.room_id)?.is_none()
        || !capability_for_agent(conn, agent.id, "read_messages", Some(message.room_id))?
    {
        return Ok(None);
    }
    if message.thread_id.is_some() {
        let thread = anchor_thread(conn, &message)?;
        match thread {
            Some(thread) if thread_readable(conn, agent, &thread)? => (),
            _ => return Ok(None),
        }
    }
    Ok(Some(message))
}

/// A personal agent that changed hands doesn't see what its earlier owner answered.
const OWN_ITEMS: &str = "SELECT t.*
  FROM task_items t JOIN agents a ON a.id=t.agent_id
  WHERE t.agent_id=?1 AND (a.kind!='personal' OR a.owner_id=t.owner_id)";

/// The agent's own items, newest change first.
pub fn list(conn: &Connection, agent_id: i64, state: Option<&str>) -> Result<ServiceResult> {
    let state = match state.filter(|word| !word.is_empty()) {
        None => None,
        Some(word) => match TaskState::parse(word) {
            Some(state) => Some(state),
            None => return Ok(ServiceResult::fail("state must be open or closed", 422)),
        },
    };
    let Some(agent) = Agent::find(conn, agent_id)? else {
        return Ok(ServiceResult::ok(json!({ "tasks": [] }), 200));
    };
    let items = query_all(
        conn,
        &format!(
            "{OWN_ITEMS} AND (?2 IS NULL OR t.state=?2) ORDER BY t.updated_at DESC,t.id DESC LIMIT ?3"
        ),
        params![agent_id, state, LIST_LIMIT],
        TaskItem::from_row,
    )?;
    let mut tasks = Vec::with_capacity(items.len());
    for item in &items {
        tasks.push(payload(conn, &agent, item)?);
    }
    Ok(ServiceResult::ok(json!({ "tasks": tasks }), 200))
}

fn find(conn: &Connection, agent_id: i64, id: i64) -> Result<Option<TaskItem>> {
    query_one(
        conn,
        &format!("{OWN_ITEMS} AND t.id=?2"),
        [agent_id, id],
        TaskItem::from_row,
    )
}

pub fn show(conn: &Connection, agent_id: i64, id: i64) -> Result<ServiceResult> {
    let Some(agent) = Agent::find(conn, agent_id)? else {
        return Ok(ServiceResult::fail("Task not found", 404));
    };
    Ok(match find(conn, agent_id, id)? {
        Some(item) => ServiceResult::ok(payload(conn, &agent, &item)?, 200),
        None => ServiceResult::fail("Task not found", 404),
    })
}

/// Answer metadata as its agent may see it:
/// - Deleted message or soft-deleted room clears both `message_id` and `body`.
/// - Unedited answer returns the stored `answer_body` (keeping option labels out of `body`).
/// - Edited answer reflects `markdown_source` only while the agent can still read the message.
fn answer_view(conn: &Connection, agent: &Agent, item: &TaskItem) -> Result<Option<Value>> {
    if !item.answered() {
        return Ok(None);
    }
    let Some(mid) = item.answer_message_id else {
        return Ok(Some(json!({
            "option_ids": item.answer_option_ids,
            "body": Value::Null,
            "message_id": Value::Null,
        })));
    };
    let live: Option<(Option<Timestamp>, Option<String>)> = query_one(
        conn,
        "SELECT m.edited_at, m.markdown_source FROM messages m
         JOIN rooms r ON r.id=m.room_id
         WHERE m.id=?1 AND r.deleted_at IS NULL",
        [mid],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let Some((edited_at, live_source)) = live else {
        return Ok(Some(json!({
            "option_ids": item.answer_option_ids,
            "body": Value::Null,
            "message_id": Value::Null,
        })));
    };
    let body = if edited_at.is_some() && readable_message(conn, agent, mid)?.is_some() {
        live_source
    } else {
        item.answer_body.clone()
    };
    Ok(Some(json!({
        "option_ids": item.answer_option_ids,
        "body": body,
        "message_id": mid,
    })))
}

/// The item as its agent sees it. Whether the person has seen it is theirs to know.
fn payload(conn: &Connection, agent: &Agent, item: &TaskItem) -> Result<Value> {
    let answer = answer_view(conn, agent, item)?;
    Ok(json!({
        "id": item.id,
        "key": item.stable_key,
        "target_user_id": item.owner_id,
        "title": item.title,
        "description": item.description,
        "blocks": item.blocks,
        "sources": item.sources,
        "options": item.options,
        "multiple": item.multiple,
        "destination": {
            "type": item.destination,
            "room_id": item.room_id,
            "anchor_id": item.anchor_message_id,
            "thread_id": item.anchor_thread_id,
        },
        "state": item.state,
        "closure_reason": item.closure_reason,
        "answer": answer,
        "version": item.version,
        "created_at": json_time(item.created_at),
        "updated_at": json_time(item.updated_at),
        "closed_at": item.closed_at.map(json_time as fn(Timestamp) -> String),
    }))
}
