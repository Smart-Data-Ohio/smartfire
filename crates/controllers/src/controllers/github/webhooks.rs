//! `Github::WebhooksController`: an API action with raw-body HMAC authentication.
use campfire_kit::{Ctx, Error, Result, StatusCode};

use crate::app::AppCtx;
use crate::integrations::github::webhooks::{self, Authentication};

pub async fn create(c: &mut Ctx) -> Result {
    let app = c.app().clone();
    if app.config.github_webhook_secret.is_none() {
        return Ok(c.head(StatusCode::SERVICE_UNAVAILABLE));
    }
    let guid = c
        .request
        .header("X-GitHub-Delivery")
        .unwrap_or("")
        .to_owned();
    let signature = c.request.header("X-Hub-Signature-256").map(str::to_owned);
    if !webhooks::well_formed(signature.as_deref(), &guid) {
        return Ok(c.head(StatusCode::UNAUTHORIZED));
    }
    c.spool_body(webhooks::MAX_PAYLOAD_BYTES).await?;
    let body = c.take_body_file().await.map_err(Error::internal)?;
    let authentication = tokio::task::spawn_blocking({
        let (secret, guid) = (app.config.github_webhook_secret.clone(), guid.clone());
        move || webhooks::authenticate(secret.as_deref(), signature.as_deref(), &guid, body)
    })
    .await
    .map_err(Error::internal)?
    .map_err(Error::internal)?;
    let raw = match authentication {
        Authentication::Unavailable => return Ok(c.head(StatusCode::SERVICE_UNAVAILABLE)),
        Authentication::Unauthorized => return Ok(c.head(StatusCode::UNAUTHORIZED)),
        Authentication::Accepted(raw) => raw,
    };
    let event = c.request.header("X-GitHub-Event").unwrap_or("").to_owned();
    webhooks::receive(&app.db, guid, event, raw)
        .await
        .map_err(Error::internal)?;
    Ok(c.head(StatusCode::OK))
}

/// No Rails route matches this path with another verb.
pub async fn not_found(_c: &mut Ctx) -> Result {
    Err(Error::NotFound)
}
