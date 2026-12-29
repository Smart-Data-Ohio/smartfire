//! BYO-agent shared thread/block summaries and personal summary preferences.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::Timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SummaryScope {
    Thread,
    Block,
    SpinOffDraft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SummaryStatus {
    Pending,
    Ready,
    Failed,
    Cancelled,
    Expired,
    Invalidated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SummaryAgentSource {
    Personal,
    WorkspaceDefault,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SummaryAgent {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub avatar_url: String,
    pub source: SummaryAgentSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SummaryAgentList {
    pub agents: Vec<SummaryAgent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SummarySettings {
    pub summary_agent_id: Option<i64>,
    pub summary_prompt: String,
    pub max_prompt_chars: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateSummarySettings {
    pub summary_agent_id: Option<i64>,
    pub summary_prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RequestSummary {
    pub scope: SummaryScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub message_ids: Option<Vec<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub through_message_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub refresh: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SummaryAuthor {
    pub id: i64,
    pub name: String,
    pub avatar_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SummaryRequestState {
    pub id: i64,
    pub room_id: i64,
    pub thread_id: i64,
    pub scope: SummaryScope,
    pub scope_key: String,
    pub status: SummaryStatus,
    pub agent: SummaryAuthor,
    pub requester_id: i64,
    pub body: Option<String>,
    pub body_html: Option<String>,
    pub model_label: Option<String>,
    pub error_message: Option<String>,
    pub source_ids: Vec<i64>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SharedSummary {
    pub scope: SummaryScope,
    pub scope_key: String,
    pub status: SummaryStatus,
    pub request_id: i64,
    pub requester_id: i64,
    pub can_cancel: bool,
    pub agent: SummaryAuthor,
    pub body: Option<String>,
    pub body_html: Option<String>,
    pub model_label: Option<String>,
    pub error_message: Option<String>,
    pub source_ids: Vec<i64>,
    pub newer_count: i64,
    pub stale: bool,
    pub updated_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ThreadSummaryList {
    pub room_id: i64,
    pub thread_id: i64,
    pub summaries: Vec<SharedSummary>,
    pub has_eligible_agent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ThreadSummariesUpdated {
    pub room_id: i64,
    pub thread_id: i64,
}
