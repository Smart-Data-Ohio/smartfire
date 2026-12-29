//! `/agents/tasks`: what an agent puts in people's Tasks. REST and MCP share the operations;
//! `task_item::proposal` decides everything.
use super::{field, id, render_result, text};
use crate::app::AppCtx;
use crate::concerns::{CurrentAgent, agent_api};
use crate::controllers::presenters::page::db_error;
use campfire_db::models::agent_service::ServiceResult;
use campfire_db::models::task_item::proposal;
use campfire_kit::{Ctx, Result};
use serde_json::Value;

/// Room for the longest item with every character escaped.
const BODY_LIMIT: usize = 512 * 1024;

async fn before(c: &mut Ctx, limit: u64, action: &str) -> Result<CurrentAgent> {
    let identity = agent_api::require_token(c, false).await?;
    agent_api::throttle(c, limit, "agents/tasks", action)?;
    agent_api::no_store(c);
    Ok(identity)
}

/// `GET /agents/tasks?state=open|closed`
pub async fn index(c: &mut Ctx) -> Result {
    let identity = before(c, 120, "index").await?;
    let state = text(field(c, "state").as_ref());
    let result = list_operation(c, identity.agent_id, state).await?;
    render_result(c, result)
}

/// `GET /agents/tasks/:id`
pub async fn show(c: &mut Ctx) -> Result {
    let identity = before(c, 120, "show").await?;
    let (agent_id, id) = (identity.agent_id, id(c, "id"));
    let result = c
        .app()
        .db
        .read(move |conn| proposal::show(conn, agent_id, id))
        .await
        .map_err(db_error)?;
    render_result(c, result)
}

/// `PUT /agents/tasks/by-key/:key`
pub async fn put(c: &mut Ctx) -> Result {
    let identity = before(c, 60, "update").await?;
    let key = c.param_str("key").unwrap_or_default().to_owned();
    let body = c.read_body(BODY_LIMIT).await;
    let result = match serde_json::from_slice(&body) {
        Ok(request) => put_operation(c, identity.agent_id, key, request).await?,
        Err(error) => ServiceResult::fail(format!("Invalid JSON: {error}"), 422),
    };
    render_result(c, result)
}

pub(super) async fn put_operation(
    c: &Ctx,
    agent_id: i64,
    key: String,
    request: Value,
) -> Result<ServiceResult> {
    c.app()
        .db
        .write(move |tx| proposal::put(tx, agent_id, &key, request))
        .await
        .map_err(db_error)
}

pub(super) async fn list_operation(
    c: &Ctx,
    agent_id: i64,
    state: Option<String>,
) -> Result<ServiceResult> {
    c.app()
        .db
        .read(move |conn| proposal::list(conn, agent_id, state.as_deref()))
        .await
        .map_err(db_error)
}
