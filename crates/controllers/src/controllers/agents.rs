//! Thin JSON adapters for WS11's shared services. Rails agents/* controllers are
//! the reference; the MCP adapter uses the same operations and minute buckets.
use campfire_db::models::{
    agent_delivery::AgentEvent,
    agent_event_access, agent_event_polling,
    agent_payloads::RepositoryAccess,
    agent_service::{OperationResult, ServiceResult},
    swarm::{
        SwarmError, boards,
        exposures::{Committed, Disclosure, Exposed, ExposureLog, ExposureSource},
        items::ItemSource,
    },
};
use campfire_kit::{Ctx, Param, Result, StatusCode, format, halt};
use serde::Serialize;
use serde_json::{Value, json};

use super::presenters::page::db_error;
// Reviewed human agent pages alongside the REST/MCP service adapters.
pub mod approvals;
pub mod conversations;
mod event_stream;
mod id_args;
pub use event_stream::event_stream;
pub mod integrations;
pub mod mcp;
pub mod pending;
mod pins;
mod polls;
mod reactions;
mod reads;
pub mod swarm;
mod work_writes;

pub async fn me(c: &mut Ctx) -> Result {
    concerns::before_actions(c, concerns::Before::default().allow_agent_access()).await?;
    agent_api::no_store(c);
    let user_id = concerns::require_current_user(c)?.id;
    let now = campfire_db::Timestamp::from_jiff(c.now());
    let payload = c
        .app()
        .db
        .read(move |conn| {
            campfire_db::Agent::for_user(conn, user_id)?
                .map(|agent| profile_payload(conn, &agent, now))
                .transpose()
        })
        .await
        .map_err(db_error)?;
    Ok(match payload {
        Some(payload) => c.render(StatusCode::OK, &format::JSON, payload.to_string()),
        None => c.head(StatusCode::NOT_FOUND),
    })
}

pub async fn update_me(c: &mut Ctx) -> Result {
    concerns::before_actions(c, concerns::Before::default().allow_agent_access()).await?;
    agent_api::no_store(c);
    let Some(identity) = c
        .current::<concerns::CurrentAgent>()
        .copied()
        .filter(|_| concerns::authenticated_by(c) == concerns::AuthenticatedBy::AgentToken)
    else {
        return Ok(c.render(
            StatusCode::FORBIDDEN,
            &format::JSON,
            json!({"error":"Forbidden: Bearer agent token required"}).to_string(),
        ));
    };
    let status = field(c, "status");
    let note = field(c, "status_note");
    let presence = field(c, "working_presence");
    let result = c
        .app()
        .db
        .write(move |tx| {
            let mut agent = campfire_db::Agent::find(tx.conn(), identity.agent_id)?
                .ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
            if let Some(status) = status {
                agent.status = attribute_string(Some(&status)).unwrap_or_default();
            }
            if let Some(note) = note {
                agent.status_note = attribute_string(Some(&note));
            }
            if let Some(presence) = presence {
                let text = text(Some(&presence));
                agent.assign_working_presence(text.as_deref(), tx.now());
            }
            match agent.save(tx) {
                Ok(()) => Ok(ServiceResult::ok(
                    profile_payload(tx.conn(), &agent, tx.now())?,
                    200,
                )),
                Err(campfire_db::Error::RecordInvalid(errors)) => Ok(ServiceResult::fail(
                    campfire_db::slash_commands::sentence(errors.full_messages()),
                    422,
                )),
                Err(error) => Err(error),
            }
        })
        .await
        .map_err(db_error)?;
    render_result(c, result)
}

fn profile_payload(
    conn: &campfire_db::Connection,
    agent: &campfire_db::Agent,
    now: campfire_db::Timestamp,
) -> campfire_db::Result<Value> {
    let name = campfire_db::User::find_by_id(conn, agent.user_id)?
        .ok_or(campfire_db::Error::RecordNotFound("User"))?
        .display_name()
        .to_owned();
    let owner = agent
        .owner_id
        .map(|id| campfire_db::User::find_by_id(conn, id))
        .transpose()?
        .flatten()
        .map(|user| json!({"id":user.id,"name":user.display_name()}));
    let mut payload = json!({"id":agent.id,"kind":agent.kind.name(),"name":name,"user_id":agent.user_id,"owner":owner,"provider":agent.provider,"runtime":agent.runtime,"description":agent.description,"status":agent.status,"status_note":agent.status_note,"status_changed_at":agent.status_changed_at.map(json_time),"last_seen_at":agent.last_seen_at.map(json_time),"working_presence":agent.working_presence_text(now)});
    payload
        .as_object_mut()
        .unwrap()
        .retain(|_, value| !value.is_null());
    Ok(payload)
}
fn json_time(time: campfire_db::Timestamp) -> String {
    format!(
        "{}.{:03}Z",
        time.jiff().strftime("%Y-%m-%dT%H:%M:%S"),
        time.subsec_microsecond() / 1000
    )
}
use crate::app::AppCtx;
use crate::concerns::{self, agent_api};

