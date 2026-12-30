//! Thin JSON adapters for WS11's shared services. Rails agents/* controllers are
//! the reference; the MCP adapter uses the same operations and minute buckets.
use campfire_db::models::{agent_event_access, agent_event_polling, agent_service::ServiceResult};
use campfire_kit::{Ctx, Param, Result, StatusCode, format, halt};
use serde_json::{Value, json};

use super::presenters::page::db_error;
// Reviewed human agent pages alongside the REST/MCP service adapters.
pub mod approvals;
pub mod conversations;
pub mod docs;
mod event_stream;
pub mod guide;
mod id_args;
pub use event_stream::event_stream;
pub mod integrations;
pub mod mcp;
pub mod pending;
mod pins;
mod polls;
mod reactions;
mod reads;
pub mod runtime;
pub mod storage;
pub mod summaries;
pub mod tasks;

use campfire_api_types::{AgentListens, ListenMode};
use campfire_app::state::agent_presence::{self, Poll};

pub async fn presence(c: &mut Ctx) -> Result {
    agent_api::no_store(c);
    let agent = agent_api::require_token(c, false).await?;
    let viewer = concerns::require_current_user(c)?.id;
    let state = c.app().agent_presence.clone();
    let now = c.app().db.env().now();
    let presence = c
        .app()
        .db
        .read(move |conn| state.for_viewer(conn, agent.agent_id, viewer, now))
        .await
        .map_err(db_error)?;
    c.json(
        StatusCode::OK,
        &json!({"agents":[{"id":agent.agent_id,"presence":agent_presence::agent_json(&presence)}]}),
    )
}

