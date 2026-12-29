//! Spin-off threads: link a new root message (and optional thread) back to a source message
//! with strict cross-channel privacy boundaries and optional BYO-agent title/brief drafting.

use std::collections::{HashMap, HashSet};

use campfire_richtext::markdown;
use regex::Regex;
use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

use crate::broadcasts::Broadcast;
use crate::models::{
    agent_access, agent_posting,
    channel_thread::{NewChannelThread, ThreadVisibility},
    summary::{CreateSummaryInput, CreateSummaryOutcome, SummaryRequest, SummaryScope},
};
use crate::sql::{query_all, query_one};
use crate::{
    Agent, ChannelThread, Connection, Membership, Message, NewMessage, Result, Room, RoomType,
    Timestamp, Tx, User,
};

pub const MAX_TITLE_CHARS: usize = 160;
pub const MAX_QUOTE_CHARS: usize = 500;
pub const DEFAULT_TITLE: &str = "Spin-off";
pub const CROSS_CHANNEL_DEFAULT_BODY: &str = "Spun off from another conversation.";

static USER_MENTION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<@(\d+)>").expect("user mention regex"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadSpinOff {
    pub id: i64,
    pub source_room_id: i64,
    pub source_thread_id: Option<i64>,
    pub source_message_id: i64,
    pub child_room_id: i64,
    pub child_message_id: i64,
    pub child_thread_id: Option<i64>,
    pub creator_id: i64,
    pub title: String,
    pub title_renamed: bool,
    pub draft_request_id: Option<i64>,
    pub post_draft_brief: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpinOffOriginInfo {
    pub id: i64,
    pub source_message_id: i64,
    pub source_room_id: i64,
    pub source_thread_id: Option<i64>,
    pub title: String,
    pub spin_off_title: String,
    pub creator_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateSpinOffInput {
    pub source_message_id: i64,
    pub destination_room_id: i64,
    pub creator_id: i64,
    pub creator_is_bot: bool,
    pub title: Option<String>,
    pub body: Option<String>,
    pub client_message_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CreateSpinOffOutcome {
    Created {
        spin_off: Box<ThreadSpinOff>,
        child_message: Box<Message>,
        copied_source: bool,
        draft_request: Option<Box<SummaryRequest>>,
    },
    NotFound,
    Forbidden(String),
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameSpinOffOutcome {
    Renamed(Box<ThreadSpinOff>),
    NotFound,
    Forbidden(String),
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ShareToParentOutcome {
    Shared {
        message: Box<Message>,
        thread: Box<ChannelThread>,
    },
    NotFound,
    Forbidden(String),
    Invalid(String),
}

/// After-commit broadcast emitted when a spin-off record is created or renamed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpinOffChanged {
    pub room_id: i64,
    pub message_id: i64,
}

impl crate::events::Broadcast for SpinOffChanged {
    const KIND: &'static str = "ThreadSpinOff#changed";
}

/// Cross-channel privacy gate: source content, derived titles, and auto-drafting are allowed
/// ONLY when the source is not in a private thread AND either the destination is the same room
/// or the source room is open and the destination is not a DM.
pub fn can_copy_source_content(
    source_room: &Room,
    source_thread: Option<&ChannelThread>,
    destination_room: &Room,
) -> bool {
    if source_thread.is_some_and(|thread| thread.visibility == ThreadVisibility::Private) {
        return false;
    }
    if destination_room.id == source_room.id {
        return true;
    }
    source_room.room_type == RoomType::Open && !destination_room.direct()
}

pub fn validate_explicit_title(raw: &str) -> std::result::Result<String, &'static str> {
    if raw.contains('\0') || raw.contains('\n') || raw.contains('\r') {
        return Err("title must be a single line without control characters");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("title cannot be blank");
    }
    if trimmed.chars().count() > MAX_TITLE_CHARS {
        return Err("title is too long (maximum is 160 characters)");
    }
    Ok(trimmed.to_owned())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut trimmed = collected
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect::<String>();
        trimmed.push('…');
        trimmed
    } else {
        collected
    }
}

/// Neutralizes `<@id>` and `@name` mentions so copied source quotes never notify anyone.
pub fn neutralize_mentions(source: &str) -> String {
    let no_user_tokens = USER_MENTION_RE.replace_all(source, "\\<@$1>");
    markdown::literal_person_mentions(&no_user_tokens)
}

fn derive_title_from_text(plain: &str) -> String {
    let first_line = plain
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let cleaned = first_line
        .trim_start_matches(['#', '>', '*', '-', ' '])
        .replace(['\t', '\r', '\n'], " ");
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        DEFAULT_TITLE.into()
    } else {
        truncate_chars(&collapsed, MAX_TITLE_CHARS)
    }
}

