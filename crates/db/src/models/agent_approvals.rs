//! Agents::Approvals. Transport adapters parse request fields into this typed input;
//! authorization, replay, budgets, settlement and payloads live here for REST and MCP.
use super::agent_access::{capability_for_agent, has_capability_anywhere};
use super::agent_approval::STATUSES;
use super::agent_posting::{Cap, check_budget};
use super::agent_service::ServiceResult;
use super::swarm::{
    SwarmError, approvals, boards,
    exposures::{Disclosure, Exposed},
    items::ItemSource,
};
use crate::sql::exists;
use crate::{AgentApproval, Connection, NewApproval, Result, Timestamp, Tx};
use rusqlite::{ToSql, params};
use serde_json::Value;
use std::collections::HashMap;

/// The most requests one list answers with.
const LIST_LIMIT: usize = 100;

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
pub type ReadResult = Result<std::result::Result<(Exposed<Value>, u16), ServiceResult>>;

#[derive(Clone, Copy)]
enum ApprovalScope {
    Unmanaged,
    Denied,
    Managed { board: i64, thread: Option<i64> },
}

fn scope(conn: &Connection, approval: &AgentApproval) -> Result<ApprovalScope> {
    let (board, thread, review) = if approval.action.starts_with("swarm.") {
        let Some((board, thread)) = approvals::review_scope(conn, approval.id, approval.agent_id)?
        else {
            return Ok(ApprovalScope::Denied);
        };
        (board, Some(thread), true)
    } else if let Some(board) = approval.room_id {
        (board, None, false)
    } else {
        return Ok(ApprovalScope::Unmanaged);
    };
    let allowed = if review {
        boards::authorize_worker(conn, board, approval.agent_id).map(|_| true)
    } else {
        boards::authorize_if_enabled(conn, board, approval.agent_id)
    };
    match allowed {
        Ok(true) => Ok(ApprovalScope::Managed { board, thread }),
        Ok(false) => Ok(ApprovalScope::Unmanaged),
        Err(crate::Error::Swarm(SwarmError::Forbidden)) => Ok(ApprovalScope::Denied),
        Err(error) => Err(error),
    }
}

