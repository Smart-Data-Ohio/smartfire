use std::collections::{BTreeSet, HashMap, VecDeque};

use rusqlite::params;
use serde::Serialize;

use super::domain::{Phase, ReportKind};
use super::tasks::{self, Actor};
use super::{SwarmError, boards, leases, now_ms};
use crate::sql::{exists, query_all};
use crate::{Connection, Result, Tx};

const MAX_PREDECESSORS: usize = 64;
const MAX_DEPENDANTS: i64 = 128;
const MAX_VISITED: usize = 512;

#[derive(Debug, Serialize)]
pub struct Dependency {
    pub thread_id: i64,
    pub name: String,
    pub phase: Phase,
    pub report_kind: Option<ReportKind>,
    pub satisfied: bool,
}

pub(super) fn predecessors(conn: &Connection, board: i64, task: i64) -> Result<Vec<Dependency>> {
    query_all(
        conn,
        "SELECT d.requires_id,COALESCE(ct.name,'Retired task'),d.phase,d.report_kind,d.satisfied
         FROM swarm_dependency_states d LEFT JOIN channel_threads ct ON ct.id=d.requires_id
         WHERE d.board_id=? AND d.task_id=? ORDER BY d.requires_id",
        params![board, task],
        |row| {
            Ok(Dependency {
                thread_id: row.get(0)?,
                name: row.get(1)?,
                phase: row.get(2)?,
                report_kind: row.get(3)?,
                satisfied: row.get(4)?,
            })
        },
    )
}

pub(super) fn dependants(conn: &Connection, board: i64, task: i64) -> Result<Vec<i64>> {
    query_all(
        conn,
        "SELECT d.task_id FROM swarm_dependencies d JOIN swarm_tasks t ON t.thread_id=d.task_id
         WHERE d.board_id=? AND d.requires_id=? AND t.retired_ms IS NULL ORDER BY d.task_id",
        params![board, task],
        |row| row.get(0),
    )
}

pub(super) fn unresolved(conn: &Connection, board: i64, task: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM swarm_dependency_states WHERE board_id=? AND task_id=? AND NOT satisfied",
        params![board, task],
        |row| row.get(0),
    )?)
}

