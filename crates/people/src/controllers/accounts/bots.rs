//! `Accounts::BotsController` (reference/app/controllers/accounts/bots_controller.rb).

pub mod credentials;
pub mod github_connections;
pub mod grants;
pub use crate::controllers::presenters::bot_input_casts as input_casts;
pub mod keys;
pub mod webhook_secrets;

use campfire_db::models::audit_log::{self, AuditLog, Context, NewAuditLog, Target};
use campfire_db::{Agent, AgentChanges, AgentKind, NewAgent, NewUser, User, UserChanges};
use campfire_kit::{Ctx, Error, Result, StatusCode};
use serde_json::{Value, json};

use crate::app::AppCtx;
use crate::concerns::{self, cast_integer};
use crate::controllers::presenters::attachments::{self, Assignment, Record};

/// A write the SPA makes alongside the bot's picture, in the transaction that attaches it (its
/// picked bot avatar, which must never land apart from the picture rendered from it).
pub type WithPicture =
    Box<dyn for<'tx> FnOnce(&campfire_db::Tx<'tx>, i64) -> campfire_db::Result<()> + Send>;

/// A new bot, as `bot_params` give it on create.
pub struct NewBot {
    pub name: String,
    pub icon_name: Option<String>,
    pub webhook_url: Option<String>,
    pub avatar: Assignment<campfire_storage::Staged>,
    pub with_picture: Option<WithPicture>,
}

/// `create`'s writes once the gates passed: the bot, its webhook, its workspace agent owned by
/// the viewer, and the audit, in one transaction so a failure leaves no half-made bot behind.
/// The inner result is the save's (`RecordInvalid` for the form, including a blank name).
pub async fn create_bot(c: &Ctx, new: NewBot) -> Result<campfire_db::Result<User>> {
    let NewBot {
        name,
        icon_name,
        webhook_url,
        avatar,
        with_picture,
    } = new;
    let owner_id = concerns::require_current_user(c)?.id;
    let context = audit_context(c)?;
    Ok(c.app()
        .db
        .write(move |tx| {
            if name.trim().is_empty() {
                let mut errors = campfire_db::Errors::default();
                errors.add("name", "can't be blank");
                return Err(campfire_db::Error::RecordInvalid(errors));
            }
            let bot = User::create_bot_with_attributes(
                tx,
                NewUser {
                    name,
                    icon_name,
                    ..Default::default()
                },
                webhook_url.as_deref(),
            )?;
            attachments::assign(tx, Record::user(bot.id), "avatar", avatar)?;
            if let Some(with_picture) = with_picture {
                with_picture(tx, bot.id)?;
            }
            let agent = Agent::create(
                tx,
                NewAgent {
                    user_id: bot.id,
                    owner_id: Some(owner_id),
                    kind: AgentKind::Workspace,
                    ..Default::default()
                },
            )?;
            let audit = NewAuditLog {
                action: "agent.create".into(),
                target: Some(audit_target(&bot, Some(&agent))),
                changes: Some(json!({"name":bot.name,"kind":"workspace"})),
                ..Default::default()
            };
            AuditLog::record(tx, audit, &context)?;
            Ok(bot)
        })
        .await)
}

/// What an edit gives, as `bot_params` and `agent_params` read the form: `None` where a key
/// wasn't given.
pub struct BotUpdate {
    pub name: Option<String>,
    pub icon_name: Option<Option<String>>,
    /// The webhook URL's value (`to_s`) when its key was given; only an administrator's counts.
    pub webhook_url: Option<Option<String>>,
    pub agent: AgentChanges,
    pub avatar: Assignment<campfire_storage::Staged>,
    pub with_picture: Option<WithPicture>,
}

/// Whether `submitted` (the form's webhook URL, when given) differs from the bot's: the change
/// `update` lets only an administrator make, with the password confirmed.
pub async fn webhook_url_changing(c: &Ctx, bot: &User, submitted: Option<&str>) -> Result<bool> {
    let Some(url) = submitted else {
        return Ok(false);
    };
    let id = bot.id;
    let previous_url = c
        .app()
        .db
        .read(move |conn| User::find(conn, id)?.webhook_url(conn))
        .await
        .map_err(Error::internal)?;
    Ok(campfire_richtext::ruby::strip(url) != previous_url.as_deref().unwrap_or(""))
}

