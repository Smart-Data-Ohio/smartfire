//! Agent delivery jobs: one ledger claim per POST, durable retries and shared sync replies.
use super::integrations as jobs;
use crate::integrations::webhook;
use crate::net::Network;
use crate::{app::App, queue::Registry};
use campfire_db::models::{
    agent_delivery::{self as domain, AgentEvent, AttemptOutcome, MESSAGE_TYPES, ruby_i64},
    swarm::{
        SwarmError, boards,
        exposures::{Committed, Disclosure, Exposed, ExposureLog, ExposureSource},
        items::ItemSource,
    },
};
use campfire_db::{Message, Room, User, Webhook};
use campfire_jobs::{Execution, JobKind, JobResult, Outcome, RetryPolicy};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::time::{Duration, UNIX_EPOCH};

#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct Delivery(pub domain::DeliveryJob);
impl campfire_db::Job for Delivery {
    const CLASS: &'static str = "Agent::DeliveryJob";
}
impl JobKind for Delivery {
    fn retry_policy() -> RetryPolicy {
        RetryPolicy::no_retries()
    }
}
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum EventWebhook {
    Published(domain::EventWebhookJob),
    Deleted(Box<campfire_db::models::agent_work_events::DeletedWorkWebhookJob>),
}
impl campfire_db::Job for EventWebhook {
    const CLASS: &'static str = "Agent::EventWebhookJob";
}
impl JobKind for EventWebhook {
    fn retry_policy() -> RetryPolicy {
        RetryPolicy::application_job().retry_on(|_| true)
    }
}
pub(super) fn register(r: &mut Registry) {
    super::mcp_events::register(r);
    r.register(deliver);
    r.register(post);
}
pub async fn deliver(app: App, job: Delivery, _: Execution) -> JobResult {
    app.db
        .write(move |tx| domain::perform_delivery(tx, job.0.event_id))
        .await?;
    Ok(Outcome::Done)
}
async fn post(app: App, job: EventWebhook, execution: Execution) -> JobResult {
    post_deferred_with_network(&app, job, execution.id, &app.subscription_network).await?;
    Ok(Outcome::Done)
}

pub async fn post_deferred_with_network(
    app: &App,
    job: EventWebhook,
    job_id: i64,
    net: &Network,
) -> anyhow::Result<()> {
    use rusqlite::OptionalExtension;
    let job = match job {
        EventWebhook::Published(job) => Some(job),
        EventWebhook::Deleted(_) => app.db.write(move |tx| {
            // A claim may have loaded the intent just before after_commit bound
            // it. Re-read the row, so deletion of its published event stays a no-op.
            let current: Option<serde_json::Value> = tx.conn().query_row(
                "SELECT arguments FROM background_jobs WHERE id=? AND job_class='Agent::EventWebhookJob'",[job_id],|r|r.get(0)).optional()?;
            let Some(current) = current else {return Ok(None)};
            let current: EventWebhook=serde_json::from_value(current).map_err(|e|campfire_db::Error::Other(e.to_string()))?;
            Ok(Some(match current {
                EventWebhook::Published(job) => job,
                // Rails never reconstructs an after_destroy_commit side effect
                // after a process stop or callback failure. The atomic intent
                // survives, but missing publication makes this job a no-op.
                EventWebhook::Deleted(_) => return Ok(None),
            }))
        }).await?,
    };
    if let Some(job) = job {
        post_with_network(app, job, net).await?;
    }
    Ok(())
}

