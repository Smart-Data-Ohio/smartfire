//! `app/services/agents/{board_posts,work_threads,work_handoffs}.rb`.
//! Typed payloads keep REST/MCP rendering in the app. A Denied outcome is a successful
//! database operation: callers commit it so Rails' budget notices survive the denial.
//! Board callers own room membership, read/post/manage grants, room type and throttling.
//! Work services own membership/read access, then manage_threads before any field validation.
use super::{agent_posting, agent_service::ServiceResult, audit_log};
use crate::models::channel_thread::{AgentWorkChanges, normalize_owner_id, tag_names_from_value};
use crate::sql::{query_all, query_one};
use crate::{
    Agent, ChannelThread, Error, HandoffPackage, NewChannelThread, Result, Room, Tx, User,
    WorkHandoff,
};
use campfire_richtext::ruby::{is_blank, strip};
use rusqlite::{Connection, params};
use serde_json::Value;

pub const LIST_MAX_LIMIT: usize = 100;
pub const LIST_STATUSES: [&str; 6] = ["planned", "in_progress", "blocked", "done", "open", "all"];

#[derive(Debug)]
pub enum Outcome<T> {
    Success { payload: T, status: u16 },
    Denied(ServiceResult),
}
impl<T> Outcome<T> {
    fn ok(payload: T, status: u16) -> Self {
        Self::Success { payload, status }
    }
    fn fail(message: &str, status: u16) -> Self {
        Self::Denied(ServiceResult::fail(message, status))
    }
}
#[derive(Debug, Clone, Default)]
pub struct BoardPostInput {
    pub title: Option<String>,
    pub body: Option<String>,
    pub tags: Option<Value>,
    pub work_status: Option<String>,
    pub run_url: Option<String>,
    pub owner_id: Option<Value>,
}
#[derive(Debug)]
pub struct HandedOffWork {
    pub thread: ChannelThread,
    pub handoff: WorkHandoff,
}

pub fn list_board_posts(
    conn: &Connection,
    agent: &Agent,
    room: &Room,
    status: Option<&str>,
    owner: Option<&str>,
    tag: Option<&str>,
) -> Result<Outcome<Vec<ChannelThread>>> {
    let status = strip(status.unwrap_or(""));
    let status = if is_blank(status) { "open" } else { status };
    if !LIST_STATUSES.contains(&status) {
        return Ok(Outcome::fail(
            "Status must be one of planned, in_progress, blocked, done, open, all",
            422,
        ));
    }
    let owner = strip(owner.unwrap_or(""));
    let numeric_owner = !owner.is_empty() && owner.bytes().all(|b| b.is_ascii_digit());
    if !is_blank(owner) && !["me", "agents"].contains(&owner) && !numeric_owner {
        return Ok(Outcome::fail("Owner must be a user id, me, or agents", 422));
    }
    use rusqlite::types::Value as Bind;
    let mut sql = format!(
        "SELECT * FROM channel_threads WHERE room_id=? AND {}",
        super::channel_thread::readable_by_sql("channel_threads.id", &agent.user_id.to_string())
    );
    let mut binds = vec![Bind::Integer(room.id)];
    match status {
        "all" => (),
        "open" => sql.push_str(" AND work_status IS NOT NULL AND work_status != 'done'"),
        _ => {
            sql.push_str(" AND work_status=?");
            binds.push(Bind::Text(status.into()));
        }
    }
    if owner == "agents" {
        sql.push_str(" AND work_owner_id IN (SELECT user_id FROM agents)");
    } else if owner == "me" || numeric_owner {
        sql.push_str(" AND work_owner_id=?");
        binds.push(if owner == "me" {
            Bind::Integer(agent.user_id)
        } else {
            owner
                .parse::<i64>()
                .map(Bind::Integer)
                .unwrap_or(Bind::Null)
        });
    }
    let tag = strip(tag.unwrap_or(""));
    if !is_blank(tag) {
        let names = crate::ThreadTag::matching_names(conn, room.id, tag)?;
        sql.push_str(" AND id IN (SELECT channel_thread_id FROM thread_tags WHERE name IN (SELECT value FROM json_each(?)))");
        binds.push(Bind::Text(serde_json::json!(names).to_string()));
    }
    sql.push_str(" ORDER BY last_activity_at DESC,id DESC LIMIT 100");
    Ok(Outcome::ok(
        query_all(
            conn,
            &sql,
            rusqlite::params_from_iter(binds),
            ChannelThread::from_row,
        )?,
        200,
    ))
}

