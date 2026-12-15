//! Accounts::Bots::CredentialsController; issuance/revocation use WS11's model.
use crate::{
    app::AppCtx,
    concerns::{self},
};
use campfire_db::models::audit_log::{AuditLog, NewAuditLog, Target};
use campfire_db::{AgentCredential, User};
use campfire_kit::{Ctx, Error, Result};

/// A new credential's expiry: the time the form's value casts to, or a raw non-time value
/// (a number, `true`) stored as given, as Rails does.
pub enum Expiry {
    At(Option<campfire_db::Timestamp>),
    Raw(rusqlite::types::Value),
}

/// `create`'s writes once the gates passed and the agent exists: the credential (its secret
/// drawn), then the audit. The inner result is the save's: the secret, shown once, or
/// `RecordInvalid` for the form.
pub async fn issue(
    c: &Ctx,
    bot: &User,
    agent_id: i64,
    name: String,
    expiry: Expiry,
) -> Result<campfire_db::Result<String>> {
    let actor = concerns::require_current_user(c)?.id;
    let context = super::audit_context(c)?;
    let bot_name = bot.name.clone();
    Ok(async {
        let (secret, audit) = c
            .app()
            .db
            .write(move |tx| {
                let (credential, secret) = match expiry {
                    Expiry::Raw(raw) => AgentCredential::create_with_raw_expiry_secret(
                        tx, agent_id, &name, actor, raw,
                    )?,
                    Expiry::At(expires_at) => {
                        let (credential, secret) = AgentCredential::create_with_secret(
                            tx, agent_id, &name, actor, expires_at,
                        )?;
                        (
                            campfire_db::models::agent_credential::IssuedCredential {
                                id: credential.id,
                                name: credential.name,
                                token_last_four: credential.token_last_four,
                            },
                            secret,
                        )
                    }
                };
                let audit = creation_audit(
                    credential.id,
                    &credential.name,
                    &credential.token_last_four,
                    &bot_name,
                );
                Ok((secret, audit))
            })
            .await?;
        // Rails commits create_with_secret! before the independent audit insert.
        c.app()
            .db
            .write(move |tx| AuditLog::record(tx, audit, &context))
            .await?;
        Ok::<_, campfire_db::Error>(secret)
    }
    .await)
}

/// `destroy`'s writes once the gates passed and the agent exists: credential `id` revoked
/// (once), then the audit. `false` when the agent has no such credential.
pub async fn revoke(c: &Ctx, bot: &User, agent_id: i64, id: i64) -> Result<bool> {
    let context = super::audit_context(c)?;
    let bot_name = bot.name.clone();
    let audit = c
        .app()
        .db
        .write(move |tx| {
            let Some(mut credential) =
                AgentCredential::find(tx.conn(), id)?.filter(|c| c.agent_id == agent_id)
            else {
                return Ok(None);
            };
            if credential.revoked_at.is_none() {
                credential.revoke(tx)?;
                return Ok(Some(Some(NewAuditLog {
                    action: "agent.credential.revoke".into(),
                    target: Some(target(id, &credential.name, &bot_name)),
                    changes: Some(serde_json::json!({"name":credential.name})),
                    ..Default::default()
                })));
            }
            Ok(Some(None))
        })
        .await
        .map_err(Error::internal)?;
    let Some(audit) = audit else {
        return Ok(false);
    };
    if let Some(audit) = audit {
        c.app()
            .db
            .write(move |tx| AuditLog::record(tx, audit, &context))
            .await
            .map_err(Error::internal)?;
    }
    Ok(true)
}
pub fn creation_audit(id: i64, name: &str, last_four: &str, bot: &str) -> NewAuditLog {
    NewAuditLog {
        action: "agent.credential.create".into(),
        target: Some(target(id, name, bot)),
        changes: Some(serde_json::json!({"name":name,"last_four":last_four})),
        ..Default::default()
    }
}

fn target(id: i64, name: &str, bot: &str) -> Target {
    Target {
        record_type: "AgentCredential".into(),
        id,
        label: Some(format!("{name} ({bot})")),
    }
}
