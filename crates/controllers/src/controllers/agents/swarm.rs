//! REST and MCP adapters for managed board workers.
use std::{sync::Arc, time::Duration};

use campfire_db::{
    Connection, Timestamp,
    models::{
        agent_access,
        agent_service::ServiceResult,
        swarm::{
            Committed, SwarmError, boards,
            domain::{Evidence, ReportKind},
            exposures::{Disclosure, Exposed, ExposureLog, ExposureSource},
            items::ItemSource,
            leases::{self, Claim},
            now_ms,
            reports::{self, ReportSubmission},
            tasks,
        },
    },
};
use campfire_kit::{Ctx, Param, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep_until};

use super::{agent_api, concerns, render_result};
use crate::app::{App, AppCtx};
use crate::concerns::CurrentAgent;
use crate::controllers::presenters::page::db_error;

const MAX_WAIT_SECONDS: u64 = 25;
// Leave time for the authorization read to finish within a second of a remote commit.
const RECHECK: Duration = Duration::from_millis(750);

#[derive(Clone, Copy)]
pub(super) enum Operation {
    List,
    Claim,
    Renew,
    Release,
    Report,
}

impl Operation {
    fn action_name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Claim => "claim",
            Self::Renew => "renew",
            Self::Release => "release",
            Self::Report => "report",
        }
    }
}

pub async fn list(c: &mut Ctx) -> Result {
    rest(c, Operation::List).await
}

pub async fn claim(c: &mut Ctx) -> Result {
    rest(c, Operation::Claim).await
}

pub async fn renew(c: &mut Ctx) -> Result {
    rest(c, Operation::Renew).await
}

pub async fn release(c: &mut Ctx) -> Result {
    rest(c, Operation::Release).await
}

pub async fn report(c: &mut Ctx) -> Result {
    rest(c, Operation::Report).await
}

async fn rest(c: &mut Ctx, operation: Operation) -> Result {
    c.params.insert("format", Param::Str("json".into()));
    agent_api::no_store(c);
    let identity = agent_api::require_token(c, true).await?;
    agent_api::throttle(c, 120, "agents/swarm", operation.action_name())?;
    let id = c
        .path_params
        .get("id")
        .and_then(Param::as_str)
        .and_then(|value| value.parse().ok())
        .unwrap_or_default();
    let mut args = c.request_params.to_json();
    if matches!(operation, Operation::Claim)
        && args.get("wait_seconds").is_none()
        && let Some(wait) = c.query_params.get("wait_seconds")
    {
        args["wait_seconds"] = wait.to_json();
    }
    let result = execute(c, identity, operation, id, args).await?;
    render_result(c, result)
}

#[derive(Clone)]
struct Worker {
    identity: CurrentAgent,
    bearer: Arc<str>,
}

impl Worker {
    fn verify(&self, conn: &Connection, now: Timestamp, origin: &str) -> campfire_db::Result<()> {
        let current = agent_access::verify_identity(conn, &self.bearer, now, origin)?
            .filter(|current| {
                !current.oauth
                    && current.agent_id == self.identity.agent_id
                    && current.credential_id == self.identity.credential_id
            })
            .ok_or(SwarmError::Forbidden)?;
        if current.paused {
            return Err(SwarmError::AgentPaused.into());
        }
        Ok(())
    }
}

