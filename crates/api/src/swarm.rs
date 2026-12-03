use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::swarm::{SwarmError, boards, domain, now_ms, tasks};
use campfire_db::{ChannelThread, Connection, Room, Tx, User};
use campfire_kit::{Ctx, Error, Result, StatusCode};
use campfire_runtime::{concerns, context::db_error};

use crate::agents::human;
use crate::endpoints::{before_actions, body, body_or_default, now};
use crate::error::fail;

endpoint!(show_board => get_board);
endpoint!(update_board => put_board);
endpoint!(enroll => post_agent);
endpoint!(revoke => delete_agent);
endpoint!(show_work => get_work);
endpoint!(create_work => post_work);
endpoint!(reopen_work => post_reopen);

async fn viewer(c: &mut Ctx) -> Result<User> {
    before_actions(c).await?;
    human(c)?.ok_or(Error::NotFound)
}

fn id(c: &Ctx, field: &str) -> Result<i64> {
    c.param_str(field)
        .and_then(concerns::cast_integer)
        .ok_or(Error::NotFound)
}

fn board_can_manage(conn: &Connection, room: i64, viewer: i64) -> campfire_db::Result<bool> {
    if !Room::find_for_user(conn, viewer, room)?.is_some_and(|r| r.board()) {
        return Err(campfire_db::Error::RecordNotFound("Board"));
    }
    boards::can_manage(conn, room, viewer)
}

fn work_thread(
    conn: &Connection,
    id: i64,
    viewer: i64,
) -> campfire_db::Result<(ChannelThread, bool)> {
    let thread = ChannelThread::find(conn, id)?;
    let manager = board_can_manage(conn, thread.room_id, viewer)?;
    if thread.visibility != campfire_db::models::channel_thread::ThreadVisibility::Public
        || thread.parent_message_id.is_some()
    {
        return Err(campfire_db::Error::RecordNotFound("Managed task"));
    }
    Ok((thread, manager))
}

fn agent(summary: boards::AgentSummary) -> api::SwarmAgent {
    api::SwarmAgent {
        id: summary.id,
        name: summary.name,
    }
}

fn stakes(value: api::SwarmStakes) -> domain::Stakes {
    match value {
        api::SwarmStakes::Low => domain::Stakes::Low,
        api::SwarmStakes::Normal => domain::Stakes::Normal,
        api::SwarmStakes::High => domain::Stakes::High,
    }
}

fn task(summary: tasks::TaskSummary) -> api::SwarmTask {
    api::SwarmTask {
        task_id: summary.task_id,
        phase: match summary.phase {
            domain::Phase::Open => api::SwarmPhase::Open,
            domain::Phase::Verifying => api::SwarmPhase::Verifying,
            domain::Phase::Review => api::SwarmPhase::Review,
            domain::Phase::Closed => api::SwarmPhase::Closed,
            domain::Phase::Expired => api::SwarmPhase::Expired,
        },
        attempt: summary.attempt,
        stakes: match summary.stakes {
            domain::Stakes::Low => api::SwarmStakes::Low,
            domain::Stakes::Normal => api::SwarmStakes::Normal,
            domain::Stakes::High => api::SwarmStakes::High,
        },
        deadline_ms: summary.deadline_ms,
        lease: summary.lease.map(|lease| api::SwarmLease {
            agent_id: lease.agent_id,
            agent_name: lease.agent_name,
            until_ms: lease.until_ms,
        }),
        approval_id: summary.approval_id,
        hold_reason: summary.hold_reason,
        started: summary.started,
    }
}

fn report(summary: tasks::ReportSummary) -> api::SwarmReport {
    api::SwarmReport {
        id: summary.id,
        attempt: summary.attempt,
        kind: match summary.kind {
            domain::ReportKind::Done => api::SwarmReportKind::Done,
            domain::ReportKind::Partial => api::SwarmReportKind::Partial,
            domain::ReportKind::Infeasible => api::SwarmReportKind::Infeasible,
            domain::ReportKind::Failed => api::SwarmReportKind::Failed,
            domain::ReportKind::Blocked => api::SwarmReportKind::Blocked,
        },
        body: summary.body,
        evidence: summary.evidence.map(|e| api::SwarmEvidence {
            obstacle: e.obstacle,
            attempted: e.attempted,
            alternatives: e.alternatives,
        }),
        submitted_ms: summary.submitted_ms,
    }
}

