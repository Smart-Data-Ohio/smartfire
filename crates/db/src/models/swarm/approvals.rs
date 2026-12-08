use super::domain::{Phase, Transition};
use super::tasks::{self, Actor};
use super::{SwarmError, boards, dependencies, now_ms};
use crate::models::agent_approval::{ApprovalChange, NewApproval};
use crate::sql::query_one;
use crate::{ActivityItem, AgentApproval, Connection, Error, Result, Tx, User};
use rusqlite::params;

pub const REVIEW_ACTION: &str = "swarm.review_report";

pub(crate) fn review_scope(
    conn: &Connection,
    approval_id: i64,
    agent_id: i64,
) -> Result<Option<(i64, i64)>> {
    query_one(
        conn,
        "SELECT t.board_id,t.thread_id FROM agent_approvals a
         JOIN swarm_review_approvals review ON review.approval_id=a.id
         JOIN swarm_reports report ON report.id=review.report_id
         JOIN swarm_tasks t ON t.thread_id=report.task_id
         JOIN rooms r ON r.id=t.board_id AND r.type='Rooms::Board' AND r.deleted_at IS NULL
         WHERE a.id=?1 AND a.agent_id=?2 AND a.action=?3",
        params![approval_id, agent_id, REVIEW_ACTION],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

pub(super) fn request(
    tx: &mut Tx<'_>,
    task_id: i64,
    board_id: i64,
    agent_id: i64,
    report_id: i64,
) -> Result<i64> {
    let agent_user_id =
        tx.conn()
            .query_row("SELECT user_id FROM agents WHERE id=?", [agent_id], |row| {
                row.get::<_, i64>(0)
            })?;
    let approval = AgentApproval::create(tx, NewApproval {
        agent_id,
        room_id: Some(board_id),
        action: REVIEW_ACTION.into(),
        summary: "Review a managed task report".into(),
        payload: Some(serde_json::json!({"task_id":task_id,"report_id":report_id,"agent_user_id":agent_user_id}).to_string()),
        expires_at: Some(tx.now().since(jiff::SignedDuration::from_hours(24 * 7))),
        ..Default::default()
    })?;
    tx.conn().execute(
        "INSERT INTO swarm_review_approvals(approval_id,report_id,created_ms) VALUES (?,?,?)",
        params![approval.id, report_id, now_ms(tx.now())],
    )?;
    approval.fan_out_inbox_items(tx)?;
    Ok(approval.id)
}

pub(crate) fn decide_report(
    tx: &mut Tx<'_>,
    approval: &AgentApproval,
    by: &User,
    decision: &str,
) -> Result<()> {
    let task_id = query_one(
        tx.conn(),
        "SELECT t.thread_id FROM swarm_review_approvals a
         JOIN swarm_reports r ON r.id=a.report_id
         JOIN swarm_tasks t ON t.thread_id=r.task_id AND t.attempt=r.attempt AND t.current_report_id=r.id
         WHERE a.approval_id=?1 AND t.active_approval_id=?1 AND t.retired_ms IS NULL",
        [approval.id],
        |row| row.get(0),
    )?.ok_or(SwarmError::Conflict)?;
    let task = tasks::state(tx.conn(), task_id)?;
    boards::require_manager(tx.conn(), task.board_id, by.id)?;
    let phase = if decision == "denied" {
        match tx.savepoint(|tx| tasks::reopen(tx, task_id, by.id, task.attempt, None)) {
            Err(Error::Swarm(SwarmError::BudgetExhausted)) => Phase::Expired,
            result => return result,
        }
    } else {
        task.phase.transition(Transition::Approve)?
    };
    tx.conn().execute(
        "UPDATE swarm_tasks SET phase=?2,active_approval_id=NULL,revision=revision+1,
         current_report_id=CASE WHEN ?2='expired' THEN NULL ELSE current_report_id END
         WHERE thread_id=?1",
        params![task_id, phase.as_str()],
    )?;
    tasks::record(
        tx,
        task_id,
        task.attempt,
        "settle",
        Actor::Human(by.id),
        Some(Phase::Review),
        Some(phase),
    )?;
    tasks::project(tx, task_id)?;
    dependencies::reproject_dependants(tx, task.board_id, task_id)
}

pub(super) fn cancel_pending(tx: &mut Tx<'_>, id: i64) -> Result<()> {
    let Some(approval) = AgentApproval::find(tx.conn(), id)? else {
        return Ok(());
    };
    if tx.conn().execute(
        "UPDATE agent_approvals SET status='cancelled',updated_at=?2
         WHERE id=?1 AND status='pending' AND action=?3",
        params![id, tx.revision_after(approval.updated_at), REVIEW_ACTION],
    )? > 0
    {
        ActivityItem::handle_for_source(tx, "AgentApproval", id)?;
        ApprovalChange::emit(tx, id);
    }
    Ok(())
}
