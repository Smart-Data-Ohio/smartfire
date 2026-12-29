//! Shared posting preflight from Agents::Posting and Agents::Budgets. Upload staging and
//! rendering stay in the app; idempotency, usage and the budget notice are domain policy.
pub mod client_ids;

use jiff::tz::TimeZone;
use rusqlite::params;
use serde_json::{Value, json};

use crate::slash_commands::time_parser;
use crate::sql::{CachedStatements, query_all, query_one};
use crate::{
    ActivityItem, ChannelThread, Connection, Error, Message, NewMessage, Result, Timestamp, Tx,
    User,
};

#[derive(Debug)]
pub enum PostingOutcome {
    Created(Message),
    Replay(Message),
    Budget(Value),
}

#[derive(Debug)]
pub enum PostingCheck {
    Allowed,
    Replay(Box<Message>),
    Budget(Value),
}

#[derive(Clone, Copy)]
pub enum Cap {
    Messages,
    ExternalActions,
}
impl Cap {
    fn name(self) -> &'static str {
        match self {
            Self::Messages => "messages",
            Self::ExternalActions => "external_actions",
        }
    }
    fn noun(self) -> &'static str {
        match self {
            Self::Messages => "message",
            Self::ExternalActions => "external action",
        }
    }
    fn column(self) -> &'static str {
        match self {
            Self::Messages => "daily_message_cap",
            Self::ExternalActions => "daily_external_action_cap",
        }
    }
}

pub struct DailyWindow {
    pub day: String,
    pub start: Timestamp,
    pub end: Timestamp,
    pub retry_after: i64,
}

pub fn daily_window(now: Timestamp, zone: &TimeZone) -> Result<DailyWindow> {
    let date = now.jiff().to_zoned(zone.clone()).date();
    let start = time_parser::local(date, 0, 0, 0, 0, zone)
        .ok_or_else(|| Error::Other("Invalid beginning of day".into()))?;
    let end = time_parser::end_of_day(now, zone)
        .ok_or_else(|| Error::Other("Invalid end of day".into()))?;
    let retry_after = ((end.as_microsecond() - now.as_microsecond()) / 1_000_000).max(1);
    Ok(DailyWindow {
        day: date.to_string(),
        start,
        end,
        retry_after,
    })
}

/// Like Time.zone in an authenticated agent request: the user's recognized zone, else UTC.
fn zone(conn: &Connection, user_id: i64) -> Result<TimeZone> {
    let name: Option<String> =
        conn.query_row_cached("SELECT time_zone FROM users WHERE id=?", [user_id], |r| {
            r.get(0)
        })?;
    Ok(time_parser::zone(name.as_deref().unwrap_or("UTC")))
}

/// None identifies a legacy bot, whose raw-body endpoint ignores client_message_id.
pub fn prepare_for_user(
    tx: &mut Tx<'_>,
    user_id: i64,
    room_id: i64,
    client_message_id: Option<&str>,
) -> Result<Option<PostingCheck>> {
    let agent_id = query_one(
        tx.conn(),
        "SELECT id FROM agents WHERE user_id=? LIMIT 1",
        [user_id],
        |r| r.get::<_, i64>(0),
    )?;
    agent_id
        .map(|agent_id| prepare(tx, agent_id, room_id, client_message_id))
        .transpose()
}

/// Explicit request lookup preserves AR's IN/blank binding policy separately from the
/// string that is assigned to the saved row. Legacy bots ignore the client id entirely.
pub fn prepare_for_user_with_lookup(
    tx: &mut Tx<'_>,
    user_id: i64,
    room_id: i64,
    stored: Option<&str>,
    lookup: &client_ids::Lookup,
) -> Result<Option<PostingCheck>> {
    let Some(agent_id) = query_one(
        tx.conn(),
        "SELECT id FROM agents WHERE user_id=? LIMIT 1",
        [user_id],
        |r| r.get::<_, i64>(0),
    )?
    else {
        crate::Room::find(tx.conn(), room_id)?.check_poster(tx.conn(), user_id)?;
        return Ok(None);
    };
    match lookup {
        client_ids::Lookup::Attribute => return prepare(tx, agent_id, room_id, stored).map(Some),
        client_ids::Lookup::InvalidParameters => {
            return Err(Error::Other(
                "can't cast ActionController::Parameters".into(),
            ));
        }
        client_ids::Lookup::Values(values) => {
            if !values.is_empty() {
                let mut binds = vec![
                    rusqlite::types::Value::Integer(room_id),
                    rusqlite::types::Value::Integer(user_id),
                ];
                binds.extend(values.iter().cloned().map(rusqlite::types::Value::Text));
                let sql = format!(
                    "SELECT * FROM messages WHERE room_id=? AND creator_id=? AND client_message_id IN ({}) LIMIT 1",
                    crate::sql::placeholders(values.len())
                );
                if let Some(message) = query_one(
                    tx.conn(),
                    &sql,
                    rusqlite::params_from_iter(binds),
                    Message::from_row,
                )? {
                    return Ok(Some(PostingCheck::Replay(Box::new(message))));
                }
            }
        }
    }
    prepare_new(tx, agent_id, user_id, room_id).map(Some)
}

