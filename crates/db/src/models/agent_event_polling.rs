//! Agents::EventPolling. Request-specific message presentation is supplied by the
//! caller, keeping REST and MCP on the same domain without depending on HTML.
use super::agent_delivery::{AgentEvent, MESSAGE_TYPES, ruby_i64};
use super::agent_payloads::{RepositoryAccess, compact, json_time};
use crate::rich_text::{BasicRichText, RichText};
use crate::sql::{query_all, query_one};
use crate::{Agent, ChannelThread, Connection, Message, Result, Room, Timestamp, User};
use serde_json::{Value, json};
use std::collections::HashMap;

pub fn poll(
    conn: &Connection,
    agent_id: i64,
    since: Option<&Value>,
    limit: Option<&Value>,
    now: Timestamp,
    access: &RepositoryAccess,
    presenter: impl FnMut(&Message) -> Result<Value>,
) -> Result<Value> {
    poll_with_rich_text(
        conn,
        agent_id,
        since,
        limit,
        now,
        access,
        &BasicRichText,
        None,
        presenter,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn poll_with_rich_text(
    conn: &Connection,
    agent_id: i64,
    since: Option<&Value>,
    limit: Option<&Value>,
    now: Timestamp,
    access: &RepositoryAccess,
    rich_text: &dyn RichText,
    rooms: Option<&[i64]>,
    mut presenter: impl FnMut(&Message) -> Result<Value>,
) -> Result<Value> {
    let since = since.map_or(0, ruby_i64);
    let limit = limit.filter(|v| !blank(v)).map(ruby_i64);
    let events =
        super::agent_event_access::readable_page_in_rooms(conn, agent_id, since, limit, rooms)?;
    let next_since = events.last().map_or(since, |e| e.id);
    let context = PollContext::load(conn, agent_id, now, access, rich_text, &events)?;
    let mut payloads = vec![];
    for event in events {
        if let Some(payload) = context.payload(&event, &mut presenter)? {
            payloads.push(payload);
        }
    }
    if !access.valid(conn)? {
        return poll_with_rich_text(
            conn,
            agent_id,
            Some(&json!(since)),
            limit.as_ref().map(|value| json!(value)).as_ref(),
            now,
            &RepositoryAccess::default(),
            rich_text,
            rooms,
            presenter,
        );
    }
    Ok(json!({"events":payloads,"next_since":next_since}))
}

pub fn event_payload(
    conn: &Connection,
    event: &AgentEvent,
    now: Timestamp,
    access: &RepositoryAccess,
    presenter: impl FnMut(&Message) -> Result<Value>,
) -> Result<Option<Value>> {
    event_payload_with_rich_text(conn, event, now, access, &BasicRichText, presenter)
}

pub fn event_payload_with_rich_text(
    conn: &Connection,
    event: &AgentEvent,
    now: Timestamp,
    access: &RepositoryAccess,
    rich_text: &dyn RichText,
    mut presenter: impl FnMut(&Message) -> Result<Value>,
) -> Result<Option<Value>> {
    let fallback = RepositoryAccess::default();
    let access = if access.valid(conn)? {
        access
    } else {
        &fallback
    };
    PollContext::load(
        conn,
        event.agent_id,
        now,
        access,
        rich_text,
        std::slice::from_ref(event),
    )?
    .payload(event, &mut presenter)
}

fn blank(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => campfire_richtext::ruby::is_blank(s),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

struct PollContext<'a> {
    conn: &'a Connection,
    agent_id: i64,
    owner_id: Option<i64>,
    now: Timestamp,
    access: &'a RepositoryAccess,
    rich_text: &'a dyn RichText,
    rooms: HashMap<i64, Value>,
    actors: HashMap<i64, Value>,
}
impl<'a> PollContext<'a> {
    fn load(
        conn: &'a Connection,
        agent_id: i64,
        now: Timestamp,
        access: &'a RepositoryAccess,
        rich_text: &'a dyn RichText,
        events: &[AgentEvent],
    ) -> Result<Self> {
        let owner_id = conn.query_row(
            "SELECT owner_id FROM agents WHERE id=?",
            [agent_id],
            |row| row.get::<_, Option<i64>>(0),
        )?;
        let names = |table: &str, ids: Vec<i64>| -> Result<HashMap<i64, Value>> {
            if ids.is_empty() {
                return Ok(HashMap::new());
            }
            Ok(query_all(
                conn,
                &format!(
                    "SELECT id,name FROM {table} WHERE id IN (SELECT value FROM json_each(?))"
                ),
                [json!(ids).to_string()],
                |r| {
                    let id: i64 = r.get(0)?;
                    Ok((id, json!({"id":id,"name":r.get::<_,Option<String>>(1)?})))
                },
            )?
            .into_iter()
            .collect())
        };
        let rooms = names("rooms", events.iter().filter_map(|e| e.room_id).collect())?;
        let actors = names("users", events.iter().filter_map(|e| e.actor_id).collect())?;
        Ok(Self {
            conn,
            agent_id,
            owner_id,
            now,
            access,
            rich_text,
            rooms,
            actors,
        })
    }
    fn common(&self, e: &AgentEvent) -> Result<Value> {
        let room = e.room_id.and_then(|id| self.rooms.get(&id));
        let actor = e.actor_id.and_then(|id| self.actors.get(&id));
        Ok(compact(
            json!({"id":e.id,"event_type":e.event_type,"outcome":e.outcome,"created_at":json_time(e.created_at),"room":room,"actor":actor}),
        ))
    }
    fn payload(
        &self,
        e: &AgentEvent,
        presenter: &mut impl FnMut(&Message) -> Result<Value>,
    ) -> Result<Option<Value>> {
        let mut payload = self.common(e)?;
        if ["github_action_completed", "fizzy_action_completed"].contains(&e.event_type.as_str()) {
            payload[if e.event_type == "github_action_completed" {
                "github_action"
            } else {
                "fizzy_action"
            }] = compact(
                json!({"approval_id":e.metadata.get("approval_id"),"action":e.metadata.get("action"),"status":e.metadata.get("status"),"url":e.metadata.get("url"),"message":e.metadata.get("message")}),
            );
        } else if e.event_type == "approval_decided"
            || (e.message_id.is_none()
                && e.metadata
                    .get("approval_id")
                    .is_some_and(|v| !v.is_null() && *v != Value::Bool(false)))
        {
            let Some(approval) = self.approval(e)? else {
                return Ok(None);
            };
            payload["approval"] = approval;
        } else if e.event_type == "slash_command" {
            if let Some(id) = e.metadata.get("thread_id").filter(|v| !v.is_null()) {
                payload["thread_id"] = id.clone();
            }
            payload["command"] =
                json!({"name":e.metadata.get("command"),"arguments":e.metadata.get("arguments")});
            if let Some(options) = e.metadata.get("options") {
                payload["command"]["options"] = options.clone();
            }
        } else {
            if e.room_id.is_none() {
                return Ok(None);
            }
            let Some(message) = e
                .message_id
                .map(|id| Message::find_by_id(self.conn, id))
                .transpose()?
                .flatten()
            else {
                return Ok(None);
            };
            payload["room"] = query_one(
                self.conn,
                "SELECT id,name FROM rooms WHERE id=?",
                [message.room_id],
                |row| Ok(json!({"id":row.get::<_,i64>(0)?,"name":row.get::<_,Option<String>>(1)?})),
            )?
            .unwrap_or(Value::Null);
            // Rails emits hop before room/actor for message events. Preserve that wire order.
            let fields = payload.as_object_mut().expect("event object");
            let room = fields.shift_remove("room").expect("readable event room");
            let actor = fields.shift_remove("actor");
            fields.insert("hop".into(), json!(e.hop()));
            fields.insert("room".into(), room);
            if let Some(actor) = actor {
                fields.insert("actor".into(), actor);
            }
            payload["message"] = match presenter(&message) {
                Ok(message) => message,
                Err(crate::Error::RecordNotFound(_)) => return Ok(None),
                Err(error) => return Err(error),
            };
            payload["pull_request"] = super::agent_payloads::pull_request_for_message(
                self.conn,
                &message,
                self.owner_id,
                &self.access.in_event(e.id),
            )?;
            if MESSAGE_TYPES.contains(&e.event_type.as_str()) {
                payload["suggested_responder"] = json!(suggested_responder(
                    self.conn,
                    self.rich_text,
                    self.agent_id,
                    &message,
                )?);
            }
        }
        Ok(Some(payload))
    }
    fn approval(&self, e: &AgentEvent) -> Result<Option<Value>> {
        let Some(id) = e
            .agent_approval_id
            .or_else(|| e.metadata.get("approval_id").map(ruby_i64))
        else {
            return Ok(None);
        };
        query_one(
            self.conn,
            &format!(
                "SELECT a.*,{} FROM agent_approvals a LEFT JOIN users u ON u.id=a.decided_by_id WHERE a.id=? AND a.agent_id=?",
                crate::User::projection("u", "decider_")
            ),
            rusqlite::params![id, self.agent_id],
            |r| {
                let expires = r.get::<_, Option<Timestamp>>("expires_at")?;
                let status = r.get::<_, String>("status")?;
                let status = if status == "pending" && expires.is_some_and(|t| t <= self.now) {
                    "expired"
                } else {
                    &status
                };
                let decider = r
                    .get::<_, Option<i64>>("decider_id")?
                    .map(|_| {
                        crate::User::from_prefixed_row(r, "decider_")
                            .map(|user| user.display_name().to_owned())
                    })
                    .transpose()?
                    .map(Value::String)
                    .or_else(|| e.metadata.get("decided_by").cloned());
                let note = r
                    .get::<_, Option<String>>("decision_note")?
                    .map(Value::String)
                    .or_else(|| e.metadata.get("note").cloned());
                Ok(compact(
                    json!({"id":id,"approval_id":id,"action":r.get::<_,String>("action")?,"summary":r.get::<_,String>("summary")?,"status":status,"decided_by":decider,"note":note,"expires_at":expires.map(json_time),"room_id":r.get::<_,Option<i64>>("room_id")?}),
                ))
            },
        )
    }
}

/// Advisory turn-taking hint for message events (`mention`, `reply`, `direct_message`).
/// Never alters delivery, suppression, or `event_type`.
pub(super) fn suggested_responder(
    conn: &Connection,
    rich_text: &dyn RichText,
    agent_id: i64,
    message: &Message,
) -> Result<bool> {
    let Some(author) = User::find_by_id(conn, message.creator_id)? else {
        return Ok(false);
    };
    if author.is_bot() || Agent::for_user(conn, author.id)?.is_some() {
        return Ok(false);
    }
    let Some(room) = Room::find_by_id(conn, message.room_id)? else {
        return Ok(false);
    };
    if room.direct() {
        return Ok(false);
    }
    let Some(thread_id) = message.thread_id else {
        return Ok(false);
    };
    let Some(thread) = ChannelThread::find_by_id(conn, thread_id)? else {
        return Ok(false);
    };
    if thread.locked_at.is_some() {
        return Ok(false);
    }
    let Some(agent) = Agent::find(conn, agent_id)? else {
        return Ok(false);
    };
    if !agent.message_can_wake(conn, author.id)?
        || !super::agent_access::may_post(conn, &agent, message.room_id, Some(thread_id))?
    {
        return Ok(false);
    }
    let explicit = message.parent_room_mentionees(conn, rich_text)?;
    if !explicit.is_empty() || super::message_group_mentions::used(conn, message)? {
        return Ok(explicit.iter().any(|user| user.id == agent.user_id)
            || super::message_group_mentions::recipients(conn, message, false)?
                .iter()
                .any(|user| user.id == agent.user_id));
    }
    if message.reply_target_deleted_at.is_some() {
        return Ok(false);
    }
    // As with a mention, an agent that can't answer isn't replaced by another. The replied-to
    // message is in this thread, or is its root.
    if let Some(reply_to_id) = message.reply_to_message_id
        && let Some(reply) = Message::find_by_id(conn, reply_to_id)?
        && let Some(reply_agent) = Agent::for_user(conn, reply.creator_id)?
    {
        return Ok(reply_agent.id == agent.id);
    }
    // The agent that spoke last in the thread, back to the author of the thread's root.
    let candidate_ids: Vec<i64> = query_all(
        conn,
        "SELECT a.id FROM (
             SELECT creator_id, id AS position FROM messages WHERE thread_id=?1 AND id<?2 AND system_note=0 AND streaming=0
             UNION ALL
             SELECT creator_id, 0 AS position FROM messages WHERE id=?3 AND system_note=0 AND streaming=0
         ) m JOIN agents a ON a.user_id=m.creator_id GROUP BY a.id ORDER BY MAX(m.position) DESC",
        rusqlite::params![thread_id, message.id, thread.parent_message_id],
        |row| row.get(0),
    )?;
    for other_id in candidate_ids {
        if let Some(other) = Agent::find(conn, other_id)?
            && other.message_can_wake(conn, author.id)?
            && super::agent_access::may_post(conn, &other, message.room_id, Some(thread_id))?
        {
            return Ok(other.id == agent.id);
        }
    }
    Ok(false)
}
