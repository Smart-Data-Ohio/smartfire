//! BYO-agent shared thread/block summaries and private spin-off drafts.
//!
//! No server-side LLM calls or API keys live here. Humans dispatch summary requests to their
//! personal agent or the workspace's configured default summary agent via an ordinary 1:1 DM,
//! and the assigned agent fetches the bounded source snapshot and posts the result back via
//! REST or MCP.

use std::collections::HashSet;

use jiff::SignedDuration;
use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::broadcasts::Broadcast;
use crate::models::{agent_access, agent_posting};
use crate::rich_text::RichText;
use crate::sql::{query_all, query_one};
use crate::{
    Account, Agent, AgentKind, ChannelThread, Connection, Message, NewMessage, Result, Role, Room,
    Timestamp, Tx, User,
};

pub const MAX_PROMPT_CHARS: usize = 2_000;
pub const MAX_BODY_CHARS: usize = 8_000;
pub const MAX_ERROR_CHARS: usize = 500;
pub const MAX_MODEL_LABEL_CHARS: usize = 128;
pub const MAX_IDEMPOTENCY_KEY_CHARS: usize = 128;
pub const MAX_SOURCE_MESSAGES: usize = 1_000;
pub const MAX_SOURCE_BYTES: usize = 300_000;
pub const MAX_PENDING_PER_REQUESTER: i64 = 3;
pub const REQUEST_TTL_SECS: i64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryScope {
    Thread,
    Block,
    SpinOffDraft,
}

impl SummaryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::Block => "block",
            Self::SpinOffDraft => "spin_off_draft",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "block" => Self::Block,
            "spin_off_draft" => Self::SpinOffDraft,
            _ => Self::Thread,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryStatus {
    Pending,
    Ready,
    Failed,
    Cancelled,
    Expired,
    Invalidated,
}