/// Check an existing client id before budget. The caller saves in the same writer transaction.
pub fn prepare(
    tx: &mut Tx<'_>,
    agent_id: i64,
    room_id: i64,
    client_message_id: Option<&str>,
) -> Result<PostingCheck> {
    let user_id: i64 =
        tx.conn()
            .query_row_cached("SELECT user_id FROM agents WHERE id=?", [agent_id], |r| {
                r.get(0)
            })?;
    if let Some(id) = client_message_id.filter(|id| !campfire_richtext::ruby::is_blank(id))
        && let Some(message) = Message::find_duplicate(tx.conn(), room_id, user_id, id)?
    {
        return Ok(PostingCheck::Replay(Box::new(message)));
    }
    prepare_new(tx, agent_id, user_id, room_id)
}

fn prepare_new(tx: &mut Tx<'_>, agent_id: i64, user_id: i64, room_id: i64) -> Result<PostingCheck> {
    crate::Room::find(tx.conn(), room_id)?.check_poster(tx.conn(), user_id)?;
    if let Some(payload) = check_budget(tx, agent_id, Cap::Messages)? {
        return Ok(PostingCheck::Budget(payload));
    }
    Ok(PostingCheck::Allowed)
}

/// Plain-message entry point for services that already hold canonicalized attributes.
/// The agent owns creator_id; a submitted attribute cannot impersonate another sender.
pub fn post(tx: &mut Tx<'_>, agent_id: i64, mut attributes: NewMessage) -> Result<PostingOutcome> {
    attributes.creator_id =
        tx.conn()
            .query_row_cached("SELECT user_id FROM agents WHERE id=?", [agent_id], |r| {
                r.get(0)
            })?;
    match prepare(
        tx,
        agent_id,
        attributes.room_id,
        attributes.client_message_id.as_deref(),
    )? {
        PostingCheck::Replay(message) => Ok(PostingOutcome::Replay(*message)),
        PostingCheck::Budget(payload) => Ok(PostingOutcome::Budget(payload)),
        PostingCheck::Allowed => Ok(PostingOutcome::Created(Message::create(tx, attributes)?)),
    }
}

/// Read-only Agents::Budgets.usage. Counts the same persisted rows as the
/// writer's cap check, without creating notices or activity items.
pub fn usage(conn: &Connection, agent_id: i64, now: Timestamp) -> Result<Value> {
    let user_id =
        conn.query_row_cached("SELECT user_id FROM agents WHERE id=?", [agent_id], |r| {
            r.get(0)
        })?;
    let window = daily_window(now, &zone(conn, user_id)?)?;
    Ok(json!({
        "messages": cap_usage(conn, agent_id, user_id, Cap::Messages, &window)?,
        "external_actions": cap_usage(conn, agent_id, user_id, Cap::ExternalActions, &window)?
    }))
}

// FLAGGED WS11 UI visibility seam: Rails page usage uses the viewer's Time.zone.
// Keep the owner counter callable with that window until usage accepts a request zone.
pub fn cap_usage(
    conn: &Connection,
    agent_id: i64,
    user_id: i64,
    cap: Cap,
    window: &DailyWindow,
) -> Result<i64> {
    let (sql, owner) = match cap {
        Cap::Messages => (
            "SELECT COUNT(*) FROM messages WHERE creator_id=? AND created_at BETWEEN ? AND ?",
            user_id,
        ),
        Cap::ExternalActions => (
            "SELECT COUNT(*) FROM agent_approvals WHERE agent_id=? AND created_at BETWEEN ? AND ?",
            agent_id,
        ),
    };
    Ok(conn.query_row_cached(sql, params![owner, window.start, window.end], |r| r.get(0))?)
}