/// `update`'s writes once the gates passed: the bot (and webhook, avatar), the agent's dirty
/// attributes, then the webhook and agent audits. The inner result is the save's
/// (`RecordInvalid` for the form).
pub async fn update_bot(c: &Ctx, bot: User, update: BotUpdate) -> Result<campfire_db::Result<()>> {
    let BotUpdate {
        name,
        icon_name,
        webhook_url,
        agent: agent_changes,
        avatar,
        with_picture,
    } = update;
    let mut bot = bot;
    let previous_url = c
        .app()
        .db
        .read({
            let id = bot.id;
            move |conn| User::find(conn, id)?.webhook_url(conn)
        })
        .await
        .map_err(Error::internal)?;
    let changes = UserChanges {
        name,
        icon_name,
        ..Default::default()
    };
    // Rails set_agent/assign_attributes retain a request's original values;
    // save! only persists attributes dirtied against that snapshot.
    let before_agent = c
        .app()
        .db
        .read({
            let id = bot.id;
            move |conn| Agent::for_user(conn, id)
        })
        .await
        .map_err(Error::internal)?;
    let dirty_agent = before_agent
        .as_ref()
        .map(|agent| dirty_agent_changes(agent, agent_changes.clone()))
        .unwrap_or_default();
    let audit_changes = dirty_agent.clone();
    let context = audit_context(c)?;
    // Preserve Rails' distinction between an omitted URL and a submitted blank URL.
    let webhook_submitted =
        concerns::require_current_user(c)?.is_administrator() && webhook_url.is_some();
    let webhook_url = webhook_url.flatten();
    let before_bot = bot.clone();
    let validation_changes = agent_changes.clone();
    let mut agent = before_agent.clone();
    let validation_agent = before_agent.clone();
    Ok(async {
        let (bot, after_url) = c.app().db.write(move |tx| {
        let agent = validation_agent;
        if let Some(agent) = &agent { agent.validate_changes(tx.conn(), validation_changes)?.into_result()?; }
        if webhook_submitted {
            bot.update_bot(tx, changes, webhook_url.as_deref())?;
        } else {
            bot.update(tx, changes)?;
        }
        let after_url = bot.webhook_url(tx.conn())?;
        attachments::assign(tx, Record::user(bot.id), "avatar", avatar)?;
        if let Some(with_picture) = with_picture {
            with_picture(tx, bot.id)?;
        }
        Ok((bot, after_url))
        }).await?;
        if let Some(mut updated) = agent.take() {
            agent = Some(c.app().db.write(move |tx| {
                // Rails save! follows the already committed update_bot. A late
                // save failure is not the earlier invalid? form response.
                updated.update(tx, dirty_agent).map_err(|error| match error {
                    campfire_db::Error::RecordInvalid(_) => campfire_db::Error::Other(error.to_string()),
                    error => error,
                })?;
                Ok(updated)
            }).await?);
        }
        let target = audit_target(&bot, agent.as_ref());
        if previous_url != after_url {
            let audit = NewAuditLog { action: "agent.webhook_url.change".into(), target: Some(target.clone()),
                changes: Some(json!({"webhook_url":audit_log::pair(json!(audit_log::webhook_origin_summary(previous_url.as_deref())?),json!(audit_log::webhook_origin_summary(after_url.as_deref())?))})), ..Default::default() };
            let context = context.clone();
            c.app().db.write(move |tx| AuditLog::record(tx, audit, &context)).await?;
        }
        let mut pairs = serde_json::Map::new();
        if before_bot.name != bot.name { pairs.insert("name".into(), audit_log::pair(json!(before_bot.name), json!(bot.name))); }
        if before_bot.icon_name != bot.icon_name { pairs.insert("icon_name".into(), audit_log::pair(json!(before_bot.icon_name), json!(bot.icon_name))); }
        if let (Some(before), Some(after)) = (&before_agent, &agent) {
            macro_rules! changed { ($($field:ident),*) => {$(if agent_field_submitted(&audit_changes, stringify!($field)) && before.$field != after.$field { pairs.insert(stringify!($field).into(), audit_log::pair(json!(before.$field), json!(after.$field))); })*}; }
            changed!(provider, runtime, description, daily_message_cap, daily_board_post_cap, daily_external_action_cap);
        }
        if !pairs.is_empty() {
            let audit = NewAuditLog { action: "agent.update".into(), target: Some(target), changes: Some(Value::Object(pairs)), ..Default::default() };
            c.app().db.write(move |tx| AuditLog::record(tx, audit, &context)).await?;
        }
        Ok::<_, campfire_db::Error>(())
    }.await)
}

/// Casting stays with WS11; the controller only tracks Rails' dirty attributes.
fn dirty_agent_changes(before: &Agent, mut changes: AgentChanges) -> AgentChanges {
    macro_rules! string { ($($field:ident),*) => {$(
        if changes.$field.as_ref() == Some(&before.$field) { changes.$field = None; }
    )*}; }
    string!(provider, runtime, description);
    macro_rules! cap {
        ($field:ident, $raw:ident) => {
            if changes
                .budget_cap_input(stringify!($field))
                .is_some_and(|input| input.value == json!(before.$field))
            {
                changes.$field = None;
                changes.$raw = None;
            }
        };
    }
    cap!(daily_message_cap, daily_message_cap_before_type_cast);
    cap!(daily_board_post_cap, daily_board_post_cap_before_type_cast);
    cap!(
        daily_external_action_cap,
        daily_external_action_cap_before_type_cast
    );
    changes
}
fn agent_field_submitted(changes: &AgentChanges, field: &str) -> bool {
    match field {
        "provider" => changes.provider.is_some(),
        "runtime" => changes.runtime.is_some(),
        "description" => changes.description.is_some(),
        field => changes.budget_cap_input(field).is_some(),
    }
}

