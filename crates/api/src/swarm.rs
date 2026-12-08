use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::swarm::{
    SwarmError, boards, budgets, dependencies, domain, now_ms, tasks,
};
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
endpoint!(update_work => patch_work);
endpoint!(replace_dependencies => put_dependencies);
endpoint!(clear_hold => post_clear_hold);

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

fn phase(value: domain::Phase) -> api::SwarmPhase {
    match value {
        domain::Phase::Open => api::SwarmPhase::Open,
        domain::Phase::Verifying => api::SwarmPhase::Verifying,
        domain::Phase::Review => api::SwarmPhase::Review,
        domain::Phase::Closed => api::SwarmPhase::Closed,
        domain::Phase::Expired => api::SwarmPhase::Expired,
    }
}

fn report_kind(value: domain::ReportKind) -> api::SwarmReportKind {
    match value {
        domain::ReportKind::Done => api::SwarmReportKind::Done,
        domain::ReportKind::Partial => api::SwarmReportKind::Partial,
        domain::ReportKind::Infeasible => api::SwarmReportKind::Infeasible,
        domain::ReportKind::Failed => api::SwarmReportKind::Failed,
        domain::ReportKind::Blocked => api::SwarmReportKind::Blocked,
    }
}

fn budget_input(input: api::SwarmBudgetInput) -> budgets::BudgetInput {
    budgets::BudgetInput {
        tokens: input.tokens,
        wall_secs: input.wall_secs,
        messages: input.messages,
        hops: input.hops,
    }
}

fn task(summary: tasks::TaskSummary) -> api::SwarmTask {
    api::SwarmTask {
        task_id: summary.task_id,
        phase: phase(summary.phase),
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
        name: summary.name,
        parent_task_id: summary.parent_task_id,
        child_task_ids: summary.child_task_ids,
        blocked_by: summary
            .blocked_by
            .into_iter()
            .map(|edge| api::SwarmDependency {
                thread_id: edge.thread_id,
                name: edge.name,
                phase: phase(edge.phase),
                report_kind: edge.report_kind.map(report_kind),
                satisfied: edge.satisfied,
            })
            .collect(),
        blocks: summary.blocks,
        unresolved_blocker_count: summary.unresolved_blocker_count,
        budget: summary.budget.map(|budget| api::SwarmBudget {
            tokens: budget.tokens,
            tokens_left: budget.tokens_left,
            wall_secs: budget.wall_secs,
            wall_secs_left: budget.wall_secs_left,
            messages: budget.messages,
            messages_left: budget.messages_left,
            hops: budget.hops,
            hops_left: budget.hops_left,
            token_meter: if budget.tokens.is_some() {
                api::SwarmTokenMeter::RunnerAttested
            } else {
                api::SwarmTokenMeter::Unmetered
            },
        }),
        bureaucracy: api::SwarmBureaucracy {
            talk_count: summary.bureaucracy.talk_count,
            output_count: summary.bureaucracy.output_count,
            talk_limit: summary.bureaucracy.talk_limit,
            held: summary.bureaucracy.held,
        },
    }
}

fn report(summary: tasks::ReportSummary) -> api::SwarmReport {
    api::SwarmReport {
        id: summary.id,
        attempt: summary.attempt,
        kind: report_kind(summary.kind),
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
    if let SwarmError::Cycle(path) = &error {
        let body = serde_json::json!({
            "error": {
                "_tag": "Validation",
                "message": message,
                "fields": { "cyclePath": path.iter().map(i64::to_string).collect::<Vec<_>>() }
            },
            "cyclePath": path
        });
        return match c.json(StatusCode::UNPROCESSABLE_ENTITY, &body) {
            Ok(response) => Error::Halt(Box::new(response)),
            Err(error) => error,
        };
    }
    fail(
        c,
        match error {
            SwarmError::Forbidden | SwarmError::AgentPaused => api::ApiError::Forbidden { message },
            SwarmError::Conflict | SwarmError::LeaseLost => api::ApiError::Conflict { message },
            SwarmError::Invalid(_)
            | SwarmError::Cycle(_)
            | SwarmError::BudgetExhausted
            | SwarmError::BureaucracyHold => api::ApiError::Validation {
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
    let work_wake = c.app().work_wake.clone();
    let broadcasts = c.app().broadcasts.clone();
    c.app()
        .db
        .write_durable(move |tx| {
            let (thread, _) = work_thread(tx.conn(), id, viewer)?;
            change(tx)?;
            tx.on_commit_success(move || {
                work_wake.wake(thread.room_id);
                broadcasts.board_automations_changed(thread.room_id);
            });
            Ok(())
        })
        .await
        .map_err(|error| broker_error(c, error))?;
    render_work(c, id, viewer, status).await
}

async fn post_work(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    let id = id(c, "id")?;
    let input: api::CreateSwarmTask = body_or_default(c).await?;
    write_work(c, id, viewer, StatusCode::CREATED, move |tx| {
        tasks::create_with_budget(
            tx,
            id,
            viewer,
            input.stakes.map(stakes),
            input.deadline_ms,
            input.budget.map(budget_input),
        )
    })
    .await
}

async fn post_reopen(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    let id = id(c, "id")?;
    let input: api::ReopenSwarmTask = body(c).await?;
    write_work(c, id, viewer, StatusCode::OK, move |tx| {
        tasks::reopen_with_budget(
            tx,
            id,
            viewer,
            input.expected_attempt,
            input.deadline_ms,
            input.budget.map(budget_input),
        )
    })
    .await
}

async fn patch_work(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    let id = id(c, "id")?;
    let input: api::UpdateSwarmTask = body(c).await?;
    write_work(c, id, viewer, StatusCode::OK, move |tx| {
        budgets::update(tx, id, viewer, budget_input(input.budget))
    })
    .await
}

async fn put_dependencies(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    let id = id(c, "id")?;
    let input: api::ReplaceSwarmDependencies = body(c).await?;
    write_work(c, id, viewer, StatusCode::OK, move |tx| {
        dependencies::replace(tx, id, viewer, &input.requires_ids)
    })
    .await
}

async fn post_clear_hold(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?.id;
    let id = id(c, "id")?;
    write_work(c, id, viewer, StatusCode::OK, move |tx| {
        budgets::clear_hold(tx, id, viewer)
    })
    .await
}