/// Agents::Budgets.check. Counting persisted rows and writing the notice are atomic with
/// the attempted post. Returning the denial (not a DB error) commits the notice on overflow.
pub fn check_budget(tx: &mut Tx<'_>, agent_id: i64, cap: Cap) -> Result<Option<Value>> {
    let (user_id, owner_id, limit): (i64, Option<i64>, Option<i64>) = tx.conn().query_row_cached(
        &format!(
            "SELECT user_id, owner_id, {} FROM agents WHERE id=?",
            cap.column()
        ),
        [agent_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let Some(limit) = limit else { return Ok(None) };
    let window = daily_window(tx.now(), &zone(tx.conn(), user_id)?)?;
    let usage = cap_usage(tx.conn(), agent_id, user_id, cap, &window)?;
    if usage < limit {
        return Ok(None);
    }
    let notice = query_one(
        tx.conn(),
        "INSERT INTO agent_budget_notices (agent_id,cap,day,created_at,updated_at) VALUES (?,?,?,?,?) ON CONFLICT(agent_id,cap,day) DO NOTHING RETURNING id",
        params![agent_id, cap.name(), window.day, tx.now(), tx.now()],
        |r| r.get::<_, i64>(0),
    )?;
    if let Some(notice_id) = notice {
        let recipients = if let Some(owner_id) = owner_id {
            vec![owner_id]
        } else {
            query_all(
                tx.conn(),
                "SELECT id FROM users WHERE status=0 AND role=1",
                [],
                |r| r.get::<_, i64>(0),
            )?
        };
        for user_id in recipients {
            if let Some(user) = User::find_by_id(tx.conn(), user_id)?
                && user.is_active()
                && !user.is_bot()
            {
                ActivityItem::refresh_unread(
                    tx,
                    user_id,
                    "AgentBudgetNotice",
                    notice_id,
                    "agent_budget_exceeded",
                )?;
            }
        }
    }
    Ok(Some(
        json!({"error":format!("Daily {} budget exceeded ({limit}/day)", cap.noun()), "cap":cap.name(), "limit":limit, "retry_after":window.retry_after}),
    ))
}

/// Preserve absent versus unusable Drive input; HTTP adapters own raw JSON casts.
#[derive(Debug, Clone, Default)]
pub enum DriveInput {
    #[default]
    Absent,
    Invalid,
    Ids(Vec<String>),
}
/// Controls replay semantics when an earlier message already used the client id. `Legacy`
/// preserves historic `client_message_id`-only behavior within a room; `Strict` powers
/// `Idempotency-Key` / `idempotency_key`, which names one message per agent in any room (200
/// replay on match, 409 conflict on mismatch).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum IdempotencyMode {
    #[default]
    Legacy,
    Strict {
        attachment: Option<AttachmentIdentity>,
    },
}
/// The file a strict retry must repeat. Each raw upload is saved as its own blob, so its name and
/// contents identify it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentIdentity {
    Blob(i64),
    Upload {
        filename: String,
        byte_size: i64,
        checksum: String,
    },
}
#[derive(Debug)]
pub enum PostResult {
    Posted(Box<Message>),
    Replayed(Box<Message>),
    Denied(super::agent_service::ServiceResult),
}

/// The 403 for a room whose posting mode shuts the agent out.
pub(super) fn posting_mode_refusal(
    conn: &Connection,
    agent_id: i64,
    room_id: i64,
) -> Result<Option<super::agent_service::ServiceResult>> {
    let Some(room) = crate::Room::find_by_id(conn, room_id)? else {
        return Ok(None);
    };
    let user_id =
        conn.query_row_cached("SELECT user_id FROM agents WHERE id=?", [agent_id], |r| {
            r.get(0)
        })?;
    Ok((!room.allows_poster(conn, user_id)?)
        .then(|| super::agent_service::ServiceResult::fail(room.posting_mode.refusal(), 403)))
}

enum PostCheck {
    Allowed(Option<Box<crate::ChannelThread>>),
    Finished(PostResult),
}

pub(super) fn idempotency_conflict() -> super::agent_service::ServiceResult {
    super::agent_service::ServiceResult {
        payload: Some(json!({
            "error": "idempotency_conflict",
            "message": "Idempotency-Key was already used with a different message payload",
        })),
        error: Some("idempotency_conflict".into()),
        status: 409,
        replayed: false,
    }
}

