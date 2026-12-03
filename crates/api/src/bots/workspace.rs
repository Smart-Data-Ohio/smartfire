//! Administrator onboarding. Memberships, grants and one-time credentials commit with the bot.
use super::*;
use crate::me_agents::{audit, avatar_input, expiry};
use campfire_db::models::{
    agent_access,
    audit_log::{AuditLog, Context},
};
use campfire_db::{
    Agent, AgentCredential, AgentGrant, AgentKind, NewAgent, NewGrant, NewUser, OpenRoomGrants,
    Room,
};
use campfire_runtime::presenters::attachments::{self, Record};

endpoint!(setup => workspace_setup);
endpoint!(create => create_workspace);

async fn workspace_setup(c: &mut Ctx) -> Result {
    let admin = administrator(c).await?;
    let rooms = c
        .app()
        .db
        .read(move |conn| {
            let mut options: Vec<_> = Room::workspace_agent_choices(conn, admin.id, None)?
                .into_iter()
                .map(|r| api::WorkspaceAgentRoomOption {
                    id: r.id,
                    open: r.open(),
                    private: !r.open(),
                    name: r.name.unwrap_or_default(),
                })
                .collect();
            options.sort_by_cached_key(|r| (r.name.to_lowercase(), r.id));
            Ok(options)
        })
        .await
        .map_err(Error::internal)?;
    let mcp_url = c
        .app()
        .config
        .mail
        .validated_app_url()
        .map(|o| format!("{o}/agents/mcp"));
    c.json(
        StatusCode::OK,
        &api::WorkspaceAgentSetup {
            rooms,
            capabilities: agent_access::CAPABILITIES.map(str::to_owned).to_vec(),
            mcp_url,
        },
    )
}

fn invalid(field: &'static str, message: &str) -> campfire_db::Error {
    let mut errors = campfire_db::Errors::default();
    errors.add(field, message);
    campfire_db::Error::RecordInvalid(errors)
}

fn trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn grant(
    tx: &campfire_db::Tx<'_>,
    agent_id: i64,
    bot_name: &str,
    admin: i64,
    capability: &str,
    room: Option<&Room>,
    context: &Context,
) -> campfire_db::Result<()> {
    let row = AgentGrant::create(
        tx,
        NewGrant {
            agent_id,
            granted_by_id: admin,
            capability: capability.into(),
            room_id: room.map(|r| r.id),
            revoked_at: None,
        },
    )?;
    AuditLog::record(
        tx,
        grants::creation_audit(&row, bot_name, room.and_then(|r| r.name.as_deref())),
        context,
    )?;
    Ok(())
}