/// `destroy`'s writes once the gate passed: the bot deactivated, then its agent's suspension
/// audited.
pub async fn remove_bot(c: &Ctx, bot: User) -> Result<()> {
    let mut bot = bot;
    let context = audit_context(c)?;
    let deactivation_context = context.clone();
    let audit = c
        .app()
        .db
        .write(move |tx| {
            let agent = Agent::for_user(tx.conn(), bot.id)?;
            bot.deactivate_with_audit(tx, &deactivation_context)?;
            Ok(NewAuditLog {
                action: "agent.suspend".into(),
                target: Some(audit_target(&bot, agent.as_ref())),
                changes: Some(json!({"by":"bot removed"})),
                ..Default::default()
            })
        })
        .await
        .map_err(Error::internal)?;
    c.app()
        .db
        .write(move |tx| AuditLog::record(tx, audit, &context))
        .await
        .map_err(Error::internal)?;
    Ok(())
}

/// `kill_switch`'s write once the gate passed: the agent suspended and its pending approvals
/// cancelled (how many), or `None` for a bot without an agent.
pub async fn suspend_agent(c: &Ctx, bot: &User) -> Result<Option<usize>> {
    let id = bot.id;
    let agent = c
        .app()
        .db
        .read(move |conn| Agent::for_user(conn, id))
        .await
        .map_err(Error::internal)?;
    let Some(agent) = agent else {
        return Ok(None);
    };
    let context = audit_context(c)?;
    let cancelled = c
        .app()
        .db
        .write(move |tx| campfire_db::models::agent_lifecycle::kill_switch(tx, agent.id, &context))
        .await
        .map_err(Error::internal)?;
    Ok(Some(cancelled))
}

pub async fn ensure_can_manage_bot(c: &mut Ctx, bot: &User) -> Result<()> {
    if can_manage_bot(c, bot).await? {
        Ok(())
    } else {
        campfire_kit::halt(c.head(StatusCode::FORBIDDEN))
    }
}

/// Whether the viewer may manage `bot`: an administrator, or the owner of its agent.
pub async fn can_manage_bot(c: &Ctx, bot: &User) -> Result<bool> {
    let viewer = concerns::require_current_user(c)?;
    if viewer.is_administrator() {
        return Ok(true);
    }
    let (bot_id, viewer_id) = (bot.id, viewer.id);
    c.app()
        .db
        .read(move |conn| {
            Ok(Agent::for_user(conn, bot_id)?
                .is_some_and(|agent| agent.owner_id == Some(viewer_id)))
        })
        .await
        .map_err(Error::internal)
}

pub fn audit_context(c: &Ctx) -> Result<Context> {
    Ok(Context {
        actor: Some(concerns::require_current_user(c)?.into()),
        ip_address: Some(c.request.remote_ip()?.to_string()),
        user_agent: c.request.user_agent().map(str::to_owned),
    })
}

pub fn audit_target(bot: &User, agent: Option<&Agent>) -> Target {
    agent
        .map(|agent| Target {
            record_type: "Agent".into(),
            id: agent.id,
            label: Some(format!("Agent {}", bot.name)),
        })
        .unwrap_or_else(|| Target::from(bot))
}

pub async fn find_active_bot(c: &Ctx, key: &str) -> Result<User> {
    let id = c
        .param_str(key)
        .and_then(cast_integer)
        .ok_or(Error::NotFound)?;
    c.app()
        .db
        .read(move |conn| match User::find_active_bot(conn, id) {
            Ok(bot) => Ok(Some(bot)),
            Err(campfire_db::Error::RecordNotFound(_)) => Ok(None),
            Err(error) => Err(error),
        })
        .await
        .map_err(Error::internal)?
        .ok_or(Error::NotFound)
}

/// Rails converts a legacy bot only after the caller has authorized this management visit.
pub async fn ensure_agent(c: &Ctx, bot: &User) -> Result<Agent> {
    let (bot, owner_id, context) = (
        bot.clone(),
        concerns::require_current_user(c)?.id,
        audit_context(c)?,
    );
    let (agent, audit) = c
        .app()
        .db
        .write(move |tx| {
            if let Some(agent) = Agent::for_user(tx.conn(), bot.id)? {
                return Ok((agent, None));
            }
            let agent = Agent::create(
                tx,
                NewAgent {
                    user_id: bot.id,
                    owner_id: Some(owner_id),
                    kind: AgentKind::Workspace,
                    ..Default::default()
                },
            )?;
            let audit = NewAuditLog {
                action: "agent.create".into(),
                target: Some(audit_target(&bot, Some(&agent))),
                changes: Some(json!({"name":bot.name,"kind":"workspace"})),
                ..Default::default()
            };
            Ok((agent, Some(audit)))
        })
        .await
        .map_err(Error::internal)?;
    if let Some(audit) = audit {
        c.app()
            .db
            .write(move |tx| AuditLog::record(tx, audit, &context))
            .await
            .map_err(Error::internal)?;
    }
    Ok(agent)
}
