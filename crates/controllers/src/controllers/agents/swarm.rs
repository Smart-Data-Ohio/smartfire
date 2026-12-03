//! REST and MCP adapters for managed board workers.
use std::{sync::Arc, time::Duration};

use campfire_db::{
    Connection, Timestamp,
    models::{
        agent_access,
        agent_service::ServiceResult,
        swarm::{
            Committed, SwarmError,
            acts::{self, RequestSubmission},
            boards,
            budgets::{self, UsageSubmission},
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
    Request,
    Usage,
}

impl Operation {
    fn action_name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Claim => "claim",
            Self::Renew => "renew",
            Self::Release => "release",
            Self::Report => "report",
            Self::Request => "request",
            Self::Usage => "usage",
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

pub async fn request(c: &mut Ctx) -> Result {
    rest(c, Operation::Request).await
}

pub async fn usage(c: &mut Ctx) -> Result {
    rest(c, Operation::Usage).await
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
                    let (payload, recorded) = if matches!(operation, Operation::Renew) {
                        let lease = leases::renew(tx, id, agent_id, &fence, &key)?;
                        let recorded = json!({
                            "task_id": lease.task_id,
                            "attempt": lease.attempt,
                            "generation": lease.generation,
                            "until_ms": lease.until_ms,
                            "deadline_ms": lease.deadline_ms,
                        });
                        let payload = serde_json::to_value(lease)
                            .map_err(|error| campfire_db::Error::Other(error.to_string()))?;
                        (payload, Some(recorded))
                    } else {
                        leases::release(tx, id, agent_id, &fence, &key)?;
                        (json!({"released": true}), None)
                    };
                    let board = tasks::board_for_task(tx.conn(), id)?;
                    let disclosures = recorded
                        .into_iter()
                        .map(|recorded| {
                            Disclosure::json(
                                board,
                                Some(id),
                                ItemSource::Act,
                                format!("swarm-renew:{id}"),
                                &recorded,
                            )
                        })
                        .collect();
                    Ok((board, Exposed::new(payload, disclosures)))
                })
                .await;
            match result {
                Ok((board, exposed)) => {
                    if matches!(operation, Operation::Release) {
                        app.work_wake.wake(board);
                    }
                    app.broadcasts.board_automations_changed(board);
                    super::commit_read_result(c, agent_id, exposed, 200).await
                }
                Err(error) => response::<Value>(Err(error)),
            }
        }
        Operation::Request | Operation::Usage => {
            let act = match Act::parse(c, operation, args) {
                Ok(act) => act,
                Err(error) => return response::<Value>(Err(error.into())),
            };
            let key = signing_key(app);
            let work_wake = app.work_wake.clone();
            let broadcasts = app.broadcasts.clone();
            let result = db
                .write_durable(move |tx| {
                    worker.verify(tx.conn(), tx.now(), &tx.env().default_url_origin)?;
                    let (exposed, status) = match act {
                        Act::Request(submission) => {
                            match acts::request(tx, id, agent_id, &key, &submission)? {
                                Ok(accepted) => accepted,
                                Err(denial) => return Ok(Err(denial)),
                            }
                        }
                        Act::Usage(submission) => (
                            budgets::record_usage(tx, id, agent_id, &key, &submission)?,
                            200,
                        ),
                    };
                    let board = tasks::board_for_task(tx.conn(), id)?;
                    tx.on_commit_success(move || {
                        work_wake.wake(board);
                        broadcasts.board_automations_changed(board);
                    });
                    Ok(Ok((exposed, status)))
                })
                .await;
            match result {
                Ok(Ok((exposed, status))) => {
                    super::commit_read_result(c, agent_id, exposed, status).await
                }
                Ok(Err(denial)) => Ok(denial),
                Err(error) => response::<Value>(Err(error)),
            }
        }
        Operation::Report => {
            let submission = match report_submission(c, args) {
                Ok(submission) => submission,
                Err(error) => return response::<Value>(Err(error.into())),
            };
            let key = signing_key(app);
            let work_wake = app.work_wake.clone();
            let broadcasts = app.broadcasts.clone();
            let result = db
                .write_durable(move |tx| {
                    worker.verify(tx.conn(), tx.now(), &tx.env().default_url_origin)?;
                    let exposed = reports::submit_exposed(tx, id, agent_id, &key, &submission)?;
                    let board = tasks::board_for_task(tx.conn(), id)?;
                    tx.on_commit_success(move || {
                        work_wake.wake(board);
                        broadcasts.board_automations_changed(board);
                    });
                    Ok(exposed)
                })
                .await;
            match result {
                Ok(exposed) => super::commit_read_result(c, agent_id, exposed, 200).await,
                Err(error) => response::<Value>(Err(error)),
            }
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
    let key = idempotency_key(c, args.idempotency_key.as_deref())?;
    Ok(ReportSubmission {
        fence: args.fence,
        kind: args.kind,
        body: args.body,
        evidence: args.evidence,
        idempotency_key: key,
    })
}

enum Act {
    Request(RequestSubmission),
    Usage(UsageSubmission),
}

impl Act {
    fn parse(
        c: &Ctx,
        operation: Operation,
        mut args: Value,
    ) -> std::result::Result<Self, SwarmError> {
        let fields = args
            .as_object_mut()
            .ok_or(SwarmError::Invalid(operation.action_name()))?;
        let body = fields
            .get("idempotency_key")
            .filter(|value| !value.is_null())
            .map(|value| value.as_str().ok_or(SwarmError::Invalid("idempotency_key")))
            .transpose()?;
        let key = idempotency_key(c, body)?;
        fields.insert("idempotency_key".into(), Value::String(key));
        match operation {
            Operation::Request => serde_json::from_value(args).map(Self::Request),
            Operation::Usage => serde_json::from_value(args).map(Self::Usage),
            _ => unreachable!("only request and usage are parsed here"),
        }
        .map_err(|_| SwarmError::Invalid(operation.action_name()))
    }
}

fn idempotency_key(c: &Ctx, body: Option<&str>) -> std::result::Result<String, SwarmError> {
    let mut keys = c.request.headers.get_all("idempotency-key").iter();
    let header = keys
        .next()
        .map(|key| {
            key.to_str()
                .map_err(|_| SwarmError::Invalid("idempotency_key"))
        })
        .transpose()?;
    if keys.next().is_some() || matches!((header, body), (Some(a), Some(b)) if a != b) {
        return Err(SwarmError::Invalid("idempotency_key"));
    }
    header
        .or(body)
        .filter(|key| !key.trim().is_empty())
        .map(str::to_owned)
        .ok_or(SwarmError::Invalid("idempotency_key"))
}