pub fn create_board_post(
    tx: &mut Tx<'_>,
    agent: &Agent,
    room: &Room,
    input: BoardPostInput,
) -> Result<Outcome<ChannelThread>> {
    super::swarm::boards::authorize_if_enabled(tx.conn(), room.id, agent.id)?;
    if let Some(payload) =
        agent_posting::check_budget(tx, agent.id, agent_posting::Cap::BoardPosts)?
    {
        return Ok(Outcome::Denied(ServiceResult::budget(payload)));
    }
    let operation = tx.savepoint(|tx| {
        let owner = input
            .owner_id
            .as_ref()
            .map(normalize_owner_id)
            .transpose()?
            .flatten()
            .unwrap_or(agent.user_id);
        ChannelThread::create_board_post(
            tx,
            NewChannelThread {
                room_id: room.id,
                creator_id: agent.user_id,
                name: input.title,
                work_status: Some(
                    input
                        .work_status
                        .filter(|s| !is_blank(s))
                        .unwrap_or_else(|| "in_progress".into()),
                ),
                work_owner_id: Some(owner),
                tag_names: input.tags.as_ref().map(tag_names_from_value),
                run_url: input.run_url,
                ..Default::default()
            },
            input.body,
        )
    });
    match operation {
        Ok(thread) => Ok(Outcome::ok(thread, 201)),
        Err(Error::RecordNotFound(_)) => {
            Ok(Outcome::fail("Agent is not a member of the room", 404))
        }
        Err(Error::RecordInvalid(errors)) => Ok(invalid(errors)),
        Err(error) => Err(error),
    }
}

pub fn list_work(conn: &Connection, agent: &Agent) -> Result<Outcome<Vec<ChannelThread>>> {
    let threads = query_all(
        conn,
        "SELECT * FROM channel_threads WHERE work_status IS NOT NULL AND work_owner_id=? AND room_id IN (SELECT room_id FROM memberships WHERE user_id=?) ORDER BY updated_at DESC,id DESC",
        params![agent.user_id, agent.user_id],
        ChannelThread::from_row,
    )?;
    let mut visible = Vec::new();
    for thread in threads {
        if thread.readable_by(conn, agent.user_id)?
            && agent.can(conn, "read_messages", Some(thread.room_id))?
        {
            visible.push(thread);
        }
        if visible.len() == LIST_MAX_LIMIT {
            break;
        }
    }
    Ok(Outcome::ok(visible, 200))
}
struct OwnedWork {
    thread: ChannelThread,
    managed_board: bool,
    managed_task: bool,
}

