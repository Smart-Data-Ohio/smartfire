//! The viewer's Tasks: questions and decisions agents put to them (`task_items`), beside the
//! approval requests they may decide.
//!
//! An inbox is its owner's alone. Someone else's item is a 404, for administrators too, and every
//! endpoint refuses agents and bots (403).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{AgentApproval, Timestamp, User};

/// `closed` items are the archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum TaskState {
    Open,
    Closed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum TaskClosureReason {
    Answered,
    Done,
    Dismissed,
}

/// `?sort=` of `GET /api/v1/tasks`. `manual` is the viewer's own order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum TaskSort {
    Manual,
    Latest,
    Channel,
    Agent,
}

/// One piece of an item, in the agent's order. A quote's message is in the item's `sources`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
#[ts(export)]
pub enum TaskBlock {
    Text { text: String },
    Quote { message_id: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskOption {
    pub id: String,
    pub label: String,
}

/// A message an item cites. `preview` is `null`, and `available` false, when it was deleted, the
/// viewer can't read it now, or they ignore its author: the item says nothing more about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskSource {
    pub message_id: i64,
    pub available: bool,
    pub preview: Option<TaskSourcePreview>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskSourcePreview {
    pub creator_id: i64,
    pub room_id: i64,
    /// The room as the viewer knows it.
    pub room_name: String,
    pub thread_id: Option<i64>,
    /// Plain text, cut at 1000 characters.
    pub body: String,
    pub created_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum TaskDestinationKind {
    /// The viewer's direct message with the agent.
    Dm,
    /// The room's timeline.
    Room,
    /// The thread of `messageId`, started by the answer if it doesn't exist.
    Thread,
}

/// Where an answer is posted. The ids are `null` when `available` is false: the room, thread or
/// message is gone or out of the viewer's reach, and an answer fails (409).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskDestination {
    pub kind: TaskDestinationKind,
    pub available: bool,
    /// `null` for a direct message that isn't open yet.
    pub room_id: Option<i64>,
    pub room_name: Option<String>,
    pub thread_id: Option<i64>,
    /// The anchor of a `thread` destination.
    pub message_id: Option<i64>,
}

/// A posted answer, while the viewer can still read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskMessage {
    pub id: i64,
    pub room_id: i64,
    pub thread_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskAnswer {
    pub option_ids: Vec<String>,
    pub body: Option<String>,
    pub message: Option<TaskMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskItem {
    pub id: i64,
    /// The proposing agent's bot user, in the reply's `users`.
    pub agent_user_id: i64,
    pub title: String,
    /// Plain text, shown before the blocks.
    pub description: Option<String>,
    /// Always present; empty for an item with none. Text blocks are plain text.
    pub blocks: Vec<TaskBlock>,
    /// Every message the item cites, the quotes among them. The ones no block quotes follow the
    /// blocks.
    pub sources: Vec<TaskSource>,
    pub options: Vec<TaskOption>,
    /// More than one option may be chosen.
    pub multiple: bool,
    pub destination: TaskDestination,
    pub state: TaskState,
    /// `null` while open.
    pub closure_reason: Option<TaskClosureReason>,
    /// Only for an item closed as `answered`.
    pub answer: Option<TaskAnswer>,
    /// What an action must name. Reading or moving the item leaves it alone.
    pub version: i64,
    pub unread: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub closed_at: Option<Timestamp>,
}

/// Both tabs' sizes, whichever the list is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskCounts {
    pub open: i64,
    pub archived: i64,
    pub pending_approvals: i64,
}

/// `GET /api/v1/tasks?archived=&sort=&direction=`: the open items, or with `archived=true` the
/// 500 closed last. `sort` defaults to `manual`; `direction` (`asc` or `desc`) defaults to `asc`,
/// and to `desc` for `latest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskList {
    pub items: Vec<TaskItem>,
    /// The pending requests the viewer may decide, newest first, in both lists. The cards'
    /// actions are the agent approval endpoints'.
    pub approvals: Vec<AgentApproval>,
    pub counts: TaskCounts,
    /// What a move must name.
    pub order_version: i64,
    /// The agents, and the authors of the previews.
    pub users: Vec<User>,
}

/// `GET /api/v1/tasks/:id`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskDetail {
    pub item: TaskItem,
    pub users: Vec<User>,
}

/// `GET /api/v1/tasks/unread`, and what `POST /api/v1/tasks/read` answers. The sidebar badge is
/// `unread` and `pendingApprovals` together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskUnread {
    /// Open items the viewer hasn't seen.
    pub unread: i64,
    pub open: i64,
    pub pending_approvals: i64,
}

/// `POST /api/v1/tasks/read`: at most 200 ids. Others' ids are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ReadTasks {
    pub ids: Vec<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum TaskActionKind {
    /// Posts `optionIds`' labels and `body` to the destination, and closes the item.
    Answer,
    Done,
    Dismiss,
    /// Reopens a closed item.
    Restore,
}

/// `POST /api/v1/tasks/:id/actions`, with an `Idempotency-Key` header. A stale `version`, a state
/// the action doesn't apply to, and a key already used for something else are each a 409, with
/// nothing posted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ActOnTask {
    pub action: TaskActionKind,
    pub version: i64,
    /// `answer` only, as `body` is; it needs one or the other.
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<String>>")]
    pub option_ids: Vec<String>,
    #[serde(default)]
    #[ts(optional)]
    pub body: Option<String>,
}

/// The item as the action left it, and the answer it posted. A repeated `Idempotency-Key` gets
/// the same two again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskActionResult {
    pub item: TaskItem,
    pub message: Option<TaskMessage>,
}

/// `POST /api/v1/tasks/:id/move`: next to one other item, or last without either. A stale
/// `orderVersion` is a 409.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MoveTask {
    pub order_version: i64,
    #[serde(default)]
    #[ts(optional)]
    pub before_id: Option<i64>,
    #[serde(default)]
    #[ts(optional)]
    pub after_id: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TaskOrder {
    pub order_version: i64,
}

/// The `tasks.changed` event on the owner's `user` topic: an item arrived, changed, was handled,
/// seen or moved. Tabs read the list and the counts again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TasksChanged {
    pub owner_id: i64,
}
