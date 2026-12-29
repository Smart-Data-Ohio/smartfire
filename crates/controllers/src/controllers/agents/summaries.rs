//! Agent REST and MCP endpoints for shared summaries and spin-off threads:
//! - `GET /agents/summary_requests/:id` (MCP: `get_summary_request`)
//! - `POST /agents/summary_requests/:id/result` (MCP: `submit_summary_result`)
//! - `POST /rooms/:room_id/agents/spin_offs` (MCP: `create_spin_off`)

use std::collections::HashMap;

use campfire_db::models::agent_access;
use campfire_db::models::agent_posting::{self, PostingCheck};
use campfire_db::models::spin_off::{CreateSpinOffInput, CreateSpinOffOutcome, ThreadSpinOff};
use campfire_db::models::summary::{
    SubmitResultOutcome, SummaryRequest, SummaryScope, SummarySourceMessage, SummaryStatus,
    effective_status, live_sources_for_request,
};
use campfire_db::{Agent, ChannelThread, User};
use campfire_kit::{Ctx, Result};
use serde_json::{Value, json};

use super::{field, id, render_result};
use crate::app::AppCtx;
use crate::concerns::{CurrentAgent, agent_api};
use crate::controllers::presenters::page::db_error;
use campfire_db::models::agent_service::ServiceResult;

async fn before_read(c: &mut Ctx, action: &str) -> Result<CurrentAgent> {
    let identity = agent_api::require_token(c, false).await?;
    agent_api::throttle(c, 120, "agents/summaries", action)?;
    agent_api::no_store(c);
    Ok(identity)
}

async fn before_write(c: &mut Ctx, action: &str) -> Result<CurrentAgent> {
    let identity = agent_api::require_token(c, true).await?;
    agent_api::throttle(c, 60, "agents/summaries", action)?;
    agent_api::no_store(c);
    Ok(identity)
}

/// `GET /agents/summary_requests/:id`
pub async fn show(c: &mut Ctx) -> Result {
    let identity = before_read(c, "get").await?;
    let request_id = id(c, "id");
    let result = show_operation(c, identity.agent_id, request_id).await?;
    render_result(c, result)
}

/// `POST /agents/summary_requests/:id/result`
pub async fn result(c: &mut Ctx) -> Result {
    let identity = before_write(c, "result").await?;
    let request_id = id(c, "id");
    let body = field(c, "body");
    let model = field(c, "model");
    let error = field(c, "error");
    let result = result_operation(c, identity.agent_id, request_id, body, model, error).await?;
    render_result(c, result)
}

/// `POST /rooms/:room_id/agents/spin_offs`
pub async fn create_spin_off(c: &mut Ctx) -> Result {
    let identity = before_write(c, "spin_off").await?;
    let room_id = id(c, "room_id");
    let source_message_id = field(c, "source_message_id");
    let title = field(c, "title");
    let body = field(c, "body");
    let client_message_id = field(c, "client_message_id");
    let result = create_spin_off_operation(
        c,
        identity.agent_id,
        room_id,
        source_message_id,
        title,
        body,
        client_message_id,
    )
    .await?;
    render_result(c, result)
}

fn request_summary_json(req: &SummaryRequest) -> Value {
    json!({
        "id": req.id,
        "status": req.status.as_str(),
        "scope": req.scope.as_str(),
        "scope_key": req.scope_key,
        "room_id": req.room_id,
        "thread_id": req.thread_id,
        "source_ids": req.source_ids,
        "body": req.body,
        "model_label": req.model_label,
        "error_message": req.error_message,
        "expires_at": req.expires_at.to_wire(),
        "completed_at": req.completed_at.map(campfire_db::Timestamp::to_wire),
    })
}

fn source_json(message: &SummarySourceMessage, authors: &HashMap<i64, String>) -> Value {
    json!({
        "id": message.id,
        "author": authors.get(&message.creator_id).map_or("Unknown", String::as_str),
        "body": message.body,
        "created_at": message.created_at.to_wire(),
    })
}

