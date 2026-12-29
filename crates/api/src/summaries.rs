//! BYO-agent shared summaries API:
//! - `GET /api/v1/summary_agents?roomId=&threadId=`
//! - `GET /api/v1/threads/:thread_id/summaries`
//! - `POST /api/v1/threads/:thread_id/summaries`
//! - `DELETE /api/v1/summary_requests/:id`

use std::collections::{BTreeSet, HashMap};

use axum::Router;
use axum::routing::{delete, get};
use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::summary::{
    CancelSummaryOutcome, CreateSummaryInput, CreateSummaryOutcome, SummaryRequest, SummaryScope,
    SummaryStatus, eligible_agents, validate_idempotency_key,
};
use campfire_db::{Agent, ChannelThread, Connection, Membership, Room, RoomType, User};
use campfire_kit::{Ctx, Error, Kit, Result, StatusCode, action, unparsed_action};
use campfire_runtime::concerns;
use campfire_runtime::context::db_error;
use campfire_runtime::presenters;
use rails_compat::Secrets;

use crate::dto;
use crate::endpoints::{before_actions, body};
use crate::error::{fail, not_found, validation};
use crate::room_doc::render_markdown_with_icons;
use crate::threads;

pub fn routes() -> Router<Kit> {
    Router::new()
        .route("/api/v1/summary_agents", get(action(summary_agents)))
        .route(
            "/api/v1/threads/{thread_id}/summaries",
            get(action(index)).post(unparsed_action(create)),
        )
        .route("/api/v1/summary_requests/{id}", delete(action(cancel)))
}

endpoint!(
    /// `GET /api/v1/summary_agents`
    summary_agents => list_summary_agents
);
endpoint!(
    /// `GET /api/v1/threads/:thread_id/summaries`
    index => list_summaries
);
endpoint!(
    /// `POST /api/v1/threads/:thread_id/summaries`
    create => create_summary
);
endpoint!(
    /// `DELETE /api/v1/summary_requests/:id`
    cancel => cancel_summary
);

fn parse_optional_id(c: &Ctx, camel: &str, snake: &str) -> Result<Option<i64>> {
    let raw = c
        .param_str(camel)
        .or_else(|| c.param_str(snake))
        .filter(|value| !value.is_empty());
    match raw {
        None => Ok(None),
        Some(value) => concerns::cast_integer(value)
            .map(Some)
            .ok_or(Error::NotFound),
    }
}

fn scope_to_api(scope: SummaryScope) -> api::SummaryScope {
    match scope {
        SummaryScope::Thread => api::SummaryScope::Thread,
        SummaryScope::Block => api::SummaryScope::Block,
        SummaryScope::SpinOffDraft => api::SummaryScope::SpinOffDraft,
    }
}

fn status_to_api(status: SummaryStatus) -> api::SummaryStatus {
    match status {
        SummaryStatus::Pending => api::SummaryStatus::Pending,
        SummaryStatus::Ready => api::SummaryStatus::Ready,
        SummaryStatus::Failed => api::SummaryStatus::Failed,
        SummaryStatus::Cancelled => api::SummaryStatus::Cancelled,
        SummaryStatus::Expired => api::SummaryStatus::Expired,
        SummaryStatus::Invalidated => api::SummaryStatus::Invalidated,
    }
}

fn load_agent_authors(
    conn: &Connection,
    secrets: &Secrets,
    agent_ids: impl IntoIterator<Item = i64>,
) -> campfire_db::Result<HashMap<i64, api::SummaryAuthor>> {
    let unique: Vec<i64> = agent_ids
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut map = HashMap::with_capacity(unique.len());
    for agent_id in unique {
        if let Some(agent) = Agent::find(conn, agent_id)?
            && let Some(user) = User::find_by_id(conn, agent.user_id)?
        {
            map.insert(
                agent_id,
                api::SummaryAuthor {
                    id: agent.id,
                    name: user.display_name().to_owned(),
                    avatar_url: presenters::avatar_path(secrets, &user),
                },
            );
        }
    }
    Ok(map)
}

fn fallback_author(agent_id: i64) -> api::SummaryAuthor {
    api::SummaryAuthor {
        id: agent_id,
        name: "Agent".into(),
        avatar_url: String::new(),
    }
}

fn request_state_dto(
    conn: &Connection,
    secrets: &Secrets,
    req: SummaryRequest,
) -> campfire_db::Result<api::SummaryRequestState> {
    let icons = campfire_app::icons::shared_icons(conn).map_err(campfire_db::Error::Other)?;
    let authors = load_agent_authors(conn, secrets, [req.agent_id])?;
    let agent = authors
        .get(&req.agent_id)
        .cloned()
        .unwrap_or_else(|| fallback_author(req.agent_id));
    let body_html = req
        .body
        .as_deref()
        .map(|text| render_markdown_with_icons(text, &icons));
    Ok(api::SummaryRequestState {
        id: req.id,
        room_id: req.room_id,
        thread_id: req.thread_id,
        scope: scope_to_api(req.scope),
        scope_key: req.scope_key,
        status: status_to_api(req.status),
        agent,
        requester_id: req.requester_id,
        body: req.body,
        body_html,
        model_label: req.model_label,
        error_message: req.error_message,
        source_ids: req.source_ids,
        created_at: dto::time(req.created_at),
        updated_at: dto::time(req.updated_at),
        completed_at: req.completed_at.map(dto::time),
        expires_at: dto::time(req.expires_at),
    })
}

