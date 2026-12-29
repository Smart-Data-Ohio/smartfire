use crate::{
    admin::body,
    error::{fail, validation},
    me_agents::{member, saved_error},
};
use axum::{
    Router,
    routing::{delete, get},
};
use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::{Account, Connection, User};
use campfire_kit::{Ctx, Error, Kit, Result, StatusCode, action, unparsed_action};
use rusqlite::params;
use serde::Deserialize;

pub fn routes() -> Router<Kit> {
    Router::new()
        .route(
            "/api/v1/me/agent_ping_trust",
            get(action(show))
                .patch(unparsed_action(update))
                .post(unparsed_action(add))
                .delete(unparsed_action(remove)),
        )
        .route(
            "/api/v1/me/agent_ping_trust/{user_id}",
            delete(action(remove)),
        )
}

endpoint!(show => settings);
endpoint!(update => change_mode);
endpoint!(add => trust);
endpoint!(remove => untrust);

#[derive(Deserialize)]
struct ChangeMode {
    mode: api::PingTrustMode,
}

#[derive(Deserialize)]
struct Person {
    #[serde(rename = "userId", alias = "user_id", alias = "trustedUserId")]
    user_id: i64,
}

fn load(conn: &Connection, owner: i64) -> campfire_db::Result<api::AgentPingTrust> {
    let mode: String = conn.query_row(
        "SELECT agent_ping_trust_mode FROM users WHERE id=?",
        [owner],
        |r| r.get(0),
    )?;
    let workspace_default = Account::first(conn)?
        .ok_or(campfire_db::Error::RecordNotFound("Account"))?
        .settings()
        .agent_ping_trust_default();
    let mut query = conn.prepare("SELECT u.id, COALESCE(u.nickname,u.name), t.owner_id IS NOT NULL
        FROM users u LEFT JOIN user_agent_ping_trust t ON t.trusted_user_id=u.id AND t.owner_id=?1
        WHERE u.status=0 AND u.role IN (0,1) AND u.id<>?1 ORDER BY LOWER(COALESCE(u.nickname,u.name)),u.id")?;
    let people = query
        .query_map([owner], |r| {
            Ok(api::PingTrustPerson {
                id: r.get(0)?,
                name: r.get(1)?,
                trusted: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(api::AgentPingTrust {
        mode: match mode.as_str() {
            "everyone" => api::PingTrustMode::Everyone,
            "trusted" => api::PingTrustMode::Trusted,
            _ => api::PingTrustMode::Inherit,
        },
        workspace_default: if workspace_default == "trusted" {
            api::PingTrustDefault::Trusted
        } else {
            api::PingTrustDefault::Everyone
        },
        people,
    })
}

async fn settings(c: &mut Ctx) -> Result {
    let owner = member(c).await?.id;
    let result = c
        .app()
        .db
        .read(move |conn| load(conn, owner))
        .await
        .map_err(saved_error)?;
    c.json(StatusCode::OK, &result)
}

async fn change_mode(c: &mut Ctx) -> Result {
    let owner = member(c).await?.id;
    let mode = match body::<ChangeMode>(c).await?.mode {
        api::PingTrustMode::Inherit => "inherit",
        api::PingTrustMode::Everyone => "everyone",
        api::PingTrustMode::Trusted => "trusted",
    };
    let result = c
        .app()
        .db
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE users SET agent_ping_trust_mode=? WHERE id=?",
                params![mode, owner],
            )?;
            load(tx.conn(), owner)
        })
        .await
        .map_err(saved_error)?;
    c.json(StatusCode::OK, &result)
}

async fn trust(c: &mut Ctx) -> Result {
    let owner = member(c).await?.id;
    let person = body::<Person>(c).await?.user_id;
    if owner == person {
        return Err(fail(c, validation("userId", "must be another person")));
    }
    let result = c
        .app()
        .db
        .write(move |tx| {
            User::find_by_id(tx.conn(), person)?
                .filter(|u| u.is_active() && !u.is_bot())
                .ok_or(campfire_db::Error::RecordNotFound("User"))?;
            tx.conn().execute(
                "INSERT INTO user_agent_ping_trust(owner_id,trusted_user_id,created_at)
            VALUES (?,?,?) ON CONFLICT DO NOTHING",
                params![owner, person, tx.now()],
            )?;
            load(tx.conn(), owner)
        })
        .await
        .map_err(saved_error)?;
    c.json(StatusCode::OK, &result)
}

async fn untrust(c: &mut Ctx) -> Result {
    let owner = member(c).await?.id;
    let person = match c.param_str("user_id") {
        Some(id) => id.parse().map_err(|_| Error::NotFound)?,
        None => body::<Person>(c).await?.user_id,
    };
    let result = c
        .app()
        .db
        .write(move |tx| {
            tx.conn().execute(
                "DELETE FROM user_agent_ping_trust WHERE owner_id=? AND trusted_user_id=?",
                params![owner, person],
            )?;
            load(tx.conn(), owner)
        })
        .await
        .map_err(saved_error)?;
    c.json(StatusCode::OK, &result)
}
