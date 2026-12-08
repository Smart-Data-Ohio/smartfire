use super::domain::{Evidence, Phase, ReportKind, Stakes, Transition};
use super::items::{self, ItemOrigin, ItemSource, NewItem};
use super::{SwarmError, approvals, boards, budgets, dependencies, leases, now_ms, reports};
use crate::models::channel_thread::ThreadVisibility;
use crate::sql::{exists, query_all, query_one};
use crate::{ChannelThread, Connection, Error, Message, Result, Tx};
use rusqlite::{Row, params};
use serde::Serialize;

const DEFAULT_DEADLINE_MS: i64 = 86_400_000;

#[derive(Debug, Serialize)]
pub struct TaskSummary {
    pub task_id: i64,
    pub phase: Phase,
    pub attempt: i64,
    pub stakes: Stakes,
    pub deadline_ms: i64,
    pub lease: Option<LeaseSummary>,
    pub approval_id: Option<i64>,
    pub hold_reason: Option<String>,
    pub started: bool,
    pub name: String,
    pub parent_task_id: Option<i64>,
    pub child_task_ids: Vec<i64>,
    pub blocked_by: Vec<dependencies::Dependency>,
    pub blocks: Vec<i64>,
    pub unresolved_blocker_count: usize,
    pub budget: Option<budgets::Budget>,
    pub bureaucracy: budgets::Bureaucracy,
}