pub(super) async fn show_operation(
    c: &Ctx,
    agent_id: i64,
    request_id: i64,
) -> Result<ServiceResult> {
    let rich_text = c.app().db.env().rich_text.clone();
    let now = campfire_db::Timestamp::from_jiff(c.now());
    c.app()
        .db
        .read_snapshot(move |conn| {
            let Some((req, _agent, _thread)) =
                SummaryRequest::authorized_for_agent(conn, request_id, agent_id)?
            else {
                return Ok(ServiceResult::fail("Summary request not found", 404));
            };
            let status = effective_status(conn, &req, now)?;
            if matches!(
                status,
                SummaryStatus::Cancelled | SummaryStatus::Expired | SummaryStatus::Invalidated
            ) {
                return Ok(ServiceResult::fail(
                    format!("Summary request is {}", status.as_str()),
                    409,
                ));
            }
            let sources = live_sources_for_request(conn, rich_text.as_ref(), &req)?;
            let expects_title_and_brief = if req.scope == SummaryScope::SpinOffDraft {
                ThreadSpinOff::find_by_draft_request(conn, req.id)?
                    .is_some_and(|s| s.post_draft_brief)
            } else {
                false
            };
            let (root, rows) = sources.map_or((None, Vec::new()), |s| (s.root, s.sources));
            let author_ids: Vec<i64> = root.iter().chain(&rows).map(|m| m.creator_id).collect();
            let authors: HashMap<i64, String> = User::where_ids(conn, &author_ids)?
                .into_iter()
                .map(|user| (user.id, user.display_name().to_owned()))
                .collect();
            let root_message = root.map(|m| source_json(&m, &authors));
            let source_rows: Vec<Value> = rows.iter().map(|m| source_json(m, &authors)).collect();
            Ok(ServiceResult::ok(
                json!({
                    "id": req.id,
                    "status": status.as_str(),
                    "scope": req.scope.as_str(),
                    "scope_key": req.scope_key,
                    "room_id": req.room_id,
                    "thread_id": req.thread_id,
                    "source_ids": req.source_ids,
                    "root_message": root_message,
                    "sources": source_rows,
                    "instructions": req.instructions,
                    "expires_at": req.expires_at.to_wire(),
                    "expects_title_and_brief": expects_title_and_brief,
                }),
                200,
            ))
        })
        .await
        .map_err(db_error)
}

fn optional_string(
    value: Option<Value>,
    name: &str,
) -> std::result::Result<Option<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        _ => Err(format!("{name} must be a string")),
    }
}

pub(super) async fn result_operation(
    c: &Ctx,
    agent_id: i64,
    request_id: i64,
    body: Option<Value>,
    model: Option<Value>,
    error: Option<Value>,
) -> Result<ServiceResult> {
    let body = match optional_string(body, "body") {
        Ok(val) => val,
        Err(msg) => return Ok(ServiceResult::fail(msg, 422)),
    };
    let model = match optional_string(model, "model") {
        Ok(val) => val,
        Err(msg) => return Ok(ServiceResult::fail(msg, 422)),
    };
    let error = match optional_string(error, "error") {
        Ok(val) => val,
        Err(msg) => return Ok(ServiceResult::fail(msg, 422)),
    };
    let outcome = c
        .app()
        .db
        .write(move |tx| {
            SummaryRequest::submit_result(
                tx,
                request_id,
                agent_id,
                body.as_deref(),
                model.as_deref(),
                error.as_deref(),
            )
        })
        .await
        .map_err(db_error)?;
    match outcome {
        SubmitResultOutcome::Completed(req) | SubmitResultOutcome::Replayed(req) => {
            Ok(ServiceResult::ok(request_summary_json(&req), 200))
        }
        SubmitResultOutcome::Expired => Ok(ServiceResult::fail("Summary request has expired", 409)),
        SubmitResultOutcome::Invalidated => Ok(ServiceResult::fail(
            "Source messages changed before summary completed",
            409,
        )),
        SubmitResultOutcome::Conflict(msg) => Ok(ServiceResult::fail(msg, 409)),
        SubmitResultOutcome::NotFound => Ok(ServiceResult::fail("Summary request not found", 404)),
        SubmitResultOutcome::Invalid(msg) => Ok(ServiceResult::fail(msg, 422)),
    }
}

