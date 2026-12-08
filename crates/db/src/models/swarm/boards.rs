use super::{SwarmError, leases, now_ms, tasks};
use crate::models::agent_access::capability_for_agent;
use crate::sql::{exists, query_all, query_one};
use crate::{Connection, Result, Tx};
use rusqlite::params;
use serde::Serialize;

pub fn is_enabled(conn: &Connection, board_id: i64) -> Result<bool> {
    exists(
        conn,
        "SELECT 1 FROM swarm_boards WHERE room_id=? AND enabled=1",
        [board_id],
    )
}

pub fn authorize_if_enabled(conn: &Connection, board_id: i64, agent_id: i64) -> Result<bool> {
    let enabled = is_enabled(conn, board_id)?;
    if enabled {
        authorize_worker(conn, board_id, agent_id)?;
    }
    Ok(enabled)
}

pub fn require_unmanaged(conn: &Connection, board_id: i64) -> Result<()> {
    if is_enabled(conn, board_id)? {
        return Err(SwarmError::Forbidden.into());
    }
    Ok(())
}

pub fn can_manage(conn: &Connection, board_id: i64, user_id: i64) -> Result<bool> {
    exists(
        conn,
        "SELECT 1 FROM rooms r JOIN users u ON u.id=?2
         JOIN memberships m ON m.room_id=r.id AND m.user_id=u.id
         WHERE r.id=?1 AND r.type='Rooms::Board' AND r.deleted_at IS NULL
           AND u.status=0 AND u.role!=2 AND (u.role=1 OR r.creator_id=u.id)",
        params![board_id, user_id],
    )
}

pub(super) fn require_manager(conn: &Connection, board_id: i64, user_id: i64) -> Result<()> {
    if !can_manage(conn, board_id, user_id)? {
        return Err(SwarmError::Forbidden.into());
    }
    Ok(())
}

pub(crate) fn manager_ids(conn: &Connection, board_id: i64) -> Result<Vec<i64>> {
    query_all(
        conn,
        "SELECT u.id FROM rooms r JOIN memberships m ON m.room_id=r.id
         JOIN users u ON u.id=m.user_id AND (u.role=1 OR r.creator_id=u.id)
         WHERE r.id=? AND r.type='Rooms::Board' AND r.deleted_at IS NULL
           AND u.status=0 AND u.role!=2 ORDER BY u.id",
        [board_id],
        |row| row.get(0),
    )
}

pub fn authorize_worker(conn: &Connection, board_id: i64, agent_id: i64) -> Result<i64> {
    let (generation, paused) = query_one(
        conn,
        "SELECT e.auth_generation, a.paused_at IS NOT NULL
         FROM swarm_board_agents e
         JOIN swarm_boards b ON b.room_id=e.board_id AND b.enabled=1
         JOIN rooms r ON r.id=b.room_id AND r.type='Rooms::Board' AND r.deleted_at IS NULL
         JOIN agents a ON a.id=e.agent_id AND a.kind='workspace' AND a.suspended_at IS NULL
         JOIN users u ON u.id=a.user_id AND u.status=0
         JOIN memberships m ON m.room_id=b.room_id AND m.user_id=u.id
         WHERE e.board_id=? AND e.agent_id=? AND e.revoked_ms IS NULL",
        params![board_id, agent_id],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
    )?
    .ok_or(SwarmError::Forbidden)?;
    if paused {
        return Err(SwarmError::AgentPaused.into());
    }
    if !capability_for_agent(conn, agent_id, "read_messages", Some(board_id))? {
        return Err(SwarmError::Forbidden.into());
    }
    Ok(generation)
}

