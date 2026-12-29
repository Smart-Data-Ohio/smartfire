//! `/rooms/:room_id/agents/doc` and `/rooms/:room_id/agents/doc/versions`, plus the matching
//! MCP tools (`read_channel_doc`, `update_channel_doc`, `list_channel_doc_versions`).

use std::collections::{BTreeSet, HashMap};

use campfire_db::models::agent_access;
use campfire_db::models::agent_service::{ServiceResult, invalid};
use campfire_db::models::room_doc::{
    DEFAULT_VERSIONS_LIMIT, MAX_BODY_BYTES, MAX_VERSIONS_LIMIT, UpdateOutcome,
};
use campfire_db::{Agent, Connection, RoomDoc, User};
use campfire_kit::{Ctx, Result};
use serde_json::{Value, json};

use super::{field, id, render_result};
use crate::app::AppCtx;
use crate::concerns::{CurrentAgent, agent_api};
use crate::controllers::presenters::page::db_error;

async fn before_read(c: &mut Ctx, action: &str) -> Result<CurrentAgent> {
    let identity = agent_api::require_token(c, false).await?;
    agent_api::throttle(c, 120, "agents/docs", action)?;
    agent_api::no_store(c);
    Ok(identity)
}

async fn before_write(c: &mut Ctx) -> Result<CurrentAgent> {
    let identity = agent_api::require_token(c, true).await?;
    agent_api::throttle(c, 60, "agents/docs", "update")?;
    agent_api::no_store(c);
    Ok(identity)
}

/// `GET /rooms/:room_id/agents/doc`
pub async fn show(c: &mut Ctx) -> Result {
    let identity = before_read(c, "show").await?;
    let room_id = id(c, "room_id");
    let result = show_operation(c, identity.agent_id, room_id).await?;
    render_result(c, result)
}

/// `PUT /rooms/:room_id/agents/doc`
pub async fn update(c: &mut Ctx) -> Result {
    let identity = before_write(c).await?;
    let room_id = id(c, "room_id");
    let body = field(c, "body");
    let base_version = field(c, "base_version");
    let result = update_operation(c, identity.agent_id, room_id, body, base_version).await?;
    render_result(c, result)
}

/// `GET /rooms/:room_id/agents/doc/versions`
pub async fn versions(c: &mut Ctx) -> Result {
    let identity = before_read(c, "versions").await?;
    let room_id = id(c, "room_id");
    let before_version = field(c, "before_version");
    let limit = field(c, "limit");
    let result =
        versions_operation(c, identity.agent_id, room_id, before_version, limit).await?;
    render_result(c, result)
}

fn author_json(user: &User) -> Value {
    json!({
        "id": user.id,
        "name": user.display_name(),
        "bot": user.is_bot(),
    })
}

fn load_authors(
    conn: &Connection,
    ids: impl IntoIterator<Item = i64>,
) -> campfire_db::Result<HashMap<i64, Value>> {
    let unique: Vec<i64> = ids
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unique.is_empty() {
        return Ok(HashMap::new());
    }
    let users = User::where_ids(conn, &unique)?;
    Ok(users
        .into_iter()
        .map(|user| (user.id, author_json(&user)))
        .collect())
}

fn doc_payload(conn: &Connection, doc: &RoomDoc) -> campfire_db::Result<Value> {
    let updated_by = match doc.updated_by_id {
        Some(uid) => User::find_by_id(conn, uid)?.map(|user| author_json(&user)),
        None => None,
    };
    Ok(json!({
        "room_id": doc.room_id,
        "body": doc.body,
        "version": doc.version,
        "updated_by": updated_by,
        "updated_at": doc.updated_at.map(campfire_db::Timestamp::to_wire),
        "max_bytes": MAX_BODY_BYTES,
    }))
}

fn authorize_agent_room(
    conn: &Connection,
    agent_id: i64,
    room_id: i64,
    capability: &'static str,
) -> campfire_db::Result<std::result::Result<Agent, ServiceResult>> {
    let Some(agent) = Agent::find(conn, agent_id)? else {
        return Ok(Err(ServiceResult::fail("Forbidden: agent is inactive", 403)));
    };
    if agent.paused() || !agent.active(conn)? {
        return Ok(Err(ServiceResult::fail(
            "Forbidden: agent is paused or inactive",
            403,
        )));
    }
    let Some(room) = agent_access::find_room(conn, &agent, room_id)? else {
        return Ok(Err(ServiceResult::fail("Room not found", 404)));
    };
    if room.deleted_at.is_some() {
        return Ok(Err(ServiceResult::fail("Room not found", 404)));
    }
    if !agent_access::capability_for_agent(conn, agent.id, capability, Some(room.id))? {
        return Ok(Err(ServiceResult::fail(
            format!("Forbidden: agent lacks {capability} capability"),
            403,
        )));
    }
    Ok(Ok(agent))
}