pub async fn post_with_network(
    app: &App,
    job: domain::EventWebhookJob,
    net: &Network,
) -> anyhow::Result<()> {
    let event = app
        .db
        .write(move |tx| domain::claim_webhook(tx, &job))
        .await?;
    let Some(event) = event else {
        return Ok(());
    };
    let result = post_event(app, &event, net).await;
    app.db
        .write(move |tx| domain::finish_webhook(tx, &event, result))
        .await?;
    Ok(())
}
pub(super) fn event_scope(
    conn: &campfire_db::Connection,
    event: &AgentEvent,
) -> campfire_db::Result<(Option<i64>, Option<i64>)> {
    use rusqlite::OptionalExtension;
    let metadata_thread = event
        .metadata
        .get("thread_id")
        .filter(|v| !v.is_null())
        .map(ruby_i64)
        .filter(|&id| id > 0);
    if matches!(
        event.event_type.as_str(),
        "approval_decided" | "github_action_completed" | "fizzy_action_completed"
    ) {
        let approval_id = event.agent_approval_id.or_else(|| {
            event
                .metadata
                .get("approval_id")
                .filter(|v| !v.is_null())
                .map(ruby_i64)
                .filter(|&id| id > 0)
        });
        let room_id = match approval_id {
            Some(id) => conn
                .query_row(
                    "SELECT room_id FROM agent_approvals WHERE id=? AND agent_id=?",
                    rusqlite::params![id, event.agent_id],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .optional()?
                .flatten()
                .or(event.room_id),
            None => event.room_id,
        };
        return Ok((room_id, metadata_thread));
    }
    if MESSAGE_TYPES.contains(&event.event_type.as_str()) {
        if let Some(message_id) = event.message_id
            && let Some(message) = Message::find_by_id(conn, message_id)?
        {
            return Ok((Some(message.room_id), message.thread_id.or(metadata_thread)));
        }
        return Ok((event.room_id, metadata_thread));
    }
    Ok((event.room_id, metadata_thread))
}

pub async fn post_event(app: &App, e: &AgentEvent, net: &Network) -> AttemptOutcome {
    let id = e.agent_id;
    let event_id = e.id;
    let e = e.clone();
    let encryption = app.ar_encryption.clone();
    let db = app.db.clone();
    let storage = app.storage.clone();
    let base = app.config.mail.app_url.clone();
    let event = e.clone();
    let (threads, managed_denied) = match app
        .db
        .read(move |conn| {
            let (room_id, _) = event_scope(conn, &event)?;
            if let Some(room_id) = room_id
                && boards::is_enabled(conn, room_id)?
            {
                match boards::authorize_worker(conn, room_id, event.agent_id) {
                    Ok(_) => {}
                    Err(campfire_db::Error::Swarm(error)) => return Ok((Vec::new(), Some(error))),
                    Err(error) => return Err(error),
                }
            }
            let mut ids = Vec::new();
            if let Some(message_id) = event.message_id
                && let Some(message) = Message::find_by_id(conn, message_id)?
                && let Some(thread_id) = message.thread_id
            {
                ids.push(thread_id);
            }
            if let Some(thread_id) = event
                .metadata
                .get("thread_id")
                .and_then(serde_json::Value::as_i64)
            {
                ids.push(thread_id);
            }
            Ok((ids, None))
        })
        .await
    {
        Ok(result) => result,
        Err(error) => return AttemptOutcome::Retry(error.to_string(), None),
    };
    if let Some(error) = managed_denied {
        return match error {
            SwarmError::AgentPaused => AttemptOutcome::Permanent(
                "Agent::Delivery::UndeliverableWebhook: Agent paused".into(),
            ),
            _ => AttemptOutcome::Permanent(
                "Agent::Delivery::UndeliverableWebhook: Managed board access denied".into(),
            ),
        };
    }
    let access_result =
        if campfire_db::models::agent_delivery::MESSAGE_TYPES.contains(&e.event_type.as_str()) {
            app.agent_repositories
                .resolve_messages(&app.db, id, threads)
                .await
        } else {
            app.agent_repositories
                .resolve_work(&app.db, id, threads)
                .await
        };
    let access = match access_result {
        Ok(access) => access,
        Err(error) => return AttemptOutcome::Retry(error.to_string(), None),
    };
    let prepared = app
        .db
        .write(move |tx| {
            if domain::suppress_if_paused(tx, e.id)? {
                return Ok(None);
            }
            let (room_id, thread_id) = event_scope(tx.conn(), &e)?;
            let managed = room_id
                .map(|room| boards::is_enabled(tx.conn(), room))
                .transpose()?
                .unwrap_or(false);
            if managed {
                match boards::authorize_worker(tx.conn(), room_id.expect("managed room"), id) {
                    Ok(_) => {}
                    Err(campfire_db::Error::Swarm(SwarmError::AgentPaused)) => {
                        domain::suppress_if_paused(tx, e.id)?;
                        return Ok(None);
                    }
                    Err(campfire_db::Error::Swarm(_)) => {
                        return Err(campfire_db::Error::Other(
                            "Agent::Delivery::UndeliverableWebhook: Managed board access denied"
                                .into(),
                        ));
                    }
                    Err(error) => return Err(error),
                }
            }
            let user_id: i64 =
                tx.conn()
                    .query_row("SELECT user_id FROM agents WHERE id=?", [id], |r| r.get(0))?;
            let bot = User::find(tx.conn(), user_id)?;
            let Some(webhook) = Webhook::find_by_user(tx.conn(), user_id)? else {
                return Ok(None);
            };
            let payload = campfire_db::models::agent_payloads::build(
                tx.conn(),
                &*db.env().rich_text,
                &e,
                &access,
            )?;
            let campfire_db::models::agent_payloads::Payload::Ready { body, sync_message } =
                payload
            else {
                let campfire_db::models::agent_payloads::Payload::Unavailable(error) = payload
                else {
                    unreachable!()
                };
                return Err(campfire_db::Error::Other(format!(
                    "Agent::Delivery::UndeliverableWebhook: {error}"
                )));
            };
            let body = match &sync_message {
                Some(message) => campfire_runtime::presenters::stickers::webhook_payload(
                    tx.conn(),
                    &storage,
                    message,
                    base.as_deref(),
                    body,
                )?,
                None => body,
            };
            let raw = RawValue::from_string(body.clone())
                .map_err(|error| campfire_db::Error::Other(error.to_string()))?;
            let disclosures = if managed {
                vec![Disclosure {
                    room_id: room_id.expect("managed room"),
                    thread_id,
                    source_kind: ItemSource::Event,
                    source_id: format!("webhook:event:{}", e.id),
                    body,
                }]
            } else {
                Vec::new()
            };
            let exposed = Exposed::new(raw, disclosures);
            let sync = sync_message
                .map(|message| {
                    Ok::<_, campfire_db::Error>((Room::find(tx.conn(), message.room_id)?, *message))
                })
                .transpose()?;
            let secret = campfire_db::models::agent_access::ensure_webhook_signing_secret(
                tx,
                &encryption,
                id,
            )?;
            Ok(Some((webhook, secret, exposed, bot, sync)))
        })
        .await;
    let prepared = match prepared {
        Ok(Some(v)) => v,
        Ok(None) => {
            return AttemptOutcome::Permanent(
                "Agent::Delivery::UndeliverableWebhook: Webhook no longer available".into(),
            );
        }
        Err(campfire_db::Error::Other(error))
            if error.starts_with("Agent::Delivery::UndeliverableWebhook: ") =>
        {
            return AttemptOutcome::Permanent(error);
        }
        Err(error) => return AttemptOutcome::Retry(error.to_string(), None),
    };
    let (webhook, secret, exposed, bot, sync) = prepared;
    let committed =
        match ExposureLog::commit_batch(&app.db, id, ExposureSource::Webhook, exposed).await {
            Ok(committed) => committed,
            Err(campfire_db::Error::Swarm(SwarmError::AgentPaused)) => {
                return AttemptOutcome::Permanent(
                    "Agent::Delivery::UndeliverableWebhook: Agent paused".into(),
                );
            }
            Err(campfire_db::Error::Swarm(_)) => {
                return AttemptOutcome::Permanent(
                    "Agent::Delivery::UndeliverableWebhook: Managed board access denied".into(),
                );
            }
            Err(error) => return AttemptOutcome::Retry(error.to_string(), None),
        };
    let response = match post_committed_webhook(
        net,
        webhook.url.as_deref().unwrap_or(""),
        &secret,
        committed,
        || app.clock.now(),
    )
    .await
    {
        Ok(v) => v,
        Err(outcome) => return outcome,
    };
    let result = classify_response(
        response.status,
        response
            .headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok()),
        app.clock.now(),
    );
    if matches!(result, AttemptOutcome::Delivered)
        && let Some((room, message)) = sync
    {
        // Rails suppresses every sync-reply extraction/storage/broadcast error after a successful Agent POST.
        if let Err(error) = receive_sync_reply(app, event_id, &bot, &room, message, response).await
        {
            tracing::warn!(%error,"Agent webhook sync reply failed");
        }
    }
    result
}

