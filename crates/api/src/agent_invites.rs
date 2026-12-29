use crate::admin::{audit_context, body, require_sudo};
use crate::error::{fail, validation};
use crate::me_agents::{audit, connection_for, enabled, member, saved_error, wake_policy};
use axum::{
    Router,
    routing::{delete, get, post},
};
use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_controllers::controllers::agents::runtime;
use campfire_db::{
    AgentCredential, NewUser, Timestamp, Tx, User, WakePolicy,
    agent_invite::{Defaults, Invite},
    audit_log::{AuditLog, Context, NewAuditLog, Target},
    personal_agents::Access,
};
use campfire_kit::{Ctx, Error, Kit, RateLimit, Result, StatusCode, action, unparsed_action};
use campfire_runtime::concerns;
use jiff::SignedDuration;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn routes() -> Router<Kit> {
    Router::new()
        .route(
            "/api/v1/me/agent_invites",
            get(action(index)).post(unparsed_action(create)),
        )
        .route("/api/v1/me/agent_invites/{id}", delete(action(revoke)))
        .route("/agents/join/{code}", get(action(status)))
        .route("/agents/join", post(unparsed_action(join)))
}

endpoint!(index => list_invites);
endpoint!(create => create_invite);
endpoint!(revoke => revoke_invite);
endpoint!(status => invite_status);
endpoint!(join => redeem);

fn present(invite: Invite) -> api::AgentInvite {
    let d = invite.defaults;
    api::AgentInvite {
        id: invite.id,
        label: d.label,
        wake_policy: match d.wake_policy {
            WakePolicy::Owner => api::WakePolicy::Owner,
            WakePolicy::Anyone => api::WakePolicy::Anyone,
        },
        listen_to_everyone: d.listen_to_everyone,
        room_ids: d.room_ids,
        capabilities: d.capabilities,
        max_uses: d.max_uses,
        uses_count: invite.uses_count,
        expires_at: d.expires_at.map(Timestamp::to_wire),
        revoked_at: invite.revoked_at.map(Timestamp::to_wire),
        created_at: invite.created_at.to_wire(),
    }
}

/// The invite as the audit log records it, never with its code or digest.
fn audit_invite(
    tx: &Tx<'_>,
    invite: &Invite,
    action: &str,
    context: &Context,
) -> campfire_db::Result<()> {
    let d = &invite.defaults;
    AuditLog::record(
        tx,
        NewAuditLog {
            action: action.into(),
            target: Some(Target {
                record_type: "AgentInvite".into(),
                id: invite.id,
                label: d.label.clone(),
            }),
            changes: Some(json!({
                "id": invite.id,
                "label": d.label,
                "max_uses": d.max_uses,
                "room_ids": d.room_ids,
                "capabilities": d.capabilities,
                "wake_policy": d.wake_policy,
                "listen_to_everyone": d.listen_to_everyone
            })),
            ..Default::default()
        },
        context,
    )?;
    Ok(())
}

async fn list_invites(c: &mut Ctx) -> Result {
    let owner = member(c).await?.id;
    let invites = c
        .app()
        .db
        .read(move |conn| {
            enabled(conn)?;
            Ok(Invite::for_owner(conn, owner)?
                .into_iter()
                .map(present)
                .collect())
        })
        .await
        .map_err(saved_error)?;
    c.json(StatusCode::OK, &api::AgentInviteList { invites })
}

async fn create_invite(c: &mut Ctx) -> Result {
    let owner = member(c).await?.id;
    require_sudo(c).await?;
    let input: api::CreateAgentInvite = body(c).await?;
    let expires_at = input
        .expires_at
        .as_deref()
        .map(str::parse::<jiff::Timestamp>)
        .transpose()
        .map_err(|_| fail(c, validation("expiresAt", "must be a future timestamp")))?
        .map(Timestamp::from_jiff);
    let defaults = Defaults {
        label: input
            .label
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        room_ids: input.room_ids,
        capabilities: input.capabilities,
        wake_policy: input
            .wake_policy
            .map(wake_policy)
            .unwrap_or(WakePolicy::Anyone),
        listen_to_everyone: input.listen_to_everyone,
        max_uses: input.max_uses,
        expires_at,
    };
    let context = audit_context(c)?;
    let (invite, code) = c
        .app()
        .db
        .write(move |tx| {
            enabled(tx.conn())?;
            let (invite, code) = Invite::create(tx, owner, defaults)?;
            audit_invite(tx, &invite, "agent_invite.create", &context)?;
            Ok((invite, code))
        })
        .await
        .map_err(saved_error)?;
    c.json(
        StatusCode::CREATED,
        &api::AgentInviteCreated {
            invite: present(invite),
            code,
        },
    )
}

