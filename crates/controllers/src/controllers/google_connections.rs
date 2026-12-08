//! `Google::ConnectionsController`: offline consent is separate from Google sign-in.
use crate::concerns::session_keys::GOOGLE_OAUTH_STATE_KEY as STATE;
use crate::integrations::google::sign_in::FLOW_TTL;
use crate::{
    app::AppCtx,
    concerns::{self, Before},
    integrations::google::api,
};
use campfire_db::{Timestamp, models::google_account::ConnectionGrant};
use campfire_kit::{Ctx, Error, Redirect, Result, StatusCode};
use rails_compat::ar_encryption::ArEncryption;
use rand::RngCore;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
pub fn configured(c: &Ctx) -> Result<()> {
    if c.app().google.api().config.configured() {
        Ok(())
    } else {
        Err(Error::Status(StatusCode::NOT_FOUND))
    }
}
fn scalar(c: &Ctx, key: &str) -> String {
    c.params
        .get(key)
        .map(|p| campfire_richtext::ruby::json_value_to_s(&p.to_json()))
        .unwrap_or_default()
}
fn redirect(c: &mut Ctx, message: &str, notice: bool) -> Result {
    redirect_to(c, "/users/me/profile", message, notice)
}
fn redirect_to(c: &mut Ctx, path: &str, message: &str, notice: bool) -> Result {
    c.redirect_to_with(
        &c.url_for(path),
        Redirect {
            notice: notice.then(|| message.into()),
            alert: (!notice).then(|| message.into()),
            ..Default::default()
        },
    )
}
pub async fn connect(c: &mut Ctx) -> Result {
    concerns::before_actions(c, Before::default()).await?;
    configured(c)?;
    concerns::sudo::require_sudo_mode(c).await?;
    let drive = c.params.get("features").is_some_and(|p| {
        p.to_json()
            .as_array()
            .is_some_and(|a| a.contains(&json!("drive")))
    });
    let location = start_connection(c, drive);
    c.redirect_to_with(
        &location,
        Redirect {
            allow_other_host: true,
            ..Default::default()
        },
    )
}