async fn post_committed_webhook<F: FnOnce() -> jiff::Timestamp + Send>(
    net: &Network,
    url: &str,
    secret: &str,
    payload: Committed<Box<RawValue>>,
    now: F,
) -> std::result::Result<webhook::Posted, AttemptOutcome> {
    let body = serde_json::to_string(&payload)
        .map_err(|error| AttemptOutcome::Retry(error.to_string(), None))?;
    webhook::post_payload(net, url, body, |body| {
        Ok(rails_compat::webhook::smartfire_headers(
            Some(secret),
            body,
            now(),
        ))
    })
    .await
    .map_err(classify_error)
}
async fn receive_sync_reply(
    app: &App,
    event_id: i64,
    bot: &User,
    room: &Room,
    message: Message,
    response: webhook::Posted,
) -> anyhow::Result<()> {
    let reply = match webhook::reply(response.status, response.content_type, response.body)? {
        webhook::WebhookReply::None => return Ok(()),
        webhook::WebhookReply::Text(text) => {
            jobs::create_text_reply(app, room, bot, Some(message), text, Some(event_id)).await?
        }
        webhook::WebhookReply::Attachment(attachment) => {
            jobs::create_attachment_reply_for_event(
                app,
                room,
                bot,
                message,
                attachment,
                Some(event_id),
            )
            .await?
        }
    };
    jobs::broadcast_create(app, room, &reply).await
}
fn classify_error(error: webhook::WebhookError) -> AttemptOutcome {
    use crate::net::http::HttpError;
    use webhook::WebhookError;
    let (name, permanent) = match &error {
        WebhookError::Guard(crate::net::guard::GuardError::Violation(_)) => {
            ("RestrictedHTTP::Violation", true)
        }
        WebhookError::Guard(crate::net::guard::GuardError::Unresolvable) => {
            ("Surfguard::Unresolvable", true)
        }
        WebhookError::InvalidUrl(_) => ("URI::InvalidURIError", true),
        WebhookError::Http(HttpError::OpenTimeout) => ("Net::OpenTimeout", false),
        WebhookError::Http(HttpError::ReadTimeout) => ("Net::ReadTimeout", false),
        WebhookError::Http(HttpError::Io(e))
            if e.kind() == std::io::ErrorKind::ConnectionRefused =>
        {
            ("Errno::ECONNREFUSED", false)
        }
        _ => ("StandardError", false),
    };
    let detail = format!("{name}: {error}");
    if permanent {
        AttemptOutcome::Permanent(detail)
    } else {
        AttemptOutcome::Retry(detail, None)
    }
}
fn classify_response(status: u16, hint: Option<&str>, now: jiff::Timestamp) -> AttemptOutcome {
    if (200..300).contains(&status) {
        return AttemptOutcome::Delivered;
    }
    if status == 408 || status == 429 || status >= 500 {
        AttemptOutcome::Retry(
            format!(
                "Agent::Delivery::RetryableWebhookResponse: Webhook endpoint returned {status}"
            ),
            parse_retry_after(hint, now),
        )
    } else {
        AttemptOutcome::Permanent(format!(
            "Agent::Delivery::PermanentWebhookResponse: Webhook endpoint returned {status}"
        ))
    }
}
fn parse_retry_after(value: Option<&str>, now: jiff::Timestamp) -> Option<Duration> {
    let value = value?.trim();
    if value.is_empty() {
        return None;
    }
    let delay = if value.bytes().all(|b| b.is_ascii_digit()) {
        value.parse::<f64>().unwrap_or(f64::INFINITY)
    } else {
        let date = httpdate::parse_http_date(value).ok()?;
        let now = UNIX_EPOCH
            + Duration::from_secs_f64(
                now.as_second() as f64 + now.subsec_nanosecond() as f64 / 1e9,
            );
        date.duration_since(now)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    };
    Some(Duration::from_secs_f64(delay.clamp(0.0, 3600.0)))
}

#[cfg(test)]
#[test]
fn ws11_retry_after_and_response_policy_match_rails_vectors() {
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../vectors/agents_delivery_contract.json"
    ))
    .unwrap();
    let now = "2026-03-02T16:00:00Z".parse().unwrap();
    for case in vectors["responses"].as_array().unwrap() {
        let actual = classify_response(case["status"].as_u64().unwrap() as u16, Some("600"), now);
        match actual {
            AttemptOutcome::Delivered => assert_eq!(case["webhook_status"], "delivered"),
            AttemptOutcome::Permanent(error) => {
                assert_eq!(case["webhook_status"], "failed");
                assert_eq!(case["last_error"], error);
            }
            AttemptOutcome::Retry(error, wait) => {
                assert_eq!(case["webhook_status"], "pending");
                assert_eq!(case["last_error"], error);
                assert_eq!(case["next_delay"].as_f64(), wait.map(|d| d.as_secs_f64()));
            }
        }
    }
    for case in vectors["retry_after"].as_array().unwrap() {
        let wait = parse_retry_after(case["hint"].as_str(), now).unwrap_or(Duration::from_secs(3));
        assert_eq!(case["delay"].as_f64(), Some(wait.as_secs_f64()));
    }
}