async fn create_workspace(c: &mut Ctx) -> Result {
    let admin = administrator(c).await?;
    require_sudo(c).await?;
    let mut input: api::CreateWorkspaceAgent = body(c).await?;
    let (avatar, picture) = avatar_input(c, input.avatar.take(), input.bot_avatar.take()).await?;
    let expires_at = expiry(c, input.expires_at.as_deref())?;
    let context = campfire_people::controllers::two_factor::audit_context(c)?;
    let origin = c.app().config.mail.validated_app_url();
    input.room_ids.sort_unstable();
    input.room_ids.dedup();
    input.capabilities.sort();
    input.capabilities.dedup();
    let response = c
        .app()
        .db
        .write(move |tx| {
            let Some(admin) = User::find_by_id(tx.conn(), admin.id)?
                .filter(|actor| actor.is_active() && actor.is_administrator())
            else {
                return Ok(None);
            };
            if input.name.trim().is_empty() {
                return Err(invalid("name", "can't be blank"));
            }
            let webhook_url = trimmed(input.webhook_url.as_deref());
            if let Some(url) = webhook_url
                && !url.parse::<axum::http::Uri>().ok().is_some_and(|uri| {
                    matches!(uri.scheme_str(), Some("https" | "http"))
                        && uri.host().is_some_and(|h| !h.is_empty())
                        && uri.authority().is_some_and(|a| !a.as_str().contains('@'))
                })
            {
                return Err(invalid("webhook_url", "must be an HTTP or HTTPS URL"));
            }
            let rooms = Room::workspace_agent_choices(tx.conn(), admin.id, Some(&input.room_ids))?;
            if rooms.len() != input.room_ids.len() {
                return Err(invalid("room_ids", "select an available room"));
            }
            if input
                .capabilities
                .iter()
                .any(|cap| !agent_access::CAPABILITIES.contains(&cap.as_str()))
            {
                return Err(invalid("capabilities", "contains an unknown capability"));
            }
            let scoped = input.grant_scope == api::WorkspaceGrantScope::Rooms;
            if scoped && input.capabilities.is_empty() {
                return Err(invalid("capabilities", "select at least one capability"));
            }
            if scoped && input.capabilities.iter().any(|c| c == "fizzy") {
                return Err(invalid(
                    "capabilities",
                    "Fizzy requires workspace-wide access",
                ));
            }
            if scoped && rooms.is_empty() && input.capabilities.iter().any(|c| c != "dm_anyone") {
                return Err(invalid("room_ids", "select at least one room"));
            }
            let bot = User::create_bot_with_grants(
                tx,
                NewUser {
                    name: input.name.trim().into(),
                    icon_name: input.icon_name.as_deref().and_then(icon_input),
                    ..Default::default()
                },
                webhook_url,
                OpenRoomGrants::InTransaction,
            )?;
            attachments::assign(tx, Record::user(bot.id), "avatar", avatar)?;
            picture.apply(tx, bot.id)?;
            let agent = Agent::create(
                tx,
                NewAgent {
                    user_id: bot.id,
                    owner_id: Some(admin.id),
                    kind: AgentKind::Workspace,
                    provider: trimmed(input.provider.as_deref()).map(str::to_owned),
                    runtime: trimmed(input.runtime.as_deref()).map(str::to_owned),
                    description: trimmed(input.description.as_deref()).map(str::to_owned),
                    ..Default::default()
                },
            )?;
            audit(
                tx,
                &agent,
                "agent.create",
                json!({"name": bot.name, "kind":"workspace"}),
                &context,
            )?;
            for room in &rooms {
                room.grant_to(tx, &[bot.id])?;
            }
            for capability in &input.capabilities {
                if scoped && capability != "dm_anyone" {
                    for room in &rooms {
                        grant(
                            tx,
                            agent.id,
                            &bot.name,
                            admin.id,
                            capability,
                            Some(room),
                            &context,
                        )?;
                    }
                } else {
                    grant(
                        tx, agent.id, &bot.name, admin.id, capability, None, &context,
                    )?;
                }
            }
            let (credential, secret) = if input.issue_token {
                let (row, secret) = AgentCredential::create_with_secret(
                    tx,
                    agent.id,
                    trimmed(input.token_name.as_deref()).unwrap_or("Primary token"),
                    admin.id,
                    expires_at,
                )?;
                AuditLog::record(
                    tx,
                    credentials::creation_audit(row.id, &row.name, &row.token_last_four, &bot.name),
                    &context,
                )?;
                (
                    Some(api::Credential {
                        id: row.id,
                        name: row.name,
                        created_by: admin.name,
                        last_four: row.token_last_four,
                        created_at: time(row.created_at),
                        expires_at: row.expires_at.map(time),
                        last_used_at: None,
                        state: api::CredentialState::Active,
                    }),
                    Some(secret),
                )
            } else {
                (None, None)
            };
            let bot_key = input.include_bot_key.then(|| {
                let key = bot.bot_key();
                let url = format!(
                    "{}{}",
                    origin
                        .as_deref()
                        .unwrap_or("https://your-smartfire-host.invalid"),
                    campfire_routes::room_bot_messages("ROOM_ID", &key)
                );
                api::BotKey {
                    id: bot.id,
                    name: bot.name.clone(),
                    example_command: campfire_presentation::helpers::curl_text_line(&url),
                    key,
                }
            });
            Ok(Some(api::WorkspaceAgentCreated {
                bot_id: bot.id,
                agent_id: agent.id,
                name: bot.name,
                bot_key,
                credential,
                secret,
                mcp_url: origin.map(|o| format!("{o}/agents/mcp")),
            }))
        })
        .await
        .map_err(Error::internal)?
        .ok_or_else(|| {
            fail(
                c,
                api::ApiError::Forbidden {
                    message: "Forbidden".into(),
                },
            )
        })?;
    c.json(StatusCode::CREATED, &response)
}
