use super::domain::Phase;
use super::exposures::Exposed;
use super::items::{self, ItemOrigin, ItemSource, NewItem};
use super::receipts::{AgentCommand, Operation};
use super::tasks::{self, Actor, TaskState};
use super::{SwarmError, boards, now_ms};
use crate::models::channel_thread::{ThreadVisibility, ThreadWorkChange};
use crate::sql::query_one;
use crate::{ChannelThread, Connection, Result, Tx};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const DEFAULT_TALK_LIMIT: i64 = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetInput {
    pub tokens: Option<i64>,
    #[serde(alias = "wall_secs")]
    pub wall_secs: i64,
    pub messages: i64,
    pub hops: i64,
}

impl Default for BudgetInput {
    fn default() -> Self {
        Self {
            tokens: None,
            wall_secs: 3_600,
            messages: 24,
            hops: 4,
        }
    }
}

impl BudgetInput {
    fn validate(self) -> Result<(), SwarmError> {
        if self.tokens.is_some_and(|tokens| tokens < 0)
            || self.wall_secs < 1
            || self.messages < 0
            || self.hops < 0
        {
            return Err(SwarmError::Invalid(
                "Budget wall seconds must be positive and other limits cannot be negative",
            ));
        }
        Ok(())
    }

    fn negated(self) -> Self {
        Self {
            tokens: self.tokens.map(|tokens| -tokens),
            wall_secs: -self.wall_secs,
            messages: -self.messages,
            hops: -self.hops,
        }
    }