pub(super) async fn execute(
    c: &Ctx,
    identity: CurrentAgent,
    operation: Operation,
    id: i64,
    args: Value,
) -> Result<ServiceResult> {
    if id <= 0 {
        return response::<Value>(Err(SwarmError::Invalid("id").into()));
    }
    let app = c.app();
    let worker = Worker {
        identity,
        bearer: concerns::agent_bearer_secret(c.request.header("authorization"))
            .expect("authenticated Bearer credential")
            .into(),
    };
    let agent_id = identity.agent_id;
    let db = &app.db;
    match operation {
        Operation::List => {
            let clock = app.clock.clone();
            let origin = db.env().default_url_origin.clone();
            let result = db
                .read_snapshot(move |conn| {
                    let now = Timestamp::from_jiff(clock.now());
                    worker.verify(conn, now, &origin)?;
                    boards::authorize_worker(conn, id, agent_id)?;
                    let tasks = tasks::list(conn, id, now_ms(now))?;
                    let disclosures = tasks
                        .iter()
                        .map(|task| {
                            let body = serde_json::to_string(task)
                                .map_err(|e| campfire_db::Error::Other(e.to_string()))?;
                            Ok(Disclosure {
                                room_id: id,
                                thread_id: Some(task.task_id),
                                source_kind: ItemSource::Thread,
                                source_id: format!("managed:task:{}", task.task_id),
                                body,
                            })
                        })
                        .collect::<campfire_db::Result<_>>()?;
                    Ok(Exposed::new(Tasks { tasks }, disclosures))
                })
                .await;
            let committed = match result {
                Ok(exposed) => {
                    ExposureLog::commit_batch(db, agent_id, ExposureSource::Read, exposed).await
                }
                Err(error) => Err(error),
            };
            response(committed)
        }
        Operation::Claim => {
            let seconds = match wait_seconds(&args) {
                Ok(seconds) => seconds,
                Err(error) => return response::<Value>(Err(error.into())),
            };
            let deadline = Instant::now() + Duration::from_secs(seconds);
            let deadline = c
                .current::<campfire_kit::front::WriteDeadline>()
                .map_or(deadline, |front| {
                    deadline.min(front.started + (front.end - front.started).mul_f64(0.8))
                });
            let result = claim_available(app, worker, id, deadline).await;
            response(result.map(|claim| Claimed { claim }))
        }
        Operation::Renew | Operation::Release => {
            let Some(fence) = args["fence"].as_str().filter(|fence| !fence.is_empty()) else {
                return response::<Value>(Err(SwarmError::Invalid("fence").into()));
            };
            let fence = fence.to_owned();
            let key = signing_key(app);
            let result = db
                .write_durable(move |tx| {
                    worker.verify(tx.conn(), tx.now(), &tx.env().default_url_origin)?;
                    let payload = if matches!(operation, Operation::Renew) {
                        serde_json::to_value(leases::renew(tx, id, agent_id, &fence, &key)?)
                            .map_err(|e| campfire_db::Error::Other(e.to_string()))?
                    } else {
                        leases::release(tx, id, agent_id, &fence, &key)?;
                        json!({"released": true})
                    };
                    Ok((tasks::board_for_task(tx.conn(), id)?, payload))
                })
                .await;
            response(result.map(|(board, payload)| {
                if matches!(operation, Operation::Release) {
                    app.work_wake.wake(board);
                }
                app.broadcasts.board_automations_changed(board);
                payload
            }))
        }
        Operation::Report => {
            let submission = match report_submission(c, args) {
                Ok(submission) => submission,
                Err(error) => return response::<Value>(Err(error.into())),
            };
            let key = signing_key(app);
            let result = db
                .write_durable(move |tx| {
                    worker.verify(tx.conn(), tx.now(), &tx.env().default_url_origin)?;
                    let receipt = reports::submit(tx, id, agent_id, &key, &submission)?;
                    let board = match tasks::board_for_task(tx.conn(), id) {
                        Ok(board) => Some(board),
                        Err(campfire_db::Error::RecordNotFound(_)) => None,
                        Err(error) => return Err(error),
                    };
                    Ok((board, receipt))
                })
                .await;
            response(result.map(|(board, receipt)| {
                if let Some(board) = board {
                    app.work_wake.wake(board);
                    app.broadcasts.board_automations_changed(board);
                }
                receipt
            }))
        }
    }
}

#[derive(Serialize)]
struct Tasks {
    tasks: Vec<tasks::TaskSummary>,
}

#[derive(Serialize)]
struct Claimed {
    claim: Option<Committed<Claim>>,
}