fn matches_strict_payload(
    tx: &Tx<'_>,
    existing: &Message,
    incoming: &NewMessage,
    drive: &DriveInput,
    attachment: Option<&AttachmentIdentity>,
) -> Result<bool> {
    if existing.room_id != incoming.room_id
        || existing.thread_id != incoming.thread_id
        || existing.reply_to_message_id != incoming.reply_to_message_id
        || existing.reply_notify_author != incoming.reply_notify_author.unwrap_or(true)
        || existing.sticker_id != incoming.sticker_id
    {
        return Ok(false);
    }
    let body_matches = if incoming.markdown_source.is_some() {
        existing.markdown_source == incoming.markdown_source
    } else if existing.markdown_source.is_some() {
        false
    } else {
        let existing_html = existing.body_html(tx.conn())?.unwrap_or_default();
        // As `Message::create_with_options` saves a body without Markdown.
        let incoming_html = match &incoming.body {
            Some(body) => campfire_richtext::markdown::literal_group_mentions(
                &tx.rich_text()
                    .try_canonicalize_html(tx.conn(), body)
                    .map_err(Error::Other)?,
            ),
            None => String::new(),
        };
        existing_html == incoming_html
    };
    if !body_matches {
        return Ok(false);
    }
    let incoming_drive: &[String] = match drive {
        DriveInput::Absent => &[],
        DriveInput::Ids(ids) => ids.as_slice(),
        DriveInput::Invalid => return Ok(false),
    };
    if existing.drive_file_ids(tx.conn())? != incoming_drive {
        return Ok(false);
    }
    matches_attachment(tx.conn(), existing.id, attachment)
}

fn matches_attachment(
    conn: &Connection,
    message_id: i64,
    incoming: Option<&AttachmentIdentity>,
) -> Result<bool> {
    let saved = query_all(
        conn,
        "SELECT b.id,b.filename,b.byte_size,b.checksum FROM active_storage_attachments a JOIN active_storage_blobs b ON b.id=a.blob_id WHERE a.record_type='Message' AND a.record_id=? AND a.name IN ('attachment','attachments')",
        [message_id],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        },
    )?;
    Ok(match (saved.as_slice(), incoming) {
        ([], None) => true,
        ([(id, ..)], Some(AttachmentIdentity::Blob(blob_id))) => id == blob_id,
        (
            [(_, saved_name, saved_size, saved_checksum)],
            Some(AttachmentIdentity::Upload {
                filename,
                byte_size,
                checksum,
            }),
        ) => {
            saved_name == filename
                && saved_size == byte_size
                && saved_checksum.as_ref() == Some(checksum)
        }
        _ => false,
    })
}

/// The message an `Idempotency-Key` already named, wherever the agent posted it. `room_id` is the
/// room this request posts in, `None` for a DM that isn't open yet.
pub(super) fn find_strict_duplicate(
    conn: &Connection,
    agent_id: i64,
    room_id: Option<i64>,
    incoming: &NewMessage,
) -> Result<Option<Message>> {
    let Some(key) = &incoming.client_message_id else {
        return Ok(None);
    };
    let user_id: i64 =
        conn.query_row_cached("SELECT user_id FROM agents WHERE id=?", [agent_id], |r| {
            r.get(0)
        })?;
    Message::find_duplicate_in_any_room(conn, room_id, user_id, key)
}

pub(super) fn prepare_service(
    tx: &mut Tx<'_>,
    agent_id: i64,
    message: &NewMessage,
) -> Result<Option<PostResult>> {
    use super::agent_service::ServiceResult;
    match prepare(
        tx,
        agent_id,
        message.room_id,
        message.client_message_id.as_deref(),
    ) {
        Ok(PostingCheck::Replay(message)) => Ok(Some(PostResult::Posted(message))),
        Ok(PostingCheck::Budget(payload)) => {
            Ok(Some(PostResult::Denied(ServiceResult::budget(payload))))
        }
        Ok(PostingCheck::Allowed) => Ok(None),
        Err(Error::PostingRestricted(mode)) => Ok(Some(PostResult::Denied(ServiceResult::fail(
            mode.refusal(),
            403,
        )))),
        Err(error) => Err(error),
    }
}