pub async fn events(c: &mut Ctx) -> Result {
    let identity = agent_api::require_token(c, false).await?;
    ensure_events(c, identity.agent_id).await?;
    agent_api::throttle(c, 120, "agents/events", "index")?;
    agent_api::no_store(c);
    let committed = match EventPolling::for_request(c)?
        .page(
            identity.agent_id,
            field(c, "since"),
            field(c, "limit"),
            ExposureSource::Poll,
        )
        .await
    {
        Ok(committed) => committed,
        Err(PageError::Swarm(error)) => {
            return render_result(c, ServiceResult::fail(error.code(), error.status()));
        }
        Err(PageError::Kit(error)) => return Err(error),
    };
    let page = serialize_committed_value(committed)?;
    c.set_header("x-smartfire-next-since", &page["next_since"].to_string());
    let payload = if c.param_str("envelope") == Some("1") {
        page
    } else {
        page["events"].clone()
    };
    Ok(c.render(StatusCode::OK, &format::JSON, payload.to_string()))
}

pub async fn poll(
    c: &Ctx,
    agent_id: i64,
    since: Option<Value>,
    limit: Option<Value>,
) -> Result<ServiceResult> {
    mcp_poll_result(
        EventPolling::for_request(c)?
            .page(agent_id, since, limit, ExposureSource::Poll)
            .await,
    )
}

fn mcp_poll_result(
    page: std::result::Result<Committed<Value>, PageError>,
) -> Result<ServiceResult> {
    match page {
        Ok(committed) => committed_service_result(committed, 200),
        Err(PageError::Swarm(error)) => Ok(ServiceResult::fail(error.code(), error.status())),
        Err(PageError::Kit(error)) => Err(error),
    }
}

#[cfg(test)]
#[test]
fn swarm_mcp_poll_preserves_exposure_admission_denials() {
    for error in [
        SwarmError::Forbidden,
        SwarmError::AgentPaused,
        SwarmError::Conflict,
    ] {
        let (code, status) = (error.code(), error.status());
        let result = mcp_poll_result(Err(PageError::Swarm(error))).unwrap();
        assert_eq!(result.error.as_deref(), Some(code));
        assert_eq!(result.status, status);
        assert!(result.payload.is_none());
    }
}

async fn commit_operation(
    c: &Ctx,
    agent_id: i64,
    result: OperationResult,
) -> Result<ServiceResult> {
    match result {
        Ok(Ok((exposed, status))) => commit_read_result(c, agent_id, exposed, status).await,
        Ok(Err(denial)) => Ok(denial),
        Err(campfire_db::Error::Swarm(error)) => {
            Ok(ServiceResult::fail(error.code(), error.status()))
        }
        Err(error) => Err(db_error(error)),
    }
}

pub(super) async fn commit_read_result<T: Serialize + Send + 'static>(
    c: &Ctx,
    agent_id: i64,
    exposed: Exposed<T>,
    status: u16,
) -> Result<ServiceResult> {
    match ExposureLog::commit_batch(&c.app().db, agent_id, ExposureSource::Read, exposed).await {
        Ok(committed) => committed_service_result(committed, status),
        Err(campfire_db::Error::Swarm(error)) => {
            Ok(ServiceResult::fail(error.code(), error.status()))
        }
        Err(error) => Err(db_error(error)),
    }
}

fn committed_service_result<T: Serialize>(
    committed: Committed<T>,
    status: u16,
) -> Result<ServiceResult> {
    Ok(ServiceResult::ok(
        serialize_committed_value(committed)?,
        status,
    ))
}