/// Start consent after the caller has checked configuration, authentication, CSRF and sudo.
pub fn start_connection(c: &mut Ctx, drive: bool) -> String {
    let mut bytes = [0; 16];
    rand::rng().fill_bytes(&mut bytes);
    let raw = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    // The consent screen has as long as a Google sign-in to come back.
    let expires_at = c.now() + jiff::SignedDuration::from_secs(FLOW_TTL);
    let signed = rails_compat::app_verifier(&c.app().secrets, STATE).generate(
        &json!(raw),
        None,
        Some(expires_at),
    );
    let user_id = concerns::current_user(c).map(|user| user.id);
    let session_id = concerns::sudo::session_id(c);
    c.session().insert(
        STATE,
        json!({"state": raw, "user_id": user_id, "session_id": session_id}),
    );
    c.app()
        .google
        .api()
        .authorize_url(&c.url_for("/google/callback"), &signed, drive)
}
/// Where the consent screen's outcome lands: the SPA's integrations settings for someone who uses
/// the new UI (its flash becomes a toast there), else the classic profile.
async fn callback_redirect(c: &mut Ctx, message: &str, notice: bool) -> Result {
    let next = match concerns::current_user(c).cloned() {
        Some(user) => concerns::next_ui(c, &user).await?,
        None => false,
    };
    let path = if next {
        "/app/settings/integrations"
    } else {
        "/users/me/profile"
    };
    redirect_to(c, path, message, notice)
}
pub async fn callback(c: &mut Ctx) -> Result {
    concerns::before_actions(c, Before::default()).await?;
    configured(c)?;
    let stored = c.session().remove(STATE).unwrap_or(Value::Null);
    let verified = rails_compat::app_verifier(&c.app().secrets, STATE)
        .verify(&scalar(c, "state"), None, c.now())
        .ok();
    let current_user_id = concerns::current_user(c).map(|user| user.id);
    let current_session_id = concerns::sudo::session_id(c);
    let state_matches = match (
        verified.as_ref().and_then(Value::as_str),
        stored.get("state").and_then(Value::as_str),
    ) {
        (Some(a), Some(b)) => bool::from(a.as_bytes().ct_eq(b.as_bytes())),
        _ => false,
    };
    let owner_matches = stored
        .get("user_id")
        .and_then(Value::as_i64)
        .is_some_and(|id| Some(id) == current_user_id)
        && stored
            .get("session_id")
            .and_then(Value::as_i64)
            .is_some_and(|id| Some(id) == current_session_id);
    if !(state_matches && owner_matches) {
        return callback_redirect(c, "Google connection expired. Try again.", false).await;
    }
    if c.params.get("error").is_some_and(|p| p.is_present()) {
        let error = scalar(c, "error");
        let reason = api::oauth_error_reason(&error).unwrap_or("unknown");
        tracing::warn!(reason, "Google OAuth authorization declined");
        return callback_redirect(c, "Google Calendar connection was not approved.", false).await;
    }
    let api = c.app().google.api();
    let result = async {
        let tokens = api
            .exchange_code(&scalar(c, "code"), &c.url_for("/google/callback"))
            .await?;
        let now = Timestamp::from_jiff(c.now());
        let id_token = tokens["id_token"]
            .as_str()
            .filter(|token| !api::blank(token))
            .ok_or_else(|| {
                api::Error::Rejected("Google token response lacked an ID token".into())
            })?;
        let (email, google_subject) = api.identity_from_id_token(id_token, now)?;
        let user = concerns::require_current_user(c)
            .map_err(|_| api::Error::Rejected("Missing user".into()))?
            .clone();
        let context = super::two_factor::audit_context(c)
            .map_err(|_| api::Error::Rejected("Missing audit actor".into()))?;
        let enc = ArEncryption::new(&c.app().secrets);
        let calendar = c
            .app()
            .db
            .write(move |tx| {
                let grant = ConnectionGrant {
                    user_id: user.id,
                    email,
                    google_subject: Some(google_subject),
                    access_token: tokens["access_token"].as_str().map(str::to_owned),
                    refresh_token: tokens["refresh_token"].as_str().map(str::to_owned),
                    scopes: tokens["scope"].as_str().map(str::to_owned),
                    access_token_expires_at: Some(tx.now().since(jiff::SignedDuration::from_secs(
                        api::integer(&tokens["expires_in"]),
                    ))),
                };
                campfire_db::models::google_connection::finish(tx, &enc, grant, &user, &context)
            })
            .await?;
        Ok::<_, api::Error>(calendar)
    }
    .await;
    match result {
        Ok(true) => callback_redirect(c, "Google Calendar connected.", true).await,
        Ok(false) => {
            callback_redirect(
                c,
                "Calendar permission was not granted. Reconnect to publish events.",
                false,
            )
            .await
        }
        Err(api::Error::Storage(campfire_db::Error::GoogleRefreshTokenMissing)) => {
            tracing::warn!("Google OAuth callback failed: missing refresh token");
            callback_redirect(
                c,
                "Google did not grant offline access. Reconnect Google Calendar and approve access.",
                false,
            )
            .await
        }
        Err(api::Error::Storage(e)) => Err(Error::internal(e)),
        Err(e) => {
            tracing::warn!(reason = %e, "Google OAuth callback failed");
            callback_redirect(c, "Could not connect Google Calendar. Try again.", false).await
        }
    }
}
pub async fn destroy(c: &mut Ctx) -> Result {
    concerns::before_actions(c, Before::default()).await?;
    configured(c)?;
    concerns::sudo::require_sudo_mode(c).await?;
    let user = concerns::require_current_user(c)?.clone();
    let notice = disconnect_user(c, user).await?;
    redirect(c, &notice, true)
}

/// The disconnect action after configuration, authentication and sudo. Every local change and
/// the durable cleanup commit together; only then does the best-effort remote stop of the
/// channel it removed run, with the grant it removed.
pub async fn disconnect_user(c: &Ctx, user: campfire_db::User) -> Result<String> {
    use campfire_db::models::google_connection;
    let context = super::two_factor::audit_context(c)?;
    let secrets = c.app().secrets.clone();
    let disconnected = c
        .app()
        .db
        .write(move |tx| google_connection::disconnect(tx, &user, &secrets, &context))
        .await
        .map_err(Error::internal)?;
    if let Some(google_connection::Disconnected {
        account,
        channel: Some(channel),
    }) = &disconnected
    {
        crate::integrations::google::calendar::stop_channel(c.app(), account, channel).await;
    }
    Ok("Google Calendar disconnected.".into())
}
