use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::direct_agent_access::{self as consent, Change};
use campfire_kit::{Ctx, Error, Result, StatusCode};
use campfire_runtime::context::db_error;

use crate::endpoints::body;
use crate::me_agents::member;

endpoint!(index => list);
endpoint!(create => request);
endpoint!(approve => agree);
endpoint!(revoke => withdraw);

fn id(c: &Ctx, key: &str) -> Result<i64> {
    c.param_str(key)
        .and_then(|s| s.parse().ok())
        .filter(|id| *id > 0)
        .ok_or(Error::NotFound)
}

async fn list(c: &mut Ctx) -> Result {
    let viewer = member(c).await?.id;
    let room = id(c, "room_id")?;
    let state = c
        .app()
        .db
        .read_snapshot(move |conn| consent::access(conn, room, viewer))
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &present(state))
}

async fn request(c: &mut Ctx) -> Result {
    let viewer = member(c).await?.id;
    let input: api::RequestDirectAgentAccess = body(c).await?;
    update(c, viewer, Change::Request(input.agent_id)).await
}

async fn agree(c: &mut Ctx) -> Result {
    let viewer = member(c).await?.id;
    update(c, viewer, Change::Approve(id(c, "id")?)).await
}

async fn withdraw(c: &mut Ctx) -> Result {
    let viewer = member(c).await?.id;
    update(c, viewer, Change::Revoke(id(c, "id")?)).await
}

async fn update(c: &mut Ctx, viewer: i64, change: Change) -> Result {
    let room = id(c, "room_id")?;
    let state = c
        .app()
        .db
        .write(move |tx| {
            consent::change(tx, room, viewer, change)?;
            consent::access(tx.conn(), room, viewer)
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &present(state))
}

fn present(state: consent::Access) -> api::DirectAgentAccess {
    api::DirectAgentAccess {
        eligible: state.eligible,
        agents: state
            .agents
            .into_iter()
            .map(|agent| api::DirectAgentChoice {
                id: agent.id,
                name: agent.name,
            })
            .collect(),
        requests: state
            .requests
            .into_iter()
            .map(|request| api::DirectAgentRequest {
                id: request.id,
                agent_id: request.agent_id,
                agent_name: request.agent_name,
                owner_id: request.owner_id,
                owner_name: request.owner_name,
                approved: request.approved,
                approvals_enabled: request.approvals_enabled,
                active: request.active,
                approval_count: request.approval_count,
                participant_count: request.participant_count,
            })
            .collect(),
    }
}
