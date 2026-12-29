//! Spin-off threads linking a new root message back to a source conversation.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{MessageDTO, RoomDocAuthor, Timestamp};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SpinOffOrigin {
    pub id: i64,
    pub source_message_id: i64,
    pub source_room_id: i64,
    pub source_thread_id: Option<i64>,
    pub title: String,
    pub spin_off_title: String,
    pub can_rename: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateSpinOff {
    pub source_message_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub client_message_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SpinOffCreated {
    pub id: i64,
    pub source_room_id: i64,
    pub source_thread_id: Option<i64>,
    pub source_message_id: i64,
    pub child_room_id: i64,
    pub child_message_id: i64,
    pub child_thread_id: Option<i64>,
    pub title: String,
    pub copied_source: bool,
    pub draft_request_id: Option<i64>,
    pub message: MessageDTO,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RenameSpinOff {
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SpinOffItem {
    pub id: i64,
    pub parent_message_id: i64,
    pub child_room_id: i64,
    pub child_message_id: i64,
    pub child_thread_id: Option<i64>,
    pub title: String,
    pub creator: RoomDocAuthor,
    pub created_at: Timestamp,
    pub reply_count: i64,
    pub last_reply_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SpinOffList {
    pub spin_offs: Vec<SpinOffItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ShareSpinOffToParent {
    pub message_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SpinOffShared {
    pub source_room_id: i64,
    pub source_thread_id: i64,
    pub message_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ThreadSpinOffsUpdated {
    pub room_id: i64,
    pub thread_id: i64,
}
