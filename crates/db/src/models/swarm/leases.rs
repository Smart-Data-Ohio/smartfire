use super::domain::{FenceBinding, Phase, Transition};
use super::exposures::{Exposed, ExposureLog, active_epoch};
use super::tasks::{self, Actor};
use super::{SwarmError, boards, now_ms};
use crate::sql::{exists, query_all, query_one};
use crate::{Connection, Error, Result, Tx};
use rusqlite::params;
use serde::Serialize;
use std::sync::LazyLock;

const LEASE_MS: i64 = 60_000;
const SWEEP_BATCH: usize = 200;

#[derive(Debug, Serialize)]
pub struct LeaseGrant {
    pub task_id: i64,
    pub attempt: i64,
    pub generation: i64,
    pub fence: String,
    pub until_ms: i64,
    pub deadline_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct Claim {
    #[serde(flatten)]
    pub lease: LeaseGrant,
    pub request: String,
}

const CLAIMABLE: &str = "
    FROM swarm_tasks t JOIN swarm_task_attempts a ON a.task_id=t.thread_id AND a.attempt=t.attempt
    JOIN channel_threads ct ON ct.id=t.thread_id
    JOIN swarm_item_payloads p ON p.item_id=a.request_item_id
    WHERE t.board_id=?1 AND a.deadline_ms>?2 AND t.phase='open' AND t.retired_ms IS NULL
      AND NOT EXISTS (
        SELECT 1 FROM swarm_dependency_states d
        WHERE d.board_id=t.board_id AND d.task_id=t.thread_id AND NOT d.satisfied
      )
      AND t.hold_reason IS NULL AND ct.closed_at IS NULL AND ct.locked_at IS NULL
      AND ct.visibility='public' AND p.body IS NOT NULL
      AND (t.pool=1 OR ct.work_owner_id=(SELECT user_id FROM agents WHERE id=?3))
      AND NOT EXISTS (
        SELECT 1 FROM swarm_leases l WHERE l.task_id=t.thread_id AND l.ended_ms IS NULL AND l.until_ms>?2
      )";

pub fn readiness(conn: &Connection, board_id: i64, agent_id: i64, now: i64) -> Result<(i64, bool)> {
    static SQL: LazyLock<String> = LazyLock::new(|| format!("SELECT 1 {CLAIMABLE} LIMIT 1"));
    let generation = boards::authorize_worker(conn, board_id, agent_id)?;
    let ready = exists(conn, &SQL, params![board_id, now, agent_id])?;
    Ok((generation, ready))
}

pub fn claim(
    tx: &mut Tx<'_>,
    board_id: i64,
    agent_id: i64,
    secret: &[u8],
) -> Result<Option<Exposed<Claim>>> {
    let conn = tx.conn();
    let enrollment_generation = boards::authorize_worker(conn, board_id, agent_id)?;
    let now = now_ms(tx.now());
    let sql = format!(
        "SELECT t.thread_id,t.attempt,a.deadline_ms,a.request_item_id,p.body {CLAIMABLE}
         ORDER BY t.thread_id LIMIT 1"
    );
    let Some((task_id, attempt, deadline_ms, item_id, request)) =
        query_one(conn, &sql, params![board_id, now, agent_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
    else {
        return Ok(None);
    };
    Phase::Open.transition(Transition::Claim)?;
    if end_task(tx, task_id, "expired")? {
        tasks::record(
            tx,
            task_id,
            attempt,
            "lease_expire",
            Actor::System,
            None,
            None,
        )?;
    }
    let generation = conn.query_row(
        "SELECT COALESCE(MAX(generation),0)+1 FROM swarm_leases WHERE task_id=?",
        [task_id],
        |r| r.get::<_, i64>(0),
    )?;
    let epoch = active_epoch(tx, agent_id)?;
    let until_ms = (now + LEASE_MS).min(deadline_ms);
    conn.execute(
        "INSERT INTO swarm_leases(task_id,generation,attempt,agent_id,epoch,enrollment_generation,
           key_id,started_ms,until_ms) VALUES (?,?,?,?,?,?,1,?,?)",
        params![
            task_id,
            generation,
            attempt,
            agent_id,
            epoch,
            enrollment_generation,
            now,
            until_ms
        ],
    )?;
    let binding = FenceBinding {
        task_id,
        attempt,
        generation,
        agent_id,
        epoch,
        enrollment_generation,
    };
    let lease = LeaseGrant {
        task_id,
        attempt,
        generation,
        fence: binding.sign(secret),
        until_ms,
        deadline_ms,
    };
    conn.execute(
        "UPDATE swarm_tasks SET started_ms=COALESCE(started_ms,?2),revision=revision+1 WHERE thread_id=?1",
        params![task_id, now],
    )?;
    tasks::record(
        tx,
        task_id,
        attempt,
        "claim",
        Actor::Agent(agent_id),
        None,
        None,
    )?;
    tasks::project(tx, task_id)?;
    let mut occurrence = [0; 16];
    occurrence[..8].copy_from_slice(&task_id.to_be_bytes());
    occurrence[8..].copy_from_slice(&generation.to_be_bytes());
    ExposureLog::admit_claim(
        tx,
        agent_id,
        epoch,
        &occurrence,
        item_id,
        Claim { lease, request },
    )
    .map(Some)
}

pub(super) struct LiveLease {
    pub generation: i64,
    pub attempt: i64,
    pub epoch: i64,
    pub current_end: i64,
    pub deadline_ms: i64,
}

pub(super) fn verify(
    tx: &Tx<'_>,
    task_id: i64,
    agent_id: i64,
    fence: &str,
    secret: &[u8],
) -> Result<LiveLease> {
    let conn = tx.conn();
    let now = now_ms(tx.now());
    let (board_id, generation, attempt, epoch, current_end, deadline_ms, enrollment_generation) = query_one(
        conn,
        "SELECT t.board_id,l.generation,l.attempt,l.epoch,l.until_ms,a.deadline_ms,l.enrollment_generation
         FROM swarm_leases l JOIN swarm_tasks t ON t.thread_id=l.task_id AND t.attempt=l.attempt
         JOIN swarm_task_attempts a ON a.task_id=l.task_id AND a.attempt=l.attempt
         JOIN channel_threads ct ON ct.id=t.thread_id
         JOIN swarm_agent_epochs e ON e.agent_id=l.agent_id AND e.epoch=l.epoch AND e.sealed_ms IS NULL
         WHERE l.task_id=?1 AND l.agent_id=?2 AND l.ended_ms IS NULL AND l.until_ms>?3
           AND a.deadline_ms>?3 AND t.phase='open' AND t.retired_ms IS NULL
           AND (t.hold_reason IS NULL OR t.hold_reason='bureaucracy')
           AND ct.closed_at IS NULL AND ct.locked_at IS NULL",
        params![task_id, agent_id, now],
        |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
    )?.ok_or(SwarmError::LeaseLost)?;
    let binding = FenceBinding {
        task_id,
        attempt,
        generation,
        agent_id,
        epoch,
        enrollment_generation,
    };
    if !binding.verifies(secret, fence) {
        return Err(SwarmError::LeaseLost.into());
    }
    match boards::authorize_worker(conn, board_id, agent_id) {
        Ok(generation) if generation == enrollment_generation => {}
        Ok(_) | Err(Error::Swarm(_)) => return Err(SwarmError::LeaseLost.into()),
        Err(error) => return Err(error),
    }
    Ok(LiveLease {
        generation,
        attempt,
        epoch,
        current_end,
        deadline_ms,
    })
}

pub fn renew(
    tx: &mut Tx<'_>,
    task_id: i64,
    agent_id: i64,
    fence: &str,
    secret: &[u8],
) -> Result<LeaseGrant> {
    let live = verify(tx, task_id, agent_id, fence, secret)?;
    Phase::Open.transition(Transition::Renew)?;
    let until_ms = (now_ms(tx.now()) + LEASE_MS)
        .min(live.deadline_ms)
        .max(live.current_end);
    tx.conn().execute(
        "UPDATE swarm_leases SET until_ms=?3 WHERE task_id=?1 AND generation=?2",
        params![task_id, live.generation, until_ms],
    )?;
    tasks::record(
        tx,
        task_id,
        live.attempt,
        "renew",
        Actor::Agent(agent_id),
        None,
        None,
    )?;
    Ok(LeaseGrant {
        task_id,
        attempt: live.attempt,
        generation: live.generation,
        fence: fence.to_owned(),
        until_ms,
        deadline_ms: live.deadline_ms,
    })
}

pub fn release(
    tx: &mut Tx<'_>,
    task_id: i64,
    agent_id: i64,
    fence: &str,
    secret: &[u8],
) -> Result<()> {
    let live = verify(tx, task_id, agent_id, fence, secret)?;
    Phase::Open.transition(Transition::Release)?;
    end_task(tx, task_id, "release")?;
    tasks::record(
        tx,
        task_id,
        live.attempt,
        "release",
        Actor::Agent(agent_id),
        None,
        None,
    )
}

pub(super) fn end_task(tx: &Tx<'_>, task_id: i64, reason: &str) -> Result<bool> {
    Ok(tx.conn().execute(
        "UPDATE swarm_leases SET ended_ms=MAX(started_ms,?2),end_reason=?3
         WHERE task_id=?1 AND ended_ms IS NULL",
        params![task_id, now_ms(tx.now()), reason],
    )? != 0)
}

pub(super) fn fence_board(tx: &Tx<'_>, board_id: i64, agent_id: Option<i64>) -> Result<()> {
    tx.conn().execute(
        "UPDATE swarm_leases SET ended_ms=MAX(started_ms,?2),end_reason='authority_lost'
         WHERE ended_ms IS NULL AND (?3 IS NULL OR agent_id=?3)
           AND task_id IN (SELECT thread_id FROM swarm_tasks WHERE board_id=?1)",
        params![board_id, now_ms(tx.now()), agent_id],
    )?;
    Ok(())
}

pub(crate) fn fence_ineligible_worker(tx: &Tx<'_>, agent_id: i64) -> Result<()> {
    let boards = query_all(
        tx.conn(),
        "SELECT DISTINCT t.board_id FROM swarm_leases l
         JOIN swarm_tasks t ON t.thread_id=l.task_id
         WHERE l.agent_id=? AND l.ended_ms IS NULL",
        [agent_id],
        |row| row.get(0),
    )?;
    for board in boards {
        match boards::authorize_worker(tx.conn(), board, agent_id) {
            Ok(_) => {}
            Err(Error::Swarm(_)) => fence_board(tx, board, Some(agent_id))?,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(crate) fn fence_owner_change(tx: &Tx<'_>, task_id: i64, owner_id: Option<i64>) -> Result<()> {
    let Some(attempt) = query_one(
        tx.conn(),
        "UPDATE swarm_leases SET ended_ms=MAX(started_ms,?2),end_reason='authority_lost'
         WHERE task_id=?1 AND ended_ms IS NULL
           AND ?3 IS NOT (SELECT user_id FROM agents WHERE id=swarm_leases.agent_id)
         RETURNING attempt",
        params![task_id, now_ms(tx.now()), owner_id],
        |r| r.get(0),
    )?
    else {
        return Ok(());
    };
    tasks::record(tx, task_id, attempt, "reassign", Actor::System, None, None)
}

pub(crate) fn fence_ineligible_thread(tx: &Tx<'_>, task_id: i64) -> Result<()> {
    end_task(tx, task_id, "authority_lost")?;
    Ok(())
}

pub(crate) fn retire(tx: &mut Tx<'_>, task_id: i64) -> Result<()> {
    if let Some((attempt, approval_id, board_id)) = query_one(
        tx.conn(),
        "UPDATE swarm_tasks SET retired_ms=?2,revision=revision+1,active_approval_id=NULL
         WHERE thread_id=?1 AND retired_ms IS NULL RETURNING attempt,
           (SELECT approval_id FROM swarm_review_approvals x WHERE x.report_id=swarm_tasks.current_report_id),board_id",
        params![task_id, now_ms(tx.now())],
        |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?, r.get(2)?)),
    )? {
        end_task(tx, task_id, "retired")?;
        if let Some(id) = approval_id {
            super::approvals::cancel_pending(tx, id)?;
        }
        tasks::record(tx, task_id, attempt, "retire", Actor::System, None, None)?;
        super::dependencies::reproject_dependants(tx, board_id, task_id)?;
    }
    Ok(())
}

pub(super) const DUE_TASKS: &str = "SELECT thread_id,attempt FROM swarm_tasks
    WHERE phase='open' AND retired_ms IS NULL AND current_deadline_ms<=?1
    ORDER BY current_deadline_ms,thread_id LIMIT ?2";

pub(super) const DUE_LEASES: &str = "SELECT task_id,generation FROM swarm_leases
    WHERE ended_ms IS NULL AND until_ms<=?1 ORDER BY until_ms,task_id LIMIT ?2";

pub struct DueExpiry {
    tasks: Vec<(i64, i64)>,
    leases: Vec<(i64, i64)>,
}

impl DueExpiry {
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.leases.is_empty()
    }
}

pub fn due_expiry(conn: &Connection, now: i64) -> Result<DueExpiry> {
    let key = |r: &rusqlite::Row<'_>| Ok((r.get(0)?, r.get(1)?));
    let tasks = query_all(conn, DUE_TASKS, params![now, SWEEP_BATCH], key)?;
    let leases = query_all(
        conn,
        DUE_LEASES,
        params![now, SWEEP_BATCH - tasks.len()],
        key,
    )?;
    Ok(DueExpiry { tasks, leases })
}

pub fn sweep(tx: &mut Tx<'_>, due: DueExpiry) -> Result<std::collections::BTreeSet<i64>> {
    let now = now_ms(tx.now());
    let conn = tx.conn();
    let mut boards = std::collections::BTreeSet::new();
    for (task, attempt) in due.tasks {
        let phase = Phase::Open.transition(Transition::Deadline)?;
        let board = query_one(
            conn,
            "UPDATE swarm_tasks SET phase=?4,hold_reason=NULL,revision=revision+1
             WHERE thread_id=?1 AND attempt=?2 AND current_deadline_ms<=?3
               AND phase='open' AND retired_ms IS NULL RETURNING board_id",
            params![task, attempt, now, phase.as_str()],
            |r| r.get(0),
        )?;
        if let Some(board) = board {
            boards.insert(board);
            end_task(tx, task, "expired")?;
            tasks::project(tx, task)?;
            tasks::record(
                tx,
                task,
                attempt,
                "deadline",
                Actor::System,
                Some(Phase::Open),
                Some(phase),
            )?;
        }
    }
    for (task, generation) in due.leases {
        let expired = query_one(
            conn,
            "UPDATE swarm_leases SET ended_ms=MAX(started_ms,?3),end_reason='expired'
             WHERE task_id=?1 AND generation=?2 AND ended_ms IS NULL AND until_ms<=?3
             RETURNING attempt,(SELECT board_id FROM swarm_tasks WHERE thread_id=?1)",
            params![task, generation, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if let Some((attempt, board)) = expired {
            boards.insert(board);
            tasks::record(tx, task, attempt, "lease_expire", Actor::System, None, None)?;
        }
    }
    Ok(boards)
}
