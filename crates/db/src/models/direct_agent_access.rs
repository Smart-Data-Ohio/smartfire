use super::{agent_access, ignore_policy};
use crate::sql::{query_all, query_one};
use crate::{Account, Connection, Error, Result, Room, Snapshot, Tx};
use rusqlite::params;

pub struct Choice {
    pub id: i64,
    pub name: String,
}

pub struct Request {
    pub id: i64,
    pub agent_id: i64,
    pub agent_name: String,
    pub owner_id: i64,
    pub owner_name: String,
    pub approved: bool,
    pub approval_count: i64,
    pub participant_count: i64,
    pub active: bool,
    pub approvals_enabled: bool,
}

pub struct Access {
    pub eligible: bool,
    pub agents: Vec<Choice>,
    pub requests: Vec<Request>,
}

pub enum Change {
    Request(i64),
    Approve(i64),
    Revoke(i64),
}

const HUMAN_DM: &str = "
    r.type='Rooms::Direct' AND r.deleted_at IS NULL
    AND (SELECT count(*) FROM memberships WHERE room_id=r.id) >= 2
    AND NOT EXISTS (
        SELECT 1 FROM memberships m LEFT JOIN users u ON u.id=m.user_id
        WHERE m.room_id=r.id AND (u.id IS NULL OR u.status!=0 OR u.role NOT IN (0,1))
    )";

fn live_agent() -> String {
    format!(
        "a.kind='personal' AND bot.role=2 AND a.paused_at IS NULL AND ({})",
        agent_access::agent_live("a")
    )
}

pub fn shared_rooms(conn: &Snapshot<'_>, agent_id: i64) -> Result<Vec<Room>> {
    query_all(
        conn,
        &format!(
            "SELECT r.* FROM direct_agent_requests q
             JOIN rooms r ON r.id=q.room_id
             JOIN agents a ON a.id=q.agent_id
             JOIN users bot ON bot.id=a.user_id
             JOIN memberships owner ON owner.room_id=r.id AND owner.user_id=a.owner_id
             WHERE q.agent_id=? AND ({HUMAN_DM}) AND ({live})
             AND NOT EXISTS (
                 SELECT 1 FROM memberships m
                 LEFT JOIN direct_agent_approvals vote ON vote.request_id=q.id AND vote.user_id=m.user_id
                 WHERE m.room_id=r.id AND vote.user_id IS NULL
             ) ORDER BY r.id",
            live = live_agent()
        ),
        [agent_id],
        Room::from_row,
    )
}

pub fn access(conn: &Connection, room_id: i64, viewer: i64) -> Result<Access> {
    state(conn, room_id, viewer).map(|(_, access)| access)
}

pub fn reset_for_history_import(tx: &Tx<'_>, room: &Room) -> Result<()> {
    if room.direct() {
        tx.conn()
            .prepare_cached("DELETE FROM direct_agent_requests WHERE room_id=?")?
            .execute([room.id])?;
    }
    Ok(())
}

fn state(conn: &Connection, room_id: i64, viewer: i64) -> Result<(Room, Access)> {
    let (room, human_dm) = query_one(
        conn,
        &format!(
            "SELECT r.*, ({HUMAN_DM}) AS human_dm FROM rooms r
             JOIN memberships m ON m.room_id=r.id JOIN users u ON u.id=m.user_id
             WHERE r.id=? AND r.type='Rooms::Direct' AND r.deleted_at IS NULL
             AND u.id=? AND u.status=0 AND u.role IN (0,1)"
        ),
        [room_id, viewer],
        |row| Ok((Room::from_row(row)?, row.get::<_, bool>("human_dm")?)),
    )?
    .ok_or(Error::RecordNotFound("Room"))?;
    let eligible =
        human_dm && Account::first(conn)?.is_some_and(|a| a.settings().member_agents_enabled());
    let agents = if eligible {
        requestable_agents(conn, room_id, viewer)?
    } else {
        Vec::new()
    };
    let requests = revocable_requests(conn, room_id, viewer, eligible)?;
    Ok((
        room,
        Access {
            eligible,
            agents,
            requests,
        },
    ))
}