pub(super) async fn create_spin_off_operation(
    c: &Ctx,
    agent_id: i64,
    destination_room_id: i64,
    source_message_id: Option<Value>,
    title: Option<Value>,
    body: Option<Value>,
    client_message_id: Option<Value>,
) -> Result<ServiceResult> {
    let source_message_id = match source_message_id {
        Some(Value::Number(n)) => match n.as_i64() {
            Some(v) if v > 0 => v,
            _ => {
                return Ok(ServiceResult::fail(
                    "source_message_id must be a positive integer",
                    422,
                ));
            }
        },
        _ => {
            return Ok(ServiceResult::fail(
                "source_message_id must be a positive integer",
                422,
            ));
        }
    };
    let title = match optional_string(title, "title") {
        Ok(val) => val,
        Err(msg) => return Ok(ServiceResult::fail(msg, 422)),
    };
    let body = match optional_string(body, "body") {
        Ok(val) => val,
        Err(msg) => return Ok(ServiceResult::fail(msg, 422)),
    };
    let client_message_id = match optional_string(client_message_id, "client_message_id") {
        Ok(val) => val,
        Err(msg) => return Ok(ServiceResult::fail(msg, 422)),
    };
    c.app()
        .db
        .write(move |tx| {
            let Some(agent) = Agent::find(tx.conn(), agent_id)? else {
                return Ok(ServiceResult::fail("Forbidden: agent is inactive", 403));
            };
            if agent.paused() || !agent.active(tx.conn())? {
                return Ok(ServiceResult::fail(
                    "Forbidden: agent is paused or inactive",
                    403,
                ));
            }
            let Some(dest_room) = agent_access::find_room(tx.conn(), &agent, destination_room_id)?
                .filter(|room| room.deleted_at.is_none())
            else {
                return Ok(ServiceResult::fail("Room not found", 404));
            };
            let Some(source_message) =
                campfire_db::Message::find_by_id(tx.conn(), source_message_id)?
            else {
                return Ok(ServiceResult::fail("Source message not found", 404));
            };
            let Some(source_room) =
                agent_access::find_room(tx.conn(), &agent, source_message.room_id)?
            else {
                return Ok(ServiceResult::fail("Source message not found", 404));
            };
            if source_room.deleted_at.is_some()
                || !agent_access::capability_for_agent(
                    tx.conn(),
                    agent.id,
                    "read_messages",
                    Some(source_room.id),
                )?
            {
                return Ok(ServiceResult::fail("Source message not found", 404));
            }
            if let Some(tid) = source_message.thread_id
                && let Some(thread) = ChannelThread::find_by_id(tx.conn(), tid)?
                && !agent_access::thread_readable(tx.conn(), &agent, &thread)?
            {
                return Ok(ServiceResult::fail("Source message not found", 404));
            }
            if !agent_access::capability_for_agent(
                tx.conn(),
                agent.id,
                "post_messages",
                Some(dest_room.id),
            )? {
                return Ok(ServiceResult::fail(
                    "Forbidden: agent lacks post_messages capability",
                    403,
                ));
            }
            match agent_posting::prepare(tx, agent.id, dest_room.id, client_message_id.as_deref()) {
                // `ThreadSpinOff::create` answers a replay with the spin-off it made.
                Ok(PostingCheck::Allowed | PostingCheck::Replay(_)) => {}
                Ok(PostingCheck::Budget(payload)) => return Ok(ServiceResult::budget(payload)),
                Err(campfire_db::Error::PostingRestricted(mode)) => {
                    return Ok(ServiceResult::fail(mode.refusal(), 403));
                }
                Err(error) => return Err(error),
            }
            match ThreadSpinOff::create(
                tx,
                CreateSpinOffInput {
                    source_message_id,
                    destination_room_id,
                    creator_id: agent.user_id,
                    creator_is_bot: true,
                    title,
                    body,
                    client_message_id,
                },
            )? {
                CreateSpinOffOutcome::Created {
                    spin_off,
                    child_message,
                    copied_source,
                    replayed,
                    ..
                } => {
                    let payload = json!({
                        "id": spin_off.id,
                        "source_room_id": spin_off.source_room_id,
                        "source_thread_id": spin_off.source_thread_id,
                        "source_message_id": spin_off.source_message_id,
                        "child_room_id": spin_off.child_room_id,
                        "child_message_id": child_message.id,
                        "title": spin_off.title,
                        "copied_source": copied_source,
                    });
                    Ok(if replayed {
                        ServiceResult::replayed(payload)
                    } else {
                        ServiceResult::ok(payload, 201)
                    })
                }
                CreateSpinOffOutcome::NotFound => Ok(ServiceResult::fail(
                    "Source or destination room not found",
                    404,
                )),
                CreateSpinOffOutcome::Forbidden(msg) => Ok(ServiceResult::fail(msg, 403)),
                CreateSpinOffOutcome::Invalid(msg) => Ok(ServiceResult::fail(msg, 422)),
            }
        })
        .await
        .map_err(db_error)
}