#[derive(Debug, Serialize)]
pub struct LeaseSummary {
    pub agent_id: i64,
    pub agent_name: String,
    pub until_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct TaskDetail {
    #[serde(flatten)]
    pub task: TaskSummary,
    pub reports: Vec<ReportSummary>,
}

#[derive(Debug, Serialize)]
pub struct ReportSummary {
    pub id: i64,
    pub attempt: i64,
    pub kind: ReportKind,
    pub body: Option<String>,
    pub evidence: Option<Evidence>,
    pub submitted_ms: i64,
}

const SUMMARY: &str = "
    SELECT t.thread_id,t.phase,t.attempt,t.stakes,a.deadline_ms,
      CASE WHEN ap.status='pending' AND ap.expires_at>?2 THEN t.active_approval_id END,
      l.agent_id, COALESCE(u.name,'Deleted agent'), l.until_ms, t.hold_reason, t.started_ms IS NOT NULL,
      ct.name, t.parent_id, t.board_id
    FROM swarm_tasks t
    JOIN channel_threads ct ON ct.id=t.thread_id
    JOIN swarm_boards b ON b.room_id=t.board_id
    JOIN swarm_task_attempts a ON a.task_id=t.thread_id AND a.attempt=t.attempt
    LEFT JOIN swarm_leases l ON l.task_id=t.thread_id AND l.attempt=t.attempt
      AND b.enabled=1 AND l.ended_ms IS NULL AND l.until_ms>?1
    LEFT JOIN agents ag ON ag.id=l.agent_id
    LEFT JOIN users u ON u.id=ag.user_id
    LEFT JOIN agent_approvals ap ON ap.id=t.active_approval_id
    WHERE t.retired_ms IS NULL";

fn summary(row: &Row<'_>) -> rusqlite::Result<(i64, TaskSummary)> {
    let lease = row
        .get::<_, Option<i64>>(6)?
        .map(|agent_id| {
            Ok::<_, rusqlite::Error>(LeaseSummary {
                agent_id,
                agent_name: row.get(7)?,
                until_ms: row.get(8)?,
            })
        })
        .transpose()?;
    Ok((
        row.get(13)?,
        TaskSummary {
            task_id: row.get(0)?,
            phase: row.get(1)?,
            attempt: row.get(2)?,
            stakes: row.get(3)?,
            deadline_ms: row.get(4)?,
            approval_id: row.get(5)?,
            lease,
            hold_reason: row.get(9)?,
            started: row.get(10)?,
            name: row.get(11)?,
            parent_task_id: row.get(12)?,
            child_task_ids: Vec::new(),
            blocked_by: Vec::new(),
            blocks: Vec::new(),
            unresolved_blocker_count: 0,
            budget: None,
            bureaucracy: budgets::Bureaucracy {
                talk_count: 0,
                output_count: 0,
                talk_limit: 6,
                held: false,
            },
        },
    ))
}

fn with_details(conn: &Connection, (board, mut task): (i64, TaskSummary)) -> Result<TaskSummary> {
    task.blocked_by = dependencies::predecessors(conn, board, task.task_id)?;
    task.unresolved_blocker_count = task
        .blocked_by
        .iter()
        .filter(|edge| !edge.satisfied)
        .count();
    task.blocks = dependencies::dependants(conn, board, task.task_id)?;
    task.child_task_ids = query_all(
        conn,
        "SELECT thread_id FROM swarm_tasks WHERE board_id=? AND parent_id=? AND retired_ms IS NULL
         ORDER BY thread_id",
        params![board, task.task_id],
        |row| row.get(0),
    )?;
    task.budget = budgets::read(conn, task.task_id, task.attempt)?;
    task.bureaucracy = budgets::bureaucracy(conn, task.task_id, task.attempt)?;
    Ok(task)
}

pub fn list(conn: &Connection, board_id: i64, now: i64) -> Result<Vec<TaskSummary>> {
    let sql = format!("{SUMMARY} AND t.board_id=?3 ORDER BY t.thread_id");
    query_all(conn, &sql, params![now, timestamp(now), board_id], summary)?
        .into_iter()
        .map(|row| with_details(conn, row))
        .collect()
}

pub fn detail(conn: &Connection, task_id: i64, now: i64) -> Result<Option<TaskDetail>> {
    let sql = format!("{SUMMARY} AND t.thread_id=?3");
    let Some(task) = query_one(conn, &sql, params![now, timestamp(now), task_id], summary)? else {
        return Ok(None);
    };
    let rows = query_all(
        conn,
        "SELECT r.id,r.attempt,r.kind,r.submitted_ms,p.body FROM swarm_reports r
         JOIN swarm_item_payloads p ON p.item_id=r.item_id WHERE r.task_id=? ORDER BY r.id DESC",
        [task_id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        },
    )?;
    let task = with_details(conn, task)?;
    let reports = rows
        .into_iter()
        .map(|(id, attempt, kind, submitted_ms, body)| {
            let (body, evidence) = reports::read_payload(body)?;
            Ok(ReportSummary {
                id,
                attempt,
                kind,
                body,
                evidence,
                submitted_ms,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Some(TaskDetail { task, reports }))
}

fn timestamp(ms: i64) -> crate::Timestamp {
    crate::Timestamp::from_microsecond(ms.saturating_mul(1000))
}

pub fn board_for_task(conn: &Connection, task_id: i64) -> Result<i64> {
    query_one(
        conn,
        "SELECT board_id FROM swarm_tasks WHERE thread_id=? AND retired_ms IS NULL",
        [task_id],
        |row| row.get(0),
    )?
    .ok_or(Error::RecordNotFound("Managed task"))
}

pub fn is_managed(conn: &Connection, task_id: i64) -> Result<bool> {
    exists(
        conn,
        "SELECT 1 FROM swarm_tasks t WHERE t.thread_id=? AND t.retired_ms IS NULL",
        [task_id],
    )
}

pub(super) struct TaskState {
    pub board_id: i64,
    pub attempt: i64,
    pub phase: Phase,
    pub stakes: Stakes,
    pub approval_id: Option<i64>,
}

pub(super) fn state(conn: &Connection, task_id: i64) -> Result<TaskState> {
    query_one(
        conn,
        "SELECT board_id,attempt,phase,stakes,active_approval_id
         FROM swarm_tasks WHERE thread_id=? AND retired_ms IS NULL",
        [task_id],
        |r| {
            Ok(TaskState {
                board_id: r.get(0)?,
                attempt: r.get(1)?,
                phase: r.get(2)?,
                stakes: r.get(3)?,
                approval_id: r.get(4)?,
            })
        },
    )?
    .ok_or(Error::RecordNotFound("Managed task"))
}

pub fn create(
    tx: &mut Tx<'_>,
    task_id: i64,
    user_id: i64,
    stakes: Option<Stakes>,
    deadline: Option<i64>,
) -> Result<()> {
    create_with_budget(tx, task_id, user_id, stakes, deadline, None)
}

pub fn create_with_budget(
    tx: &mut Tx<'_>,
    task_id: i64,
    user_id: i64,
    stakes: Option<Stakes>,
    deadline: Option<i64>,
    budget: Option<budgets::BudgetInput>,
) -> Result<()> {
    let thread = eligible_post(tx.conn(), task_id, user_id)?;
    if !boards::is_enabled(tx.conn(), thread.room_id)? {
        return Err(SwarmError::Conflict.into());
    }
    if exists(
        tx.conn(),
        "SELECT 1 FROM swarm_tasks WHERE thread_id=?",
        [task_id],
    )? {
        return Err(SwarmError::Conflict.into());
    }
    let now = now_ms(tx.now());
    let deadline = attempt_deadline(now, deadline)?;
    let item = request(tx, &thread, user_id, 1)?;
    tx.conn().execute(
        "INSERT INTO swarm_tasks(thread_id,board_id,request_item_id,stakes,current_deadline_ms) VALUES (?,?,?,?,?)",
        params![
            task_id,
            thread.room_id,
            item,
            stakes.unwrap_or(Stakes::Normal).as_str(),
            deadline
        ],
    )?;
    open_attempt(tx, task_id, 1, now, deadline, item, user_id)?;
    budgets::initialize(tx, task_id, 1, budget, user_id)?;
    record(
        tx,
        task_id,
        1,
        "create",
        Actor::Human(user_id),
        None,
        Some(Phase::Open),
    )?;
    project(tx, task_id)
}

pub fn reopen(
    tx: &mut Tx<'_>,
    task_id: i64,
    user_id: i64,
    expected_attempt: i64,
    deadline: Option<i64>,
) -> Result<()> {
    reopen_with_budget(tx, task_id, user_id, expected_attempt, deadline, None)
}

pub fn reopen_with_budget(
    tx: &mut Tx<'_>,
    task_id: i64,
    user_id: i64,
    expected_attempt: i64,
    deadline: Option<i64>,
    budget: Option<budgets::BudgetInput>,
) -> Result<()> {
    let thread = eligible_post(tx.conn(), task_id, user_id)?;
    let state = state(tx.conn(), task_id)?;
    if state.attempt != expected_attempt {
        return Err(SwarmError::Conflict.into());
    }
    reopen_checked(tx, &thread, state, user_id, deadline, budget)
}

fn reopen_checked(
    tx: &mut Tx<'_>,
    thread: &ChannelThread,
    state: TaskState,
    user_id: i64,
    deadline: Option<i64>,
    budget: Option<budgets::BudgetInput>,
) -> Result<()> {
    let phase = state.phase.transition(Transition::Reopen)?;
    let now = now_ms(tx.now());
    let selected_deadline = attempt_deadline(now, deadline)?;
    let attempt = state.attempt + 1;
    let task_id = thread.id;
    let delegated = query_one(
        tx.conn(),
        "SELECT request_item_id,current_deadline_ms FROM swarm_tasks
         WHERE thread_id=? AND parent_id IS NOT NULL",
        [task_id],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    )?;
    let (request_id, deadline) = if let Some((item, previous_deadline)) = delegated {
        let remaining = budgets::read(tx.conn(), task_id, state.attempt)?
            .ok_or(SwarmError::BudgetExhausted)?
            .wall_secs_left;
        let wall_secs = budget
            .as_ref()
            .map_or(remaining, |budget| budget.wall_secs.min(remaining));
        let deadline = selected_deadline
            .min(previous_deadline)
            .min(now.saturating_add(wall_secs.saturating_mul(1000)));
        if deadline <= now {
            return Err(SwarmError::BudgetExhausted.into());
        }
        (item, deadline)
    } else {
        (request(tx, thread, user_id, attempt)?, selected_deadline)
    };
    leases::end_task(tx, task_id, "authority_lost")?;
    if let Some(approval_id) = state.approval_id {
        approvals::cancel_pending(tx, approval_id)?;
    }
    open_attempt(tx, task_id, attempt, now, deadline, request_id, user_id)?;
    budgets::reset(tx, task_id, state.attempt, attempt, budget, user_id)?;
    tx.conn().execute(
        "UPDATE swarm_tasks SET phase=?2,attempt=?3,started_ms=NULL,hold_reason=NULL,
           current_report_id=NULL,active_approval_id=NULL,current_deadline_ms=?4,
           revision=revision+1 WHERE thread_id=?1",
        params![task_id, phase.as_str(), attempt, deadline],
    )?;
    record(
        tx,
        task_id,
        attempt,
        "reopen",
        Actor::Human(user_id),
        Some(state.phase),
        Some(phase),
    )?;
    project(tx, task_id)?;
    dependencies::reproject_dependants(tx, state.board_id, task_id)
}

pub(super) fn eligible_post(
    conn: &Connection,
    task_id: i64,
    user_id: i64,
) -> Result<ChannelThread> {
    let thread = ChannelThread::find(conn, task_id)?;
    boards::require_manager(conn, thread.room_id, user_id)?;
    if thread.visibility != ThreadVisibility::Public
        || thread.parent_message_id.is_some()
        || thread.closed_at.is_some()
        || thread.locked_at.is_some()
    {
        return Err(SwarmError::Invalid("Only open public board posts can be managed").into());
    }
    Ok(thread)
}

fn attempt_deadline(now: i64, requested: Option<i64>) -> Result<i64> {
    let deadline = requested.unwrap_or(now + DEFAULT_DEADLINE_MS);
    if deadline <= now {
        return Err(SwarmError::Invalid("The deadline must be in the future").into());
    }
    Ok(deadline)
}

fn request(tx: &Tx<'_>, thread: &ChannelThread, user_id: i64, attempt: i64) -> Result<i64> {
    let opener = query_one(
        tx.conn(),
        "SELECT id FROM messages WHERE thread_id=? AND board_post_opener=1 AND streaming=0 ORDER BY id LIMIT 1",
        [thread.id],
        |row| row.get::<_, i64>(0),
    )?;
    let mut body = thread.name.clone();
    if let Some(id) = opener {
        let message = Message::find(tx.conn(), id)?;
        let plain = message.plain_text_body(tx.conn(), tx.rich_text())?;
        if !plain.is_empty() {
            body.push_str("\n\n");
            body.push_str(&plain);
        }
    }
    items::admit(
        tx,
        &NewItem {
            room_id: thread.room_id,
            thread_id: Some(thread.id),
            task: Some((thread.id, attempt)),
            kind: "request",
            origin: ItemOrigin::Human(user_id),
            source: ItemSource::Brief,
            source_id: &format!("swarm-task:{}:{attempt}", thread.id),
            body: &body,
        },
    )
}

pub(super) fn open_attempt(
    tx: &Tx<'_>,
    task_id: i64,
    attempt: i64,
    opened: i64,
    deadline: i64,
    item: i64,
    user_id: i64,
) -> Result<()> {
    let reason = if attempt == 1 { "initial" } else { "reopen" };
    tx.conn().execute(
        "INSERT INTO swarm_task_attempts(task_id,attempt,opened_ms,deadline_ms,request_item_id,opened_by_user_id,reason)
         VALUES (?,?,?,?,?,?,?)",
        params![task_id, attempt, opened, deadline, item, user_id, reason],
    )?;
    Ok(())
}

pub(super) fn project(tx: &mut Tx<'_>, task_id: i64) -> Result<()> {
    project_work(tx, task_id, false)
}

pub(super) fn project_work(
    tx: &mut Tx<'_>,
    task_id: i64,
    dependencies_changed: bool,
) -> Result<()> {
    let (phase, started, held, board_id) = tx.conn().query_row(
        "SELECT phase,started_ms IS NOT NULL,hold_reason IS NOT NULL,board_id
         FROM swarm_tasks WHERE thread_id=?",
        [task_id],
        |row| {
            Ok((
                row.get::<_, Phase>(0)?,
                row.get(1)?,
                row.get::<_, bool>(2)?,
                row.get(3)?,
            ))
        },
    )?;
    let Some(mut thread) = ChannelThread::find_by_id(tx.conn(), task_id)? else {
        return Ok(());
    };
    let blocked = held
        || (phase == Phase::Open && dependencies::unresolved(tx.conn(), board_id, task_id)? > 0);
    thread.project_swarm_work_status(
        tx,
        phase.projected_status(started, blocked),
        dependencies_changed,
    )
}

pub(super) enum Actor {
    Human(i64),
    Agent(i64),
    System,
}

pub(super) fn record(
    tx: &Tx<'_>,
    task_id: i64,
    attempt: i64,
    kind: &str,
    actor: Actor,
    from: Option<Phase>,
    to: Option<Phase>,
) -> Result<()> {
    let (human, agent) = match actor {
        Actor::Human(id) => (Some(id), None),
        Actor::Agent(id) => (None, Some(id)),
        Actor::System => (None, None),
    };
    tx.conn().execute(
        "INSERT INTO swarm_task_events(task_id,attempt,actor_user_id,actor_agent_id,kind,from_phase,to_phase,detail,at_ms)
         VALUES (?,?,?,?,?,?,?,'{}',?)",
        params![task_id, attempt, human, agent, kind, from.map(Phase::as_str), to.map(Phase::as_str), now_ms(tx.now())],
    )?;
    Ok(())
}
