use super::domain::{Evidence, Phase, ReportKind, Transition};
use super::exposures::{Exposed, ExposureLog, active_epoch};
use super::items::{self, ItemOrigin, ItemSource, NewItem};
use super::receipts::ReportReceipt;
use super::tasks::{self, Actor};
use super::{SwarmError, approvals, boards, budgets, dependencies, leases, now_ms};
use crate::{Error, Result, Tx};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Deserialize)]
pub struct ReportSubmission {
    pub fence: String,
    pub kind: ReportKind,
    pub body: String,
    pub evidence: Option<Evidence>,
    pub idempotency_key: String,
}

#[derive(Debug, Serialize)]
pub struct ReportAccepted {
    pub report_id: i64,
}

pub(super) struct AcceptedRecord {
    pub task_id: i64,
    pub board_id: i64,
    pub generation: i64,
    pub item_id: i64,
    pub report_id: i64,
}

#[derive(Serialize, Deserialize)]
struct ReportPayload {
    body: String,
    evidence: Option<Evidence>,
}

pub(super) fn read_payload(payload: Option<String>) -> Result<(Option<String>, Option<Evidence>)> {
    let Some(payload) = payload else {
        return Ok((None, None));
    };
    let payload: ReportPayload = serde_json::from_str(&payload).map_err(json_error)?;
    Ok((Some(payload.body), payload.evidence))
}

fn json_error(error: serde_json::Error) -> Error {
    Error::Other(format!("Invalid stored swarm report: {error}"))
}

pub fn submit_exposed(
    tx: &mut Tx<'_>,
    task_id: i64,
    agent_id: i64,
    secret: &[u8],
    submission: &ReportSubmission,
) -> Result<Exposed<ReportAccepted>> {
    let accepted = submit(tx, task_id, agent_id, secret, submission)?;
    let item_id = tx.conn().query_row(
        "SELECT item_id FROM swarm_reports WHERE id=? AND task_id=?",
        params![accepted.report_id, task_id],
        |row| row.get(0),
    )?;
    let epoch = active_epoch(tx, agent_id)?;
    ExposureLog::admit_act(tx, agent_id, epoch, item_id, accepted)
}

pub fn submit(
    tx: &mut Tx<'_>,
    task_id: i64,
    agent_id: i64,
    secret: &[u8],
    submission: &ReportSubmission,
) -> Result<ReportAccepted> {
    if submission.idempotency_key.trim().is_empty() || submission.idempotency_key.len() > 64 {
        return Err(SwarmError::Invalid("An idempotency key of 1 to 64 bytes is required").into());
    }
    let payload = ReportPayload {
        body: submission.body.clone(),
        evidence: submission.evidence.clone(),
    };
    let digest = serde_json::to_vec(&(task_id, &submission.fence, submission.kind, &payload))
        .map_err(json_error)?;
    let receipt = ReportReceipt {
        agent_id,
        key: &submission.idempotency_key,
        digest: Sha256::digest(digest).into(),
    };
    if let Some(report_id) = receipt.replay(tx)? {
        boards::authorize_worker(
            tx.conn(),
            tasks::board_for_task(tx.conn(), task_id)?,
            agent_id,
        )?;
        return Ok(ReportAccepted { report_id });
    }
    let live = leases::verify(tx, task_id, agent_id, &submission.fence, secret)?;
    if payload.body.trim().is_empty() || payload.body.len() > 65_536 {
        return Err(
            SwarmError::Invalid("The report body is required and limited to 64 KiB").into(),
        );
    }
    Evidence::validate(submission.kind, payload.evidence.as_ref())?;
    let conn = tx.conn();
    let task = tasks::state(conn, task_id)?;
    let phase = task
        .phase
        .transition(Transition::Report(submission.kind, task.stakes))?;
    let through_seq = conn.query_row(
        "SELECT last_seq FROM swarm_agent_epochs WHERE agent_id=? AND epoch=?",
        params![agent_id, live.epoch],
        |row| row.get(0),
    )?;
    let body = serde_json::to_string(&payload).map_err(json_error)?;
    let item_id = items::admit(
        tx,
        &NewItem {
            room_id: task.board_id,
            thread_id: Some(task_id),
            task: Some((task_id, live.attempt)),
            kind: "report",
            origin: ItemOrigin::Managed {
                agent_id,
                epoch: live.epoch,
                through_seq,
            },
            source: ItemSource::Act,
            source_id: &format!("swarm-report:{task_id}:{}", live.generation),
            body: &body,
        },
    )?;
    // Evidence text shares the report payload's redaction. The immutable report records
    // presence so the SQLite constraint still rejects evidence-free Partial/Infeasible.
    let evidence = payload.evidence.as_ref().map(|_| "{}");
    let report_id = conn.query_row(
        "INSERT INTO swarm_reports(task_id,attempt,item_id,generation,kind,evidence,submitted_ms)
         VALUES (?,?,?,?,?,?,?) RETURNING id",
        params![
            task_id,
            live.attempt,
            item_id,
            live.generation,
            submission.kind.as_str(),
            evidence,
            now_ms(tx.now())
        ],
        |r| r.get(0),
    )?;
    leases::end_task(tx, task_id, "reported")?;
    let approval_id = if phase == Phase::Review {
        Some(approvals::request(
            tx,
            task_id,
            task.board_id,
            agent_id,
            report_id,
        )?)
    } else {
        None
    };
    let current_report = (phase != Phase::Open).then_some(report_id);
    let hold = (submission.kind == ReportKind::Blocked).then_some("agent_reported_blocker");
    conn.execute(
        "UPDATE swarm_tasks SET phase=?2,current_report_id=?3,active_approval_id=?4,
         hold_reason=?5,revision=revision+1 WHERE thread_id=?1",
        params![task_id, phase.as_str(), current_report, approval_id, hold],
    )?;
    tasks::record(
        tx,
        task_id,
        live.attempt,
        "report",
        Actor::Agent(agent_id),
        Some(task.phase),
        Some(phase),
    )?;
    budgets::record_output(tx, task_id, live.attempt)?;
    conn.execute(
        "UPDATE swarm_output_counters SET held_ms=NULL WHERE task_id=? AND attempt=? AND held_ms IS NOT NULL",
        params![task_id, live.attempt],
    )?;
    tasks::project(tx, task_id)?;
    if phase == Phase::Closed && submission.kind == ReportKind::Done {
        dependencies::reproject_dependants(tx, task.board_id, task_id)?;
    }
    receipt.store(
        tx,
        AcceptedRecord {
            board_id: task.board_id,
            task_id,
            report_id,
            item_id,
            generation: live.generation,
        },
    )?;
    Ok(ReportAccepted { report_id })
}
