use super::budgets::{self, BudgetInput};
use super::domain::Phase;
use super::items::{self, ItemOrigin, ItemSource, NewItem};
use super::receipts::{AgentCommand, Operation};
use super::tasks::{self, Actor};
use super::{SwarmError, dependencies, now_ms};
use crate::models::agent_access::capability_for_agent;
use crate::models::agent_posting::{self, Cap};
use crate::models::agent_service::{OperationResult, ServiceResult};
use crate::models::channel_thread::{NAME_LIMIT, ThreadWorkChange};
use crate::models::message::SOURCE_LIMIT;
use crate::{ChannelThread, NewChannelThread, Tx};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Debug, Deserialize, Serialize)]
pub struct RequestSubmission {
    #[serde(alias = "lease_fence")]
    pub fence: String,
    #[serde(skip_serializing)]
    pub idempotency_key: String,
    pub attempt: Option<i64>,
    pub generation: Option<i64>,
    pub title: String,
    pub body: String,
    pub budget: BudgetInput,
    #[serde(default, alias = "requiresIds")]
    pub requires_ids: Vec<i64>,
    #[serde(default, alias = "blockParent")]
    pub block_parent: bool,
}

pub fn request(
    tx: &mut Tx<'_>,
    task_id: i64,
    agent_id: i64,
    secret: &[u8],
    submission: &RequestSubmission,
) -> OperationResult {
    tx.savepoint(|tx| {
        let command = AgentCommand::new(
            tx, task_id, agent_id, Operation::Request, &submission.idempotency_key, submission,
        )?;
        if let Some(response) = command.replay(tx)? {
            return Ok(Ok((response, 200)));
        }
        let live = command.verify(tx, &submission.fence, secret, submission.attempt, submission.generation)?;
        let title = submission.title.trim();
        if title.is_empty() || title.chars().count() > NAME_LIMIT {
            return Err(SwarmError::Invalid("A task title of 1 to 100 characters is required").into());
        }
        if submission.body.trim().is_empty()
            || submission.body.len() > 65_536
            || submission.body.chars().count() > SOURCE_LIMIT
        {
            return Err(SwarmError::Invalid("The task body is required and limited to 50,000 characters and 64 KiB").into());
        }
        if submission.requires_ids.len() > 64 {
            return Err(SwarmError::Invalid("A task can have at most 64 predecessors").into());
        }

        let parent = tasks::state(tx.conn(), task_id)?;
        let budget = budgets::ensure(tx, task_id, live.attempt)?;
        let (parent_budget, child_budget) = budget.carve(submission.budget)?;
        let now = now_ms(tx.now());
        let deadline = now
            .saturating_add(child_budget.wall_secs.saturating_mul(1_000))
            .min(live.deadline_ms);
        if deadline <= now {
            return Err(SwarmError::LeaseLost.into());
        }

        for capability in ["post_messages", "manage_threads"] {
            if !capability_for_agent(tx.conn(), agent_id, capability, Some(command.board_id))? {
                return Err(SwarmError::Forbidden.into());
            }
        }
        if let Some(payload) = agent_posting::check_budget(tx, agent_id, Cap::BoardPosts)? {
            return Ok(Err(ServiceResult::budget(payload)));
        }

        let child = ChannelThread::create_board_post(
            tx,
            NewChannelThread {
                room_id: command.board_id,
                creator_id: command.user_id,
                name: Some(title.to_owned()),
                work_status: Some("planned".into()),
                ..Default::default()
            },
            Some(submission.body.clone()),
        ).map_err(|error| match error {
            crate::Error::RecordInvalid(_) => SwarmError::Invalid("The delegated board post is invalid").into(),
            other => other,
        })?;
        let child_id = child.id;
        let item_id = items::admit(tx, &NewItem {
            room_id: command.board_id,
            thread_id: Some(child_id),
            task: Some((child_id, 1)),
            kind: "request",
            origin: ItemOrigin::Managed {
                agent_id,
                epoch: live.epoch,
                through_seq: command.through_seq(tx, &live)?,
            },
            source: ItemSource::Act,
            source_id: &format!("swarm-request:{child_id}"),
            body: &format!("{title}\n\n{}", submission.body),
        })?;
        tx.conn().execute(
            "INSERT INTO swarm_tasks(thread_id,board_id,parent_id,request_item_id,stakes,current_deadline_ms)
             VALUES (?,?,?,?,?,?)",
            params![child_id, command.board_id, task_id, item_id, parent.stakes.as_str(), deadline],
        )?;
        tasks::open_attempt(tx, child_id, 1, now, deadline, item_id, command.user_id)?;
        budgets::record_carve(tx, (task_id, live.attempt), child_id, agent_id, budget, parent_budget, child_budget)?;
        tasks::record(tx, child_id, 1, "create", Actor::Agent(agent_id), None, Some(Phase::Open))?;

        let requires: BTreeSet<_> = submission.requires_ids.iter().copied().collect();
        if !requires.is_empty() {
            for predecessor in requires {
                dependencies::insert(tx, command.board_id, child_id, predecessor, command.user_id)?;
            }
            tasks::record(tx, child_id, 1, "edges", Actor::Agent(agent_id), None, None)?;
        }
        if submission.block_parent {
            dependencies::insert(tx, command.board_id, task_id, child_id, command.user_id)?;
            tasks::record(tx, task_id, live.attempt, "edges", Actor::Agent(agent_id), None, None)?;
            dependencies::reproject(tx, command.board_id, task_id)?;
        }
        budgets::record_output(tx, task_id, live.attempt)?;
        tasks::project(tx, child_id)?;
        ThreadWorkChange::emit(tx, task_id);
        let exposed = command.accept(tx, &live, item_id, json!({
            "task_id": task_id,
            "child_task_id": child_id,
            "attempt": live.attempt,
            "generation": live.generation,
            "item_id": item_id,
            "deadline_ms": deadline,
            "budget": child_budget,
            "parent_budget": parent_budget,
        }))?;
        Ok(Ok((exposed, 200)))
    })
}