impl SummaryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::Invalidated => "invalidated",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "ready" => Self::Ready,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "expired" => Self::Expired,
            "invalidated" => Self::Invalidated,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryAgentSource {
    Personal,
    WorkspaceDefault,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryAgentCandidate {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub source: SummaryAgentSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSummaryPreference {
    pub user_id: i64,
    pub summary_agent_id: Option<i64>,
    pub summary_prompt: String,
    pub updated_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryRequest {
    pub id: i64,
    pub room_id: i64,
    pub thread_id: i64,
    pub requester_id: i64,
    pub agent_id: i64,
    pub scope: SummaryScope,
    pub scope_key: String,
    pub through_message_id: Option<i64>,
    pub source_ids: Vec<i64>,
    pub source_fingerprint: String,
    pub cache_key: String,
    pub instructions: String,
    pub idempotency_key: Option<String>,
    pub request_fingerprint: Option<String>,
    pub status: SummaryStatus,
    pub body: Option<String>,
    pub error_message: Option<String>,
    pub model_label: Option<String>,
    pub dm_room_id: Option<i64>,
    pub dm_message_id: Option<i64>,
    pub expires_at: Timestamp,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummarySourceMessage {
    pub id: i64,
    pub creator_id: i64,
    pub author_name: String,
    pub body: String,
    pub created_at: Timestamp,
    pub edited_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummarySources {
    pub root: Option<SummarySourceMessage>,
    pub sources: Vec<SummarySourceMessage>,
    pub source_ids: Vec<i64>,
    pub fingerprint: String,
    pub total_bytes: usize,
}

/// After-commit broadcast emitted when a shared thread/block summary changes state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSummariesChanged {
    pub room_id: i64,
    pub thread_id: i64,
}

impl crate::events::Broadcast for ThreadSummariesChanged {
    const KIND: &'static str = "SummaryRequest#changed";
}

#[derive(Debug, Clone)]
pub struct CreateSummaryInput {
    pub room_id: i64,
    pub thread_id: i64,
    pub requester_id: i64,
    pub scope: SummaryScope,
    pub message_ids: Vec<i64>,
    pub through_message_id: Option<i64>,
    pub refresh: bool,
    pub idempotency_key: Option<String>,
    pub scope_key_override: Option<String>,
    pub instructions_override: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateSummaryOutcome {
    Created(SummaryRequest),
    Reused(SummaryRequest),
    IdempotentReplay(SummaryRequest),
    IdempotencyConflict,
    NoEligibleAgent,
    TooManyPending,
    Invalid(String),
    Forbidden(String),
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelSummaryOutcome {
    Cancelled(Box<SummaryRequest>),
    AlreadyTerminal(SummaryStatus),
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitResultOutcome {
    Completed(SummaryRequest),
    Replayed(SummaryRequest),
    Expired,
    Invalidated,
    Conflict(String),
    NotFound,
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedSummaryEntry {
    pub scope: SummaryScope,
    pub scope_key: String,
    pub latest: SummaryRequest,
    pub latest_effective_status: SummaryStatus,
    pub ready: Option<SummaryRequest>,
    pub newer_count: i64,
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn normalize_text(raw: &str) -> String {
    if !raw.contains('\r') {
        return raw.to_owned();
    }
    raw.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn validate_prompt(raw: &str) -> std::result::Result<String, &'static str> {
    let normalized = normalize_text(raw).trim().to_owned();
    if normalized.contains('\0') {
        return Err("cannot contain NUL bytes");
    }
    if normalized.chars().count() > MAX_PROMPT_CHARS {
        return Err("is too long (maximum is 2000 characters)");
    }
    Ok(normalized)
}

pub fn validate_idempotency_key(raw: &str) -> std::result::Result<String, &'static str> {
    let key = raw.trim();
    if key.is_empty() {
        return Err("Idempotency-Key cannot be blank");
    }
    if key.len() > MAX_IDEMPOTENCY_KEY_CHARS {
        return Err("Idempotency-Key is too long (maximum is 128 characters)");
    }
    if !key.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err("Idempotency-Key must contain only printable ASCII characters");
    }
    Ok(key.to_owned())
}

fn validate_model_label(raw: Option<&str>) -> std::result::Result<Option<String>, &'static str> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err("model must not contain control characters");
    }
    if trimmed.chars().count() > MAX_MODEL_LABEL_CHARS {
        return Err("model is too long (maximum is 128 characters)");
    }
    Ok(Some(trimmed.to_owned()))
}

fn is_agent_eligible_base(conn: &Connection, agent: &Agent) -> Result<bool> {
    if agent.paused() || agent.suspended_at.is_some() {
        return Ok(false);
    }
    let bot = User::find(conn, agent.user_id)?;
    if !bot.is_active() {
        return Ok(false);
    }
    if agent.kind == AgentKind::Personal {
        let Some(owner_id) = agent.owner_id else {
            return Ok(false);
        };
        let owner = User::find_by_id(conn, owner_id)?;
        if owner.is_none_or(|u| !u.is_active()) {
            return Ok(false);
        }
        let enabled = Account::first(conn)?
            .map(|a| a.settings().member_agents_enabled())
            .unwrap_or(true);
        if !enabled {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Validates that `agent_id` can be configured as the workspace default summary agent.
pub fn validate_workspace_default_agent(
    conn: &Connection,
    agent_id: i64,
) -> std::result::Result<(), &'static str> {
    let Some(agent) = Agent::find(conn, agent_id).map_err(|_| "could not be loaded")? else {
        return Err("must be an active workspace agent");
    };
    if agent.kind == AgentKind::Personal {
        return Err("must be a workspace agent, not a personal agent");
    }
    if !is_agent_eligible_base(conn, &agent).map_err(|_| "could not be checked")? {
        return Err("must be an active, unpaused, unsuspended workspace agent");
    }
    Ok(())
}

fn agent_can_read_scope(
    conn: &Connection,
    agent: &Agent,
    room_id: Option<i64>,
    thread_id: Option<i64>,
) -> Result<bool> {
    if let Some(thread_id) = thread_id {
        let Some(thread) = ChannelThread::find_by_id(conn, thread_id)? else {
            return Ok(false);
        };
        if let Some(expected_room) = room_id
            && thread.room_id != expected_room
        {
            return Ok(false);
        }
        if !agent_access::capability_for_agent(
            conn,
            agent.id,
            "read_messages",
            Some(thread.room_id),
        )? {
            return Ok(false);
        }
        if !agent_access::thread_readable(conn, agent, &thread)? {
            return Ok(false);
        }
        return Ok(true);
    }
    if let Some(room_id) = room_id {
        return agent_access::capability_for_agent(conn, agent.id, "read_messages", Some(room_id));
    }
    Ok(true)
}

/// Lists active, unpaused, unsuspended agents `requester_id` may dispatch summaries to.
pub fn eligible_agents(
    conn: &Connection,
    requester_id: i64,
    room_id: Option<i64>,
    thread_id: Option<i64>,
) -> Result<Vec<SummaryAgentCandidate>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let personal_ids: Vec<i64> = query_all(
        conn,
        "SELECT a.id FROM agents a JOIN users u ON u.id = a.user_id
         WHERE a.kind = 'personal' AND a.owner_id = ?1 AND u.status = 0
         ORDER BY a.id ASC",
        [requester_id],
        |r| r.get(0),
    )?;
    for id in personal_ids {
        let Some(agent) = Agent::find(conn, id)? else {
            continue;
        };
        if !is_agent_eligible_base(conn, &agent)? {
            continue;
        }
        if !agent_can_read_scope(conn, &agent, room_id, thread_id)? {
            continue;
        }
        if seen.insert(agent.id) {
            let user = User::find(conn, agent.user_id)?;
            out.push(SummaryAgentCandidate {
                id: agent.id,
                user_id: agent.user_id,
                name: user.display_name().to_owned(),
                source: SummaryAgentSource::Personal,
            });
        }
    }

    if let Some(default_id) =
        Account::first(conn)?.and_then(|a| a.settings().default_summary_agent_id())
        && let Some(agent) = Agent::find(conn, default_id)?
        && agent.kind != AgentKind::Personal
        && is_agent_eligible_base(conn, &agent)?
        && agent_can_read_scope(conn, &agent, room_id, thread_id)?
        && seen.insert(agent.id)
    {
        let user = User::find(conn, agent.user_id)?;
        out.push(SummaryAgentCandidate {
            id: agent.id,
            user_id: agent.user_id,
            name: user.display_name().to_owned(),
            source: SummaryAgentSource::WorkspaceDefault,
        });
    }

    Ok(out)
}

pub fn resolve_effective_agent(
    conn: &Connection,
    requester_id: i64,
    room_id: i64,
    thread_id: i64,
) -> Result<Option<SummaryAgentCandidate>> {
    let pref = UserSummaryPreference::find(conn, requester_id)?;
    let candidates = eligible_agents(conn, requester_id, Some(room_id), Some(thread_id))?;
    if let Some(preferred_id) = pref.summary_agent_id
        && let Some(found) = candidates.iter().find(|c| c.id == preferred_id)
    {
        return Ok(Some(found.clone()));
    }
    if let Some(default_id) =
        Account::first(conn)?.and_then(|a| a.settings().default_summary_agent_id())
        && let Some(found) = candidates.iter().find(|c| c.id == default_id)
    {
        return Ok(Some(found.clone()));
    }
    Ok(candidates
        .into_iter()
        .find(|c| c.source == SummaryAgentSource::Personal))
}

impl UserSummaryPreference {
    pub fn find(conn: &Connection, user_id: i64) -> Result<Self> {
        Ok(query_one(
            conn,
            "SELECT user_id, summary_agent_id, summary_prompt, updated_at
             FROM user_summary_preferences WHERE user_id = ?1",
            [user_id],
            |row| {
                Ok(Self {
                    user_id: row.get("user_id")?,
                    summary_agent_id: row.get("summary_agent_id")?,
                    summary_prompt: row.get("summary_prompt")?,
                    updated_at: Some(row.get("updated_at")?),
                })
            },
        )?
        .unwrap_or(Self {
            user_id,
            summary_agent_id: None,
            summary_prompt: String::new(),
            updated_at: None,
        }))
    }

    pub fn save(
        tx: &mut Tx<'_>,
        user_id: i64,
        summary_agent_id: Option<i64>,
        raw_prompt: &str,
    ) -> Result<std::result::Result<Self, (&'static str, &'static str)>> {
        let prompt = match validate_prompt(raw_prompt) {
            Ok(p) => p,
            Err(msg) => return Ok(Err(("summaryPrompt", msg))),
        };
        if let Some(agent_id) = summary_agent_id {
            let eligible = eligible_agents(tx.conn(), user_id, None, None)?;
            if !eligible.iter().any(|candidate| candidate.id == agent_id) {
                return Ok(Err((
                    "summaryAgentId",
                    "must be one of your active personal agents or the workspace default summary agent",
                )));
            }
        }
        let now = tx.now();
        tx.conn().execute(
            "INSERT INTO user_summary_preferences (user_id, summary_agent_id, summary_prompt, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(user_id) DO UPDATE SET
               summary_agent_id = excluded.summary_agent_id,
               summary_prompt = excluded.summary_prompt,
               updated_at = excluded.updated_at",
            params![user_id, summary_agent_id, prompt, now],
        )?;
        Ok(Ok(Self {
            user_id,
            summary_agent_id,
            summary_prompt: prompt,
            updated_at: Some(now),
        }))
    }
}

fn is_bot_or_agent_user(conn: &Connection, user_id: i64) -> Result<bool> {
    let user = User::find_by_id(conn, user_id)?;
    if user.is_some_and(|u| matches!(u.role, Role::Bot | Role::WebhookAuthor)) {
        return Ok(true);
    }
    Ok(Agent::for_user(conn, user_id)?.is_some())
}

fn source_body(conn: &Connection, rich_text: &dyn RichText, message: &Message) -> Result<String> {
    if let Some(src) = message
        .markdown_source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(normalize_text(src));
    }
    Ok(normalize_text(&message.plain_text_body(conn, rich_text)?))
}

fn to_source_message(
    conn: &Connection,
    rich_text: &dyn RichText,
    message: &Message,
) -> Result<SummarySourceMessage> {
    let author_name = User::find_by_id(conn, message.creator_id)?
        .map(|u| u.display_name().to_owned())
        .unwrap_or_else(|| "Unknown".into());
    let body = source_body(conn, rich_text, message)?;
    Ok(SummarySourceMessage {
        id: message.id,
        creator_id: message.creator_id,
        author_name,
        body,
        created_at: message.created_at,
        edited_at: message.edited_at,
    })
}

fn compute_source_fingerprint(
    root: Option<&SummarySourceMessage>,
    sources: &[SummarySourceMessage],
) -> String {
    let mut rows: Vec<(bool, i64, i64, Option<String>, &str)> =
        Vec::with_capacity(sources.len() + usize::from(root.is_some()));
    if let Some(root) = root {
        rows.push((
            true,
            root.id,
            root.creator_id,
            root.edited_at.map(Timestamp::to_wire),
            &root.body,
        ));
    }
    for msg in sources {
        rows.push((
            false,
            msg.id,
            msg.creator_id,
            msg.edited_at.map(Timestamp::to_wire),
            &msg.body,
        ));
    }
    let encoded = serde_json::to_string(&rows).expect("canonical summary source rows encode");
    sha256_hex(&encoded)
}

fn compute_cache_key(
    thread_id: i64,
    scope_key: &str,
    source_fingerprint: &str,
    agent_id: i64,
    instructions: &str,
) -> String {
    let instructions_hash = sha256_hex(instructions);
    let encoded = serde_json::to_string(&(
        thread_id,
        scope_key,
        source_fingerprint,
        agent_id,
        instructions_hash,
    ))
    .expect("cache key encodes");
    sha256_hex(&encoded)
}

fn compute_request_fingerprint(
    thread_id: i64,
    scope: SummaryScope,
    message_ids: &[i64],
    through_message_id: Option<i64>,
    refresh: bool,
) -> String {
    let encoded = serde_json::to_string(&(
        thread_id,
        scope.as_str(),
        message_ids,
        through_message_id,
        refresh,
    ))
    .expect("request fingerprint encodes");
    sha256_hex(&encoded)
}

pub fn load_sources(
    conn: &Connection,
    rich_text: &dyn RichText,
    thread: &ChannelThread,
    scope: SummaryScope,
    block_ids: &[i64],
    through_message_id: Option<i64>,
) -> Result<std::result::Result<SummarySources, String>> {
    let root_message = match thread.parent_message_id {
        Some(parent_id) => Message::find_by_id(conn, parent_id)?,
        None => None,
    };
    let root = match &root_message {
        Some(msg) => Some(to_source_message(conn, rich_text, msg)?),
        None => None,
    };

    let reply_messages: Vec<Message> = match scope {
        SummaryScope::Thread => query_all(
            conn,
            "SELECT * FROM messages
             WHERE thread_id = ?1 AND system_note = 0 AND streaming = 0
             ORDER BY id ASC",
            [thread.id],
            Message::from_row,
        )?,
        SummaryScope::SpinOffDraft => match through_message_id {
            Some(ceiling) => query_all(
                conn,
                "SELECT * FROM messages
                 WHERE thread_id = ?1 AND system_note = 0 AND streaming = 0 AND id <= ?2
                 ORDER BY id ASC",
                params![thread.id, ceiling],
                Message::from_row,
            )?,
            None => query_all(
                conn,
                "SELECT * FROM messages
                 WHERE thread_id = ?1 AND system_note = 0 AND streaming = 0
                 ORDER BY id ASC",
                [thread.id],
                Message::from_row,
            )?,
        },
        SummaryScope::Block => {
            if block_ids.is_empty() {
                return Ok(Err("messageIds must contain at least one message".into()));
            }
            let mut prev = 0_i64;
            for &id in block_ids {
                if id <= prev {
                    return Ok(Err(
                        "messageIds must be strictly increasing without duplicates".into(),
                    ));
                }
                prev = id;
            }
            let first = block_ids[0];
            let last = *block_ids.last().unwrap();
            let span: Vec<Message> = query_all(
                conn,
                "SELECT * FROM messages
                 WHERE thread_id = ?1 AND system_note = 0 AND streaming = 0
                   AND id >= ?2 AND id <= ?3
                 ORDER BY id ASC",
                params![thread.id, first, last],
                Message::from_row,
            )?;
            let span_ids: Vec<i64> = span.iter().map(|m| m.id).collect();
            if span_ids != block_ids {
                return Ok(Err(
                    "messageIds must be consecutive finished non-system replies in this thread"
                        .into(),
                ));
            }
            for msg in &span {
                if !is_bot_or_agent_user(conn, msg.creator_id)? {
                    return Ok(Err(
                        "messageIds must all be authored by an agent or bot".into()
                    ));
                }
            }
            span
        }
    };

    let mut sources = Vec::with_capacity(reply_messages.len());
    for msg in &reply_messages {
        sources.push(to_source_message(conn, rich_text, msg)?);
    }

    let mut source_ids = Vec::with_capacity(
        sources.len() + usize::from(scope != SummaryScope::Block && root.is_some()),
    );
    if scope != SummaryScope::Block
        && let Some(ref root_msg) = root
    {
        source_ids.push(root_msg.id);
    }
    source_ids.extend(sources.iter().map(|s| s.id));

    if source_ids.is_empty() {
        return Ok(Err("No finished messages available to summarize".into()));
    }
    if source_ids.len() > MAX_SOURCE_MESSAGES {
        return Ok(Err(format!(
            "Too many messages to summarize ({} exceeds limit of {MAX_SOURCE_MESSAGES})",
            source_ids.len()
        )));
    }

    let total_bytes: usize = root
        .as_ref()
        .map_or(0, |r| r.body.len())
        .saturating_add(sources.iter().map(|s| s.body.len()).sum::<usize>());
    if total_bytes > MAX_SOURCE_BYTES {
        return Ok(Err(format!(
            "Source text is too large to summarize ({total_bytes} bytes exceeds limit of {MAX_SOURCE_BYTES} bytes)"
        )));
    }

    let fingerprint = compute_source_fingerprint(root.as_ref(), &sources);
    Ok(Ok(SummarySources {
        root,
        sources,
        source_ids,
        fingerprint,
        total_bytes,
    }))
}

/// Recomputes live sources for an existing `SummaryRequest` to verify freshness.
pub fn live_sources_for_request(
    conn: &Connection,
    rich_text: &dyn RichText,
    req: &SummaryRequest,
) -> Result<Option<SummarySources>> {
    let Some(room) = Room::find_by_id(conn, req.room_id)? else {
        return Ok(None);
    };
    if room.deleted_at.is_some() {
        return Ok(None);
    }
    let Some(thread) = ChannelThread::find_by_id(conn, req.thread_id)? else {
        return Ok(None);
    };
    let loaded = load_sources(
        conn,
        rich_text,
        &thread,
        req.scope,
        if req.scope == SummaryScope::Block {
            &req.source_ids
        } else {
            &[]
        },
        req.through_message_id,
    )?;
    match loaded {
        Ok(sources) => Ok(Some(sources)),
        Err(_) => Ok(None),
    }
}

pub fn fingerprint_matches_live(
    conn: &Connection,
    rich_text: &dyn RichText,
    req: &SummaryRequest,
) -> Result<bool> {
    Ok(live_sources_for_request(conn, rich_text, req)?
        .is_some_and(|sources| sources.fingerprint == req.source_fingerprint))
}

impl SummaryRequest {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let scope_raw: String = row.get("scope")?;
        let status_raw: String = row.get("status")?;
        let source_ids_json: String = row.get("source_ids_json")?;
        let source_ids: Vec<i64> = serde_json::from_str(&source_ids_json).unwrap_or_default();
        Ok(Self {
            id: row.get("id")?,
            room_id: row.get("room_id")?,
            thread_id: row.get("thread_id")?,
            requester_id: row.get("requester_id")?,
            agent_id: row.get("agent_id")?,
            scope: SummaryScope::from_db(&scope_raw),
            scope_key: row.get("scope_key")?,
            through_message_id: row.get("through_message_id")?,
            source_ids,
            source_fingerprint: row.get("source_fingerprint")?,
            cache_key: row.get("cache_key")?,
            instructions: row.get("instructions")?,
            idempotency_key: row.get("idempotency_key")?,
            request_fingerprint: row.get("request_fingerprint")?,
            status: SummaryStatus::from_db(&status_raw),
            body: row.get("body")?,
            error_message: row.get("error_message")?,
            model_label: row.get("model_label")?,
            dm_room_id: row.get("dm_room_id")?,
            dm_message_id: row.get("dm_message_id")?,
            expires_at: row.get("expires_at")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            completed_at: row.get("completed_at")?,
        })
    }

    pub fn find_by_id(conn: &Connection, id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            "SELECT * FROM summary_requests WHERE id = ?1",
            [id],
            Self::from_row,
        )
    }

    fn find_by_idempotency(
        conn: &Connection,
        requester_id: i64,
        key: &str,
    ) -> Result<Option<Self>> {
        query_one(
            conn,
            "SELECT * FROM summary_requests WHERE requester_id = ?1 AND idempotency_key = ?2",
            params![requester_id, key],
            Self::from_row,
        )
    }

    fn find_matching_cache(
        conn: &Connection,
        rich_text: &dyn RichText,
        cache_key: &str,
        now: Timestamp,
    ) -> Result<Option<Self>> {
        let candidates = query_all(
            conn,
            "SELECT * FROM summary_requests
             WHERE cache_key = ?1 AND status IN ('ready', 'pending')
             ORDER BY CASE status WHEN 'ready' THEN 0 ELSE 1 END, id DESC
             LIMIT 10",
            [cache_key],
            Self::from_row,
        )?;
        for req in candidates {
            if req.status == SummaryStatus::Pending && req.expires_at <= now {
                continue;
            }
            if fingerprint_matches_live(conn, rich_text, &req)? {
                return Ok(Some(req));
            }
        }
        Ok(None)
    }

    pub fn sweep_requester_pending(tx: &mut Tx<'_>, requester_id: i64) -> Result<()> {
        let now = tx.now();
        let expired: Vec<(i64, i64, i64, String)> = query_all(
            tx.conn(),
            "SELECT id, room_id, thread_id, scope FROM summary_requests
             WHERE requester_id = ?1 AND status = 'pending' AND expires_at <= ?2",
            params![requester_id, now],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        for (id, room_id, thread_id, scope) in expired {
            tx.conn().execute(
                "UPDATE summary_requests SET status = 'expired', updated_at = ?1, completed_at = ?1 WHERE id = ?2 AND status = 'pending'",
                params![now, id],
            )?;
            if scope != "spin_off_draft" {
                tx.broadcast_after_commit_once(&ThreadSummariesChanged { room_id, thread_id });
            }
        }

        let remaining = query_all(
            tx.conn(),
            "SELECT * FROM summary_requests
             WHERE requester_id = ?1 AND status = 'pending'
             ORDER BY id ASC",
            [requester_id],
            Self::from_row,
        )?;
        for req in remaining {
            if !fingerprint_matches_live(tx.conn(), tx.rich_text(), &req)? {
                tx.conn().execute(
                    "UPDATE summary_requests SET status = 'invalidated', updated_at = ?1, completed_at = ?1 WHERE id = ?2 AND status = 'pending'",
                    params![now, req.id],
                )?;
                if req.scope != SummaryScope::SpinOffDraft {
                    tx.broadcast_after_commit_once(&ThreadSummariesChanged {
                        room_id: req.room_id,
                        thread_id: req.thread_id,
                    });
                }
            }
        }
        Ok(())
    }

    /// Creates, replays, or reuses a summary request and dispatches the DM notification.
    pub fn request(tx: &mut Tx<'_>, input: CreateSummaryInput) -> Result<CreateSummaryOutcome> {
        let requester = User::find(tx.conn(), input.requester_id)?;
        if !requester.is_active() || requester.is_bot() {
            return Ok(CreateSummaryOutcome::Forbidden("Not allowed".into()));
        }
        let Some(room) = Room::find_by_id(tx.conn(), input.room_id)? else {
            return Ok(CreateSummaryOutcome::NotFound);
        };
        if room.deleted_at.is_some() {
            return Ok(CreateSummaryOutcome::NotFound);
        }
        let Some(thread) = ChannelThread::find_by_id(tx.conn(), input.thread_id)? else {
            return Ok(CreateSummaryOutcome::NotFound);
        };
        if thread.room_id != room.id || !thread.readable_by(tx.conn(), requester.id)? {
            return Ok(CreateSummaryOutcome::NotFound);
        }
        if !room.can_post(&requester, false) {
            return Ok(CreateSummaryOutcome::Forbidden(
                "You can't request summaries in this channel".into(),
            ));
        }

        let request_fingerprint = compute_request_fingerprint(
            thread.id,
            input.scope,
            &input.message_ids,
            input.through_message_id,
            input.refresh,
        );
        if let Some(ref key) = input.idempotency_key
            && let Some(existing) = Self::find_by_idempotency(tx.conn(), requester.id, key)?
        {
            if existing.request_fingerprint.as_deref() == Some(request_fingerprint.as_str()) {
                return Ok(CreateSummaryOutcome::IdempotentReplay(existing));
            }
            return Ok(CreateSummaryOutcome::IdempotencyConflict);
        }

        let loaded = load_sources(
            tx.conn(),
            tx.rich_text(),
            &thread,
            input.scope,
            &input.message_ids,
            input.through_message_id,
        )?;
        let sources = match loaded {
            Ok(sources) => sources,
            Err(message) => return Ok(CreateSummaryOutcome::Invalid(message)),
        };

        let Some(agent_candidate) =
            resolve_effective_agent(tx.conn(), requester.id, room.id, thread.id)?
        else {
            return Ok(CreateSummaryOutcome::NoEligibleAgent);
        };

        let scope_key = if let Some(override_key) = input.scope_key_override {
            override_key
        } else {
            match input.scope {
                SummaryScope::Thread => "thread".into(),
                SummaryScope::Block => format!("block:{}", input.message_ids[0]),
                SummaryScope::SpinOffDraft => "spin_off_draft:pending".into(),
            }
        };

        let pref = UserSummaryPreference::find(tx.conn(), requester.id)?;
        let instructions = input.instructions_override.unwrap_or(pref.summary_prompt);
        let cache_key = compute_cache_key(
            thread.id,
            &scope_key,
            &sources.fingerprint,
            agent_candidate.id,
            &instructions,
        );
        let now = tx.now();

        if !input.refresh
            && input.scope != SummaryScope::SpinOffDraft
            && let Some(cached) =
                Self::find_matching_cache(tx.conn(), tx.rich_text(), &cache_key, now)?
        {
            return Ok(CreateSummaryOutcome::Reused(cached));
        }

        Self::sweep_requester_pending(tx, requester.id)?;
        let pending_count: i64 = tx.conn().query_row(
            "SELECT COUNT(*) FROM summary_requests WHERE requester_id = ?1 AND status = 'pending'",
            [requester.id],
            |r| r.get(0),
        )?;
        if pending_count >= MAX_PENDING_PER_REQUESTER {
            if input.scope != SummaryScope::SpinOffDraft {
                let oldest_draft: Option<i64> = query_one(
                    tx.conn(),
                    "SELECT id FROM summary_requests
                     WHERE requester_id = ?1 AND status = 'pending' AND scope = 'spin_off_draft'
                     ORDER BY id ASC LIMIT 1",
                    [requester.id],
                    |r| r.get(0),
                )?;
                if let Some(draft_id) = oldest_draft {
                    tx.conn().execute(
                        "UPDATE summary_requests SET status = 'cancelled', updated_at = ?1, completed_at = ?1 WHERE id = ?2",
                        params![now, draft_id],
                    )?;
                } else {
                    return Ok(CreateSummaryOutcome::TooManyPending);
                }
            } else {
                return Ok(CreateSummaryOutcome::TooManyPending);
            }
        }

        let expires_at = now.ago(SignedDuration::from_secs(-REQUEST_TTL_SECS));
        let source_ids_json =
            serde_json::to_string(&sources.source_ids).expect("source ids encode");
        let id: i64 = tx.conn().query_row(
            "INSERT INTO summary_requests (
                room_id, thread_id, requester_id, agent_id, scope, scope_key,
                through_message_id, source_ids_json, source_fingerprint, cache_key,
                instructions, idempotency_key, request_fingerprint, status,
                expires_at, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'pending', ?14, ?15, ?15)
             RETURNING id",
            params![
                room.id,
                thread.id,
                requester.id,
                agent_candidate.id,
                input.scope.as_str(),
                scope_key,
                input.through_message_id,
                source_ids_json,
                sources.fingerprint,
                cache_key,
                instructions,
                input.idempotency_key,
                request_fingerprint,
                expires_at,
                now,
            ],
            |r| r.get(0),
        )?;

        let final_scope_key =
            if input.scope == SummaryScope::SpinOffDraft && scope_key == "spin_off_draft:pending" {
                let generated = format!("spin_off_draft:{id}");
                tx.conn().execute(
                    "UPDATE summary_requests SET scope_key = ?1 WHERE id = ?2",
                    params![generated, id],
                )?;
                generated
            } else {
                scope_key
            };

        let existing_dm =
            Room::find_direct_for(tx.conn(), &[requester.id, agent_candidate.user_id])?;
        let dm_room = match existing_dm {
            Some(dm) => dm,
            None => {
                let dm = Room::find_or_create_direct_for(
                    tx,
                    &[requester.id, agent_candidate.user_id],
                    requester.id,
                )?;
                for membership in dm.memberships(tx.conn())? {
                    tx.emit_after_commit(crate::Event::broadcast(&Broadcast::MembershipChanged {
                        membership_id: membership.id,
                    }));
                }
                dm
            }
        };

        let thread_label = thread.name.replace(['\r', '\n'], " ");
        let scope_label = match input.scope {
            SummaryScope::Thread => "thread summary",
            SummaryScope::Block => "agent reply block summary",
            SummaryScope::SpinOffDraft => "spin-off title and brief draft",
        };
        let dm_markdown = format!(
            "Summary request #{id} ({scope_label}) for thread \"{thread_label}\".\n\
             Fetch: `GET /agents/summary_requests/{id}` (MCP: `get_summary_request`)\n\
             Submit: `POST /agents/summary_requests/{id}/result` (MCP: `submit_summary_result`)"
        );
        let dm_message = Message::create(
            tx,
            NewMessage {
                room_id: dm_room.id,
                creator_id: requester.id,
                client_message_id: Some(format!("summary-request-{id}")),
                markdown_source: Some(dm_markdown),
                suppress_group_mentions: true,
                outside_text: true,
                ..Default::default()
            },
        )?;
        agent_posting::broadcast_create(tx, &dm_message)?;

        tx.conn().execute(
            "UPDATE summary_requests SET dm_room_id = ?1, dm_message_id = ?2, updated_at = ?3 WHERE id = ?4",
            params![dm_room.id, dm_message.id, now, id],
        )?;

        if input.scope != SummaryScope::SpinOffDraft {
            tx.broadcast_after_commit_once(&ThreadSummariesChanged {
                room_id: room.id,
                thread_id: thread.id,
            });
        }

        let created = Self {
            id,
            room_id: room.id,
            thread_id: thread.id,
            requester_id: requester.id,
            agent_id: agent_candidate.id,
            scope: input.scope,
            scope_key: final_scope_key,
            through_message_id: input.through_message_id,
            source_ids: sources.source_ids,
            source_fingerprint: sources.fingerprint,
            cache_key,
            instructions,
            idempotency_key: input.idempotency_key,
            request_fingerprint: Some(request_fingerprint),
            status: SummaryStatus::Pending,
            body: None,
            error_message: None,
            model_label: None,
            dm_room_id: Some(dm_room.id),
            dm_message_id: Some(dm_message.id),
            expires_at,
            created_at: now,
            updated_at: now,
            completed_at: None,
        };
        Ok(CreateSummaryOutcome::Created(created))
    }

    pub fn cancel(tx: &mut Tx<'_>, id: i64, requester_id: i64) -> Result<CancelSummaryOutcome> {
        let Some(mut req) = Self::find_by_id(tx.conn(), id)? else {
            return Ok(CancelSummaryOutcome::NotFound);
        };
        if req.requester_id != requester_id {
            return Ok(CancelSummaryOutcome::NotFound);
        }
        if req.status == SummaryStatus::Cancelled {
            return Ok(CancelSummaryOutcome::Cancelled(Box::new(req)));
        }
        if req.status != SummaryStatus::Pending {
            return Ok(CancelSummaryOutcome::AlreadyTerminal(req.status));
        }
        let now = tx.now();
        tx.conn().execute(
            "UPDATE summary_requests SET status = 'cancelled', updated_at = ?1, completed_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        req.status = SummaryStatus::Cancelled;
        req.updated_at = now;
        req.completed_at = Some(now);
        if req.scope != SummaryScope::SpinOffDraft {
            tx.broadcast_after_commit_once(&ThreadSummariesChanged {
                room_id: req.room_id,
                thread_id: req.thread_id,
            });
        }
        Ok(CancelSummaryOutcome::Cancelled(Box::new(req)))
    }

    /// Lists shared (non-`spin_off_draft`) summaries grouped by `scope_key`, re-validating live
    /// source fingerprints on read.
    pub fn list_shared_for_thread(
        conn: &Connection,
        rich_text: &dyn RichText,
        thread_id: i64,
        now: Timestamp,
    ) -> Result<Vec<SharedSummaryEntry>> {
        let rows = query_all(
            conn,
            "SELECT * FROM summary_requests
             WHERE thread_id = ?1 AND scope IN ('thread', 'block')
             ORDER BY id DESC",
            [thread_id],
            Self::from_row,
        )?;
        let mut grouped: Vec<(String, Vec<SummaryRequest>)> = Vec::new();
        for req in rows {
            if let Some((_, bucket)) = grouped.iter_mut().find(|(key, _)| key == &req.scope_key) {
                bucket.push(req);
            } else {
                grouped.push((req.scope_key.clone(), vec![req]));
            }
        }

        let thread = ChannelThread::find_by_id(conn, thread_id)?;
        let root_id = thread.as_ref().and_then(|t| t.parent_message_id);

        let mut entries = Vec::with_capacity(grouped.len());
        for (scope_key, bucket) in grouped {
            let latest = bucket[0].clone();
            let latest_effective_status = effective_status(conn, rich_text, &latest, now)?;
            let mut ready = None;
            for candidate in &bucket {
                if candidate.status == SummaryStatus::Ready
                    && fingerprint_matches_live(conn, rich_text, candidate)?
                {
                    ready = Some(candidate.clone());
                    break;
                }
            }
            let newer_count = if latest.scope == SummaryScope::Thread {
                let reference = ready.as_ref().unwrap_or(&latest);
                let last_reply_id = reference
                    .source_ids
                    .iter()
                    .copied()
                    .filter(|id| Some(*id) != root_id)
                    .max();
                match last_reply_id {
                    Some(last_id) => conn.query_row(
                        "SELECT COUNT(*) FROM messages
                         WHERE thread_id = ?1 AND system_note = 0 AND streaming = 0 AND id > ?2",
                        params![thread_id, last_id],
                        |r| r.get(0),
                    )?,
                    None => conn.query_row(
                        "SELECT COUNT(*) FROM messages
                         WHERE thread_id = ?1 AND system_note = 0 AND streaming = 0",
                        [thread_id],
                        |r| r.get(0),
                    )?,
                }
            } else {
                0
            };
            entries.push(SharedSummaryEntry {
                scope: latest.scope,
                scope_key,
                latest,
                latest_effective_status,
                ready,
                newer_count,
            });
        }
        Ok(entries)
    }

    /// Verifies that both the requester and the assigned agent can still read the request's scope.
    pub fn authorized_for_agent(
        conn: &Connection,
        id: i64,
        agent_id: i64,
    ) -> Result<Option<(SummaryRequest, Agent, ChannelThread)>> {
        let Some(req) = Self::find_by_id(conn, id)? else {
            return Ok(None);
        };
        if req.agent_id != agent_id {
            return Ok(None);
        }
        let Some(agent) = Agent::find(conn, agent_id)? else {
            return Ok(None);
        };
        if !is_agent_eligible_base(conn, &agent)? {
            return Ok(None);
        }
        let Some(room) = Room::find_by_id(conn, req.room_id)? else {
            return Ok(None);
        };
        if room.deleted_at.is_some() {
            return Ok(None);
        }
        let Some(thread) = ChannelThread::find_by_id(conn, req.thread_id)? else {
            return Ok(None);
        };
        let Some(requester) = User::find_by_id(conn, req.requester_id)? else {
            return Ok(None);
        };
        if !requester.is_active() || !thread.readable_by(conn, requester.id)? {
            return Ok(None);
        }
        if !agent_can_read_scope(conn, &agent, Some(room.id), Some(thread.id))? {
            return Ok(None);
        }
        Ok(Some((req, agent, thread)))
    }

    pub fn submit_result(
        tx: &mut Tx<'_>,
        id: i64,
        agent_id: i64,
        raw_body: Option<&str>,
        raw_model: Option<&str>,
        raw_error: Option<&str>,
    ) -> Result<SubmitResultOutcome> {
        let (body, model_label, error_message) = match (raw_body, raw_error) {
            (Some(body), None) => {
                let normalized = normalize_text(body).trim().to_owned();
                if normalized.is_empty() {
                    return Ok(SubmitResultOutcome::Invalid("body cannot be blank".into()));
                }
                if normalized.contains('\0') {
                    return Ok(SubmitResultOutcome::Invalid(
                        "body cannot contain NUL bytes".into(),
                    ));
                }
                if normalized.chars().count() > MAX_BODY_CHARS {
                    return Ok(SubmitResultOutcome::Invalid(format!(
                        "body is too long (maximum is {MAX_BODY_CHARS} characters)"
                    )));
                }
                let model = match validate_model_label(raw_model) {
                    Ok(m) => m,
                    Err(msg) => return Ok(SubmitResultOutcome::Invalid(msg.into())),
                };
                (Some(normalized), model, None)
            }
            (None, Some(err)) => {
                let normalized = normalize_text(err).trim().to_owned();
                if normalized.is_empty() {
                    return Ok(SubmitResultOutcome::Invalid("error cannot be blank".into()));
                }
                if normalized.contains('\0') {
                    return Ok(SubmitResultOutcome::Invalid(
                        "error cannot contain NUL bytes".into(),
                    ));
                }
                if normalized.chars().count() > MAX_ERROR_CHARS {
                    return Ok(SubmitResultOutcome::Invalid(format!(
                        "error is too long (maximum is {MAX_ERROR_CHARS} characters)"
                    )));
                }
                (None, None, Some(normalized))
            }
            (Some(_), Some(_)) => {
                return Ok(SubmitResultOutcome::Invalid(
                    "provide either body or error, not both".into(),
                ));
            }
            (None, None) => {
                return Ok(SubmitResultOutcome::Invalid(
                    "provide either body or error".into(),
                ));
            }
        };

        let Some((mut req, agent, _thread)) = Self::authorized_for_agent(tx.conn(), id, agent_id)?
        else {
            return Ok(SubmitResultOutcome::NotFound);
        };

        // Idempotent retries on already-finished requests return 200 OK.
        if req.status == SummaryStatus::Ready
            && body.is_some()
            && req.body == body
            && req.model_label == model_label
        {
            return Ok(SubmitResultOutcome::Replayed(req));
        }
        if req.status == SummaryStatus::Failed
            && error_message.is_some()
            && req.error_message == error_message
        {
            return Ok(SubmitResultOutcome::Replayed(req));
        }
        if req.status != SummaryStatus::Pending {
            return Ok(SubmitResultOutcome::Conflict(format!(
                "Summary request is already {}",
                req.status.as_str()
            )));
        }

        let now = tx.now();
        if now >= req.expires_at {
            tx.conn().execute(
                "UPDATE summary_requests SET status = 'expired', updated_at = ?1, completed_at = ?1 WHERE id = ?2",
                params![now, id],
            )?;
            if req.scope != SummaryScope::SpinOffDraft {
                tx.broadcast_after_commit_once(&ThreadSummariesChanged {
                    room_id: req.room_id,
                    thread_id: req.thread_id,
                });
            }
            return Ok(SubmitResultOutcome::Expired);
        }

        if !fingerprint_matches_live(tx.conn(), tx.rich_text(), &req)? {
            tx.conn().execute(
                "UPDATE summary_requests SET status = 'invalidated', updated_at = ?1, completed_at = ?1 WHERE id = ?2",
                params![now, id],
            )?;
            if req.scope != SummaryScope::SpinOffDraft {
                tx.broadcast_after_commit_once(&ThreadSummariesChanged {
                    room_id: req.room_id,
                    thread_id: req.thread_id,
                });
            }
            return Ok(SubmitResultOutcome::Invalidated);
        }

        if let Some(ref text) = body {
            tx.conn().execute(
                "UPDATE summary_requests
                 SET status = 'ready', body = ?1, model_label = ?2, error_message = NULL,
                     updated_at = ?3, completed_at = ?3
                 WHERE id = ?4",
                params![text, model_label, now, id],
            )?;
            req.status = SummaryStatus::Ready;
            req.body = Some(text.clone());
            req.model_label = model_label;
            req.error_message = None;
            req.updated_at = now;
            req.completed_at = Some(now);

            if req.scope == SummaryScope::SpinOffDraft {
                super::spin_off::apply_draft_result(tx, &req, &agent, text)?;
            }
        } else if let Some(ref err) = error_message {
            tx.conn().execute(
                "UPDATE summary_requests
                 SET status = 'failed', error_message = ?1, updated_at = ?2, completed_at = ?2
                 WHERE id = ?3",
                params![err, now, id],
            )?;
            req.status = SummaryStatus::Failed;
            req.error_message = Some(err.clone());
            req.updated_at = now;
            req.completed_at = Some(now);
        }

        if req.scope != SummaryScope::SpinOffDraft {
            tx.broadcast_after_commit_once(&ThreadSummariesChanged {
                room_id: req.room_id,
                thread_id: req.thread_id,
            });
        }

        Ok(SubmitResultOutcome::Completed(req))
    }
}

pub fn effective_status(
    conn: &Connection,
    rich_text: &dyn RichText,
    req: &SummaryRequest,
    now: Timestamp,
) -> Result<SummaryStatus> {
    if req.status == SummaryStatus::Pending && now >= req.expires_at {
        return Ok(SummaryStatus::Expired);
    }
    if matches!(req.status, SummaryStatus::Pending | SummaryStatus::Ready)
        && !fingerprint_matches_live(conn, rich_text, req)?
    {
        return Ok(SummaryStatus::Invalidated);
    }
    Ok(req.status)
}