async fn revoke_invite(c: &mut Ctx) -> Result {
    let owner = member(c).await?.id;
    let id = c
        .param_str("id")
        .and_then(|v| v.parse().ok())
        .ok_or(Error::NotFound)?;
    let context = audit_context(c)?;
    c.app()
        .db
        .write(move |tx| {
            enabled(tx.conn())?;
            if let Some(invite) = Invite::revoke(tx, owner, id)? {
                audit_invite(tx, &invite, "agent_invite.revoke", &context)?;
            }
            Ok(())
        })
        .await
        .map_err(saved_error)?;
    Ok(c.head(StatusCode::NO_CONTENT))
}

fn throttle(c: &mut Ctx) -> Result<()> {
    if c.rate_limited(
        &RateLimit::new("agent_join", 30, SignedDuration::from_mins(1)),
        None,
    )? {
        return Err(fail(
            c,
            api::ApiError::RateLimited {
                message: "Too many attempts".into(),
                retry_after: 60,
            },
        ));
    }
    Ok(())
}

async fn invite_status(c: &mut Ctx) -> Result {
    concerns::reject_banned_ip_always(c).await?;
    throttle(c)?;
    let code = c.param_str("code").ok_or(Error::NotFound)?.to_owned();
    let now = c.app().db.env().now();
    let status = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let invite = Invite::active(conn, &code, now)?;
            if invite.remaining() == Some(0) {
                return Err(campfire_db::Error::RecordNotFound("AgentInvite"));
            }
            let owner = User::find(conn, invite.owner_id)?;
            Ok(json!({
                "active": true,
                "owner_name": owner.display_name(),
                "label": invite.defaults.label,
                "expires_at": invite.defaults.expires_at.map(Timestamp::to_wire),
                "remaining_uses": invite.remaining()
            }))
        })
        .await
        .map_err(saved_error)?;
    c.json(StatusCode::OK, &status)
}

#[derive(Deserialize)]
struct Join {
    code: String,
    name: String,
    display_name: Option<String>,
    /// Absent leaves it as it is; `null` clears it.
    #[serde(default, deserialize_with = "crate::admin::given")]
    runtime: Option<Value>,
}

async fn redeem(c: &mut Ctx) -> Result {
    concerns::reject_banned_ip(c).await?;
    throttle(c)?;
    let input: Join = serde_json::from_slice(&c.read_body(16384).await)
        .map_err(|_| fail(c, validation("body", "must include a code and name")))?;
    let name = input.name.trim().to_owned();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(fail(c, validation("name", "must be printable text")));
    }
    let runtime = input
        .runtime
        .map(runtime::validate)
        .transpose()
        .map_err(|e| fail(c, validation("runtime", e)))?;
    let user = NewUser {
        name,
        nickname: input.display_name,
        ..Default::default()
    };
    let context = audit_context(c)?;
    let (created, result) = c
        .app()
        .db
        .write(move |tx| {
            let invite = Invite::active(tx.conn(), &input.code, tx.now())?;
            let (mut agent, created) = invite.redeem(tx, user)?;
            if let Some(metadata) = runtime {
                agent.runtime_json = metadata;
                agent.save(tx)?;
            }
            if !created {
                revoke_credentials(tx, agent.id, &context)?;
            }
            let (credential, token) = AgentCredential::create_personal_with_secret(
                tx,
                agent.id,
                "Agent join",
                invite.owner_id,
                Some(tx.now().since(SignedDuration::from_hours(90 * 24))),
            )?;
            let mut details = Access::of(tx.conn(), &agent)?.audit_details();
            details["invite_id"] = json!(invite.id);
            details["credential_id"] = json!(credential.id);
            details["created"] = json!(created);
            audit(tx, &agent, "agent.join", details, &context)?;
            let bot = User::find(tx.conn(), agent.user_id)?;
            let profile = json!({
                "id": agent.id,
                "user_id": bot.id,
                "name": bot.name,
                "display_name": bot.display_name(),
                "owner_id": invite.owner_id,
                "kind": "personal",
                "runtime": runtime::read(&agent),
                "wake_policy": agent.wake_policy,
                "listen_to_everyone": agent.listen_to_everyone
            });
            Ok((created, json!({"token": token, "agent": profile})))
        })
        .await
        .map_err(saved_error)?;
    c.json(
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        &result,
    )
}

fn revoke_credentials(tx: &Tx<'_>, agent_id: i64, context: &Context) -> campfire_db::Result<()> {
    for mut credential in AgentCredential::for_agent(tx.conn(), agent_id)? {
        if !credential.active(tx.now()) {
            continue;
        }
        if let Some(connection) = connection_for(tx.conn(), credential.id)? {
            connection.revoke(tx)?;
            campfire_app::oauth::audit(tx, &connection, "oauth.revoke", context)?;
        } else {
            credential.revoke(tx)?;
        }
    }
    Ok(())
}