fn split_title_and_brief(text: &str) -> (String, String) {
    let normalized = super::summary::normalize_text(text);
    let mut lines = normalized.lines();
    let mut title_line = "";
    for line in lines.by_ref() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            title_line = trimmed;
            break;
        }
    }
    let title = derive_title_from_text(title_line);
    let brief = lines.collect::<Vec<_>>().join("\n").trim().to_owned();
    (title, brief)
}

fn quote_source_body(author_name: &str, plain_text: &str) -> String {
    let excerpt = truncate_chars(plain_text.trim(), MAX_QUOTE_CHARS);
    let neutralized = neutralize_mentions(&excerpt);
    let quoted_lines = neutralized
        .lines()
        .map(|line| {
            if line.is_empty() {
                ">".to_owned()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if quoted_lines.is_empty() {
        format!("> **{author_name}**")
    } else {
        format!("> **{author_name}:**\n{quoted_lines}")
    }
}

fn can_read_source(
    conn: &Connection,
    user_id: i64,
    message: &Message,
) -> Result<Option<(Room, Option<ChannelThread>)>> {
    let Some(room) = Room::find_by_id(conn, message.room_id)? else {
        return Ok(None);
    };
    if room.deleted_at.is_some() {
        return Ok(None);
    }
    if Membership::find_by_room_and_user(conn, room.id, user_id)?.is_none() {
        return Ok(None);
    }
    let thread = match message.thread_id {
        Some(thread_id) => {
            let Some(thread) = ChannelThread::find_by_id(conn, thread_id)? else {
                return Ok(None);
            };
            if !thread.readable_by(conn, user_id)? {
                return Ok(None);
            }
            Some(thread)
        }
        None => None,
    };
    Ok(Some((room, thread)))
}

impl ThreadSpinOff {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            source_room_id: row.get("source_room_id")?,
            source_thread_id: row.get("source_thread_id")?,
            source_message_id: row.get("source_message_id")?,
            child_room_id: row.get("child_room_id")?,
            child_message_id: row.get("child_message_id")?,
            child_thread_id: row.get("child_thread_id")?,
            creator_id: row.get("creator_id")?,
            title: row.get("title")?,
            title_renamed: row.get::<_, i64>("title_renamed")? != 0,
            draft_request_id: row.get("draft_request_id")?,
            post_draft_brief: row.get::<_, i64>("post_draft_brief")? != 0,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    pub fn find_by_id(conn: &Connection, id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            "SELECT * FROM thread_spin_offs WHERE id = ?1",
            [id],
            Self::from_row,
        )
    }

    pub fn find_by_child_message(conn: &Connection, child_message_id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            "SELECT * FROM thread_spin_offs WHERE child_message_id = ?1",
            [child_message_id],
            Self::from_row,
        )
    }

    pub fn find_by_draft_request(conn: &Connection, draft_request_id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            "SELECT * FROM thread_spin_offs WHERE draft_request_id = ?1",
            [draft_request_id],
            Self::from_row,
        )
    }

    pub fn for_source_message(conn: &Connection, source_message_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            "SELECT * FROM thread_spin_offs WHERE source_message_id = ?1 ORDER BY id ASC",
            [source_message_id],
            Self::from_row,
        )
    }

    pub fn for_source_thread(conn: &Connection, source_thread_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            "SELECT * FROM thread_spin_offs WHERE source_thread_id = ?1 ORDER BY id ASC",
            [source_thread_id],
            Self::from_row,
        )
    }

    /// Returns spin-off origin metadata for each child message whose source message is currently
    /// readable by `viewer_id`.
    pub fn origins_for_viewer(
        conn: &Connection,
        child_message_ids: &[i64],
        viewer_id: i64,
    ) -> Result<HashMap<i64, SpinOffOriginInfo>> {
        if child_message_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = query_all(
            conn,
            "SELECT * FROM thread_spin_offs
             WHERE child_message_id IN (SELECT value FROM json_each(?1))",
            [serde_json::json!(child_message_ids).to_string()],
            Self::from_row,
        )?;
        let mut out = HashMap::new();
        let mut source_room_cache: HashMap<i64, Option<Room>> = HashMap::new();
        let mut source_thread_cache: HashMap<i64, Option<ChannelThread>> = HashMap::new();
        let mut member_cache: HashSet<i64> = HashSet::new();
        let mut non_member_cache: HashSet<i64> = HashSet::new();

        for row in rows {
            let room = match source_room_cache.entry(row.source_room_id) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
                std::collections::hash_map::Entry::Vacant(entry) => entry
                    .insert(Room::find_by_id(conn, row.source_room_id)?)
                    .clone(),
            };
            let Some(room) = room.filter(|r| r.deleted_at.is_none()) else {
                continue;
            };
            let is_member = if member_cache.contains(&room.id) {
                true
            } else if non_member_cache.contains(&room.id) {
                false
            } else {
                let found = Membership::find_by_room_and_user(conn, room.id, viewer_id)?.is_some();
                if found {
                    member_cache.insert(room.id);
                } else {
                    non_member_cache.insert(room.id);
                }
                found
            };
            if !is_member {
                continue;
            }
            if let Some(source_thread_id) = row.source_thread_id {
                let thread = match source_thread_cache.entry(source_thread_id) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.get().clone(),
                    std::collections::hash_map::Entry::Vacant(entry) => entry
                        .insert(ChannelThread::find_by_id(conn, source_thread_id)?)
                        .clone(),
                };
                let Some(thread) = thread else {
                    continue;
                };
                if !thread.readable_by(conn, viewer_id)? {
                    continue;
                }
            }
            let room_title = room.name.unwrap_or_else(|| "Direct message".into());
            out.insert(
                row.child_message_id,
                SpinOffOriginInfo {
                    id: row.id,
                    source_message_id: row.source_message_id,
                    source_room_id: row.source_room_id,
                    source_thread_id: row.source_thread_id,
                    title: room_title,
                    spin_off_title: row.title,
                    creator_id: row.creator_id,
                },
            );
        }
        Ok(out)
    }

    pub fn create(tx: &mut Tx<'_>, input: CreateSpinOffInput) -> Result<CreateSpinOffOutcome> {
        let Some(source_message) = Message::find_by_id(tx.conn(), input.source_message_id)? else {
            return Ok(CreateSpinOffOutcome::NotFound);
        };
        let Some((source_room, source_thread)) =
            can_read_source(tx.conn(), input.creator_id, &source_message)?
        else {
            return Ok(CreateSpinOffOutcome::NotFound);
        };

        let Some(dest_room) = Room::find_by_id(tx.conn(), input.destination_room_id)? else {
            return Ok(CreateSpinOffOutcome::NotFound);
        };
        if dest_room.deleted_at.is_some() {
            return Ok(CreateSpinOffOutcome::NotFound);
        }
        if Membership::find_by_room_and_user(tx.conn(), dest_room.id, input.creator_id)?.is_none() {
            return Ok(CreateSpinOffOutcome::NotFound);
        }
        let creator = User::find(tx.conn(), input.creator_id)?;
        if !creator.is_active() || !dest_room.can_post(&creator, input.creator_is_bot) {
            return Ok(CreateSpinOffOutcome::Forbidden(
                "You can't post in this channel".into(),
            ));
        }

        let explicit_title = match input.title.as_deref() {
            Some(raw) if !raw.trim().is_empty() => match validate_explicit_title(raw) {
                Ok(t) => Some(t),
                Err(msg) => return Ok(CreateSpinOffOutcome::Invalid(msg.into())),
            },
            _ => None,
        };

        let explicit_body = match input.body.as_deref() {
            Some(raw) if !raw.trim().is_empty() => {
                if raw.chars().count() > crate::message::SOURCE_LIMIT {
                    return Ok(CreateSpinOffOutcome::Invalid(
                        "body is too long (maximum is 50000 characters)".into(),
                    ));
                }
                if raw.contains('\0') {
                    return Ok(CreateSpinOffOutcome::Invalid(
                        "body cannot contain NUL bytes".into(),
                    ));
                }
                Some(raw.to_owned())
            }
            _ => None,
        };

        let copied_source =
            can_copy_source_content(&source_room, source_thread.as_ref(), &dest_room);
        let title_renamed = explicit_title.is_some();
        let body_omitted = explicit_body.is_none();

        let source_plain = if copied_source && (explicit_title.is_none() || body_omitted) {
            source_message.plain_text_body(tx.conn(), tx.rich_text())?
        } else {
            String::new()
        };

        let title = if let Some(t) = explicit_title {
            t
        } else if copied_source {
            derive_title_from_text(&source_plain)
        } else {
            DEFAULT_TITLE.into()
        };

        let child_markdown = if let Some(b) = explicit_body {
            b
        } else if copied_source {
            let author_name = User::find_by_id(tx.conn(), source_message.creator_id)?
                .map(|u| u.display_name().to_owned())
                .unwrap_or_else(|| "Unknown".into());
            quote_source_body(&author_name, &source_plain)
        } else {
            CROSS_CHANNEL_DEFAULT_BODY.into()
        };

        let child_message = Message::create(
            tx,
            NewMessage {
                room_id: dest_room.id,
                creator_id: creator.id,
                client_message_id: input.client_message_id,
                markdown_source: Some(child_markdown),
                suppress_group_mentions: body_omitted,
                outside_text: body_omitted && copied_source,
                ..Default::default()
            },
        )?;
        agent_posting::broadcast_create(tx, &child_message)?;

        let post_draft_brief = copied_source && body_omitted;
        let now = tx.now();
        let id: i64 = tx.conn().query_row(
            "INSERT INTO thread_spin_offs (
                source_room_id, source_thread_id, source_message_id,
                child_room_id, child_message_id, child_thread_id,
                creator_id, title, title_renamed, draft_request_id, post_draft_brief,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, NULL, ?9, ?10, ?10)
             RETURNING id",
            params![
                source_room.id,
                source_thread.as_ref().map(|t| t.id),
                source_message.id,
                dest_room.id,
                child_message.id,
                creator.id,
                title,
                i64::from(title_renamed),
                i64::from(post_draft_brief),
                now,
            ],
            |r| r.get(0),
        )?;

        let mut draft_request = None;
        let should_draft = copied_source
            && !input.creator_is_bot
            && creator.is_active()
            && (!title_renamed || body_omitted);

        if should_draft {
            let draft_thread_id = match source_thread.as_ref() {
                Some(t) => Some(t.id),
                None => ChannelThread::find_by_parent_message(tx.conn(), source_message.id)?
                    .filter(|t| t.visibility == ThreadVisibility::Public)
                    .map(|t| t.id),
            };
            if let Some(thread_id) = draft_thread_id {
                let draft_instructions = if post_draft_brief {
                    "Line 1: concise single-line title (no markdown heading). Remaining lines: brief summary of the source discussion up to this message.".into()
                } else {
                    "Line 1: concise single-line title (no markdown heading).".into()
                };
                if let CreateSummaryOutcome::Created(req) = SummaryRequest::request(
                    tx,
                    CreateSummaryInput {
                        room_id: source_room.id,
                        thread_id,
                        requester_id: creator.id,
                        scope: SummaryScope::SpinOffDraft,
                        message_ids: Vec::new(),
                        through_message_id: Some(source_message.id),
                        refresh: true,
                        idempotency_key: None,
                        scope_key_override: Some(format!("spin_off:{id}")),
                        instructions_override: Some(draft_instructions),
                    },
                )? {
                    tx.conn().execute(
                        "UPDATE thread_spin_offs SET draft_request_id = ?1 WHERE id = ?2",
                        params![req.id, id],
                    )?;
                    draft_request = Some(req);
                }
            }
        }

        let spin_off = Self {
            id,
            source_room_id: source_room.id,
            source_thread_id: source_thread.as_ref().map(|t| t.id),
            source_message_id: source_message.id,
            child_room_id: dest_room.id,
            child_message_id: child_message.id,
            child_thread_id: None,
            creator_id: creator.id,
            title,
            title_renamed,
            draft_request_id: draft_request.as_ref().map(|r| r.id),
            post_draft_brief,
            created_at: now,
            updated_at: now,
        };
        tx.broadcast_after_commit_once(&SpinOffChanged {
            room_id: dest_room.id,
            message_id: child_message.id,
        });
        Ok(CreateSpinOffOutcome::Created {
            spin_off: Box::new(spin_off),
            child_message: Box::new(child_message),
            copied_source,
            draft_request: draft_request.map(Box::new),
        })
    }

    pub fn rename(
        tx: &mut Tx<'_>,
        child_message_id: i64,
        actor: &User,
        raw_title: &str,
    ) -> Result<RenameSpinOffOutcome> {
        let Some(mut spin_off) = Self::find_by_child_message(tx.conn(), child_message_id)? else {
            return Ok(RenameSpinOffOutcome::NotFound);
        };
        let Some(room) = Room::find_by_id(tx.conn(), spin_off.child_room_id)? else {
            return Ok(RenameSpinOffOutcome::NotFound);
        };
        if room.deleted_at.is_some()
            || Membership::find_by_room_and_user(tx.conn(), room.id, actor.id)?.is_none()
        {
            return Ok(RenameSpinOffOutcome::NotFound);
        }
        if actor.id != spin_off.creator_id && !actor.is_administrator() {
            return Ok(RenameSpinOffOutcome::Forbidden(
                "Only the spin-off starter or an administrator can rename it".into(),
            ));
        }
        let title = match validate_explicit_title(raw_title) {
            Ok(t) => t,
            Err(msg) => return Ok(RenameSpinOffOutcome::Invalid(msg.into())),
        };
        let now = tx.now();
        tx.conn().execute(
            "UPDATE thread_spin_offs SET title = ?1, title_renamed = 1, updated_at = ?2 WHERE id = ?3",
            params![title, now, spin_off.id],
        )?;
        spin_off.title = title;
        spin_off.title_renamed = true;
        spin_off.updated_at = now;
        tx.broadcast_after_commit_once(&SpinOffChanged {
            room_id: spin_off.child_room_id,
            message_id: spin_off.child_message_id,
        });
        tx.emit_after_commit(crate::Event::broadcast(&Broadcast::MessageUpdated {
            message_id: spin_off.child_message_id,
        }));
        Ok(RenameSpinOffOutcome::Renamed(Box::new(spin_off)))
    }

    pub fn share_to_parent(
        tx: &mut Tx<'_>,
        spin_off_id: i64,
        reply_message_id: i64,
        actor: &User,
    ) -> Result<ShareToParentOutcome> {
        let Some(spin_off) = Self::find_by_id(tx.conn(), spin_off_id)? else {
            return Ok(ShareToParentOutcome::NotFound);
        };
        let Some(reply) = Message::find_by_id(tx.conn(), reply_message_id)? else {
            return Ok(ShareToParentOutcome::NotFound);
        };
        if reply.room_id != spin_off.child_room_id {
            return Ok(ShareToParentOutcome::NotFound);
        }
        let Some(child_thread) =
            ChannelThread::find_by_parent_message(tx.conn(), spin_off.child_message_id)?
        else {
            return Ok(ShareToParentOutcome::Invalid(
                "This spin-off has no thread yet".into(),
            ));
        };
        if reply.thread_id != Some(child_thread.id) {
            return Ok(ShareToParentOutcome::Invalid(
                "messageId must be a reply inside this spin-off thread".into(),
            ));
        }
        if !child_thread.readable_by(tx.conn(), actor.id)? {
            return Ok(ShareToParentOutcome::NotFound);
        }
        let Some(source_room) = Room::find_by_id(tx.conn(), spin_off.source_room_id)? else {
            return Ok(ShareToParentOutcome::NotFound);
        };
        if source_room.deleted_at.is_some()
            || Membership::find_by_room_and_user(tx.conn(), source_room.id, actor.id)?.is_none()
        {
            return Ok(ShareToParentOutcome::NotFound);
        }
        if !actor.is_active() || !source_room.can_post(actor, false) {
            return Ok(ShareToParentOutcome::Forbidden(
                "You can't post in the parent channel".into(),
            ));
        }

        let mut target_thread = match spin_off.source_thread_id {
            Some(tid) => {
                let Some(thread) = ChannelThread::find_by_id(tx.conn(), tid)? else {
                    return Ok(ShareToParentOutcome::NotFound);
                };
                if !thread.readable_by(tx.conn(), actor.id)? {
                    return Ok(ShareToParentOutcome::NotFound);
                }
                thread
            }
            None => {
                match ChannelThread::find_by_parent_message(tx.conn(), spin_off.source_message_id)?
                {
                    Some(thread) => {
                        if !thread.readable_by(tx.conn(), actor.id)? {
                            return Ok(ShareToParentOutcome::NotFound);
                        }
                        thread
                    }
                    None => ChannelThread::create(
                        tx,
                        NewChannelThread {
                            room_id: source_room.id,
                            creator_id: actor.id,
                            parent_message_id: Some(spin_off.source_message_id),
                            name: Some(truncate_chars(&spin_off.title, 100)),
                            visibility: ThreadVisibility::Public,
                            ..Default::default()
                        },
                    )?,
                }
            }
        };

        if target_thread.locked_at.is_some() {
            return Ok(ShareToParentOutcome::Forbidden(
                crate::channel_thread::LOCKED_MESSAGE.into(),
            ));
        }

        let link = format!(
            "/app/r/{}/t/{}?m={}",
            spin_off.child_room_id, child_thread.id, reply.id
        );
        let safe_title = spin_off.title.replace(['[', ']', '\r', '\n'], " ");
        let body = format!("Shared from spin-off [{safe_title}]({link})");
        let posted = target_thread.post_message(
            tx,
            actor.id,
            NewMessage {
                room_id: source_room.id,
                creator_id: actor.id,
                thread_id: Some(target_thread.id),
                markdown_source: Some(body),
                suppress_group_mentions: true,
                ..Default::default()
            },
        )?;
        agent_posting::broadcast_create(tx, &posted)?;
        Ok(ShareToParentOutcome::Shared {
            message: Box::new(posted),
            thread: Box::new(target_thread),
        })
    }
}