pub fn unresolved_for_threads(conn: &Connection, ids: &[i64]) -> Result<HashMap<i64, i64>> {
    Ok(query_all(
        conn,
        "SELECT t.thread_id, (
           SELECT count(*) FROM swarm_dependency_states d
           WHERE d.board_id=t.board_id AND d.task_id=t.thread_id AND NOT d.satisfied
         ) FROM json_each(?) ids JOIN swarm_tasks t ON t.thread_id=ids.value
         WHERE t.retired_ms IS NULL",
        [serde_json::json!(ids).to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?
    .into_iter()
    .collect())
}

fn check_path(conn: &Connection, board: i64, task: i64, predecessor: i64) -> Result<()> {
    let mut queue = VecDeque::from([predecessor]);
    let mut origin = HashMap::from([(predecessor, task)]);
    while let Some(node) = queue.pop_front() {
        if node == task {
            let mut path = vec![task];
            let mut previous = node;
            while previous != predecessor {
                previous = origin[&previous];
                path.push(previous);
            }
            path.push(task);
            path.reverse();
            return Err(SwarmError::Cycle(path).into());
        }
        let next = query_all(
            conn,
            "SELECT requires_id FROM swarm_dependencies WHERE board_id=? AND task_id=? ORDER BY requires_id",
            params![board, node],
            |row| row.get(0),
        )?;
        for adjacent in next {
            if let std::collections::hash_map::Entry::Vacant(entry) = origin.entry(adjacent) {
                entry.insert(node);
                queue.push_back(adjacent);
            }
        }
        if origin.len() > MAX_VISITED {
            return Err(SwarmError::Invalid("Dependency traversal exceeds 512 tasks").into());
        }
    }
    Ok(())
}

fn preflight(conn: &Connection, board: i64, task: i64, predecessor: i64) -> Result<()> {
    if !exists(
        conn,
        "SELECT 1 FROM swarm_tasks WHERE board_id=? AND thread_id=? AND retired_ms IS NULL",
        params![board, predecessor],
    )? {
        return Err(SwarmError::Invalid("Choose an active task on this board").into());
    }
    check_path(conn, board, task, predecessor)?;
    let other_dependants: i64 = conn.query_row(
        "SELECT count(*) FROM swarm_dependencies WHERE board_id=? AND requires_id=? AND task_id<>?",
        params![board, predecessor, task],
        |row| row.get(0),
    )?;
    if other_dependants >= MAX_DEPENDANTS {
        return Err(SwarmError::Invalid("A task can have at most 128 dependants").into());
    }
    Ok(())
}

pub(super) fn insert(
    tx: &Tx<'_>,
    board: i64,
    task: i64,
    predecessor: i64,
    user: i64,
) -> Result<()> {
    preflight(tx.conn(), board, task, predecessor)?;
    let count: i64 = tx.conn().query_row(
        "SELECT count(*) FROM swarm_dependencies WHERE board_id=? AND task_id=?",
        params![board, task],
        |row| row.get(0),
    )?;
    if count >= MAX_PREDECESSORS as i64 {
        return Err(SwarmError::Invalid("A task can have at most 64 predecessors").into());
    }
    write_edge(tx, board, task, predecessor, user)
}

fn write_edge(tx: &Tx<'_>, board: i64, task: i64, predecessor: i64, user: i64) -> Result<()> {
    tx.conn().execute(
        "INSERT INTO swarm_dependencies(board_id,task_id,requires_id,added_by_user_id,created_ms)
         VALUES (?,?,?,?,?)",
        params![board, task, predecessor, user, now_ms(tx.now())],
    )?;
    Ok(())
}

pub fn replace(tx: &mut Tx<'_>, task: i64, user: i64, requires: &[i64]) -> Result<()> {
    let thread = tasks::eligible_post(tx.conn(), task, user)?;
    let state = tasks::state(tx.conn(), task)?;
    if state.phase == Phase::Closed || !boards::is_enabled(tx.conn(), thread.room_id)? {
        return Err(
            SwarmError::Invalid("Dependencies can only be edited on active managed tasks").into(),
        );
    }
    if requires.len() > MAX_PREDECESSORS {
        return Err(SwarmError::Invalid("A task can have at most 64 predecessors").into());
    }
    let board = state.board_id;
    let requires: BTreeSet<_> = requires.iter().copied().collect();
    for predecessor in &requires {
        preflight(tx.conn(), board, task, *predecessor)?;
    }
    tx.conn().execute(
        "DELETE FROM swarm_dependencies WHERE board_id=? AND task_id=?",
        params![board, task],
    )?;
    for predecessor in requires {
        write_edge(tx, board, task, predecessor, user)?;
    }
    tasks::record(
        tx,
        task,
        state.attempt,
        "edges",
        Actor::Human(user),
        None,
        None,
    )?;
    reproject(tx, board, task)
}

pub(super) fn reproject(tx: &mut Tx<'_>, board: i64, task: i64) -> Result<()> {
    if unresolved(tx.conn(), board, task)? > 0 {
        leases::end_task(tx, task, "authority_lost")?;
        tx.conn().execute(
            "UPDATE swarm_tasks SET started_ms=NULL WHERE thread_id=? AND phase='open'",
            [task],
        )?;
    }
    tasks::project_work(tx, task, true)
}

pub(super) fn reproject_dependants(tx: &mut Tx<'_>, board: i64, predecessor: i64) -> Result<()> {
    for task in dependants(tx.conn(), board, predecessor)? {
        reproject(tx, board, task)?;
    }
    Ok(())
}