pub(super) fn serialize_committed_value<T: Serialize>(committed: Committed<T>) -> Result<Value> {
    serde_json::to_value(&committed).map_err(campfire_kit::Error::internal)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RoomPolicy {
    Unmanaged,
    ManagedAllowed,
    ManagedDenied,
}

pub(super) fn room_policy(
    conn: &campfire_db::Connection,
    cache: &mut std::collections::HashMap<i64, RoomPolicy>,
    room_id: Option<i64>,
    agent_id: i64,
) -> campfire_db::Result<RoomPolicy> {
    let Some(room_id) = room_id else {
        return Ok(RoomPolicy::Unmanaged);
    };
    if let Some(policy) = cache.get(&room_id).copied() {
        return Ok(policy);
    }
    let policy = if !boards::is_enabled(conn, room_id)? {
        RoomPolicy::Unmanaged
    } else {
        match boards::authorize_worker(conn, room_id, agent_id) {
            Ok(_) => RoomPolicy::ManagedAllowed,
            Err(campfire_db::Error::Swarm(SwarmError::Forbidden)) => RoomPolicy::ManagedDenied,
            Err(error) => return Err(error),
        }
    };
    cache.insert(room_id, policy);
    Ok(policy)
}

enum PageError {
    Swarm(SwarmError),
    Kit(campfire_kit::Error),
}

impl PageError {
    fn into_kit(self) -> campfire_kit::Error {
        match self {
            Self::Swarm(error) => db_error(error.into()),
            Self::Kit(error) => error,
        }
    }
}

struct PollEntry {
    event: AgentEvent,
    room_id: Option<i64>,
    thread_id: Option<i64>,
    managed: bool,
}

struct ScannedPollPage {
    entries: Vec<PollEntry>,
    next_since: i64,
    any_managed: bool,
}

fn scan_poll_page(
    conn: &campfire_db::Connection,
    agent_id: i64,
    since_id: i64,
    page_limit: Option<i64>,
) -> campfire_db::Result<ScannedPollPage> {
    let target = page_limit.unwrap_or(50).clamp(1, 100) as usize;
    let mut scan_since = since_id;
    let mut next_since = since_id;
    let mut entries = Vec::new();
    let mut any_managed = false;
    let mut policies = std::collections::HashMap::new();
    while entries.len() < target {
        let fetch_limit = if any_managed { 100 } else { target as i64 };
        let batch =
            agent_event_access::readable_page(conn, agent_id, scan_since, Some(fetch_limit))?;
        if batch.is_empty() {
            break;
        }
        let exhausted = batch.len() < fetch_limit as usize;
        for event in batch {
            scan_since = event.id;
            let Some(scope) = agent_event_access::event_scope(conn, &event)? else {
                any_managed = true;
                next_since = event.id;
                continue;
            };
            let (room_id, thread_id) = (scope.room_id, scope.thread_id);
            let policy = if scope.swarm_review {
                match boards::authorize_worker(conn, room_id.expect("scoped review"), agent_id) {
                    Ok(_) => RoomPolicy::ManagedAllowed,
                    Err(campfire_db::Error::Swarm(SwarmError::Forbidden)) => {
                        RoomPolicy::ManagedDenied
                    }
                    Err(error) => return Err(error),
                }
            } else {
                room_policy(conn, &mut policies, room_id, agent_id)?
            };
            match policy {
                RoomPolicy::Unmanaged => {
                    next_since = event.id;
                    entries.push(PollEntry {
                        event,
                        room_id,
                        thread_id,
                        managed: false,
                    });
                }
                RoomPolicy::ManagedAllowed => {
                    any_managed = true;
                    next_since = event.id;
                    entries.push(PollEntry {
                        event,
                        room_id,
                        thread_id,
                        managed: true,
                    });
                }
                RoomPolicy::ManagedDenied => {
                    any_managed = true;
                    next_since = event.id;
                }
            }
            if entries.len() >= target {
                break;
            }
        }
        if exhausted {
            break;
        }
    }
    Ok(ScannedPollPage {
        entries,
        next_since,
        any_managed,
    })
}

fn render_managed_poll_entries(
    presenter: &super::presenters::Presenter<'_>,
    entries: &[PollEntry],
    now: campfire_db::Timestamp,
    access: &RepositoryAccess,
) -> campfire_db::Result<(Vec<Value>, Vec<Disclosure>)> {
    let mut payloads = Vec::with_capacity(entries.len());
    let mut disclosures = Vec::new();
    for entry in entries {
        if let Some(payload) = agent_event_polling::event_payload(
            presenter.conn,
            &entry.event,
            now,
            access,
            |message| presenter.agent_message_payload(message),
        )? {
            if entry.managed {
                disclosures.push(Disclosure {
                    room_id: entry.room_id.expect("managed poll event room"),
                    thread_id: entry.thread_id,
                    source_kind: ItemSource::Event,
                    source_id: format!("poll:event:{}", entry.event.id),
                    body: payload.to_string(),
                });
            }
            payloads.push(payload);
        }
    }
    Ok((payloads, disclosures))
}

#[derive(Clone)]
struct EventPolling {
    app: crate::app::App,
    presentation: super::messages::Presentation,
}

impl EventPolling {
    fn for_request(c: &Ctx) -> Result<Self> {
        Ok(Self {
            app: c.app().clone(),
            presentation: super::messages::Presentation::for_request(c)?,
        })
    }

    async fn page(
        &self,
        agent_id: i64,
        since: Option<Value>,
        limit: Option<Value>,
        source: ExposureSource,
    ) -> std::result::Result<Committed<Value>, PageError> {
        let now = campfire_db::Timestamp::from_jiff(self.app.clock.now());
        let since_id = since.as_ref().map_or(0, ruby_i64);
        let page_limit = limit.as_ref().filter(|v| !mcp::blank(v)).map(ruby_i64);
        let events = match self
            .app
            .db
            .read(
                move |conn| match scan_poll_page(conn, agent_id, since_id, page_limit) {
                    Ok(scanned) => Ok(Ok(scanned
                        .entries
                        .into_iter()
                        .map(|entry| entry.event.id)
                        .collect::<Vec<_>>())),
                    Err(campfire_db::Error::Swarm(error)) => Ok(Err(error)),
                    Err(error) => Err(error),
                },
            )
            .await
            .map_err(|error| PageError::Kit(db_error(error)))?
        {
            Ok(events) => events,
            Err(error) => return Err(PageError::Swarm(error)),
        };
        let access = self
            .app
            .agent_repositories
            .resolve_events(&self.app.db, agent_id, events)
            .await
            .map_err(|error| PageError::Kit(db_error(error)))?;
        let exposed = match self
            .presentation
            .run(move |presenter| {
                let _snapshot = campfire_db::Snapshot::begin(presenter.conn)?;
                let scanned = match scan_poll_page(presenter.conn, agent_id, since_id, page_limit) {
                    Ok(scanned) => scanned,
                    Err(campfire_db::Error::Swarm(error)) => return Ok(Err(error)),
                    Err(error) => return Err(error),
                };
                if !scanned.any_managed {
                    let page = agent_event_polling::poll(
                        presenter.conn,
                        agent_id,
                        since.as_ref(),
                        limit.as_ref(),
                        now,
                        &access,
                        |message| presenter.agent_message_payload(message),
                    )?;
                    return Ok(Ok(Exposed::new(page, Vec::new())));
                }
                let was_valid = access.valid(presenter.conn)?;
                let fallback = RepositoryAccess::default();
                let active_access = if was_valid { &access } else { &fallback };
                let (mut payloads, mut disclosures) =
                    render_managed_poll_entries(presenter, &scanned.entries, now, active_access)?;
                if was_valid && !access.valid(presenter.conn)? {
                    (payloads, disclosures) =
                        render_managed_poll_entries(presenter, &scanned.entries, now, &fallback)?;
                }
                let page = json!({"events": payloads, "next_since": scanned.next_since});
                Ok(Ok(Exposed::new(page, disclosures)))
            })
            .await
            .map_err(PageError::Kit)?
        {
            Ok(exposed) => exposed,
            Err(error) => return Err(PageError::Swarm(error)),
        };
        ExposureLog::commit_batch(&self.app.db, agent_id, source, exposed)
            .await
            .map_err(|error| match error {
                campfire_db::Error::Swarm(err) => PageError::Swarm(err),
                other => PageError::Kit(db_error(other)),
            })
    }
}

pub async fn ack(c: &mut Ctx) -> Result {
    let identity = agent_api::require_token(c, false).await?;
    agent_api::throttle(c, 120, "agents/events", "ack")?;
    agent_api::no_store(c);
    let id = id(c, "id");
    let result = c
        .app()
        .db
        .write(move |tx| acknowledge(tx, identity.agent_id, id))
        .await
        .map_err(db_error)?;
    render_result(c, result)
}

pub fn acknowledge(
    tx: &campfire_db::Tx<'_>,
    agent_id: i64,
    id: i64,
) -> campfire_db::Result<ServiceResult> {
    Ok(match agent_event_access::acknowledge(tx, agent_id, id)? {
        agent_event_access::Acknowledgment::Acknowledged { id } => {
            ServiceResult::ok(json!({"id":id,"outcome":"acknowledged"}), 200)
        }
        agent_event_access::Acknowledgment::NotFound => ServiceResult::fail("Event not found", 404),
        agent_event_access::Acknowledgment::Forbidden => {
            ServiceResult::fail("Forbidden: agent lacks read_messages capability", 403)
        }
    })
}

pub async fn ensure_anywhere(c: &mut Ctx, agent_id: i64, capability: &'static str) -> Result<()> {
    let allowed = c
        .app()
        .db
        .read(move |conn| {
            campfire_db::models::agent_access::has_capability_anywhere(conn, agent_id, capability)
        })
        .await
        .map_err(db_error)?;
    require_capability(c, allowed, capability)
}

pub async fn ensure_events(c: &mut Ctx, agent_id: i64) -> Result<()> {
    let allowed = c
        .app()
        .db
        .read(move |conn| campfire_db::models::agent_access::receives_events(conn, agent_id))
        .await
        .map_err(db_error)?;
    require_capability(c, allowed, "read_messages")
}

fn require_capability(c: &mut Ctx, allowed: bool, capability: &str) -> Result<()> {
    if !allowed {
        return halt(c.render(
            StatusCode::FORBIDDEN,
            &format::JSON,
            json!({"error":format!("Forbidden: agent lacks {capability} capability")}).to_string(),
        ));
    }
    Ok(())
}

pub async fn create_step(c: &mut Ctx) -> Result {
    let identity = agent_api::require_token(c, true).await?;
    agent_api::throttle(c, 60, "agents/steps", "create")?;
    agent_api::no_store(c);
    let fields = fields(c);
    let result = c
        .app()
        .db
        .write(move |tx| create_step_service(tx, identity.agent_id, &fields))
        .await;
    let result = commit_operation(c, identity.agent_id, result).await?;
    render_result(c, result)
}
pub async fn update_step(c: &mut Ctx) -> Result {
    let identity = agent_api::require_token(c, true).await?;
    agent_api::throttle(c, 60, "agents/steps", "update")?;
    agent_api::no_store(c);
    let fields = fields(c);
    let id = id(c, "id");
    let result = c
        .app()
        .db
        .write(move |tx| update_step_service(tx, identity.agent_id, id, &fields))
        .await;
    let result = commit_operation(c, identity.agent_id, result).await?;
    render_result(c, result)
}

pub fn create_step_service(
    tx: &mut campfire_db::Tx<'_>,
    agent_id: i64,
    fields: &Value,
) -> OperationResult {
    use campfire_db::models::agent_step::{self, NewAgentStep};
    let mut fields = fields.clone();
    id_args::normalize(tx.conn(), agent_id, "add_step", &mut fields)?;
    let (duration_ms, input_errors) = duration_input(fields.get("duration_ms"));
    agent_step::create_with_input_errors(
        tx,
        agent_id,
        NewAgentStep {
            message_id: integer(fields.get("message_id").filter(|value| !mcp::blank(value))),
            channel_thread_id: integer(fields.get("thread_id").filter(|value| !mcp::blank(value))),
            name: attribute_string(fields.get("name")).unwrap_or_default(),
            status: attribute_string(fields.get("status")).unwrap_or_else(|| "running".into()),
            input_summary: attribute_string(fields.get("input_summary")),
            output_summary: attribute_string(fields.get("output_summary")),
            duration_ms,
            ..Default::default()
        },
        input_errors,
    )
}
pub fn update_step_service(
    tx: &mut campfire_db::Tx<'_>,
    agent_id: i64,
    id: i64,
    fields: &Value,
) -> OperationResult {
    use campfire_db::models::agent_step::{self, AgentStepChanges};
    let (duration_ms, input_errors) = duration_input(fields.get("duration_ms"));
    agent_step::update_with_input_errors(
        tx,
        agent_id,
        id,
        AgentStepChanges {
            name: fields
                .get("name")
                .map(|v| attribute_string(Some(v)).unwrap_or_default()),
            status: fields
                .get("status")
                .map(|v| attribute_string(Some(v)).unwrap_or_default()),
            input_summary: fields
                .get("input_summary")
                .map(|v| attribute_string(Some(v))),
            output_summary: fields
                .get("output_summary")
                .map(|v| attribute_string(Some(v))),
            duration_ms: fields.get("duration_ms").map(|_| duration_ms),
        },
        input_errors,
    )
}

pub async fn register_command(c: &mut Ctx) -> Result {
    let identity = agent_api::require_token(c, true).await?;
    agent_api::throttle(c, 60, "agents/slash_commands", "create")?;
    let room = id(c, "room_id");
    let name = c
        .params
        .get("name")
        .and_then(Param::to_s)
        .unwrap_or_default();
    let description = c.params.get("description").and_then(Param::to_s);
    let takes_arguments = c
        .params
        .get("takes_arguments")
        .and_then(Param::to_s)
        .as_deref()
        .and_then(campfire_db::account::cast_boolean);
    let option_schema = field(c, "option_schema");
    let result = c
        .app()
        .db
        .write(move |tx| {
            campfire_db::models::agent_slash_command::register_with_schema(
                tx,
                identity.agent_id,
                room,
                &name,
                description.as_deref(),
                takes_arguments,
                option_schema,
            )
        })
        .await;
    let result = commit_operation(c, identity.agent_id, result).await?;
    render_result(c, result)
}
pub async fn unregister_command(c: &mut Ctx) -> Result {
    let identity = agent_api::require_token(c, true).await?;
    agent_api::throttle(c, 60, "agents/slash_commands", "destroy")?;
    let room = id(c, "room_id");
    let name = c.param_str("name").unwrap_or_default().to_owned();
    let result = c
        .app()
        .db
        .write(move |tx| {
            campfire_db::models::agent_slash_command::unregister(tx, identity.agent_id, room, &name)
        })
        .await
        .map_err(db_error)?;
    render_result(c, result)
}

pub fn render_result(c: &mut Ctx, result: ServiceResult) -> Result {
    let status = StatusCode::from_u16(result.status).map_err(campfire_kit::Error::internal)?;
    if result.status == 404 {
        return Ok(c.head(status));
    }
    let body = if result.is_ok() {
        result.payload.unwrap_or(Value::Null)
    } else {
        result.failure_body()
    };
    Ok(c.render(status, &format::JSON, body.to_string()))
}
fn field(c: &Ctx, key: &str) -> Option<Value> {
    c.params.get(key).map(Param::to_json)
}
fn fields(c: &Ctx) -> Value {
    Value::Object(
        [
            "message_id",
            "thread_id",
            "name",
            "status",
            "input_summary",
            "output_summary",
            "duration_ms",
        ]
        .into_iter()
        .filter_map(|key| {
            c.params
                .get(key)
                .filter(|p| !matches!(p, Param::Array(_) | Param::Hash(_)))
                .map(|p| (key.to_owned(), p.to_json()))
        })
        .collect(),
    )
}
fn id(c: &Ctx, key: &str) -> i64 {
    c.params
        .get(key)
        .map(Param::to_json)
        .as_ref()
        .map_or(0, ruby_i64)
}
pub fn integer(value: Option<&Value>) -> Option<i64> {
    value
        .filter(|v| !v.is_null() && !v.as_str().is_some_and(|s| s.is_empty()))
        .map(ruby_i64)
}
pub fn text(value: Option<&Value>) -> Option<String> {
    value.filter(|v| !v.is_null()).map(|v| {
        v.as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| ruby_inspect(v))
    })
}