#[derive(Debug, Serialize)]
pub struct AgentSummary {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct BoardSettings {
    pub enabled: bool,
    pub enrolled_agents: Vec<AgentSummary>,
    pub eligible_agents: Vec<AgentSummary>,
    pub tasks: Vec<tasks::TaskSummary>,
}

pub fn settings_at(
    conn: &Connection,
    board_id: i64,
    now: i64,
    can_manage: bool,
) -> Result<BoardSettings> {
    let enabled = is_enabled(conn, board_id)?;
    let tasks = tasks::list(conn, board_id, now)?;
    if !can_manage {
        return Ok(BoardSettings {
            enabled,
            enrolled_agents: vec![],
            eligible_agents: vec![],
            tasks,
        });
    }
    let enrolled_agents = query_all(
        conn,
        "SELECT a.id,u.name FROM swarm_board_agents e
         JOIN agents a ON a.id=e.agent_id JOIN users u ON u.id=a.user_id
         WHERE e.board_id=? AND e.revoked_ms IS NULL ORDER BY u.name,a.id",
        [board_id],
        |row| {
            Ok(AgentSummary {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        },
    )?;
    let mut eligible_agents = query_all(
        conn,
        "SELECT a.id,u.name FROM agents a JOIN users u ON u.id=a.user_id
         JOIN memberships m ON m.user_id=u.id
         WHERE m.room_id=? AND a.kind='workspace' AND a.suspended_at IS NULL
           AND u.status=0 AND NOT EXISTS (
             SELECT 1 FROM swarm_board_agents e
             WHERE e.board_id=m.room_id AND e.agent_id=a.id AND e.revoked_ms IS NULL
           ) ORDER BY u.name,a.id",
        [board_id],
        |row| {
            Ok(AgentSummary {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        },
    )?;
    // Keep enrolled workers visible for revocation even after they lose membership or a grant.
    let results = super::super::agent_access::capabilities_for_agents(
        conn,
        "read_messages",
        &eligible_agents
            .iter()
            .map(|a| (a.id, Some(board_id)))
            .collect::<Vec<_>>(),
    )?;
    eligible_agents.retain(|agent| results.get(&(agent.id, Some(board_id))) == Some(&true));
    Ok(BoardSettings {
        enabled,
        enrolled_agents,
        eligible_agents,
        tasks,
    })
}

pub fn set_enabled(tx: &mut Tx<'_>, board_id: i64, user_id: i64, enabled: bool) -> Result<()> {
    require_manager(tx.conn(), board_id, user_id)?;
    let now = now_ms(tx.now());
    if is_enabled(tx.conn(), board_id)? == enabled {
        return Ok(());
    }
    tx.conn().execute(
        "INSERT INTO swarm_boards(room_id,enabled,enabled_at_ms) VALUES (?1,?2,?3)
         ON CONFLICT(room_id) DO UPDATE SET enabled=excluded.enabled,
           enabled_at_ms=CASE WHEN excluded.enabled THEN excluded.enabled_at_ms ELSE swarm_boards.enabled_at_ms END,
           revision=swarm_boards.revision+1",
        params![board_id, enabled, now],
    )?;
    if !enabled {
        leases::fence_board(tx, board_id, None)?;
    }
    Ok(())
}

pub fn set_enrolled(
    tx: &mut Tx<'_>,
    board_id: i64,
    agent_id: i64,
    user_id: i64,
    enrolled: bool,
) -> Result<()> {
    let conn = tx.conn();
    require_manager(conn, board_id, user_id)?;
    let now = now_ms(tx.now());
    if enrolled {
        if !is_enabled(conn, board_id)? {
            return Err(SwarmError::Conflict.into());
        }
        if !exists(
            conn,
            "SELECT 1 FROM agents a JOIN users u ON u.id=a.user_id
             JOIN memberships m ON m.user_id=u.id AND m.room_id=?
             WHERE a.id=? AND a.kind='workspace' AND a.suspended_at IS NULL AND u.status=0",
            params![board_id, agent_id],
        )? || !capability_for_agent(conn, agent_id, "read_messages", Some(board_id))?
        {
            return Err(SwarmError::Invalid(
                "Only active workspace agents with access to this board can enroll",
            )
            .into());
        }
        conn.execute(
            "INSERT INTO swarm_board_agents(board_id,agent_id,enrolled_by_user_id,enrolled_ms)
             VALUES (?1,?2,?3,?4)
             ON CONFLICT(board_id,agent_id) DO UPDATE SET revoked_ms=NULL,
               auth_generation=swarm_board_agents.auth_generation+1,
               enrolled_by_user_id=excluded.enrolled_by_user_id,enrolled_ms=excluded.enrolled_ms
             WHERE swarm_board_agents.revoked_ms IS NOT NULL",
            params![board_id, agent_id, user_id, now],
        )?;
    } else {
        conn.execute(
            "UPDATE swarm_board_agents SET revoked_ms=MAX(enrolled_ms,?3),auth_generation=auth_generation+1
             WHERE board_id=?1 AND agent_id=?2 AND revoked_ms IS NULL",
            params![board_id, agent_id, now],
        )?;
        leases::fence_board(tx, board_id, Some(agent_id))?;
    }
    Ok(())
}