fn find_owned(conn: &Connection, agent: &Agent, id: i64) -> Result<Option<OwnedWork>> {
    let work = query_one(
        conn,
        "SELECT t.*,
         EXISTS(SELECT 1 FROM swarm_boards b WHERE b.room_id=t.room_id AND b.enabled=1) AS managed_board,
         EXISTS(SELECT 1 FROM swarm_tasks w WHERE w.thread_id=t.id AND w.retired_ms IS NULL) AS managed_task
         FROM channel_threads t WHERE t.id=? AND t.work_status IS NOT NULL AND t.work_owner_id=?
           AND EXISTS(SELECT 1 FROM memberships WHERE room_id=t.room_id AND user_id=?)",
        params![id, agent.user_id, agent.user_id],
        |row| Ok(OwnedWork {
            thread: ChannelThread::from_row(row)?,
            managed_board: row.get("managed_board")?,
            managed_task: row.get("managed_task")?,
        }),
    )?;
    let Some(work) = work else {
        return Ok(None);
    };
    if !work.thread.readable_by(conn, agent.user_id)? {
        return Ok(None);
    }
    if !current_capability(conn, agent, "read_messages", work.thread.room_id)? {
        return Ok(None);
    }
    Ok(Some(work))
}
pub fn show_work(conn: &Connection, agent: &Agent, id: i64) -> Result<Outcome<ChannelThread>> {
    Ok(match find_owned(conn, agent, id)? {
        Some(work) => Outcome::ok(work.thread, 200),
        None => Outcome::fail("Work not found", 404),
    })
}
fn writable(conn: &Connection, agent: &Agent, id: i64) -> Result<Outcome<OwnedWork>> {
    let Some(work) = find_owned(conn, agent, id)? else {
        return Ok(Outcome::fail("Work not found", 404));
    };
    let room = work.thread.room_id;
    if work.managed_board {
        super::swarm::boards::authorize_worker(conn, room, agent.id)?;
    }
    if !current_capability(conn, agent, "manage_threads", room)? {
        return Ok(Outcome::fail(
            "Forbidden: agent lacks manage_threads capability",
            403,
        ));
    }
    if work.managed_task {
        return Ok(Outcome::fail(
            "Use the managed task lease and report endpoints",
            409,
        ));
    }
    Ok(Outcome::ok(work, 200))
}
pub fn update_work(
    tx: &mut Tx<'_>,
    agent: &Agent,
    id: i64,
    changes: AgentWorkChanges,
) -> Result<Outcome<ChannelThread>> {
    let mut thread = match writable(tx.conn(), agent, id)? {
        Outcome::Success { payload, .. } => payload.thread,
        Outcome::Denied(denial) => return Ok(Outcome::Denied(denial)),
    };
    match thread.update_work_by_agent(tx, agent, changes) {
        Ok(()) => Ok(Outcome::ok(thread, 200)),
        Err(Error::RecordInvalid(errors)) => Ok(invalid(errors)),
        Err(error) => Err(error),
    }
}
/// None omits the markdown key; Some(Null) is an explicit blank that clears the result.
pub fn set_result(
    tx: &mut Tx<'_>,
    agent: &Agent,
    id: i64,
    markdown: Option<&Value>,
) -> Result<Outcome<ChannelThread>> {
    let mut thread = match writable(tx.conn(), agent, id)? {
        Outcome::Success { payload, .. } => payload.thread,
        Outcome::Denied(denial) => return Ok(Outcome::Denied(denial)),
    };
    let Some(markdown) = markdown else {
        return Ok(Outcome::fail("Markdown can't be blank", 422));
    };
    match thread.update_result_by_agent(tx, agent, markdown) {
        Ok(()) => Ok(Outcome::ok(thread, 200)),
        Err(Error::RecordInvalid(errors)) => Ok(invalid(errors)),
        Err(error) => Err(error),
    }
}
pub fn handoff_work(
    tx: &mut Tx<'_>,
    agent: &Agent,
    id: i64,
    receiver_agent_id: i64,
    package: HandoffPackage,
    context: &audit_log::Context,
) -> Result<Outcome<HandedOffWork>> {
    if Agent::find(tx.conn(), agent.id)?
        .is_some_and(|agent| agent.kind == crate::AgentKind::Personal)
    {
        return Ok(Outcome::fail("Not available to personal agents", 403));
    }
    let OwnedWork {
        mut thread,
        managed_board,
        ..
    } = match writable(tx.conn(), agent, id)? {
        Outcome::Success { payload, .. } => payload,
        Outcome::Denied(denial) => return Ok(Outcome::Denied(denial)),
    };
    let receiver = Agent::find(tx.conn(), receiver_agent_id)?;
    if let Some(error) = WorkHandoff::receiver_error(tx.conn(), &thread, receiver.as_ref())? {
        return Ok(Outcome::fail(error, 422));
    }
    let receiver = receiver.expect("receiver policy requires an Agent");
    if managed_board {
        super::swarm::boards::authorize_worker(tx.conn(), thread.room_id, receiver.id)?;
    }
    let sender = User::find(tx.conn(), agent.user_id)?;
    // The service uses `links || []` / `open_questions || []` before the model's
    // Array(value) normalization. Ruby treats an explicit false as absent here.
    let mut package = package;
    if package.links == Value::Bool(false) {
        package.links = Value::Null;
    }
    if package.open_questions == Value::Bool(false) {
        package.open_questions = Value::Null;
    }
    match thread.hand_off(tx, &sender, &receiver, package, context) {
        Ok(handoff) => Ok(Outcome::ok(HandedOffWork { thread, handoff }, 201)),
        Err(Error::RecordNotFound(_)) => Ok(Outcome::fail("Work not found", 404)),
        Err(Error::RecordInvalid(errors)) => Ok(invalid(errors)),
        Err(error) => Err(error),
    }
}
fn invalid<T>(errors: crate::Errors) -> Outcome<T> {
    Outcome::Denied(refusal(&errors))
}
/// An agent's answer to a refused save.
pub fn refusal(errors: &crate::Errors) -> ServiceResult {
    ServiceResult::fail(crate::slash_commands::sentence(errors.full_messages()), 422)
}

// The public batch reader checks live agent/user/grant/room state in one SELECT.
// No capability fact is carried across a request or a writer-lock boundary.
fn current_capability(
    conn: &Connection,
    agent: &Agent,
    capability: &str,
    room: i64,
) -> Result<bool> {
    Ok(
        Agent::capabilities_for_rooms(conn, capability, &[(agent.id, Some(room))])?
            .get(&(agent.id, Some(room)))
            .copied()
            .unwrap_or(false),
    )
}