/// Applies an agent-submitted `spin_off_draft` result to its linked `thread_spin_offs` row.
pub(crate) fn apply_draft_result(
    tx: &mut Tx<'_>,
    req: &SummaryRequest,
    agent: &Agent,
    text: &str,
) -> Result<()> {
    let Some(mut spin_off) = ThreadSpinOff::find_by_draft_request(tx.conn(), req.id)? else {
        return Ok(());
    };
    let (title, brief) = split_title_and_brief(text);
    let now = tx.now();
    let mut changed = false;

    if !spin_off.title_renamed && !title.is_empty() && title != spin_off.title {
        tx.conn().execute(
            "UPDATE thread_spin_offs SET title = ?1, updated_at = ?2 WHERE id = ?3",
            params![title, now, spin_off.id],
        )?;
        spin_off.title = title.clone();
        changed = true;
    }

    if spin_off.post_draft_brief && !brief.is_empty() {
        let child_room = Room::find_by_id(tx.conn(), spin_off.child_room_id)?;
        let bot_user = User::find_by_id(tx.conn(), agent.user_id)?;
        if let (Some(room), Some(bot)) = (child_room, bot_user)
            && room.deleted_at.is_none()
            && agent_access::capability_for_agent(
                tx.conn(),
                agent.id,
                "post_messages",
                Some(room.id),
            )?
            && room.can_post(&bot, true)
            && Message::find_by_id(tx.conn(), spin_off.child_message_id)?.is_some()
        {
            let existing =
                ChannelThread::find_by_parent_message(tx.conn(), spin_off.child_message_id)?;
            let created_new = existing.is_none();
            let mut thread = match existing {
                Some(t) => t,
                None => ChannelThread::create(
                    tx,
                    NewChannelThread {
                        room_id: room.id,
                        creator_id: agent.user_id,
                        parent_message_id: Some(spin_off.child_message_id),
                        name: Some(truncate_chars(&spin_off.title, 100)),
                        visibility: ThreadVisibility::Public,
                        ..Default::default()
                    },
                )?,
            };
            if thread.locked_at.is_none() {
                let msg = thread.post_message(
                    tx,
                    agent.user_id,
                    NewMessage {
                        room_id: room.id,
                        creator_id: agent.user_id,
                        thread_id: Some(thread.id),
                        client_message_id: Some(format!("spin-off-brief-{}", req.id)),
                        markdown_source: Some(brief),
                        suppress_group_mentions: true,
                        outside_text: true,
                        ..Default::default()
                    },
                )?;
                tx.conn().execute(
                    "UPDATE thread_spin_offs SET child_thread_id = ?1, updated_at = ?2 WHERE id = ?3",
                    params![thread.id, now, spin_off.id],
                )?;
                agent_posting::broadcast_create(tx, &msg)?;
                if created_new {
                    tx.emit_after_commit(crate::Event::broadcast(&Broadcast::ThreadIndicator {
                        message_id: spin_off.child_message_id,
                        reply_count: 1,
                    }));
                }
                changed = true;
            }
        }
    }

    if changed {
        tx.broadcast_after_commit_once(&SpinOffChanged {
            room_id: spin_off.child_room_id,
            message_id: spin_off.child_message_id,
        });
        tx.emit_after_commit(crate::Event::broadcast(&Broadcast::MessageUpdated {
            message_id: spin_off.child_message_id,
        }));
    }
    Ok(())
}