    fn difference(self, other: Self) -> Self {
        Self {
            tokens: self
                .tokens
                .map(|tokens| tokens - other.tokens.unwrap_or_default()),
            wall_secs: self.wall_secs - other.wall_secs,
            messages: self.messages - other.messages,
            hops: self.hops - other.hops,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Budget {
    pub tokens: Option<i64>,
    pub wall_secs: i64,
    pub messages: i64,
    pub hops: i64,
    pub tokens_left: Option<i64>,
    pub wall_secs_left: i64,
    pub messages_left: i64,
    pub hops_left: i64,
    pub token_meter: &'static str,
}

impl Budget {
    pub fn new(totals: BudgetInput) -> Result<Self, SwarmError> {
        totals.validate()?;
        Ok(Self::from_amounts(totals, totals))
    }

    fn from_amounts(totals: BudgetInput, left: BudgetInput) -> Self {
        Self {
            tokens: totals.tokens,
            wall_secs: totals.wall_secs,
            messages: totals.messages,
            hops: totals.hops,
            tokens_left: left.tokens,
            wall_secs_left: left.wall_secs,
            messages_left: left.messages,
            hops_left: left.hops,
            token_meter: if totals.tokens.is_some() {
                "runner_attested"
            } else {
                "unmetered"
            },
        }
    }

    fn totals(self) -> BudgetInput {
        BudgetInput {
            tokens: self.tokens,
            wall_secs: self.wall_secs,
            messages: self.messages,
            hops: self.hops,
        }
    }

    fn remaining(self) -> BudgetInput {
        BudgetInput {
            tokens: self.tokens_left,
            wall_secs: self.wall_secs_left,
            messages: self.messages_left,
            hops: self.hops_left,
        }
    }

    pub fn carve(self, requested: BudgetInput) -> Result<(Self, Self), SwarmError> {
        let child = Self::new(requested)?;
        if self.tokens.is_some() && child.tokens.is_none() {
            return Err(SwarmError::Invalid(
                "A metered task cannot delegate an unmetered budget",
            ));
        }
        let debit = BudgetInput {
            messages: requested
                .messages
                .checked_add(1)
                .ok_or(SwarmError::BudgetExhausted)?,
            hops: requested
                .hops
                .checked_add(1)
                .ok_or(SwarmError::BudgetExhausted)?,
            ..requested
        };
        Ok((self.debit(debit)?, child))
    }

    fn debit(self, debit: BudgetInput) -> Result<Self, SwarmError> {
        Ok(Self::from_amounts(
            self.totals(),
            subtract(self.remaining(), debit)?,
        ))
    }
}

fn subtract(available: BudgetInput, debit: BudgetInput) -> Result<BudgetInput, SwarmError> {
    if available
        .tokens
        .is_some_and(|tokens| tokens < debit.tokens.unwrap_or_default())
        || available.wall_secs < debit.wall_secs
        || available.messages < debit.messages
        || available.hops < debit.hops
    {
        return Err(SwarmError::BudgetExhausted);
    }
    Ok(available.difference(debit))
}

pub fn read(conn: &Connection, task_id: i64, attempt: i64) -> Result<Option<Budget>> {
    query_one(
        conn,
        "SELECT tokens,wall_secs,messages,hops,tokens_left,wall_secs_left,messages_left,hops_left
         FROM swarm_budgets WHERE task_id=?1 AND attempt=?2",
        params![task_id, attempt],
        |row| {
            Ok(Budget::from_amounts(
                BudgetInput {
                    tokens: row.get(0)?,
                    wall_secs: row.get(1)?,
                    messages: row.get(2)?,
                    hops: row.get(3)?,
                },
                BudgetInput {
                    tokens: row.get(4)?,
                    wall_secs: row.get(5)?,
                    messages: row.get(6)?,
                    hops: row.get(7)?,
                },
            ))
        },
    )
}

fn write(tx: &Tx<'_>, task_id: i64, attempt: i64, budget: Budget) -> Result<()> {
    tx.conn().execute(
        "INSERT INTO swarm_budgets(task_id,attempt,tokens,wall_secs,messages,hops,
            tokens_left,wall_secs_left,messages_left,hops_left,token_meter)
         VALUES (?,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(task_id,attempt) DO UPDATE SET
            tokens=excluded.tokens,wall_secs=excluded.wall_secs,messages=excluded.messages,
            hops=excluded.hops,tokens_left=excluded.tokens_left,wall_secs_left=excluded.wall_secs_left,
            messages_left=excluded.messages_left,hops_left=excluded.hops_left,token_meter=excluded.token_meter",
        params![
            task_id,
            attempt,
            budget.tokens,
            budget.wall_secs,
            budget.messages,
            budget.hops,
            budget.tokens_left,
            budget.wall_secs_left,
            budget.messages_left,
            budget.hops_left,
            budget.token_meter
        ],
    )?;
    Ok(())
}

struct Entry {
    task_id: i64,
    attempt: i64,
    kind: &'static str,
    child_task_id: Option<i64>,
    actor: Actor,
    delta: BudgetInput,
    detail: Value,
}

impl Entry {
    fn write(self, tx: &Tx<'_>) -> Result<i64> {
        let (user_id, agent_id) = match self.actor {
            Actor::Human(id) => (Some(id), None),
            Actor::Agent(id) => (None, Some(id)),
            Actor::System => (None, None),
        };
        Ok(tx.conn().query_row(
            "INSERT INTO swarm_budget_entries(task_id,attempt,kind,child_task_id,actor_user_id,
                actor_agent_id,tokens_delta,wall_secs_delta,messages_delta,hops_delta,detail,at_ms)
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?) RETURNING id",
            params![
                self.task_id,
                self.attempt,
                self.kind,
                self.child_task_id,
                user_id,
                agent_id,
                self.delta.tokens,
                self.delta.wall_secs,
                self.delta.messages,
                self.delta.hops,
                self.detail.to_string(),
                now_ms(tx.now())
            ],
            |row| row.get(0),
        )?)
    }
}

pub(super) fn ensure(tx: &Tx<'_>, task_id: i64, attempt: i64) -> Result<Budget> {
    if let Some(budget) = read(tx.conn(), task_id, attempt)? {
        return Ok(budget);
    }
    // Attempts created before the budget migration receive the default on their first write.
    grant(
        tx,
        task_id,
        attempt,
        BudgetInput::default(),
        Actor::System,
        "initial",
    )
}

pub(super) fn initialize(
    tx: &Tx<'_>,
    task_id: i64,
    attempt: i64,
    input: Option<BudgetInput>,
    user_id: i64,
) -> Result<()> {
    grant(
        tx,
        task_id,
        attempt,
        input.unwrap_or_default(),
        Actor::Human(user_id),
        "initial",
    )?;
    Ok(())
}

fn grant(
    tx: &Tx<'_>,
    task_id: i64,
    attempt: i64,
    input: BudgetInput,
    actor: Actor,
    kind: &'static str,
) -> Result<Budget> {
    let budget = Budget::new(input)?;
    write(tx, task_id, attempt, budget)?;
    Entry {
        task_id,
        attempt,
        kind,
        child_task_id: None,
        actor,
        delta: input,
        detail: json!({}),
    }
    .write(tx)?;
    Ok(budget)
}

pub(super) fn reset(
    tx: &Tx<'_>,
    task_id: i64,
    previous_attempt: i64,
    attempt: i64,
    input: Option<BudgetInput>,
    user_id: i64,
) -> Result<()> {
    let previous = ensure(tx, task_id, previous_attempt)?;
    if !is_delegated(tx.conn(), task_id)? {
        grant(
            tx,
            task_id,
            attempt,
            input.unwrap_or(previous.totals()),
            Actor::Human(user_id),
            "reopen",
        )?;
        return Ok(());
    }

    let remaining = previous.remaining();
    let new = if let Some(input) = input {
        validate_delegated_limit(remaining, input)?;
        Budget::new(input)?
    } else {
        // A fully spent wall allowance can still be recorded on a new attempt.
        Budget::from_amounts(
            BudgetInput {
                wall_secs: remaining.wall_secs.max(1),
                ..remaining
            },
            remaining,
        )
    };
    let moved = new.remaining();
    write(tx, task_id, previous_attempt, previous.debit(moved)?)?;
    write(tx, task_id, attempt, new)?;
    for (entry_attempt, other_attempt, delta) in [
        (previous_attempt, attempt, moved.negated()),
        (attempt, previous_attempt, moved),
    ] {
        Entry {
            task_id,
            attempt: entry_attempt,
            kind: "reopen",
            child_task_id: None,
            actor: Actor::Human(user_id),
            delta,
            detail: json!({"otherAttempt": other_attempt}),
        }
        .write(tx)?;
    }
    Ok(())
}

pub fn update(tx: &mut Tx<'_>, task_id: i64, user_id: i64, input: BudgetInput) -> Result<()> {
    let task = managed_open(tx.conn(), task_id, user_id)?;
    let budget = ensure(tx, task_id, task.attempt)?;
    input.validate()?;
    let totals = budget.totals();
    if is_delegated(tx.conn(), task_id)? {
        validate_delegated_limit(totals, input)?;
    }
    let spent = totals.difference(budget.remaining());
    if input.tokens.is_some() != totals.tokens.is_some()
        && (budget.remaining() != totals || has_budget_activity(tx.conn(), task_id, task.attempt)?)
    {
        return Err(SwarmError::Invalid(
            "A budget's token meter cannot change after usage or delegation",
        )
        .into());
    }
    let left = subtract(input, spent)?;
    write(tx, task_id, task.attempt, Budget::from_amounts(input, left))?;
    Entry {
        task_id,
        attempt: task.attempt,
        kind: "initial",
        child_task_id: None,
        actor: Actor::Human(user_id),
        delta: input.difference(totals),
        detail: json!({"reason": "update", "previous": totals, "budget": input}),
    }
    .write(tx)?;
    ThreadWorkChange::emit(tx, task_id);
    Ok(())
}

fn is_delegated(conn: &Connection, task_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT parent_id IS NOT NULL FROM swarm_tasks WHERE thread_id=?",
        [task_id],
        |row| row.get(0),
    )?)
}

