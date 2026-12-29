//! Agents::Approvals. Transport adapters parse request fields into this typed input;
//! authorization, replay, budgets, settlement and payloads live here for REST and MCP.
use super::agent_access::{capability_for_agent, has_capability_anywhere};
use super::agent_approval::STATUSES;
use super::agent_posting::{Cap, check_budget};
use super::agent_service::ServiceResult;
use crate::sql::exists;
use crate::{AgentApproval, Connection, NewApproval, Result, Timestamp, Tx};
use rusqlite::{ToSql, params};
use serde_json::Value;

#[derive(Debug, Default, Clone)]
pub struct ApprovalRequest {
    pub room_id: Option<i64>,
    pub action: String,
    pub summary: String,
    pub payload: Option<String>,
    pub external_id: Option<String>,
    pub expires_at: Option<Timestamp>,
}
fn forbidden() -> ServiceResult {
    ServiceResult::fail("Forbidden: agent lacks external_action capability", 403)
}
fn missing() -> ServiceResult {
    ServiceResult::fail("Approval not found", 404)
}
fn resolved_room(conn: &Connection, room_id: Option<i64>) -> Result<Option<i64>> {
    Ok(match room_id {
        Some(id) if exists(conn, "SELECT 1 FROM rooms WHERE id=?", [id])? => Some(id),
        _ => None,
    })
}
/// The agent's newest requests it may still see, at most 100 of them. A page can hold
/// requests past their deadline that are still stored as pending: they read as expired, and their
/// ids go to `overdue` for [`AgentApproval::settle_overdue`].
pub fn list(
    conn: &Connection,
    now: Timestamp,
    agent_id: i64,
    status: Option<&str>,
    overdue: &mut Vec<i64>,
) -> Result<ServiceResult> {
    if !has_capability_anywhere(conn, agent_id, "external_action")? {
        return Ok(forbidden());
    }
    // Each form reads one index newest first, so it can stop at the last visible row it needs.
    let status = status.filter(|s| STATUSES.contains(s));
    let (sql, values): (&str, &[&dyn ToSql]) = match &status {
        None => (
            "SELECT * FROM agent_approvals WHERE agent_id=? ORDER BY id DESC",
            &[&agent_id],
        ),
        Some("pending") => (
            "SELECT * FROM agent_approvals WHERE agent_id=? AND status='pending' AND expires_at>? ORDER BY id DESC",
            &[&agent_id, &now],
        ),
        Some("expired") => (
            "SELECT * FROM agent_approvals WHERE agent_id=?1 AND status='expired'
             UNION ALL
             SELECT * FROM agent_approvals WHERE agent_id=?1 AND status='pending' AND expires_at<=?2
             ORDER BY id DESC",
            &[&agent_id, &now],
        ),
        Some(status) => (
            "SELECT * FROM agent_approvals WHERE agent_id=? AND status=? ORDER BY id DESC",
            &[&agent_id, status],
        ),
    };
    let mut stmt = conn.prepare_cached(sql)?;
    let mut payloads = Vec::new();
    for approval in stmt.query_map(values, AgentApproval::from_row)?.take(100) {
        payloads.push(approval_payload(conn, now, &approval?, overdue)?);
    }
    Ok(ServiceResult::ok(payloads.into(), 200))
}

/// One of the agent's requests. `overdue` is as for [`list`].
pub fn show(
    conn: &Connection,
    now: Timestamp,
    agent_id: i64,
    id: i64,
    overdue: &mut Vec<i64>,
) -> Result<ServiceResult> {
    let Some(approval) = AgentApproval::find(conn, id)?.filter(|a| a.agent_id == agent_id) else {
        return Ok(missing());
    };
    let room_id = resolved_room(conn, approval.room_id)?;
    if !capability_for_agent(conn, agent_id, "external_action", room_id)? {
        return Ok(forbidden());
    }
    Ok(ServiceResult::ok(
        approval_payload(conn, now, &approval, overdue)?,
        200,
    ))
}