fn check_service(
    tx: &mut Tx<'_>,
    agent_id: i64,
    a: &NewMessage,
    drive: &DriveInput,
    mode: &IdempotencyMode,
) -> Result<PostCheck> {
    use super::agent_service::{ServiceResult, invalid};
    let thread = if let Some(id) = a.thread_id {
        let Some(thread) =
            crate::ChannelThread::find_by_id(tx.conn(), id)?.filter(|t| t.room_id == a.room_id)
        else {
            return Ok(PostCheck::Finished(PostResult::Denied(
                ServiceResult::fail("Thread not found", 404),
            )));
        };
        let agent =
            crate::Agent::find(tx.conn(), agent_id)?.ok_or(Error::RecordNotFound("Agent"))?;
        if !super::agent_access::thread_readable(tx.conn(), &agent, &thread)? {
            return Ok(PostCheck::Finished(PostResult::Denied(
                ServiceResult::fail("Thread not found", 404),
            )));
        }
        if thread.locked_at.is_some() {
            return Ok(PostCheck::Finished(PostResult::Denied(
                ServiceResult::fail("This thread is locked", 422),
            )));
        }
        Some(thread)
    } else {
        if let Some(id) = a.reply_to_message_id {
            let target = Message::find_by_id(tx.conn(), id)?
                .filter(|m| m.room_id == a.room_id && m.thread_id.is_none());
            if target.is_none() {
                return Err(Error::RecordNotFound("Message"));
            }
        }
        None
    };
    if let IdempotencyMode::Strict { attachment } = mode
        && let Some(message) = find_strict_duplicate(tx.conn(), agent_id, Some(a.room_id), a)?
    {
        return Ok(PostCheck::Finished(
            if matches_strict_payload(tx, &message, a, drive, attachment.as_ref())? {
                PostResult::Replayed(Box::new(message))
            } else {
                PostResult::Denied(idempotency_conflict())
            },
        ));
    }
    if let Some(result) = prepare_service(tx, agent_id, a)? {
        return Ok(PostCheck::Finished(result));
    }
    if !matches!(drive, DriveInput::Absent)
        && !matches!(drive, DriveInput::Ids(ids) if ids.iter().all(|id| super::message::valid_drive_file_id(id)))
    {
        let mut errors = crate::Errors::default();
        errors.add("drive_attachments", "includes an invalid file id");
        return Ok(PostCheck::Finished(PostResult::Denied(invalid(errors))));
    }
    Ok(PostCheck::Allowed(thread.map(Box::new)))
}

/// The same service preflight, before the app stages an attachment. The writer checks again.
pub fn preflight_service(
    tx: &mut Tx<'_>,
    agent_id: i64,
    a: &NewMessage,
    drive: &DriveInput,
) -> Result<Option<PostResult>> {
    preflight_service_with_mode(tx, agent_id, a, drive, IdempotencyMode::Legacy)
}

pub fn preflight_service_with_mode(
    tx: &mut Tx<'_>,
    agent_id: i64,
    a: &NewMessage,
    drive: &DriveInput,
    mode: IdempotencyMode,
) -> Result<Option<PostResult>> {
    Ok(match check_service(tx, agent_id, a, drive, &mode)? {
        PostCheck::Allowed(_) => None,
        PostCheck::Finished(result) => Some(result),
    })
}

/// Agents::Posting. Caller supplies authenticated room membership and post grant.
pub fn post_service(
    tx: &mut Tx<'_>,
    agent_id: i64,
    a: NewMessage,
    drive: DriveInput,
) -> Result<PostResult> {
    post_service_with_mode(tx, agent_id, a, drive, IdempotencyMode::Legacy)
}

pub fn post_service_with_mode(
    tx: &mut Tx<'_>,
    agent_id: i64,
    a: NewMessage,
    drive: DriveInput,
    mode: IdempotencyMode,
) -> Result<PostResult> {
    post_service_with_preparation_mode(tx, agent_id, a, drive, mode, |_, _| Ok(()))
}