fn has_budget_activity(conn: &Connection, task_id: i64, attempt: i64) -> Result<bool> {
    crate::sql::exists(
        conn,
        "SELECT 1 FROM swarm_budget_entries
         WHERE task_id=?1 AND attempt=?2 AND kind IN ('usage','carve_out') LIMIT 1",
        params![task_id, attempt],
    )
}

fn validate_delegated_limit(available: BudgetInput, input: BudgetInput) -> Result<()> {
    if available.tokens.is_some() != input.tokens.is_some() {
        return Err(SwarmError::Invalid("The delegated token meter cannot change").into());
    }
    subtract(available, input)?;
    Ok(())
}

pub(super) fn record_carve(
    tx: &Tx<'_>,
    parent: (i64, i64),
    child_id: i64,
    agent_id: i64,
    before: Budget,
    after: Budget,
    child: Budget,
) -> Result<()> {
    let (task_id, attempt) = parent;
    write(tx, task_id, attempt, after)?;
    write(tx, child_id, 1, child)?;
    Entry {
        task_id,
        attempt,
        kind: "carve_out",
        child_task_id: Some(child_id),
        actor: Actor::Agent(agent_id),
        delta: after.remaining().difference(before.remaining()),
        detail: json!({"reservation": child.totals(), "requestMessages": 1, "requestHops": 1}),
    }
    .write(tx)?;
    Entry {
        task_id: child_id,
        attempt: 1,
        kind: "carve_in",
        child_task_id: None,
        actor: Actor::Agent(agent_id),
        delta: child.totals(),
        detail: json!({"parentTaskId": task_id, "parentAttempt": attempt}),
    }
    .write(tx)?;
    Ok(())
}