fn requestable_agents(conn: &Connection, room_id: i64, viewer: i64) -> Result<Vec<Choice>> {
    query_all(
        conn,
        &format!(
            "SELECT a.id, COALESCE(bot.nickname,bot.name) FROM agents a
             JOIN users bot ON bot.id=a.user_id
             WHERE a.owner_id=? AND ({live}) AND NOT EXISTS (
                SELECT 1 FROM direct_agent_requests WHERE agent_id=a.id AND room_id=?
             ) ORDER BY a.id",
            live = live_agent()
        ),
        [viewer, room_id],
        |row| {
            Ok(Choice {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        },
    )
}

fn revocable_requests(
    conn: &Connection,
    room_id: i64,
    viewer: i64,
    eligible: bool,
) -> Result<Vec<Request>> {
    query_all(
        conn,
        &format!(
            "SELECT q.id,a.id,COALESCE(bot.nickname,bot.name),a.owner_id,
                    COALESCE(owner.nickname,owner.name),({live}) AND EXISTS (
                        SELECT 1 FROM memberships WHERE room_id=q.room_id AND user_id=a.owner_id
                    ),
                    count(*) FILTER (WHERE vote.user_id=?),count(vote.user_id),count(*)
             FROM direct_agent_requests q
             JOIN agents a ON a.id=q.agent_id
             JOIN users bot ON bot.id=a.user_id
             JOIN users owner ON owner.id=a.owner_id
             JOIN memberships m ON m.room_id=q.room_id
             LEFT JOIN direct_agent_approvals vote ON vote.request_id=q.id AND vote.user_id=m.user_id
             WHERE q.room_id=? GROUP BY q.id ORDER BY q.id",
            live = live_agent()
        ),
        [viewer, room_id],
        |row| {
            let enabled = eligible && row.get::<_, bool>(5)?;
            let approved = row.get::<_, bool>(6)?;
            let approval_count = row.get(7)?;
            let participant_count = row.get(8)?;
            Ok(Request {
                id: row.get(0)?,
                agent_id: row.get(1)?,
                agent_name: row.get(2)?,
                owner_id: row.get(3)?,
                owner_name: row.get(4)?,
                approved,
                approval_count,
                participant_count,
                active: enabled && approval_count == participant_count,
                approvals_enabled: enabled,
            })
        },
    )
}

pub fn change(tx: &mut Tx<'_>, room_id: i64, viewer: i64, change: Change) -> Result<()> {
    const MISSING: Error = Error::RecordNotFound("Direct agent request");
    let (room, access) = state(tx.conn(), room_id, viewer)?;
    let (request_id, note) = match change {
        Change::Request(agent_id) => {
            if access
                .requests
                .iter()
                .any(|r| r.agent_id == agent_id && r.owner_id == viewer)
            {
                return Ok(());
            }
            let agent = access
                .agents
                .iter()
                .find(|a| a.id == agent_id)
                .ok_or(MISSING)?;
            ignore_policy::require_contact(tx.conn(), viewer, &room.user_ids(tx.conn())?)?;
            let id = tx.conn().query_row(
                "INSERT INTO direct_agent_requests(room_id,agent_id,created_at)
                 VALUES(?,?,?) RETURNING id",
                params![room_id, agent_id, tx.now()],
                |row| row.get::<_, i64>(0),
            )?;
            (
                id,
                Some(format!(
                    "asked to let their personal agent {} read past and future text in this DM. Everyone must agree. Choose Agent access in the ⋯ menu to review.",
                    agent.name
                )),
            )
        }
        Change::Approve(id) | Change::Revoke(id) => {
            let request = access.requests.iter().find(|r| r.id == id).ok_or(MISSING)?;
            let name = &request.agent_name;
            if matches!(change, Change::Revoke(_)) {
                tx.conn()
                    .execute("DELETE FROM direct_agent_requests WHERE id=?", [id])?;
                let note = if request.approval_count == request.participant_count {
                    format!("revoked {name}’s access to this conversation.")
                } else {
                    format!("closed the request for {name} to read this conversation.")
                };
                return room.direct_note(tx, &note, viewer);
            }
            if request.approved {
                return Ok(());
            }
            if !request.approvals_enabled {
                return Err(MISSING);
            }
            let note = (request.approval_count + 1 == request.participant_count).then(|| {
                format!(
                    "gave the final approval for {name} to read past and future text in this DM. Anyone can revoke access under Agent access in the ⋯ menu."
                )
            });
            (id, note)
        }
    };
    tx.conn().execute(
        "INSERT INTO direct_agent_approvals(request_id,user_id,created_at) VALUES(?,?,?)",
        params![request_id, viewer, tx.now()],
    )?;
    if let Some(note) = note {
        room.direct_note(tx, &note, viewer)?;
    }
    Ok(())
}