/// Storage preparation runs in the message savepoint. Denials roll back its rows and callbacks.
/// REST and MCP still call the same posting service, with the app owning upload staging.
pub fn post_service_with_preparation(
    tx: &mut Tx<'_>,
    agent_id: i64,
    a: NewMessage,
    drive: DriveInput,
    prepare_attachment: impl FnOnce(&mut Tx<'_>, &mut NewMessage) -> Result<()>,
) -> Result<PostResult> {
    post_service_with_preparation_mode(
        tx,
        agent_id,
        a,
        drive,
        IdempotencyMode::Legacy,
        prepare_attachment,
    )
}

pub fn post_service_with_preparation_mode(
    tx: &mut Tx<'_>,
    agent_id: i64,
    a: NewMessage,
    drive: DriveInput,
    mode: IdempotencyMode,
    prepare_attachment: impl FnOnce(&mut Tx<'_>, &mut NewMessage) -> Result<()>,
) -> Result<PostResult> {
    let result =
        save_service_with_preparation_mode(tx, agent_id, a, drive, mode, prepare_attachment)?;
    if let PostResult::Posted(message) = &result {
        broadcast_create(tx, message)?;
        super::bot_webhook_fanout::deliver(tx, message)?;
    }
    Ok(result)
}

/// Root attachment posts process their committed upload before broadcasting and fan-out,
/// matching `Agents::Posting.post_root`. Other callers retain transactional delivery.
pub fn save_service_with_preparation(
    tx: &mut Tx<'_>,
    agent_id: i64,
    a: NewMessage,
    drive: DriveInput,
    prepare_attachment: impl FnOnce(&mut Tx<'_>, &mut NewMessage) -> Result<()>,
) -> Result<PostResult> {
    save_service_with_preparation_mode(
        tx,
        agent_id,
        a,
        drive,
        IdempotencyMode::Legacy,
        prepare_attachment,
    )
}

pub fn save_service_with_preparation_mode(
    tx: &mut Tx<'_>,
    agent_id: i64,
    mut a: NewMessage,
    drive: DriveInput,
    mode: IdempotencyMode,
    prepare_attachment: impl FnOnce(&mut Tx<'_>, &mut NewMessage) -> Result<()>,
) -> Result<PostResult> {
    use super::agent_service::invalid;
    let mut thread = match check_service(tx, agent_id, &a, &drive, &mode)? {
        PostCheck::Allowed(thread) => thread,
        PostCheck::Finished(result) => return Ok(result),
    };
    if let DriveInput::Ids(ids) = drive {
        a.drive_file_ids = ids;
    }
    if a.markdown_source.is_some() {
        a.body = None;
    }
    a.creator_id =
        tx.conn()
            .query_row("SELECT user_id FROM agents WHERE id=?", [agent_id], |r| {
                r.get(0)
            })?;
    let message = match tx.savepoint(|tx| {
        prepare_attachment(tx, &mut a)?;
        save_talk(tx, agent_id, thread.as_deref_mut(), a)
    }) {
        Ok(message) => message,
        Err(Error::RecordInvalid(errors)) => return Ok(PostResult::Denied(invalid(errors))),
        Err(error) => return Err(error),
    };
    Ok(PostResult::Posted(Box::new(message)))
}

pub(super) fn save_talk(
    tx: &mut Tx<'_>,
    agent_id: i64,
    thread: Option<&mut ChannelThread>,
    attributes: NewMessage,
) -> Result<Message> {
    match thread {
        Some(thread) if super::agent_access::is_owner_dm(tx.conn(), agent_id, thread.room_id)? => {
            thread.post_owner_dm_message(tx, agent_id, attributes)
        }
        Some(thread) => thread.post_message(tx, attributes.creator_id, attributes),
        None => Message::create(tx, attributes),
    }
}

pub fn broadcast_stream_start(tx: &mut Tx<'_>, message: &Message) -> Result<()> {
    use crate::broadcasts::Broadcast;
    tx.emit_after_commit(crate::Event::broadcast(&Broadcast::MessageCreated {
        message_id: message.id,
    }));
    Ok(())
}

pub fn broadcast_create(tx: &mut Tx<'_>, message: &Message) -> Result<()> {
    broadcast_stream_start(tx, message)?;
    if message.thread_id.is_none() && !message.system_note {
        broadcast_unread_room(tx, message)?;
    }
    Ok(())
}

pub fn broadcast_unread_room(tx: &mut Tx<'_>, message: &Message) -> Result<()> {
    use crate::broadcasts::Broadcast;
    let memberships = crate::Room::find(tx.conn(), message.room_id)?.memberships(tx.conn())?;
    let mentions = if memberships
        .iter()
        .any(|m| m.involvement == Some(crate::Involvement::Muted))
    {
        message
            .mentionees(tx.conn(), tx.rich_text())?
            .into_iter()
            .map(|u| u.id)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let user_ids = memberships
        .into_iter()
        .filter(|m| {
            m.involvement != Some(crate::Involvement::Muted) || mentions.contains(&m.user_id)
        })
        .map(|m| m.user_id)
        .collect();
    tx.emit_after_commit(crate::Event::broadcast(&Broadcast::UnreadRoom {
        user_ids,
        room_id: message.room_id,
        message_id: Some(message.id),
        author_id: message.creator_id,
    }));
    Ok(())
}