async fn list_summary_agents(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let room_id = parse_optional_id(c, "roomId", "room_id")?;
    let thread_id = parse_optional_id(c, "threadId", "thread_id")?;
    let secrets = c.app().secrets.clone();
    let list = c
        .app()
        .db
        .read(move |conn| {
            let mut checked_room = room_id;
            if let Some(tid) = thread_id {
                let Some(thread) = ChannelThread::find_by_id(conn, tid)? else {
                    return Ok(None);
                };
                if let Some(rid) = room_id
                    && thread.room_id != rid
                {
                    return Ok(None);
                }
                let room = Room::find(conn, thread.room_id)?;
                if room.deleted_at.is_some() || !thread.readable_by(conn, viewer.id)? {
                    return Ok(None);
                }
                checked_room = Some(room.id);
            } else if let Some(rid) = room_id {
                let Some(room) = Room::find_by_id(conn, rid)? else {
                    return Ok(None);
                };
                if room.deleted_at.is_some() {
                    return Ok(None);
                }
                let member = Membership::find_by_room_and_user(conn, rid, viewer.id)?.is_some();
                if !member && room.room_type != RoomType::Open {
                    return Ok(None);
                }
            }
            let candidates = eligible_agents(conn, viewer.id, checked_room, thread_id)?;
            let mut agents = Vec::with_capacity(candidates.len());
            for candidate in candidates {
                let avatar_url = User::find_by_id(conn, candidate.user_id)?
                    .map(|u| presenters::avatar_path(&secrets, &u))
                    .unwrap_or_default();
                agents.push(api::SummaryAgent {
                    id: candidate.id,
                    user_id: candidate.user_id,
                    name: candidate.name,
                    avatar_url,
                    source: match candidate.source {
                        campfire_db::SummaryAgentSource::Personal => {
                            api::SummaryAgentSource::Personal
                        }
                        campfire_db::SummaryAgentSource::WorkspaceDefault => {
                            api::SummaryAgentSource::WorkspaceDefault
                        }
                    },
                });
            }
            Ok(Some(api::SummaryAgentList { agents }))
        })
        .await
        .map_err(db_error)?
        .ok_or(Error::NotFound)?;
    c.json(StatusCode::OK, &list)
}

