use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum SwarmPhase {
    Open,
    Verifying,
    Review,
    Closed,
    Expired,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum SwarmStakes {
    Low,
    Normal,
    High,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum SwarmReportKind {
    Done,
    Partial,
    Infeasible,
    Failed,
    Blocked,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SwarmAgent {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SwarmLease {
    pub agent_id: i64,
    pub agent_name: String,
    pub until_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SwarmTask {
    pub task_id: i64,
    pub phase: SwarmPhase,
    pub attempt: i64,
    pub stakes: SwarmStakes,
    pub deadline_ms: i64,
    pub lease: Option<SwarmLease>,
    pub approval_id: Option<i64>,
    pub hold_reason: Option<String>,
    pub started: bool,
    pub name: String,
    pub parent_task_id: Option<i64>,
    pub child_task_ids: Vec<i64>,
    pub blocked_by: Vec<SwarmDependency>,
    pub blocks: Vec<i64>,
    pub unresolved_blocker_count: usize,
    pub budget: Option<SwarmBudget>,
    pub bureaucracy: SwarmBureaucracy,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SwarmDependency {
    pub thread_id: i64,
    pub name: String,
    pub phase: SwarmPhase,
    pub report_kind: Option<SwarmReportKind>,
    pub satisfied: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SwarmTokenMeter {
    RunnerAttested,
    Unmetered,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SwarmBudget {
    pub tokens: Option<i64>,
    pub tokens_left: Option<i64>,
    pub wall_secs: i64,
    pub wall_secs_left: i64,
    pub messages: i64,
    pub messages_left: i64,
    pub hops: i64,
    pub hops_left: i64,
    pub token_meter: SwarmTokenMeter,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SwarmBureaucracy {
    pub talk_count: i64,
    pub output_count: i64,
    pub talk_limit: i64,
    pub held: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SwarmBudgetInput {
    pub tokens: Option<i64>,
    pub wall_secs: i64,
    pub messages: i64,
    pub hops: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateSwarmTask {
    pub budget: SwarmBudgetInput,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ReplaceSwarmDependencies {
    pub requires_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SwarmEvidence {
    pub obstacle: String,
    pub attempted: String,
    pub alternatives: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SwarmReport {
    pub id: i64,
    pub attempt: i64,
    pub kind: SwarmReportKind,
    pub body: Option<String>,
    pub evidence: Option<SwarmEvidence>,
    pub submitted_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SwarmBoard {
    pub enabled: bool,
    pub can_manage: bool,
    pub enrolled_agents: Vec<SwarmAgent>,
    pub eligible_agents: Vec<SwarmAgent>,
    pub tasks: Vec<SwarmTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SwarmWork {
    pub enabled: bool,
    pub can_manage: bool,
    pub task: Option<SwarmTask>,
    pub reports: Vec<SwarmReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct UpdateSwarmBoard {
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateSwarmTask {
    #[serde(default)]
    #[ts(optional)]
    pub stakes: Option<SwarmStakes>,
    #[serde(default, alias = "deadline_ms")]
    #[ts(optional)]
    pub deadline_ms: Option<i64>,
    #[serde(default)]
    #[ts(optional)]
    pub budget: Option<SwarmBudgetInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ReopenSwarmTask {
    pub expected_attempt: i64,
    #[serde(default, alias = "deadline_ms")]
    #[ts(optional)]
    pub deadline_ms: Option<i64>,
    #[serde(default)]
    #[ts(optional)]
    pub budget: Option<SwarmBudgetInput>,
}