fn broker_error(c: &mut Ctx, error: campfire_db::Error) -> Error {
    let campfire_db::Error::Swarm(error) = error else {
        return db_error(error);
    };
    let message = error.to_string();
    fail(
        c,
        match error {
            SwarmError::Forbidden | SwarmError::AgentPaused => api::ApiError::Forbidden { message },
            SwarmError::Conflict | SwarmError::LeaseLost => api::ApiError::Conflict { message },
            SwarmError::Invalid(_) => api::ApiError::Validation {
                message,
                fields: Default::default(),
            },
        },
    )
}

async fn render_board(c: &mut Ctx, room: i64, viewer: i64) -> Result {
    let time = now_ms(now(c));
    let settings = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let can_manage = board_can_manage(conn, room, viewer)?;
            let settings = boards::settings_at(conn, room, time, can_manage)?;
            Ok(api::SwarmBoard {
                enabled: settings.enabled,
                can_manage,
                enrolled_agents: settings.enrolled_agents.into_iter().map(agent).collect(),
                eligible_agents: settings.eligible_agents.into_iter().map(agent).collect(),
                tasks: settings.tasks.into_iter().map(task).collect(),
            })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &settings)
}

async fn get_board(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    render_board(c, id(c, "room_id")?, viewer).await
}

async fn write_board(
    c: &mut Ctx,
    room: i64,
    viewer: i64,
    change: impl FnOnce(&mut Tx<'_>) -> campfire_db::Result<()> + Send + 'static,
) -> Result {
    c.app()
        .db
        .write_durable(change)
        .await
        .map_err(|error| broker_error(c, error))?;
    c.app().work_wake.wake(room);
    c.app().broadcasts.board_automations_changed(room);
    render_board(c, room, viewer).await
}

async fn put_board(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    let room = id(c, "room_id")?;
    let input: api::UpdateSwarmBoard = body(c).await?;
    write_board(c, room, viewer, move |tx| {
        boards::set_enabled(tx, room, viewer, input.enabled)
    })
    .await
}

async fn change_enrollment(c: &mut Ctx, enrolled: bool) -> Result {
    let viewer = viewer(c).await?.id;
    let room = id(c, "room_id")?;
    let agent = id(c, "agent_id")?;
    write_board(c, room, viewer, move |tx| {
        boards::set_enrolled(tx, room, agent, viewer, enrolled)
    })
    .await
}

async fn post_agent(c: &mut Ctx) -> Result {
    change_enrollment(c, true).await
}

async fn delete_agent(c: &mut Ctx) -> Result {
    change_enrollment(c, false).await
}

async fn render_work(c: &mut Ctx, id: i64, viewer: i64, status: StatusCode) -> Result {
    let time = now_ms(now(c));
    let value = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let (thread, manager) = work_thread(conn, id, viewer)?;
            let enabled = boards::is_enabled(conn, thread.room_id)?;
            let can_manage = manager && thread.closed_at.is_none() && thread.locked_at.is_none();
            let detail = tasks::detail(conn, id, time)?;
            let (task, reports) = detail.map_or((None, vec![]), |detail| {
                (
                    Some(task(detail.task)),
                    detail.reports.into_iter().map(report).collect(),
                )
            });
            Ok(api::SwarmWork {
                enabled,
                can_manage,
                task,
                reports,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(status, &value)
}

async fn get_work(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    render_work(c, id(c, "id")?, viewer, StatusCode::OK).await
}

async fn write_work(
    c: &mut Ctx,
    id: i64,
    viewer: i64,
    status: StatusCode,
    change: impl FnOnce(&mut Tx<'_>) -> campfire_db::Result<()> + Send + 'static,
) -> Result {
    let room = c
        .app()
        .db
        .write_durable(move |tx| {
            let (thread, _) = work_thread(tx.conn(), id, viewer)?;
            change(tx)?;
            Ok(thread.room_id)
        })
        .await
        .map_err(|error| broker_error(c, error))?;
    c.app().work_wake.wake(room);
    c.app().broadcasts.board_automations_changed(room);
    render_work(c, id, viewer, status).await
}

async fn post_work(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    let id = id(c, "id")?;
    let input: api::CreateSwarmTask = body_or_default(c).await?;
    write_work(c, id, viewer, StatusCode::CREATED, move |tx| {
        tasks::create(tx, id, viewer, input.stakes.map(stakes), input.deadline_ms)
    })
    .await
}

async fn post_reopen(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    let id = id(c, "id")?;
    let input: api::ReopenSwarmTask = body(c).await?;
    write_work(c, id, viewer, StatusCode::OK, move |tx| {
        tasks::reopen(tx, id, viewer, input.expected_attempt, input.deadline_ms)
    })
    .await
}
