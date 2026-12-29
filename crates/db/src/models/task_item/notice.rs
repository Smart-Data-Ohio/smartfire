//! Tells a person what an agent put in their Tasks. Each agent's changes gather for a few seconds
//! in one durable row, then go out as one ordinary DM from the agent.
use jiff::SignedDuration;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

use super::{TaskItem, TaskState};
use crate::models::agent_direct_messages::{DirectMessageResult, open_and_post};
use crate::models::agent_posting::DriveInput;
use crate::models::audit_log;
use crate::sql::query_one;
use crate::{Agent, AgentKind, Event, Job, NewMessage, Result, Timestamp, Tx, User};

/// How long the first change waits for others.
pub const WINDOW: Duration = Duration::from_secs(5);
/// The most items a DM names.
const NAMED: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskNoticeJob {
    pub notice_id: i64,
}
impl Job for TaskNoticeJob {
    const CLASS: &'static str = "Task::NoticeJob";
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    task_id: i64,
    /// The version this change made.
    version: i64,
    created: bool,
}

/// Adds the change to the agent's pending notice, starting one if there's none. The row and its
/// job commit with the change.
pub(super) fn record(tx: &mut Tx<'_>, item: &TaskItem, created: bool) -> Result<()> {
    let now = tx.now();
    let pending = query_one(
        tx.conn(),
        "SELECT id,summary_json,deliver_after FROM task_notices WHERE owner_id=? AND agent_id=? AND delivered_at IS NULL",
        [item.owner_id, item.agent_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Timestamp>(2)?,
            ))
        },
    )?;
    let mut entry = Entry {
        task_id: item.id,
        version: item.version,
        created,
    };
    let Some((id, summary, deliver_after)) = pending else {
        // The last notice sent has nothing left to do.
        tx.conn().execute(
            "DELETE FROM task_notices WHERE owner_id=? AND agent_id=?",
            [item.owner_id, item.agent_id],
        )?;
        let id = tx.conn().query_row(
            "INSERT INTO task_notices(owner_id,agent_id,summary_json,deliver_after,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?5) RETURNING id",
            params![
                item.owner_id,
                item.agent_id,
                json!([entry]).to_string(),
                now.since(window()),
                now
            ],
            |row| row.get(0),
        )?;
        tx.emit_after_commit(Event::job_in(WINDOW, &TaskNoticeJob { notice_id: id }));
        return Ok(());
    };
    let mut entries = entries(&summary)?;
    if let Some(at) = entries.iter().position(|e| e.task_id == entry.task_id) {
        entry.created |= entries.remove(at).created;
    }
    entries.push(entry);
    tx.conn().execute(
        "UPDATE task_notices SET summary_json=?,updated_at=? WHERE id=?",
        params![json!(entries).to_string(), now, id],
    )?;
    if deliver_after < now {
        // Its job is late, or failed for good. A second one finds the row delivered.
        tx.emit_after_commit(Event::job(&TaskNoticeJob { notice_id: id }));
    }
    Ok(())
}

fn window() -> SignedDuration {
    SignedDuration::try_from(WINDOW).expect("a few seconds")
}

fn entries(summary: &str) -> Result<Vec<Entry>> {
    serde_json::from_str(summary).map_err(|error| crate::Error::Other(error.to_string()))
}

/// Sends the notice, once. Answers how long is left when it isn't due yet.
///
/// The agent or the person may have changed since: a notice either may no longer send or get is
/// dropped, as is one the agent's DM permission or daily budget refuses. The items stay unread.
pub fn deliver(tx: &mut Tx<'_>, notice_id: i64) -> Result<Option<Duration>> {
    let pending = query_one(
        tx.conn(),
        "SELECT owner_id,agent_id,summary_json,deliver_after FROM task_notices WHERE id=? AND delivered_at IS NULL",
        [notice_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Timestamp>(3)?,
            ))
        },
    )?;
    let Some((owner_id, agent_id, summary, deliver_after)) = pending else {
        return Ok(None);
    };
    let left = deliver_after.as_microsecond() - tx.now().as_microsecond();
    if left > 0 {
        return Ok(Some(Duration::from_micros(left.unsigned_abs())));
    }
    let sent = may_notify(tx, agent_id, owner_id)?
        && match message(tx, owner_id, &entries(&summary)?)? {
            Some(text) => {
                let attributes = NewMessage {
                    markdown_source: Some(text),
                    ..Default::default()
                };
                let audit = audit_log::Context::default();
                let posted = open_and_post(
                    tx,
                    agent_id,
                    owner_id,
                    attributes,
                    DriveInput::Absent,
                    &audit,
                )?;
                matches!(posted, DirectMessageResult::Posted { .. })
            }
            None => false,
        };
    if sent {
        tx.conn().execute(
            "UPDATE task_notices SET delivered_at=?1,updated_at=?1 WHERE id=?2",
            params![tx.now(), notice_id],
        )?;
    } else {
        tx.conn()
            .execute("DELETE FROM task_notices WHERE id=?", [notice_id])?;
    }
    Ok(None)
}

fn may_notify(tx: &Tx<'_>, agent_id: i64, owner_id: i64) -> Result<bool> {
    let Some(agent) = Agent::find(tx.conn(), agent_id)? else {
        return Ok(false);
    };
    let owner = User::find_by_id(tx.conn(), owner_id)?;
    Ok(!agent.paused()
        && agent.active(tx.conn())?
        && (agent.kind == AgentKind::Workspace || agent.owner_id == Some(owner_id))
        && owner.is_some_and(|user| user.is_active() && !user.is_bot()))
}

/// Names each item by its title now. An item the person closed since the change needs no notice.
fn message(tx: &Tx<'_>, owner_id: i64, entries: &[Entry]) -> Result<Option<String>> {
    let mut lines = Vec::new();
    for entry in entries {
        let item = match TaskItem::find_owned(tx.conn(), owner_id, entry.task_id) {
            Ok(item) => item,
            Err(crate::Error::RecordNotFound(_)) => continue,
            Err(error) => return Err(error),
        };
        if item.state == TaskState::Closed && item.version > entry.version {
            continue;
        }
        let change = if entry.created { "New" } else { "Updated" };
        lines.push(format!("{change} task: {}", item.title));
    }
    Ok(match lines.len() {
        0 => None,
        1 => lines.pop(),
        count => {
            lines.truncate(NAMED);
            if count > NAMED {
                lines.push(format!("{} more", count - NAMED));
            }
            Some(format!("- {}", lines.join("\n- ")))
        }
    })
}