fn approval_payload(
    conn: &Connection,
    now: Timestamp,
    approval: &AgentApproval,
    overdue: &mut Vec<i64>,
) -> Result<Value> {
    if approval.effective_status(now) != approval.status {
        overdue.push(approval.id);
    }
    approval.payload(conn, now)
}

pub fn create(
    tx: &mut Tx<'_>,
    agent_id: i64,
    request: ApprovalRequest,
    credential_id: Option<i64>,
) -> Result<ServiceResult> {
    create_with_input_error(tx, agent_id, request, credential_id, None)
}

/// Transport seam: resolve raw expiry errors after authorization, replay and budget.
pub fn create_with_input_error(
    tx: &mut Tx<'_>,
    agent_id: i64,
    request: ApprovalRequest,
    credential_id: Option<i64>,
    input_error: Option<String>,
) -> Result<ServiceResult> {
    if let Some(room) = request.room_id
        && !exists(
            tx.conn(),
            "SELECT 1 FROM rooms r JOIN memberships m ON m.room_id=r.id JOIN agents a ON a.user_id=m.user_id WHERE r.id=? AND a.id=? AND r.deleted_at IS NULL",
            params![room, agent_id],
        )?
    {
        return Ok(ServiceResult::fail("Room not found", 404));
    };
    if !capability_for_agent(tx.conn(), agent_id, "external_action", request.room_id)? {
        return Ok(forbidden());
    };
    if let Some(external) = &request.external_id
        && !campfire_richtext::ruby::is_blank(external)
        && let Some(mut existing) =
            AgentApproval::find_by_external_id(tx.conn(), agent_id, external)?
    {
        existing.expire_if_due(tx)?;
        return Ok(ServiceResult::ok(existing.created_payload(tx.now()), 200));
    }
    if request.action.starts_with("github.") {
        return Ok(ServiceResult::fail(
            "github.* actions are requested through /rooms/:room_id/agents/github/pull_request_actions",
            422,
        ));
    };
    if request.action.starts_with("fizzy.") {
        return Ok(ServiceResult::fail(
            "fizzy.* actions are requested through /agents/fizzy/card_actions",
            422,
        ));
    };
    if let Some(denial) = check_budget(tx, agent_id, Cap::ExternalActions)? {
        return Ok(ServiceResult::budget(denial));
    };
    if let Some(error) = input_error {
        return Ok(ServiceResult::fail(error, 422));
    }
    let attributes = NewApproval {
        agent_id,
        room_id: request.room_id,
        agent_credential_id: credential_id,
        action: request.action,
        summary: request.summary,
        payload: request.payload,
        external_id: request.external_id,
        expires_at: request.expires_at,
        ..Default::default()
    };
    let errors = AgentApproval::validate(tx.conn(), &attributes, tx.now(), None)?;
    if !errors.is_empty() {
        return Ok(ServiceResult::fail(
            crate::slash_commands::sentence(errors.full_messages()),
            422,
        ));
    };
    let approval = AgentApproval::create(tx, attributes)?;
    Ok(ServiceResult::ok(approval.created_payload(tx.now()), 201))
}
pub fn cancel(tx: &mut Tx<'_>, agent_id: i64, id: i64) -> Result<ServiceResult> {
    let Some(mut approval) = AgentApproval::find(tx.conn(), id)?.filter(|a| a.agent_id == agent_id)
    else {
        return Ok(missing());
    };
    if !capability_for_agent(
        tx.conn(),
        agent_id,
        "external_action",
        resolved_room(tx.conn(), approval.room_id)?,
    )? {
        return Ok(forbidden());
    };
    let errors = approval.cancel_by_agent(tx)?;
    if !errors.is_empty() {
        return Ok(ServiceResult::fail(
            crate::slash_commands::sentence(errors.full_messages()),
            422,
        ));
    };
    Ok(ServiceResult::ok(
        approval.payload(tx.conn(), tx.now())?,
        200,
    ))
}