pub fn ruby_i64(value: &Value) -> i64 {
    match value {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f as i64))
            .unwrap_or(0),
        Value::String(s) => concerns::ruby_to_i(s),
        _ => 0,
    }
}

fn attribute_string(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::Bool(true)) => Some("t".into()),
        Some(Value::Bool(false)) => Some("f".into()),
        _ => text(value),
    }
}

fn duration_input(value: Option<&Value>) -> (Option<i64>, campfire_db::Errors) {
    let mut errors = campfire_db::Errors::default();
    let invalid = match value {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => None,
        Some(Value::Number(_)) => Some("must be an integer"),
        Some(Value::String(s)) => {
            if s.trim().parse::<f64>().is_err() {
                Some("is not a number")
            } else {
                let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    Some("must be an integer")
                } else {
                    None
                }
            }
        }
        _ => Some("is not a number"),
    };
    if let Some(message) = invalid {
        errors.add("duration_ms", message);
        (None, errors)
    } else {
        (integer(value), errors)
    }
}

pub fn ruby_inspect(value: &Value) -> String {
    match value {
        Value::Null => "nil".into(),
        Value::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(ruby_inspect)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(values) => format!(
            "{{{}}}",
            values
                .iter()
                .map(|(key, value)| format!("{} => {}", json!(key), ruby_inspect(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => value.to_string(),
    }
}

/// Active Record's find_by integer candidate coercion for sibling API transports.
pub(super) fn lookup_id_candidates(value: &Value) -> Vec<i64> {
    reads::lookup_ids(value)
}