fn parse_non_negative_i64(value: Option<&Value>) -> std::result::Result<i64, &'static str> {
    match value {
        Some(Value::Number(n)) => n
            .as_i64()
            .filter(|&v| v >= 0)
            .ok_or("base_version must be a non-negative integer"),
        _ => Err("base_version must be a non-negative integer"),
    }
}

fn parse_optional_positive_i64(
    value: Option<&Value>,
    field_name: &str,
) -> std::result::Result<Option<i64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(v) if v > 0 => Ok(Some(v)),
            _ => Err(format!("{field_name} must be a positive integer")),
        },
        Some(Value::String(s)) => match s.trim().parse::<i64>() {
            Ok(v) if v > 0 => Ok(Some(v)),
            _ => Err(format!("{field_name} must be a positive integer")),
        },
        _ => Err(format!("{field_name} must be a positive integer")),
    }
}

pub(super) async fn show_operation(
    c: &Ctx,
    agent_id: i64,
    room_id: i64,
) -> Result<ServiceResult> {
    c.app()
        .db
        .read(move |conn| {
            if let Err(refusal) =
                authorize_agent_room(conn, agent_id, room_id, "read_messages")?
            {
                return Ok(refusal);
            }
            let doc = RoomDoc::find(conn, room_id)?;
            Ok(ServiceResult::ok(doc_payload(conn, &doc)?, 200))
        })
        .await
        .map_err(db_error)
}

pub(super) async fn update_operation(
    c: &Ctx,
    agent_id: i64,
    room_id: i64,
    body: Option<Value>,
    base_version: Option<Value>,
) -> Result<ServiceResult> {
    let body = match body {
        Some(Value::String(text)) => text,
        _ => return Ok(ServiceResult::fail("body must be a string", 422)),
    };
    let base_version = match parse_non_negative_i64(base_version.as_ref()) {
        Ok(version) => version,
        Err(message) => return Ok(ServiceResult::fail(message, 422)),
    };
    c.app()
        .db
        .write(move |tx| {
            let agent =
                match authorize_agent_room(tx.conn(), agent_id, room_id, "post_messages")? {
                    Ok(agent) => agent,
                    Err(refusal) => return Ok(refusal),
                };
            match RoomDoc::update(tx, room_id, Some(agent.user_id), &body, base_version)? {
                UpdateOutcome::Saved { doc, .. } => {
                    Ok(ServiceResult::ok(doc_payload(tx.conn(), &doc)?, 200))
                }
                UpdateOutcome::Conflict { current } => {
                    let message = format!(
                        "base_version {base_version} does not match current version {}",
                        current.version
                    );
                    let doc = doc_payload(tx.conn(), &current)?;
                    Ok(ServiceResult {
                        payload: Some(json!({
                            "error": "doc_conflict",
                            "message": message,
                            "doc": doc,
                        })),
                        error: Some("doc_conflict".into()),
                        status: 409,
                        replayed: false,
                    })
                }
                UpdateOutcome::Invalid(errors) => Ok(invalid(errors)),
            }
        })
        .await
        .map_err(db_error)
}

pub(super) async fn versions_operation(
    c: &Ctx,
    agent_id: i64,
    room_id: i64,
    before_version: Option<Value>,
    limit: Option<Value>,
) -> Result<ServiceResult> {
    let before_version = match parse_optional_positive_i64(before_version.as_ref(), "before_version")
    {
        Ok(version) => version,
        Err(message) => return Ok(ServiceResult::fail(message, 422)),
    };
    let limit = match parse_optional_positive_i64(limit.as_ref(), "limit") {
        Ok(Some(raw)) => (raw as usize).clamp(1, MAX_VERSIONS_LIMIT),
        Ok(None) => DEFAULT_VERSIONS_LIMIT,
        Err(message) => return Ok(ServiceResult::fail(message, 422)),
    };
    c.app()
        .db
        .read(move |conn| {
            if let Err(refusal) =
                authorize_agent_room(conn, agent_id, room_id, "read_messages")?
            {
                return Ok(refusal);
            }
            let page = RoomDoc::versions(conn, room_id, before_version, limit)?;
            let authors = load_authors(
                conn,
                page.versions.iter().filter_map(|version| version.author_id),
            )?;
            let versions: Vec<Value> = page
                .versions
                .into_iter()
                .map(|row| {
                    let author = row.author_id.and_then(|uid| authors.get(&uid).cloned());
                    json!({
                        "version": row.version,
                        "body": row.body,
                        "author": author,
                        "created_at": row.created_at.to_wire(),
                    })
                })
                .collect();
            Ok(ServiceResult::ok(
                json!({
                    "room_id": room_id,
                    "versions": versions,
                    "has_more": page.has_more,
                    "next_before_version": page.next_before_version,
                }),
                200,
            ))
        })
        .await
        .map_err(db_error)
}