pub async fn me(c: &mut Ctx) -> Result {
    concerns::before_actions(c, concerns::Before::default().allow_agent_access()).await?;
    agent_api::no_store(c);
    let user_id = concerns::require_current_user(c)?.id;
    let now = campfire_db::Timestamp::from_jiff(c.now());
    let state = c.app().agent_presence.clone();
    let payload = c
        .app()
        .db
        .read(move |conn| {
            campfire_db::Agent::for_user(conn, user_id)?
                .map(|agent| profile_payload(conn, &agent, now, &state))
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
    let state = c.app().agent_presence.clone();
    let runtime = match field(c, "runtime").map(runtime::validate).transpose() {
        Ok(runtime) => runtime,
        Err(message) => return c.json(StatusCode::UNPROCESSABLE_ENTITY, &json!({"error":message})),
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
            if let Some(runtime) = runtime {
                agent.runtime_json = runtime;
            }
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
                    profile_payload(tx.conn(), &agent, tx.now(), &state)?,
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
    state: &agent_presence::State,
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
    let mut payload = json!({"id":agent.id,"kind":agent.kind.name(),"name":name,"user_id":agent.user_id,"owner":owner,"provider":agent.provider,"runtime":runtime::read(agent),"description":agent.description,"status":agent.status,"status_note":agent.status_note,"status_changed_at":agent.status_changed_at.map(json_time),"last_seen_at":agent.last_seen_at.map(json_time),"working_presence":agent.working_presence_text(now)});
    payload
        .as_object_mut()
        .unwrap()
        .retain(|_, value| !value.is_null());
    let presence = state.for_viewer(conn, agent.id, agent.user_id, now)?;
    if let Some(last_seen) = &presence.last_seen_at {
        payload["last_seen_at"] = json!(last_seen);
    }
    payload["presence"] = agent_presence::agent_json(&presence);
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
    let page = poll(c, identity.agent_id, field(c, "since"), field(c, "limit")).await?;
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
) -> Result<Value> {
    EventPolling::for_request(c)?
        .page(agent_id, since, limit)
        .await
}

/// `channel_ids` as a list or comma-separated, `None` unless sent. Anything but room ids is
/// refused: dropping it would leave the agent on a feed it didn't ask for.
fn requested_channels(c: &Ctx) -> Result<Option<Vec<i64>>> {
    let ids: Option<Vec<i64>> = match field(c, "channel_ids") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(ids)) => ids
            .iter()
            .map(|id| id.as_i64().or_else(|| id.as_str()?.trim().parse().ok()))
            .collect(),
        Some(Value::String(ids)) => ids.split(',').map(|id| id.trim().parse().ok()).collect(),
        Some(id) => id.as_i64().map(|id| vec![id]),
    };
    if ids.is_none() {
        return halt(campfire_kit::Response::with_body(
            StatusCode::UNPROCESSABLE_ENTITY,
            campfire_kit::response::JSON_UTF8,
            json!({"error":"channel_ids must be room IDs"}).to_string(),
        ));
    }
    Ok(ids)
}

#[derive(Clone)]
struct EventPolling {
    filter: AgentListens,
    app: crate::app::App,
    presentation: super::messages::Presentation,
}

impl EventPolling {
    fn for_request(c: &Ctx) -> Result<Self> {
        let channel_ids = requested_channels(c)?;
        let mode = match c.param_str("mode") {
            Some("joined") => ListenMode::Joined,
            Some("channels") => ListenMode::Channels,
            _ if channel_ids.is_some() => ListenMode::Channels,
            _ => ListenMode::Addressed,
        };
        Ok(Self {
            filter: AgentListens {
                mode,
                channel_ids: channel_ids.unwrap_or_default(),
            },
            app: c.app().clone(),
            presentation: super::messages::Presentation::for_request(c)?,
        })
    }

    fn resolve_filter(
        conn: &campfire_db::Connection,
        agent_id: i64,
        mut listens: AgentListens,
    ) -> campfire_db::Result<AgentListens> {
        if listens.mode == ListenMode::Addressed {
            return Ok(listens);
        }
        let agent = campfire_db::Agent::find(conn, agent_id)?
            .ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
        let among = (listens.mode != ListenMode::Joined).then_some(listens.channel_ids.as_slice());
        listens.channel_ids =
            campfire_db::agent_access::joined_readable_rooms(conn, agent.user_id, among)?;
        Ok(listens)
    }

    async fn page(
        &self,
        agent_id: i64,
        since: Option<Value>,
        limit: Option<Value>,
    ) -> Result<Value> {
        let now = campfire_db::Timestamp::from_jiff(self.app.clock.now());
        let poll = Poll::start(now);
        let cursor = since.as_ref().filter(|v| !v.is_null()).map(ruby_i64);
        let since_id = cursor.unwrap_or(0);
        let filter = self.filter.clone();
        let page_limit = limit.as_ref().filter(|v| !mcp::blank(v)).map(ruby_i64);
        let (events, listens) = self
            .app
            .db
            .read(move |conn| {
                let listens = Self::resolve_filter(conn, agent_id, filter)?;
                let rooms = (listens.mode != ListenMode::Addressed)
                    .then_some(listens.channel_ids.as_slice());
                let events = agent_event_access::readable_page_in_rooms(
                    conn, agent_id, since_id, page_limit, rooms,
                )?
                .into_iter()
                .map(|event| event.id)
                .collect();
                Ok((events, listens))
            })
            .await
            .map_err(db_error)?;
        let access = self
            .app
            .agent_repositories
            .resolve_events(&self.app.db, agent_id, events)
            .await
            .map_err(db_error)?;
        let rich_text = self.app.db.env().rich_text.clone();
        let rooms = (listens.mode != ListenMode::Addressed).then(|| listens.channel_ids.clone());
        let page = self
            .presentation
            .run(move |presenter| {
                let _snapshot = campfire_db::Snapshot::begin(presenter.conn)?;
                agent_event_polling::poll_with_rich_text(
                    presenter.conn,
                    agent_id,
                    since.as_ref(),
                    limit.as_ref(),
                    now,
                    &access,
                    rich_text.as_ref(),
                    rooms.as_deref(),
                    |message| presenter.agent_message_payload(message),
                )
            })
            .await?;
        self.app.agent_presence.polled(
            agent_id,
            poll,
            listens,
            cursor,
            page["events"]
                .as_array()
                .is_some_and(|events| !events.is_empty()),
        );
        Ok(page)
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
        .await
        .map_err(db_error)?;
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
        .await
        .map_err(db_error)?;
    render_result(c, result)
}

pub fn create_step_service(
    tx: &mut campfire_db::Tx<'_>,
    agent_id: i64,
    fields: &Value,
) -> campfire_db::Result<ServiceResult> {
    use campfire_db::models::agent_step::{self, NewAgentStep};
    let mut fields = fields.clone();
    id_args::normalize(tx.conn(), agent_id, "add_step", &mut fields)?;
    let Some(message_id) = integer(fields.get("message_id").filter(|value| !mcp::blank(value)))
    else {
        return Ok(ServiceResult::fail("message_id is required", 422));
    };
    let (duration_ms, input_errors) = duration_input(fields.get("duration_ms"));
    agent_step::create_with_input_errors(
        tx,
        agent_id,
        NewAgentStep {
            message_id,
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
) -> campfire_db::Result<ServiceResult> {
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
        .await
        .map_err(db_error)?;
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
    if result.is_ok() && result.replayed {
        c.set_header("idempotent-replayed", "true");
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