async fn list_summaries(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (thread, room, viewer) = threads::scope(c).await?;
    let now = campfire_db::Timestamp::from_jiff(c.now());
    let secrets = c.app().secrets.clone();
    let list = c
        .app()
        .db
        .read(move |conn| {
            let entries = SummaryRequest::list_shared_for_thread(conn, thread.id, now)?;
            let has_eligible_agent = viewer.is_active()
                && !viewer.is_bot()
                && room.can_post(&viewer, false)
                && !eligible_agents(conn, viewer.id, Some(room.id), Some(thread.id))?.is_empty();
            let icons =
                campfire_app::icons::shared_icons(conn).map_err(campfire_db::Error::Other)?;
            let authors = load_agent_authors(
                conn,
                &secrets,
                entries.iter().flat_map(|entry| {
                    [entry.latest.agent_id]
                        .into_iter()
                        .chain(entry.ready.as_ref().map(|r| r.agent_id))
                }),
            )?;
            let summaries = entries
                .into_iter()
                .map(|entry| {
                    let display = entry.ready.as_ref().unwrap_or(&entry.latest);
                    // An earlier summary that still holds stands in for an invalidated one.
                    let status = match (entry.latest_effective_status, &entry.ready) {
                        (SummaryStatus::Invalidated, Some(_)) => SummaryStatus::Ready,
                        (status, _) => status,
                    };
                    let requested = entry.latest.requester_id == viewer.id;
                    let body = entry.ready.as_ref().and_then(|r| r.body.clone());
                    let body_html = body
                        .as_deref()
                        .map(|text| render_markdown_with_icons(text, &icons));
                    let agent = authors
                        .get(&display.agent_id)
                        .cloned()
                        .unwrap_or_else(|| fallback_author(display.agent_id));
                    api::SharedSummary {
                        scope: scope_to_api(entry.scope),
                        scope_key: entry.scope_key,
                        status: status_to_api(status),
                        request_id: entry.latest.id,
                        requester_id: entry.latest.requester_id,
                        can_cancel: requested && status == SummaryStatus::Pending,
                        agent,
                        body,
                        body_html,
                        model_label: entry.ready.as_ref().and_then(|r| r.model_label.clone()),
                        error_message: entry
                            .latest
                            .error_message
                            .clone()
                            .filter(|_| requested && status == SummaryStatus::Failed),
                        source_ids: display.source_ids.clone(),
                        newer_count: entry.newer_count,
                        stale: entry.newer_count > 0,
                        updated_at: dto::time(entry.latest.updated_at),
                        completed_at: entry
                            .ready
                            .as_ref()
                            .and_then(|r| r.completed_at)
                            .map(dto::time),
                        expires_at: dto::time(entry.latest.expires_at),
                    }
                })
                .collect();
            Ok(api::ThreadSummaryList {
                room_id: room.id,
                thread_id: thread.id,
                summaries,
                has_eligible_agent,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

async fn create_summary(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (thread, room, viewer) = threads::scope(c).await?;
    if !viewer.is_active() || viewer.is_bot() {
        return Err(fail(
            c,
            api::ApiError::Forbidden {
                message: "Not allowed".into(),
            },
        ));
    }
    let Some(header_val) = c.request.headers.get("idempotency-key") else {
        return Err(fail(c, validation("idempotencyKey", "is required")));
    };
    let Ok(raw_key) = header_val.to_str() else {
        return Err(fail(
            c,
            validation(
                "idempotencyKey",
                "must contain only printable ASCII characters",
            ),
        ));
    };
    let idempotency_key = match validate_idempotency_key(raw_key) {
        Ok(key) => key,
        Err(msg) => return Err(fail(c, validation("idempotencyKey", msg))),
    };
    let input: api::RequestSummary = body(c).await?;
    let scope = match input.scope {
        api::SummaryScope::Thread => SummaryScope::Thread,
        api::SummaryScope::Block => SummaryScope::Block,
        api::SummaryScope::SpinOffDraft => {
            return Err(fail(c, validation("scope", "must be thread or block")));
        }
    };
    if input.through_message_id.is_some() {
        return Err(fail(
            c,
            validation("throughMessageId", "is not accepted for this scope"),
        ));
    }
    let message_ids = input.message_ids.unwrap_or_default();
    let refresh = input.refresh.unwrap_or(false);
    let secrets = c.app().secrets.clone();

    let outcome = c
        .app()
        .db
        .write(move |tx| {
            SummaryRequest::request(
                tx,
                CreateSummaryInput {
                    room_id: room.id,
                    thread_id: thread.id,
                    requester_id: viewer.id,
                    scope,
                    message_ids,
                    through_message_id: None,
                    refresh,
                    idempotency_key: Some(idempotency_key),
                    scope_key_override: None,
                    instructions_override: None,
                },
            )
        })
        .await
        .map_err(db_error)?;

    match outcome {
        CreateSummaryOutcome::Created(req) => {
            let dto = c
                .app()
                .db
                .read(move |conn| request_state_dto(conn, &secrets, req))
                .await
                .map_err(db_error)?;
            c.json(StatusCode::CREATED, &dto)
        }
        CreateSummaryOutcome::Reused(req) | CreateSummaryOutcome::IdempotentReplay(req) => {
            let dto = c
                .app()
                .db
                .read(move |conn| request_state_dto(conn, &secrets, req))
                .await
                .map_err(db_error)?;
            c.json(StatusCode::OK, &dto)
        }
        CreateSummaryOutcome::IdempotencyConflict => Err(fail(
            c,
            api::ApiError::Conflict {
                message: "Idempotency-Key was already used with a different summary request".into(),
            },
        )),
        CreateSummaryOutcome::NoEligibleAgent => Err(fail(
            c,
            validation(
                "summaryAgentId",
                "no eligible summary agent is available for this thread",
            ),
        )),
        CreateSummaryOutcome::TooManyPending => Err(fail(
            c,
            api::ApiError::RateLimited {
                message: "You already have 3 summary requests pending".into(),
                retry_after: 60,
            },
        )),
        CreateSummaryOutcome::Invalid(message) => Err(fail(
            c,
            api::ApiError::Validation {
                message,
                fields: Default::default(),
            },
        )),
        CreateSummaryOutcome::Forbidden(message) => {
            Err(fail(c, api::ApiError::Forbidden { message }))
        }
        CreateSummaryOutcome::NotFound => Err(fail(c, not_found())),
    }
}

async fn cancel_summary(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let id = c
        .param_str("id")
        .and_then(concerns::cast_integer)
        .ok_or(Error::NotFound)?;
    let secrets = c.app().secrets.clone();
    let outcome = c
        .app()
        .db
        .write(move |tx| SummaryRequest::cancel(tx, id, viewer.id))
        .await
        .map_err(db_error)?;
    match outcome {
        CancelSummaryOutcome::Cancelled(req) => {
            let dto = c
                .app()
                .db
                .read(move |conn| request_state_dto(conn, &secrets, *req))
                .await
                .map_err(db_error)?;
            c.json(StatusCode::OK, &dto)
        }
        CancelSummaryOutcome::AlreadyTerminal(status) => Err(fail(
            c,
            api::ApiError::Conflict {
                message: format!("Summary request is already {}", status.as_str()),
            },
        )),
        CancelSummaryOutcome::NotFound => Err(fail(c, not_found())),
    }
}