/// The agent's newest requests it may still see, at most [`LIST_LIMIT`] of them. A page can hold
/// requests past their deadline that are still stored as pending: they read as expired, and their
/// ids go to `overdue` for [`AgentApproval::settle_overdue`].
pub fn list(
    conn: &Connection,
    now: Timestamp,
    agent_id: i64,
    status: Option<&str>,
    overdue: &mut Vec<i64>,
) -> ReadResult {
    if !has_capability_anywhere(conn, agent_id, "external_action")? {
        return Ok(Err(forbidden()));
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
    let mut payloads = Vec::new();
    let mut disclosures = Vec::new();
    let mut rooms = HashMap::new();
    let mut stmt = conn.prepare_cached(sql)?;
    for approval in stmt.query_map(values, AgentApproval::from_row)? {
        let approval = approval?;
        let Some(scope) = visible_scope(conn, &approval, &mut rooms)? else {
            continue;
        };
        payloads.push(approval_payload(
            conn,
            now,
            &approval,
            scope,
            &mut disclosures,
            overdue,
        )?);
        if payloads.len() == LIST_LIMIT {
            break;
        }
    }
    Ok(Ok((Exposed::new(payloads.into(), disclosures), 200)))
}

/// The scope of a listed request, or `None` when the agent may not see it. Every request in one
/// room gets one answer, except a task review, so `rooms` keeps it.
fn visible_scope(
    conn: &Connection,
    approval: &AgentApproval,
    rooms: &mut HashMap<i64, Option<ApprovalScope>>,
) -> Result<Option<ApprovalScope>> {
    let room = approval
        .room_id
        .filter(|_| !approval.action.starts_with("swarm."));
    if let Some(known) = room.and_then(|room| rooms.get(&room)) {
        return Ok(*known);
    }
    let visible = match scope(conn, approval)? {
        ApprovalScope::Denied => None,
        ApprovalScope::Managed { board, .. }
            if !capability_for_agent(conn, approval.agent_id, "external_action", Some(board))? =>
        {
            None
        }
        scope => Some(scope),
    };
    if let Some(room) = room {
        rooms.insert(room, visible);
    }
    Ok(visible)
}

/// One of the agent's requests. `overdue` is as for [`list`].
pub fn show(
    conn: &Connection,
    now: Timestamp,
    agent_id: i64,
    id: i64,
    overdue: &mut Vec<i64>,
) -> ReadResult {
    let Some(approval) = AgentApproval::find(conn, id)?.filter(|a| a.agent_id == agent_id) else {
        return Ok(Err(missing()));
    };
    let scope = scope(conn, &approval)?;
    if matches!(scope, ApprovalScope::Denied) {
        return Ok(Err(missing()));
    }
    let room_id = match scope {
        ApprovalScope::Managed { board, .. } => Some(board),
        _ => resolved_room(conn, approval.room_id)?,
    };
    if !capability_for_agent(conn, agent_id, "external_action", room_id)? {
        return Ok(Err(forbidden()));
    }
    let mut disclosures = Vec::new();
    let value = approval_payload(conn, now, &approval, scope, &mut disclosures, overdue)?;
    Ok(Ok((Exposed::new(value, disclosures), 200)))
}

fn approval_payload(
    conn: &Connection,
    now: Timestamp,
    approval: &AgentApproval,
    scope: ApprovalScope,
    disclosures: &mut Vec<Disclosure>,
    overdue: &mut Vec<i64>,
) -> Result<Value> {
    if approval.effective_status(now) != approval.status {
        overdue.push(approval.id);
    }
    let value = approval.payload(conn, now)?;
    disclosures.extend(approval_disclosure(approval.id, scope, &value));
    Ok(value)
}

fn approval_disclosure(id: i64, scope: ApprovalScope, value: &Value) -> Option<Disclosure> {
    match scope {
        ApprovalScope::Managed { board, thread } => Some(Disclosure::json(
            board,
            thread,
            ItemSource::Event,
            format!("approval:{id}"),
            value,
        )),
        _ => None,
    }
}

fn exposed_receipt(
    approval: &AgentApproval,
    scope: ApprovalScope,
    now: Timestamp,
) -> Exposed<Value> {
    let value = approval.created_payload(now);
    let disclosures = approval_disclosure(approval.id, scope, &value);
    Exposed::new(value, disclosures.into_iter().collect())
}

pub fn created_receipt(approval: &AgentApproval, now: Timestamp, managed: bool) -> Exposed<Value> {
    let scope = match approval.room_id.filter(|_| managed) {
        Some(board) => ApprovalScope::Managed {
            board,
            thread: None,
        },
        None => ApprovalScope::Unmanaged,
    };
    exposed_receipt(approval, scope, now)
}

pub fn replay(tx: &mut Tx<'_>, mut approval: AgentApproval) -> ReadResult {
    let scope = scope(tx.conn(), &approval)?;
    match scope {
        ApprovalScope::Denied => return Ok(Err(missing())),
        ApprovalScope::Managed { board, .. }
            if !capability_for_agent(
                tx.conn(),
                approval.agent_id,
                "external_action",
                Some(board),
            )? =>
        {
            return Ok(Err(forbidden()));
        }
        _ => {}
    }
    approval.expire_if_due(tx)?;
    Ok(Ok((exposed_receipt(&approval, scope, tx.now()), 200)))
}

pub fn create(
    tx: &mut Tx<'_>,
    agent_id: i64,
    request: ApprovalRequest,
    credential_id: Option<i64>,
) -> ReadResult {
    create_with_input_error(tx, agent_id, request, credential_id, None)
}

/// Transport seam: resolve raw expiry errors after authorization, replay and budget.
pub fn create_with_input_error(
    tx: &mut Tx<'_>,
    agent_id: i64,
    request: ApprovalRequest,
    credential_id: Option<i64>,
    input_error: Option<String>,
) -> ReadResult {
    if request.action.trim().starts_with("swarm.") {
        return Ok(Err(ServiceResult::fail(
            "Swarm approvals are issued by managed task execution",
            422,
        )));
    }
    if let Some(room) = request.room_id
        && !exists(
            tx.conn(),
            "SELECT 1 FROM rooms r JOIN memberships m ON m.room_id=r.id JOIN agents a ON a.user_id=m.user_id WHERE r.id=? AND a.id=? AND r.deleted_at IS NULL",
            params![room, agent_id],
        )?
    {
        return Ok(Err(ServiceResult::fail("Room not found", 404)));
    };
    let managed = match request.room_id {
        Some(room) => boards::authorize_if_enabled(tx.conn(), room, agent_id)?,
        None => false,
    };
    if !capability_for_agent(tx.conn(), agent_id, "external_action", request.room_id)? {
        return Ok(Err(forbidden()));
    };
    if let Some(external) = &request.external_id
        && !campfire_richtext::ruby::is_blank(external)
        && let Some(existing) = AgentApproval::find_by_external_id(tx.conn(), agent_id, external)?
    {
        return replay(tx, existing);
    }
    if request.action.starts_with("github.") {
        return Ok(Err(ServiceResult::fail(
            "github.* actions are requested through /rooms/:room_id/agents/github/pull_request_actions",
            422,
        )));
    };
    if request.action.starts_with("fizzy.") {
        return Ok(Err(ServiceResult::fail(
            "fizzy.* actions are requested through /agents/fizzy/card_actions",
            422,
        )));
    };
    if let Some(denial) = check_budget(tx, agent_id, Cap::ExternalActions)? {
        return Ok(Err(ServiceResult::budget(denial)));
    };
    if let Some(error) = input_error {
        return Ok(Err(ServiceResult::fail(error, 422)));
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
        return Ok(Err(ServiceResult::fail(
            crate::slash_commands::sentence(errors.full_messages()),
            422,
        )));
    };
    let approval = AgentApproval::create(tx, attributes)?;
    Ok(Ok((created_receipt(&approval, tx.now(), managed), 201)))
}
pub fn cancel(tx: &mut Tx<'_>, agent_id: i64, id: i64) -> ReadResult {
    let Some(mut approval) = AgentApproval::find(tx.conn(), id)?.filter(|a| a.agent_id == agent_id)
    else {
        return Ok(Err(missing()));
    };
    let scope = scope(tx.conn(), &approval)?;
    let room_id = match scope {
        ApprovalScope::Denied => return Ok(Err(missing())),
        ApprovalScope::Managed { board, .. } => Some(board),
        ApprovalScope::Unmanaged => resolved_room(tx.conn(), approval.room_id)?,
    };
    if !capability_for_agent(tx.conn(), agent_id, "external_action", room_id)? {
        return Ok(Err(forbidden()));
    }
    if approval.swarm_review() {
        return Ok(Err(ServiceResult::fail(
            "Only a board manager can resolve a task review",
            422,
        )));
    }
    let errors = approval.cancel_by_agent(tx)?;
    if !errors.is_empty() {
        return Ok(Err(ServiceResult::fail(
            crate::slash_commands::sentence(errors.full_messages()),
            422,
        )));
    }
    let value = approval.payload(tx.conn(), tx.now())?;
    let disclosure = approval_disclosure(approval.id, scope, &value);
    Ok(Ok((
        Exposed::new(value, disclosure.into_iter().collect()),
        200,
    )))
}
