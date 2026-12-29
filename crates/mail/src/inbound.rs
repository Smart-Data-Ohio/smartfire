//! Active Mailbox ingress storage, status callbacks, RoomMailbox and BounceMailbox.
use crate::ruby::{blank, strip};
use crate::{
    config::Config,
    jobs::{IncinerationJob, MessageCreated, RoutingJob},
    parse::{Email, MAX_MIME_DEPTH, Verdict, authenticated_sender},
};
use campfire_db::user::email_addresses::{ExternalEmailMatch, match_external_addresses};
use campfire_db::{
    Attachment, Connection, Database, Event, Job, Membership, Message, NewMessage, Room, Timestamp,
    Tx, User,
};
use campfire_storage::{Filename, Staged, Storage};
use rails_compat::unicode;
use rusqlite::{OptionalExtension, params};
use sha1::{Digest, Sha1};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

pub const INCINERATE_AFTER: Duration = Duration::from_secs(30 * 24 * 3600);
pub const RECORD_TYPE: &str = "ActionMailbox::InboundEmail";
/// Each room's emailed messages per hour.
const HOURLY_LIMIT: u32 = 30;
/// What the kept copies of all inbound mail may take. The oldest routed ones make way for new mail.
pub const RAW_BUDGET: i64 = 1024 * 1024 * 1024;
/// The least a copy counts for against `RAW_BUDGET`, which also bounds how many there can be.
const RAW_MINIMUM: i64 = 64 * 1024;
/// Copies removed in one write.
const RAW_REMOVALS: usize = 1000;
/// The longest line RFC 5322 allows. A longer `Message-ID` is treated as missing.
const MESSAGE_ID_LIMIT: usize = 998;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum Status {
    Pending = 0,
    Processing = 1,
    Delivered = 2,
    Failed = 3,
    Bounced = 4,
}
impl Status {
    pub fn processed(self) -> bool {
        matches!(self, Self::Delivered | Self::Failed | Self::Bounced)
    }
}
#[derive(Clone, Default)]
pub struct Throttle(Arc<Mutex<HashMap<(i64, i64), u32>>>);
impl Throttle {
    /// Counts a message, unless the room already had its share this hour.
    pub fn rate_limited(&self, room_id: i64, now: Timestamp) -> bool {
        let hour = now.as_second().div_euclid(3600);
        let mut counters = self.0.lock().unwrap_or_else(|e| e.into_inner());
        counters.retain(|(_, bucket), _| *bucket >= hour - 1);
        let count = counters.entry((room_id, hour)).or_default();
        let limited = *count >= HOURLY_LIMIT;
        if !limited {
            *count += 1;
        }
        limited
    }
    /// Gives back a message counted at `now` that wasn't accepted.
    fn release(&self, room_id: i64, now: Timestamp) {
        let hour = now.as_second().div_euclid(3600);
        let mut counters = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = counters.get_mut(&(room_id, hour)) {
            *count = count.saturating_sub(1);
        }
    }
}
fn storage_error(error: campfire_storage::Error) -> campfire_db::Error {
    campfire_db::Error::Other(error.to_string())
}
/// What tells one email from another: its `Message-ID` and the checksum of its bytes.
struct Identity {
    message_id: String,
    checksum: String,
}
impl Identity {
    fn of(raw: &[u8]) -> Self {
        use mailparse::MailHeaderMap as _;
        let checksum = hex::encode(Sha1::digest(raw));
        let message_id = mailparse::parse_headers(raw)
            .ok()
            .and_then(|(headers, _)| headers.get_first_value("Message-ID"))
            .map(|value| {
                strip(&value)
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_owned()
            })
            .filter(|id| id.len() <= MESSAGE_ID_LIMIT)
            .unwrap_or_else(|| {
                format!(
                    "{checksum}@{}.mail",
                    std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".into())
                )
            });
        Self {
            message_id,
            checksum,
        }
    }
    fn known(&self, conn: &Connection) -> campfire_db::Result<bool> {
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM action_mailbox_inbound_emails WHERE message_id = ? AND message_checksum = ?)",
            params![self.message_id, self.checksum],
            |r| r.get(0),
        )?)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    Stored(i64),
    /// The same email was stored before.
    Duplicate,
    /// No recipient is a room's address, or the room has had its messages for this hour.
    Dropped,
    /// Mail still waiting to be routed takes all of `RAW_BUDGET`. Worth sending again later.
    Full,
}
/// Takes an email from the relay, storing it only when it is for a room that can have it now.
pub async fn receive(
    db: &Database,
    storage: Arc<Storage>,
    config: &Config,
    throttle: &Throttle,
    raw: Vec<u8>,
) -> anyhow::Result<Received> {
    let (raw, identity, headers) = tokio::task::spawn_blocking(move || {
        let identity = Identity::of(&raw);
        let headers = Email::parse_headers(&raw);
        (raw, identity, headers)
    })
    .await?;
    let headers = match headers {
        Ok(headers) => headers,
        Err(error) => {
            tracing::info!(%error, "inbound email with unreadable headers dropped");
            return Ok(Received::Dropped);
        }
    };
    let config = config.clone();
    let (identity, room, known) = db
        .read(move |conn| {
            let room = recipient_room(conn, &headers, &config)?;
            let known = identity.known(conn)?;
            Ok((identity, room, known))
        })
        .await?;
    let Ok(room) = room else {
        return Ok(Received::Dropped);
    };
    if known {
        return Ok(Received::Duplicate);
    }
    let now = db.env().now();
    if throttle.rate_limited(room.id, now) {
        return Ok(Received::Dropped);
    }
    let received = store(db, storage, raw, identity).await;
    if !matches!(received, Ok(Received::Stored(_))) {
        throttle.release(room.id, now);
    }
    received
}
/// Stores an email whoever it is for. Mail from outside goes through [`receive`].
pub async fn accept(
    db: &Database,
    storage: Arc<Storage>,
    raw: Vec<u8>,
) -> anyhow::Result<Option<i64>> {
    let identity = Identity::of(&raw);
    Ok(match store(db, storage, raw, identity).await? {
        Received::Stored(id) => Some(id),
        _ => None,
    })
}
/// Accepting the email, blob and RoutingJob is one SQLite transaction.
/// Files are staged outside it, and discarded automatically on duplicate acceptance or rollback.
async fn store(
    db: &Database,
    storage: Arc<Storage>,
    raw: Vec<u8>,
    identity: Identity,
) -> anyhow::Result<Received> {
    let bytes = raw.len() as i64;
    let staged = tokio::task::spawn_blocking(move || {
        storage.stage_bytes(&raw, Filename::new("message.eml"), Some("message/rfc822"))
    })
    .await??;
    let (received, staged) = db.write(move |tx| {
        if identity.known(tx.conn())? {
            return Ok((Received::Duplicate, staged));
        }
        if !make_room(tx, bytes)? {
            return Ok((Received::Full, staged));
        }
        let id = tx.conn().query_row("INSERT INTO action_mailbox_inbound_emails (message_id, message_checksum, status, created_at, updated_at) VALUES (?, ?, 0, ?, ?) RETURNING id", params![identity.message_id, identity.checksum, tx.now(), tx.now()], |r| r.get::<_, i64>(0))?;
        let blob = staged.insert(tx.conn(), tx.now().jiff()).map_err(storage_error)?;
        Attachment::create(tx, RECORD_TYPE, id, "raw_email", blob.id)?;
        tx.emit_after_commit(Event::job(&RoutingJob {inbound_email_id: id}));
        Ok((Received::Stored(id), staged))
    }).await?;
    if matches!(received, Received::Stored(_)) {
        staged.keep();
    }
    Ok(received)
}
/// Keeps the raw copies within `RAW_BUDGET` with `bytes` more, removing the oldest ones that no
/// RoutingJob will read: delivered and bounced mail first, then mail whose routing failed for
/// good. `false`, with nothing removed, when mail that is still waiting takes too much.
fn make_room(tx: &mut Tx<'_>, bytes: i64) -> campfire_db::Result<bool> {
    let held: i64 = tx.conn().query_row(
        "SELECT coalesce(sum(max(b.byte_size, ?2)), 0) FROM active_storage_attachments a
         JOIN active_storage_blobs b ON b.id = a.blob_id
         WHERE a.record_type = ?1 AND a.name = 'raw_email'",
        params![RECORD_TYPE, RAW_MINIMUM],
        |r| r.get(0),
    )?;
    let mut over = held + bytes.max(RAW_MINIMUM) - RAW_BUDGET;
    if over <= 0 {
        return Ok(true);
    }
    let mut statement = tx.conn().prepare(
        "SELECT e.id, max(b.byte_size, ?2) FROM action_mailbox_inbound_emails e
         JOIN active_storage_attachments a
           ON a.record_type = ?1 AND a.record_id = e.id AND a.name = 'raw_email'
         JOIN active_storage_blobs b ON b.id = a.blob_id
         WHERE e.id NOT IN (SELECT json_extract(arguments, '$.inbound_email_id') FROM background_jobs
                            WHERE job_class = ?3 AND status IN ('ready', 'running')
                              AND json_extract(arguments, '$.inbound_email_id') IS NOT NULL)
         ORDER BY e.status NOT IN (2, 4), e.id LIMIT ?4",
    )?;
    let routed = statement
        .query_map(
            params![
                RECORD_TYPE,
                RAW_MINIMUM,
                RoutingJob::CLASS,
                RAW_REMOVALS as i64
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
    drop(statement);
    if routed.len() < RAW_REMOVALS && routed.iter().map(|(_, size)| size).sum::<i64>() < over {
        return Ok(false);
    }
    for (id, size) in routed {
        if over <= 0 {
            break;
        }
        discard_raw(tx, id)?;
        over -= size;
    }
    Ok(true)
}
fn discard_raw(tx: &mut Tx<'_>, id: i64) -> campfire_db::Result<()> {
    if let Some(attachment) = Attachment::find_for(tx.conn(), RECORD_TYPE, id, "raw_email")? {
        attachment.delete(tx)?;
        tx.emit_after_commit(Event::PurgeBlob {
            blob_id: attachment.blob_id,
        });
    }
    Ok(())
}
pub fn set_status(tx: &mut Tx<'_>, id: i64, status: Status) -> campfire_db::Result<()> {
    let before = tx
        .conn()
        .query_row(
            "SELECT status FROM action_mailbox_inbound_emails WHERE id = ?",
            [id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .ok_or(campfire_db::Error::RecordNotFound(RECORD_TYPE))?;
    if before != status as i64 {
        tx.conn().execute(
            "UPDATE action_mailbox_inbound_emails SET status = ?, updated_at = ? WHERE id = ?",
            params![status as i64, tx.now(), id],
        )?;
        if status.processed() {
            tx.emit_after_commit(Event::job_in(
                INCINERATE_AFTER,
                &IncinerationJob {
                    inbound_email_id: id,
                },
            ));
        }
    }
    Ok(())
}
pub fn incinerate(tx: &mut Tx<'_>, id: i64) -> campfire_db::Result<bool> {
    let row = tx
        .conn()
        .query_row(
            "SELECT status, updated_at FROM action_mailbox_inbound_emails WHERE id = ?",
            [id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Timestamp>(1)?)),
        )
        .optional()?;
    let Some((status, updated_at)) = row else {
        return Ok(false);
    };
    // Rails: updated_at < incinerate_after.ago.end_of_day (not a rolling exact timestamp).
    let cutoff = tx
        .now()
        .as_second()
        .saturating_sub(INCINERATE_AFTER.as_secs() as i64)
        .div_euclid(86400)
        * 86400
        + 86400;
    if !matches!(status, 2..=4) || updated_at.as_microsecond() >= cutoff * 1_000_000 - 1 {
        return Ok(false);
    }
    discard_raw(tx, id)?;
    tx.conn().execute(
        "DELETE FROM action_mailbox_inbound_emails WHERE id = ?",
        [id],
    )?;
    Ok(true)
}
/// Markdown and mention rendering belongs to WS5/WS8; the app injects its renderer here.
pub trait Renderer: Send + Sync {
    fn render(&self, conn: &Connection, room: &Room, source: &str) -> campfire_db::Result<String>;
}
impl<F> Renderer for F
where
    F: Fn(&Connection, &Room, &str) -> campfire_db::Result<String> + Send + Sync,
{
    fn render(&self, conn: &Connection, room: &Room, source: &str) -> campfire_db::Result<String> {
        self(conn, room, source)
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Routed {
    Dropped,
    Bounced,
    Posted(i64),
    WaitingForRenderer,
    AlreadyRouted,
}
fn already_routed(conn: &Connection, id: i64) -> campfire_db::Result<bool> {
    let status = conn
        .query_row(
            "SELECT status FROM action_mailbox_inbound_emails WHERE id = ?",
            [id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .ok_or(campfire_db::Error::RecordNotFound(RECORD_TYPE))?;
    // Failed describes an attempt, not a committed route. The durable job may retry it.
    Ok(matches!(status, 2 | 4))
}
fn find_room(conn: &Connection, token: &str) -> campfire_db::Result<Option<Room>> {
    let id = conn.query_row("SELECT id FROM rooms WHERE inbound_email_token = ? AND deleted_at IS NULL AND type != 'Rooms::Direct' LIMIT 1", [token], |r| r.get::<_, i64>(0)).optional()?;
    id.map(|id| Room::find(conn, id)).transpose()
}
/// The first live room among the recipients, or how mail for none of them ends.
fn recipient_room(
    conn: &Connection,
    email: &Email,
    config: &Config,
) -> campfire_db::Result<Result<Room, Routed>> {
    let Some(domain) = config.domain.as_deref() else {
        return Ok(Err(if email.room_token().is_some() {
            Routed::Dropped
        } else {
            Routed::Bounced
        }));
    };
    let mut unmatched = Routed::Bounced;
    for (token, recipient_domain) in email.room_recipients() {
        if recipient_domain.eq_ignore_ascii_case(domain) {
            unmatched = Routed::Dropped;
            if let Some(room) = find_room(conn, token)? {
                return Ok(Ok(room));
            }
        }
    }
    Ok(Err(unmatched))
}
fn creator(
    tx: &mut Tx<'_>,
    room: &Room,
    email: &Email,
    cfg: &Config,
) -> campfire_db::Result<Option<(User, bool)>> {
    if email.single_from
        && let Some(address) = &email.from
        && let Some(ExternalEmailMatch::Existing(users)) =
            match_external_addresses(tx.conn(), &[address], unicode::downcase)?.remove(address)
    {
        for user in users {
            if user.is_active()
                && user.role != campfire_db::Role::Bot
                && tx.conn().query_row(
                    "SELECT EXISTS(SELECT 1 FROM memberships WHERE room_id = ? AND user_id = ?)",
                    params![room.id, user.id],
                    |row| row.get::<_, bool>(0),
                )?
                && authenticated_sender(&email.auth_headers, cfg.authserv_id.as_deref(), address)
            {
                return Ok(Some((user, true)));
            }
        }
    }
    if !room.allows_active_bot() {
        return Ok(None);
    }
    let id = tx
        .conn()
        .query_row(
            "SELECT id FROM users WHERE status = 0 AND role = 2 AND name = 'Email' LIMIT 1",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    let bot = if let Some(id) = id {
        User::find(tx.conn(), id)?
    } else {
        User::create_email_bot(tx)?
    };
    if Membership::find_by_room_and_user(tx.conn(), room.id, bot.id)?.is_none() {
        // Membership.find_or_create_by!(user:) uses column defaults and the create-time
        // default_stage_role callback. Room.grant_to uses insert_all and skips that callback.
        tx.conn().execute(
            "INSERT INTO memberships (room_id, user_id, stage_role, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
            params![room.id, bot.id, room.stage().then_some("listener"), tx.now(), tx.now()],
        )?;
    }
    Ok(Some((bot, false)))
}
/// Transactional posting through WS2 Message::create_markdown, with Event-based side effects.
pub fn post(
    tx: &mut Tx<'_>,
    email: &Email,
    config: &Config,
    renderer: Option<&dyn Renderer>,
    attachment: Option<&Staged>,
) -> campfire_db::Result<Routed> {
    let room = match recipient_room(tx.conn(), email, config)? {
        Ok(room) => room,
        Err(unmatched) => return Ok(unmatched),
    };
    // Pinned Rails overflows its stack here. The WS10 parity exception preserves
    // zero posts while committing a terminal bounce instead of leaving Processing.
    if email.mime_depth > MAX_MIME_DEPTH {
        return Ok(Routed::Bounced);
    }
    if renderer.is_none() && email.source(false).is_some() {
        return Ok(Routed::WaitingForRenderer);
    }
    let Some((creator, member)) = creator(tx, &room, email, config)? else {
        return Ok(Routed::Bounced);
    };
    if !room.allows_poster(tx.conn(), creator.id)? {
        return Ok(Routed::Bounced);
    }
    let Some(source) = email.source(member) else {
        return Ok(Routed::Dropped);
    };
    let renderer = renderer
        .ok_or_else(|| campfire_db::Error::Other("mail Markdown renderer is unavailable".into()))?;
    let body = renderer.render(tx.conn(), &room, &source)?;
    let blob_id = attachment
        .map(|staged| {
            staged
                .insert(tx.conn(), tx.now().jiff())
                .map(|b| b.id)
                .map_err(storage_error)
        })
        .transpose()?;
    let message = Message::create_markdown(
        tx,
        NewMessage {
            room_id: room.id,
            creator_id: creator.id,
            body: Some(body),
            attachment_blob_id: blob_id,
            // The mail may quote or forward someone else's words.
            outside_text: true,
            ..Default::default()
        },
        &source,
    )?;
    tx.emit_after_commit(Event::job(&MessageCreated {
        message_id: message.id,
    }));
    Ok(Routed::Posted(message.id))
}
pub async fn route(
    db: &Database,
    storage: Arc<Storage>,
    config: Config,
    renderer: Option<Arc<dyn Renderer>>,
    id: i64,
) -> anyhow::Result<Routed> {
    let key = db
        .write(move |tx| {
            if already_routed(tx.conn(), id)? {
                return Ok(None);
            }
            set_status(tx, id, Status::Processing)?;
            let attachment = Attachment::find_for(tx.conn(), RECORD_TYPE, id, "raw_email")?
                .ok_or(campfire_db::Error::RecordNotFound("raw_email"))?;
            Ok(Some(attachment.blob(tx.conn())?.key))
        })
        .await?;
    let Some(key) = key else {
        return Ok(Routed::AlreadyRouted);
    };
    let raw_storage = storage.clone();
    let parsed = tokio::task::spawn_blocking(move || {
        Email::parse_for_routing(&std::fs::read(raw_storage.service.path_for(&key))?)
    })
    .await?;
    let result = async {
        let email = parsed?;
        let staged = if renderer.is_some()
            && let Some(file) = email
                .files
                .iter()
                .find(|f| !blank(&f.filename) && f.verdict == Verdict::Ok)
                .cloned()
        {
            Some(
                tokio::task::spawn_blocking(move || {
                    storage.stage_bytes(
                        &file.bytes,
                        Filename::new(file.filename),
                        Some(&file.content_type),
                    )
                })
                .await??,
            )
        } else {
            None
        };
        let routed = db
            .write(move |tx| {
                // Two workers may have read Processing before either posted. The serialized
                // writer checks again, with the post and terminal status in this transaction.
                if already_routed(tx.conn(), id)? {
                    return Ok(Routed::AlreadyRouted);
                }
                let routed = post(tx, &email, &config, renderer.as_deref(), staged.as_ref())?;
                if matches!(routed, Routed::Posted(_))
                    && let Some(staged) = staged
                {
                    // Keep the committed file even when an earlier after-commit callback fails.
                    // On rollback the queued closure drops its staged file instead.
                    tx.after_commit(move |_| {
                        staged.keep();
                        Ok(())
                    });
                }
                set_status(
                    tx,
                    id,
                    if routed == Routed::WaitingForRenderer {
                        Status::Pending
                    } else if routed == Routed::Bounced {
                        Status::Bounced
                    } else {
                        Status::Delivered
                    },
                )?;
                if matches!(routed, Routed::Dropped | Routed::Bounced) {
                    discard_raw(tx, id)?;
                }
                Ok(routed)
            })
            .await?;
        Ok::<_, anyhow::Error>(routed)
    }
    .await;
    if let Err(error) = &result {
        let status = if campfire_jobs::is_transient(error) {
            Status::Pending
        } else {
            Status::Failed
        };
        db.write(move |tx| {
            // An after-commit callback error must not reset a successfully committed route.
            if !already_routed(tx.conn(), id)? {
                set_status(tx, id, status)?;
            }
            Ok(())
        })
        .await?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_released_place_is_free_even_after_a_refusal() {
        let (throttle, now) = (Throttle::default(), Timestamp::from_second(0));
        for _ in 0..HOURLY_LIMIT {
            assert!(!throttle.rate_limited(1, now));
        }
        assert!(throttle.rate_limited(1, now));
        throttle.release(1, now);
        assert!(!throttle.rate_limited(1, now));
        assert!(throttle.rate_limited(1, now));
    }
}
