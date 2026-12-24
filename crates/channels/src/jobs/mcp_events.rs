//! Every delivery attempt claims the ledger and checks current access before signing.
use crate::{app::App, net::Network, queue::Registry};
use campfire_db::{
    Timestamp,
    models::{
        agent_delivery::AgentEvent,
        agent_event_access::event_scope,
        mcp_events::{self as domain, Category, DeliveryJob, DeliveryOutcome, Subscription},
        swarm::{
            SwarmError, boards,
            exposures::{Committed, Disclosure, Exposed, ExposureLog, ExposureSource},
            items::ItemSource,
        },
    },
};
use campfire_jobs::{Execution, JobKind, JobResult, Outcome, RetryPolicy};
use campfire_runtime::presenters::Presenter;
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue};

#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct Job(pub DeliveryJob);
impl campfire_db::Job for Job {
    const CLASS: &'static str = "Agent::McpEventDeliveryJob";
}
impl JobKind for Job {
    const QUEUE: &'static str = crate::queue::MCP_EVENTS_QUEUE;
    fn retry_policy() -> RetryPolicy {
        RetryPolicy::no_retries()
    }
}
pub(super) fn register(r: &mut Registry) {
    r.register(deliver);
}
async fn deliver(app: App, job: Job, _: Execution) -> JobResult {
    post_with_network(&app, job.0, &app.subscription_network).await?;
    Ok(Outcome::Done)
}
pub async fn post_with_network(app: &App, job: DeliveryJob, net: &Network) -> anyhow::Result<()> {
    let Some(delivery) = app.db.write(move |tx| domain::claim(tx, &job)).await? else {
        return Ok(());
    };
    let event_id = delivery.event_id;
    let (event, resolve) = app
        .db
        .read(move |conn| {
            let Some(event) = AgentEvent::find(conn, event_id)? else {
                return Ok((None, false));
            };
            let allowed = match event_scope(conn, &event)? {
                Some(scope) if scope.managed(conn)? => {
                    match boards::authorize_worker(
                        conn,
                        scope.room_id.expect("managed room"),
                        event.agent_id,
                    ) {
                        Ok(_) => true,
                        Err(campfire_db::Error::Swarm(_)) => false,
                        Err(error) => return Err(error),
                    }
                }
                Some(_) => true,
                None => false,
            };
            Ok((Some(event), allowed))
        })
        .await?;
    let access = match event {
        Some(event) if resolve => {
            app.agent_repositories
                .resolve_events(&app.db, event.agent_id, vec![event.id])
                .await?
        }
        _ => campfire_db::models::agent_payloads::RepositoryAccess::default(),
    };
    let d = delivery.clone();
    let state = app.clone();
    let prepared=app.db.write(move |tx| {
        let Some(s)=Subscription::find(tx.conn(),&d.subscription_id)? else {return Ok(None)};
        let pending: bool = tx.conn().query_row("SELECT EXISTS(SELECT 1 FROM mcp_event_deliveries WHERE id=? AND attempts=? AND status='pending')", rusqlite::params![d.id,d.attempts], |r| r.get(0))?;
        if !pending { return Ok(None) }
        if campfire_db::Agent::find(tx.conn(),s.agent_id)?.is_some_and(|a|a.paused()) {domain::suppress(tx,&d)?;return Ok(None)}
        if s.refresh_before<=tx.now() {domain::expire(tx,&d)?;return Ok(None)}
        if !domain::principal_live(tx.conn(),s.credential_id,tx.now(),&tx.env().default_url_origin)? {
            domain::finish(tx,&d,DeliveryOutcome::Terminate(domain::Termination::AccessRevoked))?;
            return Ok(None);
        }
        if !campfire_db::models::agent_event_access::delivery_authorized(tx.conn(),d.event_id)? {domain::suppress(tx,&d)?;return Ok(None)}
        let Some(event)=AgentEvent::find(tx.conn(),d.event_id)? else {domain::suppress(tx,&d)?;return Ok(None)};
        let Some(scope) = event_scope(tx.conn(), &event)? else {
            domain::suppress(tx, &d)?;
            return Ok(None);
        };
        let (room_id, thread_id) = (scope.room_id, scope.thread_id);
        let managed = match room_id {
            Some(id) if scope.managed(tx.conn())? => {
                match boards::authorize_worker(tx.conn(), id, s.agent_id) {
                    Ok(_) => true,
                    Err(campfire_db::Error::Swarm(
                        SwarmError::Forbidden | SwarmError::AgentPaused,
                    )) => {
                        domain::suppress(tx, &d)?;
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
            }
            _ => false,
        };
        let cached = d.body.as_ref().map(|body| serde_json::from_str::<serde_json::Value>(body)
            .map_err(|e| campfire_db::Error::Other(e.to_string()))).transpose()?;
        let mut event = event;
        // Polling acknowledgement does not change the occurrence owed to this webhook.
        if event.outcome.as_deref() == Some("acknowledged")
            && let Some(outcome) = cached.as_ref().and_then(|body| body["data"]["outcome"].as_str())
        {
            event.outcome = Some(outcome.to_owned());
        }
        let mut presenter=Presenter::new(tx.conn(),&state,None);
        presenter.cache_base_url=Some(tx.env().default_url_origin.clone());
        presenter.current_user_id=Some(campfire_db::Agent::find(tx.conn(),s.agent_id)?.expect("live agent").user_id);
        presenter.use_viewer_zone(presenter.current_user_id.expect("agent viewer"))?;
        let Some(data)=campfire_db::models::agent_event_polling::event_payload(tx.conn(),&event,tx.now(),&access,|m|presenter.agent_message_payload(m))? else {domain::suppress(tx,&d)?;return Ok(None)};
        if cached.as_ref().is_some_and(|body| body["data"] != data) {
            domain::suppress_access_changed(tx, &d)?;
            return Ok(None);
        }
        let body = match d.body.clone() {
            Some(body) => {
                let cursor = domain::delivery_cursor(tx.conn(), &s.id, Some(d.id))?;
                let mut cached = cached.expect("parsed cached body");
                let previous = cached["cursor"].as_str().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
                // Replay can add earlier obligations. Only lower the cursor; event data and ID stay immutable.
                if cursor < previous {
                    cached["cursor"] = json!(cursor.to_string());
                    let body = cached.to_string();
                    if tx.conn().execute("UPDATE mcp_event_deliveries SET body=? WHERE id=? AND attempts=? AND status='pending'", rusqlite::params![body,d.id,d.attempts])? == 0 { return Ok(None) }
                    body
                } else {
                    body
                }
            },
            None => {
                let cursor=domain::delivery_cursor(tx.conn(),&s.id,Some(d.id))?;
                let body=json!({"eventId":d.webhook_id,"name":event.event_type,"timestamp":event.created_at.jiff().to_string(),"data":data,"cursor":cursor.to_string()}).to_string();
                if !campfire_app::integrations::mcp_events::body_fits(&body) {domain::finish(tx,&d,DeliveryOutcome::Permanent(Category::Http4xx))?;return Ok(None)}
                if tx.conn().execute("UPDATE mcp_event_deliveries SET body=? WHERE id=? AND attempts=? AND status='pending'", rusqlite::params![body,d.id,d.attempts])? == 0 { return Ok(None) }
                body
            }
        };
        let raw = RawValue::from_string(body.clone())
            .map_err(|error| campfire_db::Error::Other(error.to_string()))?;
        let disclosures = if managed {
            vec![Disclosure {
                room_id: room_id.expect("managed room"),
                thread_id,
                source_kind: ItemSource::Event,
                source_id: format!("mcp-webhook:delivery:{}", d.id),
                body,
            }]
        } else {
            Vec::new()
        };
        Ok(Some((s, Exposed::new(raw, disclosures))))
    }).await?;
    let Some((subscription, exposed)) = prepared else {
        return Ok(());
    };
    let committed = match ExposureLog::commit_batch(
        &app.db,
        subscription.agent_id,
        ExposureSource::Webhook,
        exposed,
    )
    .await
    {
        Ok(committed) => committed,
        Err(campfire_db::Error::Swarm(SwarmError::Forbidden | SwarmError::AgentPaused)) => {
            app.db
                .write(move |tx| domain::suppress(tx, &delivery))
                .await?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let secret = app.ar_encryption.decrypt(&subscription.secret)?;
    let now = Timestamp::from_jiff(app.clock.now());
    let previous = subscription
        .previous_secret
        .as_ref()
        .filter(|_| {
            subscription
                .previous_secret_expires_at
                .is_some_and(|t| t > now)
        })
        .map(|s| app.ar_encryption.decrypt(s))
        .transpose()?;
    let result = post_committed_mcp_event(
        net,
        &subscription.url,
        campfire_app::integrations::mcp_events::Signing {
            secret: &secret,
            previous: previous.as_deref(),
            id: &delivery.webhook_id,
            subscription: Some(&subscription.id),
        },
        committed,
        || app.clock.now(),
    )
    .await?;
    let outcome = campfire_app::integrations::mcp_events::outcome(&result, app.clock.now());
    app.db
        .write(move |tx| domain::finish(tx, &delivery, outcome))
        .await?;
    Ok(())
}

async fn post_committed_mcp_event<F: Fn() -> jiff::Timestamp + Send + Sync>(
    net: &Network,
    url: &str,
    signing: campfire_app::integrations::mcp_events::Signing<'_>,
    payload: Committed<Box<RawValue>>,
    now: F,
) -> anyhow::Result<
    std::result::Result<
        crate::integrations::webhook::Posted,
        crate::integrations::webhook::WebhookError,
    >,
> {
    let body = serde_json::to_string(&payload)?;
    Ok(campfire_app::integrations::mcp_events::post(net, url, signing, body, now).await)
}
