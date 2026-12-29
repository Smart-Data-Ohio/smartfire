//! Personal agents taking part in a 1:1 direct message between two people.
//!
//! The two people stay the room's only members, so its `direct_member_key` never changes. A
//! `direct_room_agents` row brings one person's agent into the conversation: it is woken there and
//! shown beside them. Reading, posting and reacting come from the owner-DM rule
//! (`agent_access::owner_dm_sql`); a removed row ends those for this room.

use rusqlite::{Connection, params};

use crate::broadcasts::Broadcast;
use crate::sql::{CachedStatements, exists, query_all};
use crate::{Agent, Result, Room, Tx, User};

/// SQL for "`room` is a 1:1 direct message between two active people": two members, neither a
/// bot or an agent, and not a group (named, or keyed as one) that happens to hold two.
pub(crate) fn person_pair_sql(room: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM rooms pair WHERE pair.id=({room}) AND pair.type='Rooms::Direct' AND pair.deleted_at IS NULL \
         AND (pair.direct_member_key IS NULL OR pair.direct_member_key NOT LIKE 'group:%') AND TRIM(COALESCE(pair.name,''))='' \
         AND (SELECT COUNT(*) FROM memberships pair_member WHERE pair_member.room_id=pair.id)=2 \
         AND NOT EXISTS (SELECT 1 FROM memberships pair_member JOIN users pair_user ON pair_user.id=pair_member.user_id \
         WHERE pair_member.room_id=pair.id AND (pair_user.status!=0 OR pair_user.role IN (2,3) \
         OR EXISTS (SELECT 1 FROM agents pair_agent WHERE pair_agent.user_id=pair_user.id))))"
    )
}

/// SQL for "the agent aliased `agent` belongs to one of the two people in this 1:1".
fn paired_owner_sql(agent: &str, room: &str) -> String {
    format!(
        "{agent}.kind='personal' AND EXISTS (SELECT 1 FROM memberships pair_owner WHERE pair_owner.room_id=({room}) AND pair_owner.user_id={agent}.owner_id) AND {}",
        person_pair_sql(room)
    )
}

fn joined_sql(agent: &str, room: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM direct_room_agents joined WHERE joined.room_id=({room}) AND joined.agent_id={agent}.id AND joined.removed_at IS NULL)"
    )
}

/// SQL for "the agent aliased `agent` takes part in this 1:1".
pub(crate) fn participating_sql(agent: &str, room: &str) -> String {
    format!(
        "{} AND {}",
        joined_sql(agent, room),
        paired_owner_sql(agent, room)
    )
}

/// SQL for "someone removed the agent aliased `agent` from this room".
pub(crate) fn removed_sql(agent: &str, room: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM direct_room_agents removed WHERE removed.room_id=({room}) AND removed.agent_id={agent}.id AND removed.removed_at IS NOT NULL)"
    )
}

pub fn is_person_pair(conn: &Connection, room_id: i64) -> Result<bool> {
    exists(
        conn,
        &format!("SELECT 1 WHERE {}", person_pair_sql("?1")),
        [room_id],
    )
}

pub fn participates(conn: &Connection, agent_id: i64, room_id: i64) -> Result<bool> {
    exists(
        conn,
        &format!(
            "SELECT 1 FROM agents a WHERE a.id=?1 AND ({})",
            participating_sql("a", "?2")
        ),
        params![agent_id, room_id],
    )
}

/// The agents taking part, live ones only, in the order they joined.
pub fn participants(conn: &Connection, room_id: i64) -> Result<Vec<Agent>> {
    query_all(
        conn,
        &format!(
            "SELECT a.* FROM direct_room_agents dra JOIN agents a ON a.id=dra.agent_id WHERE dra.room_id=?1 AND ({}) AND ({}) ORDER BY dra.created_at,a.id",
            participating_sql("a", "?1"),
            super::agent_access::agent_live("a")
        ),
        [room_id],
        Agent::from_row,
    )
}

/// Both people can name participants. Only a new post by the owner can bring another agent in.
pub fn mentionable_user_ids(
    conn: &Connection,
    room_id: i64,
    joining_author_id: Option<i64>,
) -> Result<Vec<i64>> {
    query_all(
        conn,
        &format!(
            "SELECT a.user_id FROM agents a WHERE ((a.owner_id=?2 AND a.paused_at IS NULL) OR ({}))
             AND ({}) AND ({}) ORDER BY a.id",
            joined_sql("a", "?1"),
            paired_owner_sql("a", "?1"),
            super::agent_access::agent_live("a"),
        ),
        params![room_id, joining_author_id],
        |row| row.get(0),
    )
}

/// `user_id`'s own live personal agents that aren't taking part in this 1:1 yet.
pub fn addable(conn: &Connection, room_id: i64, user_id: i64) -> Result<Vec<Agent>> {
    query_all(
        conn,
        &format!(
            "SELECT a.* FROM agents a WHERE a.owner_id=?2 AND a.paused_at IS NULL AND ({}) AND ({}) AND NOT ({}) ORDER BY a.id",
            paired_owner_sql("a", "?1"),
            super::agent_access::agent_live("a"),
            joined_sql("a", "?1")
        ),
        params![room_id, user_id],
        Agent::from_row,
    )
}