#[derive(Debug, Deserialize, Serialize)]
pub struct UsageSubmission {
    #[serde(alias = "lease_fence")]
    pub fence: String,
    #[serde(skip_serializing)]
    pub idempotency_key: String,
    pub attempt: Option<i64>,
    pub generation: Option<i64>,
    pub tokens: Option<i64>,
    #[serde(default, alias = "wallSecs")]
    pub wall_secs: i64,
    #[serde(default)]
    pub messages: i64,
}

pub fn record_usage(
    tx: &mut Tx<'_>,
    task_id: i64,
    agent_id: i64,
    secret: &[u8],
    submission: &UsageSubmission,
) -> Result<Exposed<Value>> {
    tx.savepoint(|tx| {
        let command = AgentCommand::new(
            tx,
            task_id,
            agent_id,
            Operation::Usage,
            &submission.idempotency_key,
            submission,
        )?;
        if let Some(response) = command.replay(tx)? {
            return Ok(response);
        }
        let live = command.verify(
            tx,
            &submission.fence,
            secret,
            submission.attempt,
            submission.generation,
        )?;
        let debit = BudgetInput {
            tokens: submission.tokens,
            wall_secs: submission.wall_secs,
            messages: submission.messages,
            hops: 0,
        };
        if debit.tokens.is_some_and(|tokens| tokens < 0)
            || debit.wall_secs < 0
            || debit.messages < 0
        {
            return Err(SwarmError::Invalid("Usage cannot be negative").into());
        }
        let before = ensure(tx, task_id, live.attempt)?;
        let budget = before.debit(debit)?;
        write(tx, task_id, live.attempt, budget)?;
        let entry_id = Entry {
            task_id,
            attempt: live.attempt,
            kind: "usage",
            child_task_id: None,
            actor: Actor::Agent(agent_id),
            delta: budget.remaining().difference(before.remaining()),
            detail: json!({"attested": debit, "leaseGeneration": live.generation}),
        }
        .write(tx)?;
        let body = json!({"budget": budget, "entryId": entry_id});
        let item_id = items::admit(
            tx,
            &NewItem {
                room_id: command.board_id,
                thread_id: Some(task_id),
                task: Some((task_id, live.attempt)),
                kind: "system",
                origin: ItemOrigin::Managed {
                    agent_id,
                    epoch: live.epoch,
                    through_seq: command.through_seq(tx, &live)?,
                },
                source: ItemSource::Act,
                source_id: &format!("swarm-usage:{entry_id}"),
                body: &body.to_string(),
            },
        )?;
        ThreadWorkChange::emit(tx, task_id);
        command.accept(
            tx,
            &live,
            item_id,
            json!({
                "task_id": task_id,
                "attempt": live.attempt,
                "generation": live.generation,
                "item_id": item_id,
                "budget_entry_id": entry_id,
                "budget": budget,
            }),
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bureaucracy {
    pub talk_count: i64,
    pub output_count: i64,
    pub talk_limit: i64,
    pub held: bool,
}

pub fn bureaucracy(conn: &Connection, task_id: i64, attempt: i64) -> Result<Bureaucracy> {
    Ok(conn.query_row(
        "SELECT COALESCE(c.talk_count,0),COALESCE(c.output_count,0),COALESCE(c.talk_limit,?3),
                (t.attempt=?2 AND t.hold_reason IS 'bureaucracy')
         FROM swarm_tasks t LEFT JOIN swarm_output_counters c ON c.task_id=t.thread_id AND c.attempt=?2
         WHERE t.thread_id=?1",
        params![task_id, attempt, DEFAULT_TALK_LIMIT],
        |row| {
            Ok(Bureaucracy {
                talk_count: row.get(0)?,
                output_count: row.get(1)?,
                talk_limit: row.get(2)?,
                held: row.get(3)?,
            })
        },
    )?)
}

pub fn record_output(tx: &Tx<'_>, task_id: i64, attempt: i64) -> Result<()> {
    tx.conn().execute(
        "INSERT INTO swarm_output_counters(task_id,attempt,output_count) VALUES (?1,?2,1)
         ON CONFLICT(task_id,attempt) DO UPDATE SET output_count=output_count+1",
        params![task_id, attempt],
    )?;
    Ok(())
}

pub fn record_talk(tx: &mut Tx<'_>, task_id: i64, agent_id: i64) -> Result<()> {
    let Some((board_id, attempt, hold)) = query_one(
        tx.conn(),
        "SELECT t.board_id,t.attempt,t.hold_reason FROM swarm_tasks t
         JOIN swarm_boards b ON b.room_id=t.board_id AND b.enabled=1
         WHERE t.thread_id=?1 AND t.phase='open' AND t.retired_ms IS NULL",
        [task_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        },
    )?
    else {
        return Ok(());
    };
    boards::authorize_worker(tx.conn(), board_id, agent_id)?;
    if hold.as_deref() == Some("bureaucracy") {
        return Err(SwarmError::BureaucracyHold.into());
    }
    let over_limit: bool = tx.conn().query_row(
        "INSERT INTO swarm_output_counters(task_id,attempt,talk_count)
         VALUES (?1,?2,1)
         ON CONFLICT(task_id,attempt) DO UPDATE SET talk_count=talk_count+1
         RETURNING talk_count-output_count > talk_limit",
        params![task_id, attempt],
        |row| row.get(0),
    )?;
    if over_limit && hold.is_none() {
        tx.conn().execute(
            "UPDATE swarm_tasks SET hold_reason='bureaucracy',revision=revision+1 WHERE thread_id=?",
            [task_id],
        )?;
        tx.conn().execute(
            "UPDATE swarm_output_counters SET held_ms=?3 WHERE task_id=?1 AND attempt=?2",
            params![task_id, attempt, now_ms(tx.now())],
        )?;
        tasks::record(
            tx,
            task_id,
            attempt,
            "hold",
            Actor::Agent(agent_id),
            None,
            None,
        )?;
        tasks::project(tx, task_id)?;
    }
    ThreadWorkChange::emit(tx, task_id);
    Ok(())
}

pub fn clear_hold(tx: &mut Tx<'_>, task_id: i64, user_id: i64) -> Result<()> {
    let task = managed_open(tx.conn(), task_id, user_id)?;
    let changed = tx.conn().execute(
        "UPDATE swarm_tasks SET hold_reason=NULL,revision=revision+1
         WHERE thread_id=? AND hold_reason='bureaucracy'",
        [task_id],
    )?;
    if changed > 0 {
        tx.conn().execute(
            "UPDATE swarm_output_counters SET talk_count=0,output_count=0,held_ms=NULL,
                 cleared_by_user_id=?3,cleared_ms=?4 WHERE task_id=?1 AND attempt=?2",
            params![task_id, task.attempt, user_id, now_ms(tx.now())],
        )?;
        tasks::record(
            tx,
            task_id,
            task.attempt,
            "hold",
            Actor::Human(user_id),
            None,
            None,
        )?;
        tasks::project(tx, task_id)?;
        ThreadWorkChange::emit(tx, task_id);
    }
    Ok(())
}

fn managed_open(conn: &Connection, task_id: i64, user_id: i64) -> Result<TaskState> {
    let task = tasks::state(conn, task_id)?;
    boards::require_manager(conn, task.board_id, user_id)?;
    let thread = ChannelThread::find(conn, task_id)?;
    if !boards::is_enabled(conn, task.board_id)?
        || task.phase != Phase::Open
        || thread.closed_at.is_some()
        || thread.locked_at.is_some()
        || thread.visibility != ThreadVisibility::Public
    {
        return Err(SwarmError::Conflict.into());
    }
    Ok(task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    #[test]
    fn carve_reserves_full_child_and_request_cost() {
        let input = BudgetInput {
            tokens: Some(10),
            wall_secs: 2,
            messages: 1,
            hops: 1,
        };
        let parent = Budget::new(input).unwrap();
        let child = BudgetInput {
            messages: 0,
            hops: 0,
            ..input
        };
        let (left, allocated) = parent.carve(child).unwrap();
        assert_eq!(allocated, Budget::new(child).unwrap());
        assert_eq!(
            left.remaining(),
            BudgetInput {
                tokens: Some(0),
                wall_secs: 0,
                messages: 0,
                hops: 0,
            }
        );
        assert_eq!(parent.carve(input), Err(SwarmError::BudgetExhausted));
        assert!(matches!(
            parent.carve(BudgetInput {
                tokens: None,
                ..child
            }),
            Err(SwarmError::Invalid(_))
        ));
    }

    #[test]
    fn carve_rejects_request_cost_overflow() {
        let input = BudgetInput {
            tokens: Some(i64::MAX),
            wall_secs: i64::MAX,
            messages: i64::MAX,
            hops: i64::MAX,
        };
        let parent = Budget::new(input).unwrap();
        assert_eq!(
            parent.carve(BudgetInput { hops: 0, ..input }),
            Err(SwarmError::BudgetExhausted)
        );
        assert_eq!(
            parent.carve(BudgetInput {
                messages: 0,
                ..input
            }),
            Err(SwarmError::BudgetExhausted)
        );
        let requested = BudgetInput {
            messages: i64::MAX - 1,
            hops: i64::MAX - 1,
            ..input
        };
        let (left, child) = parent.carve(requested).unwrap();
        assert_eq!((left.messages_left, left.hops_left), (0, 0));
        assert_eq!(child.totals(), requested);
    }

    #[test]
    fn budgets_conserve_all_meters_across_10_000_random_delegation_trees() {
        let mut rng = StdRng::seed_from_u64(20261203);
        for _ in 0..10_000 {
            let input = BudgetInput {
                tokens: Some(rng.random_range(1..=1_000)),
                wall_secs: rng.random_range(80..=320),
                messages: rng.random_range(32..=128),
                hops: rng.random_range(16..=64),
            };
            let mut nodes = vec![Budget::new(input).unwrap()];
            let mut spent = [0; 4];
            for _ in 0..rng.random_range(8..=48) {
                let parent_id = rng.random_range(0..nodes.len());
                let parent = nodes[parent_id];
                let tokens = parent.tokens_left.unwrap();
                if parent.wall_secs_left > 0
                    && parent.messages_left > 0
                    && parent.hops_left > 0
                    && (nodes.len() == 1 || rng.random_bool(0.6))
                {
                    let request = BudgetInput {
                        tokens: Some(rng.random_range(0..=tokens / 2)),
                        wall_secs: rng.random_range(1..=(parent.wall_secs_left / 2).max(1)),
                        messages: rng.random_range(0..=parent.messages_left / 2),
                        hops: rng.random_range(0..=parent.hops_left / 2),
                    };
                    let (left, child) = parent.carve(request).unwrap();
                    nodes[parent_id] = left;
                    nodes.push(child);
                    spent[2] += 1;
                    spent[3] += 1;
                } else {
                    let usage = BudgetInput {
                        tokens: Some(rng.random_range(0..=tokens)),
                        wall_secs: rng.random_range(0..=parent.wall_secs_left),
                        messages: rng.random_range(0..=parent.messages_left),
                        hops: 0,
                    };
                    nodes[parent_id] = parent.debit(usage).unwrap();
                    spent[0] += usage.tokens.unwrap();
                    spent[1] += usage.wall_secs;
                    spent[2] += usage.messages;
                }

                let remaining_and_spent = nodes.iter().fold(spent, |sum, budget| {
                    [
                        sum[0] + budget.tokens_left.unwrap(),
                        sum[1] + budget.wall_secs_left,
                        sum[2] + budget.messages_left,
                        sum[3] + budget.hops_left,
                    ]
                });
                assert_eq!(
                    remaining_and_spent,
                    [
                        input.tokens.unwrap(),
                        input.wall_secs,
                        input.messages,
                        input.hops
                    ]
                );
            }
            assert!(nodes.len() > 1);
        }
    }
}