fn response<T: Serialize>(result: campfire_db::Result<T>) -> Result<ServiceResult> {
    match result {
        Ok(payload) => Ok(ServiceResult::ok(
            serde_json::to_value(payload).map_err(campfire_kit::Error::internal)?,
            200,
        )),
        Err(campfire_db::Error::Swarm(error)) => {
            Ok(ServiceResult::fail(error.code(), error.status()))
        }
        Err(error) => Err(db_error(error)),
    }
}

fn wait_seconds(args: &Value) -> std::result::Result<u64, SwarmError> {
    let Some(value) = args.get("wait_seconds") else {
        return Ok(0);
    };
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|seconds| *seconds <= MAX_WAIT_SECONDS)
        .ok_or(SwarmError::Invalid("wait_seconds"))
}

fn signing_key(app: &App) -> Vec<u8> {
    app.secrets
        .key_generator
        .generate_key("smartfire swarm lease", 32)
}

async fn claim_available(
    app: &App,
    worker: Worker,
    board_id: i64,
    deadline: Instant,
) -> campfire_db::Result<Option<Committed<Claim>>> {
    let mut wake = app.work_wake.subscribe(board_id);
    let mut enrollment = None;
    let agent_id = worker.identity.agent_id;
    loop {
        let next_check = Instant::now() + RECHECK;
        let reader = worker.clone();
        let clock = app.clock.clone();
        let origin = app.db.env().default_url_origin.clone();
        let permit = app.work_wake.check_permit().await;
        let (generation, ready) = app
            .db
            .read_snapshot(move |conn| {
                // The blocking read can outlive a cancelled request.
                let _permit = permit;
                let now = Timestamp::from_jiff(clock.now());
                reader.verify(conn, now, &origin)?;
                leases::readiness(conn, board_id, agent_id, now_ms(now))
            })
            .await?;
        if enrollment.is_some_and(|previous| previous != generation) {
            return Err(SwarmError::Forbidden.into());
        }
        enrollment = Some(generation);
        if ready {
            let writer = worker.clone();
            let key = signing_key(app);
            let result = app
                .db
                .write_durable(move |tx| {
                    writer.verify(tx.conn(), tx.now(), &tx.env().default_url_origin)?;
                    if boards::authorize_worker(tx.conn(), board_id, agent_id)? != generation {
                        return Err(SwarmError::Forbidden.into());
                    }
                    leases::claim(tx, board_id, agent_id, &key)
                })
                .await?;
            if let Some(exposed) = result {
                app.broadcasts.board_automations_changed(board_id);
                return ExposureLog::commit_batch(
                    &app.db,
                    agent_id,
                    ExposureSource::Claim,
                    exposed,
                )
                .await
                .map(Some);
            }
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        tokio::select! {
            _ = wake.changed() => {},
            _ = sleep_until(deadline.min(next_check)) => {},
        }
    }
}

#[derive(Deserialize)]
struct ReportArgs {
    fence: String,
    kind: ReportKind,
    body: String,
    evidence: Option<Evidence>,
    idempotency_key: Option<String>,
}

fn report_submission(c: &Ctx, args: Value) -> std::result::Result<ReportSubmission, SwarmError> {
    let args: ReportArgs =
        serde_json::from_value(args).map_err(|_| SwarmError::Invalid("report"))?;
    let mut keys = c.request.headers.get_all("idempotency-key").iter();
    let header = keys
        .next()
        .map(|key| {
            key.to_str()
                .map_err(|_| SwarmError::Invalid("idempotency_key"))
        })
        .transpose()?;
    if keys.next().is_some()
        || matches!((header, args.idempotency_key.as_deref()), (Some(a), Some(b)) if a != b)
    {
        return Err(SwarmError::Invalid("idempotency_key"));
    }
    let key = header
        .or(args.idempotency_key.as_deref())
        .filter(|key| !key.trim().is_empty())
        .ok_or(SwarmError::Invalid("idempotency_key"))?;
    Ok(ReportSubmission {
        fence: args.fence,
        kind: args.kind,
        body: args.body,
        evidence: args.evidence,
        idempotency_key: key.to_owned(),
    })
}