/// The agents a 1:1 composer suggests to `viewer_id`: those taking part, then the viewer's own
/// that naming would bring in (flagged). `query` matches a name or nickname.
pub fn suggestions(
    conn: &Connection,
    room_id: i64,
    viewer_id: i64,
    query: Option<&str>,
) -> Result<Vec<(User, bool)>> {
    let query = query.map(str::to_lowercase);
    let taking_part = participants(conn, room_id)?.into_iter().map(|a| (a, false));
    let joining = addable(conn, room_id, viewer_id)?
        .into_iter()
        .map(|a| (a, true));
    let mut found = Vec::new();
    for (agent, joins) in taking_part.chain(joining) {
        let user = User::find(conn, agent.user_id)?;
        let matches = query.as_deref().is_none_or(|query| {
            user.name.to_lowercase().contains(query)
                || user
                    .nickname
                    .as_deref()
                    .is_some_and(|nickname| nickname.to_lowercase().contains(query))
        });
        if matches {
            found.push((user, joins));
        }
    }
    Ok(found)
}

/// Why an agent can't be added or removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The room isn't a 1:1 between two people.
    NotAPair,
    /// Not the actor's to add or remove.
    NotAllowed,
    /// No such agent here.
    NotFound,
    /// The agent is paused, suspended, deactivated, or not a personal agent.
    Unavailable,
}

/// Adds `actor`'s own agent to the 1:1. Adding one already there is a no-op.
pub fn add(
    tx: &mut Tx<'_>,
    room: &Room,
    agent_id: i64,
    actor: &User,
) -> Result<std::result::Result<bool, Refusal>> {
    if !is_person_pair(tx.conn(), room.id)?
        || crate::Membership::find_by_room_and_user(tx.conn(), room.id, actor.id)?.is_none()
    {
        return Ok(Err(Refusal::NotAPair));
    }
    let Some(agent) = Agent::find(tx.conn(), agent_id)? else {
        return Ok(Err(Refusal::NotFound));
    };
    if agent.owner_id != Some(actor.id) {
        return Ok(Err(Refusal::NotAllowed));
    }
    if agent.kind != crate::AgentKind::Personal || agent.paused() || !agent.active(tx.conn())? {
        return Ok(Err(Refusal::Unavailable));
    }
    if participates(tx.conn(), agent.id, room.id)? {
        return Ok(Ok(false));
    }
    join(tx, room.id, agent.id, actor.id)?;
    Ok(Ok(true))
}

fn join(tx: &mut Tx<'_>, room_id: i64, agent_id: i64, actor_id: i64) -> Result<()> {
    let now = tx.now();
    tx.conn().execute_cached(
        "INSERT INTO direct_room_agents(room_id,agent_id,added_by_id,created_at,removed_at) VALUES (?1,?2,?3,?4,NULL) \
         ON CONFLICT(room_id,agent_id) DO UPDATE SET added_by_id=?3,created_at=?4,removed_at=NULL",
        params![room_id, agent_id, actor_id, now],
    )?;
    changed(tx, room_id);
    Ok(())
}

fn changed(tx: &mut Tx<'_>, room_id: i64) {
    tx.emit_after_commit(crate::Event::broadcast(&Broadcast::RoomManaged { room_id }));
}

/// Takes an agent out of the 1:1, ending its access to it at once. Either person, the agent's
/// owner, or a workspace administrator may.
pub fn remove(
    tx: &mut Tx<'_>,
    room: &Room,
    agent_id: i64,
    actor: &User,
) -> Result<std::result::Result<(), Refusal>> {
    let Some(agent) = Agent::find(tx.conn(), agent_id)? else {
        return Ok(Err(Refusal::NotFound));
    };
    let member = crate::Membership::find_by_room_and_user(tx.conn(), room.id, actor.id)?.is_some();
    if !member && agent.owner_id != Some(actor.id) && !actor.is_administrator() {
        return Ok(Err(Refusal::NotFound));
    }
    let now = tx.now();
    let removed = tx.conn().execute_cached(
        "UPDATE direct_room_agents SET removed_at=?1 WHERE room_id=?2 AND agent_id=?3 AND removed_at IS NULL",
        params![now, room.id, agent.id],
    )?;
    if removed == 0 {
        return Ok(Err(Refusal::NotFound));
    }
    changed(tx, room.id);
    Ok(Ok(()))
}

/// A person naming their own agent in a 1:1 brings it in. Returns whether anyone joined.
pub fn add_mentioned(
    tx: &mut Tx<'_>,
    room_id: i64,
    author_id: i64,
    mentioned_user_ids: &[i64],
) -> Result<bool> {
    if mentioned_user_ids.is_empty() || !is_person_pair(tx.conn(), room_id)? {
        return Ok(false);
    }
    let mut joined = false;
    for agent in addable(tx.conn(), room_id, author_id)? {
        if mentioned_user_ids.contains(&agent.user_id) {
            join(tx, room_id, agent.id, author_id)?;
            joined = true;
        }
    }
    Ok(joined)
}
