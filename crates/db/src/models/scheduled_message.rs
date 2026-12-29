//! `app/models/scheduled_message.rb` and `scheduled_message/dispatcher.rb`.
//! Dispatch one row per write transaction. The claim, post and history commit together; stale
//! claims written by Rails are reclaimable after five minutes. The scheduler belongs to WS3.

use jiff::SignedDuration;
use rusqlite::{Connection, Row, params};

use crate::broadcasts::Broadcast;
use crate::error::OptionalExt;
use crate::models::active_storage::{Attachment, Blob};
use crate::models::message::{ATTACHMENTS_PER_MESSAGE, SOURCE_LIMIT};
use crate::sql::{CachedStatements, query_all, query_one};
use crate::{
    ActivityItem, ChannelThread, Database, Errors, Event, Membership, Message, NewMessage, Result,
    Room, Timestamp, Tx, User,
};

pub const STALE_CLAIM_AFTER: SignedDuration = SignedDuration::from_mins(5);

/// The checksums of stored files as they are now, by blob id.
pub type StoredChecksums = std::collections::HashMap<i64, String>;

#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledMessage {
    pub id: i64,
    pub user_id: i64,
    pub room_id: i64,
    pub thread_id: Option<i64>,
    pub reply_to_message_id: Option<i64>,
    pub sent_message_id: Option<i64>,
    pub markdown_source: String,
    pub send_at: Timestamp,
    pub claimed_at: Option<Timestamp>,
    pub sent_at: Option<Timestamp>,
    pub dropped_at: Option<Timestamp>,
    pub drop_reason: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A scheduled message was created, edited, sent or dropped (`removed: false`), or cancelled
/// (`removed: true`). The classic app has no broadcast for these; the cable sink publishes the
/// single-page app's `scheduled.changed` / `scheduled.removed` to the author's other tabs.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScheduledMessageChange {
    pub id: i64,
    pub user_id: i64,
    pub room_id: i64,
    pub removed: bool,
}

impl crate::events::Broadcast for ScheduledMessageChange {
    const KIND: &'static str = "ScheduledMessage#sync_change";
}

#[derive(Debug, Clone)]
pub struct NewScheduledMessage {
    pub user_id: i64,
    pub room_id: i64,
    pub thread_id: Option<i64>,
    pub reply_to_message_id: Option<i64>,
    pub markdown_source: String,
    pub send_at: Timestamp,
}

impl ScheduledMessage {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            user_id: row.get("user_id")?,
            room_id: row.get("room_id")?,
            thread_id: row.get("thread_id")?,
            reply_to_message_id: row.get("reply_to_message_id")?,
            sent_message_id: row.get("sent_message_id")?,
            markdown_source: row.get("markdown_source")?,
            send_at: row.get("send_at")?,
            claimed_at: row.get("claimed_at")?,
            sent_at: row.get("sent_at")?,
            dropped_at: row.get("dropped_at")?,
            drop_reason: row.get("drop_reason")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    /// Rows by id, for batch preloads (missing ids are skipped).
    pub fn for_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        query_all(
            conn,
            "SELECT * FROM scheduled_messages WHERE id IN (SELECT value FROM json_each(?))",
            [serde_json::json!(ids).to_string()],
            Self::from_row,
        )
    }

    pub fn find(conn: &Connection, id: i64) -> Result<Self> {
        Self::find_by_id(conn, id)?.or_not_found("ScheduledMessage")
    }

    pub fn find_by_id(conn: &Connection, id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            "SELECT * FROM scheduled_messages WHERE id = ?",
            [id],
            Self::from_row,
        )
    }

    /// `owned_by(user).pending.ordered` or `.past`: ordering and history are independent of
    /// access, which callers check through `sendable` when presenting rows.
    pub fn owned_by(conn: &Connection, user_id: i64, past: bool) -> Result<Vec<Self>> {
        let (condition, order) = if past {
            (
                "(sent_at IS NOT NULL OR dropped_at IS NOT NULL)",
                "send_at DESC, id DESC",
            )
        } else {
            (
                "sent_at IS NULL AND dropped_at IS NULL",
                "send_at ASC, id ASC",
            )
        };
        query_all(
            conn,
            &format!(
                "SELECT * FROM scheduled_messages WHERE user_id = ? AND {condition} ORDER BY {order}"
            ),
            [user_id],
            Self::from_row,
        )
    }

    /// A page of [`owned_by`](Self::owned_by), optionally one room's: up to `limit` rows strictly
    /// after the `(send_at, id)` key `after` in the same order (later ones for pending, earlier
    /// ones for past).
    pub fn owned_page(
        conn: &Connection,
        user_id: i64,
        past: bool,
        room_id: Option<i64>,
        after: Option<(Timestamp, i64)>,
        limit: i64,
    ) -> Result<Vec<Self>> {
        let (condition, order, beyond) = if past {
            (
                "(sent_at IS NOT NULL OR dropped_at IS NOT NULL)",
                "send_at DESC, id DESC",
                "(send_at, id) < (?3, ?4)",
            )
        } else {
            (
                "sent_at IS NULL AND dropped_at IS NULL",
                "send_at ASC, id ASC",
                "(send_at, id) > (?3, ?4)",
            )
        };
        let beyond = if after.is_some() { beyond } else { "TRUE" };
        let (at, id) = after.unzip();
        query_all(
            conn,
            &format!(
                "SELECT * FROM scheduled_messages WHERE user_id = ?1 AND {condition} AND (?2 IS NULL OR room_id = ?2) AND {beyond} ORDER BY {order} LIMIT ?5"
            ),
            params![user_id, room_id, at, id, limit],
            Self::from_row,
        )
    }

    pub fn pending(&self) -> bool {
        self.sent_at.is_none() && self.dropped_at.is_none()
    }
    pub fn sent(&self) -> bool {
        self.sent_at.is_some()
    }
    pub fn dropped(&self) -> bool {
        self.dropped_at.is_some()
    }
    pub fn claimed(&self, now: Timestamp) -> bool {
        self.pending()
            && self
                .claimed_at
                .is_some_and(|at| at >= now.ago(STALE_CLAIM_AFTER))
    }

    /// Required user/room; optional conversation associations; body presence/character limit;
    /// future send time only when changed. Scheduled replies require the *same* stream, unlike
    /// Message's exception for replying to a thread's parent root message.
    pub fn validate(
        conn: &Connection,
        attrs: &NewScheduledMessage,
        now: Timestamp,
        send_at_changed: bool,
    ) -> Result<Errors> {
        Self::validate_with_attachments(conn, attrs, now, send_at_changed, 0)
    }

    fn validate_with_attachments(
        conn: &Connection,
        attrs: &NewScheduledMessage,
        now: Timestamp,
        send_at_changed: bool,
        file_count: usize,
    ) -> Result<Errors> {
        let mut errors = Errors::default();
        if User::find_by_id(conn, attrs.user_id)?.is_none() {
            errors.add("user", "must exist");
        }
        if Room::find_by_id(conn, attrs.room_id)?.is_none() {
            errors.add("room", "must exist");
        }
        if attrs.markdown_source.trim().is_empty() && file_count == 0 {
            errors.add("markdown_source", "can't be blank");
        }
        if file_count > ATTACHMENTS_PER_MESSAGE {
            errors.add(
                "attachments",
                format!("are limited to {ATTACHMENTS_PER_MESSAGE} per message"),
            );
        }
        if attrs.markdown_source.chars().count() > SOURCE_LIMIT {
            errors.add(
                "markdown_source",
                format!("is too long (maximum is {SOURCE_LIMIT} characters)"),
            );
        }
        if send_at_changed && attrs.send_at <= now {
            errors.add("send_at", "must be in the future");
        }
        if let Some(thread) = attrs
            .thread_id
            .map(|id| ChannelThread::find_by_id(conn, id))
            .transpose()?
            .flatten()
            && thread.room_id != attrs.room_id
        {
            errors.add("thread", "must belong to the scheduled room");
        }
        if let Some(id) = attrs.reply_to_message_id {
            match Message::find_by_id(conn, id)? {
                None => errors.add("reply_to_message_id", "must be in the same conversation"),
                Some(source)
                    if !Self::reply_visible(
                        conn,
                        &source,
                        attrs.user_id,
                        attrs.room_id,
                        attrs.thread_id,
                    )? =>
                {
                    errors.add("reply_to_message", "must be in the same conversation");
                }
                Some(_) => {}
            }
        }
        Ok(errors)
    }

    pub fn create(tx: &mut Tx<'_>, attrs: NewScheduledMessage) -> Result<Self> {
        Self::create_with_attachments(tx, attrs, &[])
    }

    pub fn create_with_attachments(
        tx: &mut Tx<'_>,
        attrs: NewScheduledMessage,
        blob_ids: &[i64],
    ) -> Result<Self> {
        if let Some(thread_id) = attrs.thread_id {
            let thread = ChannelThread::find(tx.conn(), thread_id)?;
            if thread.visibility == super::channel_thread::ThreadVisibility::Private
                && !thread.readable_by(tx.conn(), attrs.user_id)?
            {
                return Err(crate::Error::RecordNotFound("ChannelThread"));
            }
        }
        Self::validate_with_attachments(tx.conn(), &attrs, tx.now(), true, blob_ids.len())?
            .into_result()?;
        Room::find(tx.conn(), attrs.room_id)?.check_poster(tx.conn(), attrs.user_id)?;
        let id = tx.conn().query_row_cached(
            "INSERT INTO scheduled_messages (user_id, room_id, thread_id, reply_to_message_id, markdown_source, send_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
            params![attrs.user_id, attrs.room_id, attrs.thread_id, attrs.reply_to_message_id, attrs.markdown_source, attrs.send_at, tx.now(), tx.now()], |r| r.get(0))?;
        let created = Self::find(tx.conn(), id)?;
        created.replace_attachments(tx, blob_ids)?;
        created.emit_change(tx, false);
        Ok(created)
    }

    fn emit_change(&self, tx: &mut Tx<'_>, removed: bool) {
        tx.emit_after_commit(Event::broadcast(&ScheduledMessageChange {
            id: self.id,
            user_id: self.user_id,
            room_id: self.room_id,
            removed,
        }));
    }

    pub fn touch(&self, tx: &mut Tx<'_>) -> Result<()> {
        tx.conn().execute_cached(
            "UPDATE scheduled_messages SET updated_at=? WHERE id=?",
            params![tx.now(), self.id],
        )?;
        self.emit_change(tx, false);
        Ok(())
    }

    /// `scheduled.changed` for the pending ones in a room that its author (or, with `None`,
    /// everyone) is losing: their `sendable` turns false with no write of their own. Call it
    /// before the membership or room goes.
    pub(crate) fn emit_pending_in_room(
        tx: &mut Tx<'_>,
        room_id: i64,
        user_id: Option<i64>,
    ) -> Result<()> {
        let rows = query_all(
            tx.conn(),
            "SELECT * FROM scheduled_messages WHERE room_id = ?1 AND (?2 IS NULL OR user_id = ?2) AND sent_at IS NULL AND dropped_at IS NULL",
            params![room_id, user_id],
            Self::from_row,
        )?;
        for row in rows {
            row.emit_change(tx, false);
        }
        Ok(())
    }

    /// `scheduled.changed` for the ones linked to a message being deleted: the foreign keys null
    /// their `sent_message_id` or `reply_to_message_id`.
    pub(crate) fn emit_linked_to_message(tx: &mut Tx<'_>, message_id: i64) -> Result<()> {
        let rows = query_all(
            tx.conn(),
            "SELECT * FROM scheduled_messages WHERE sent_message_id = ?1 OR reply_to_message_id = ?1",
            [message_id],
            Self::from_row,
        )?;
        for row in rows {
            row.emit_change(tx, false);
        }
        Ok(())
    }

    /// The draft's editable fields. Ownership and the controller's refusal to edit/cancel a
    /// live claim are WS8b's; `claimed` is provided for that guard.
    pub fn update(
        &mut self,
        tx: &mut Tx<'_>,
        source: &str,
        send_at: Timestamp,
        reply_to_message_id: Option<i64>,
    ) -> Result<()> {
        self.update_with_attachments(tx, source, send_at, reply_to_message_id, None)
    }

    pub fn update_with_attachments(
        &mut self,
        tx: &mut Tx<'_>,
        source: &str,
        send_at: Timestamp,
        reply_to_message_id: Option<i64>,
        blob_ids: Option<&[i64]>,
    ) -> Result<()> {
        let attrs = NewScheduledMessage {
            user_id: self.user_id,
            room_id: self.room_id,
            thread_id: self.thread_id,
            reply_to_message_id,
            markdown_source: source.to_string(),
            send_at,
        };
        let current = self
            .attachment_slots(tx.conn())?
            .into_iter()
            .map(|attachment| attachment.blob_id)
            .collect::<Vec<_>>();
        let files = blob_ids.unwrap_or(&current);
        Self::validate_with_attachments(
            tx.conn(),
            &attrs,
            tx.now(),
            send_at != self.send_at,
            files.len(),
        )?
        .into_result()?;
        Room::find(tx.conn(), self.room_id)?.check_poster(tx.conn(), self.user_id)?;
        if source != self.markdown_source
            || send_at != self.send_at
            || reply_to_message_id != self.reply_to_message_id
            || files != current
        {
            if files != current {
                self.replace_attachments(tx, files)?;
            }
            tx.conn().execute_cached("UPDATE scheduled_messages SET markdown_source = ?, send_at = ?, reply_to_message_id = ?, updated_at = ? WHERE id = ?",
                params![source, send_at, reply_to_message_id, tx.now(), self.id])?;
            *self = Self::find(tx.conn(), self.id)?;
            self.emit_change(tx, false);
        }
        Ok(())
    }

    pub fn attachments(&self, conn: &Connection) -> Result<Vec<(Attachment, Blob)>> {
        self.attachment_slots(conn)?
            .into_iter()
            .filter_map(|attachment| match attachment.blob(conn) {
                Ok(blob) => Some(Ok((attachment, blob))),
                Err(crate::Error::RecordNotFound("ActiveStorage::Blob")) => None,
                Err(error) => Some(Err(error)),
            })
            .collect()
    }

    fn attachment_slots(&self, conn: &Connection) -> Result<Vec<Attachment>> {
        query_all(
            conn,
            "SELECT * FROM active_storage_attachments WHERE record_type='ScheduledMessage' AND record_id=? AND name='attachments' ORDER BY id",
            [self.id],
            Attachment::from_row,
        )
    }

    /// Flags follow the validated dispatch ids, including a reordered or filtered selection.
    pub(crate) fn attachment_spoilers_for(
        &self,
        conn: &Connection,
        blob_ids: &[i64],
    ) -> Result<Vec<bool>> {
        let slots = self.attachment_slots(conn)?;
        blob_ids
            .iter()
            .map(|blob_id| {
                slots
                    .iter()
                    .find(|attachment| attachment.blob_id == *blob_id)
                    .map(|attachment| attachment.spoiler)
                    .or_not_found("ActiveStorage::Attachment")
            })
            .collect()
    }

    pub(crate) fn replace_attachments(&self, tx: &mut Tx<'_>, blob_ids: &[i64]) -> Result<()> {
        let current = self.attachment_slots(tx.conn())?;
        for attachment in &current {
            attachment.delete(tx)?;
            if !blob_ids.contains(&attachment.blob_id) {
                tx.emit_after_commit(Event::PurgeBlob {
                    blob_id: attachment.blob_id,
                });
            }
        }
        for &blob_id in blob_ids {
            tx.conn().execute_cached(
                "UPDATE active_storage_blobs SET metadata=json_set(COALESCE(metadata, '{}'), '$.scheduled_by', ?) WHERE id=?",
                params![self.user_id, blob_id],
            )?;
            let spoiler = current
                .iter()
                .find(|attachment| attachment.blob_id == blob_id)
                .is_some_and(|attachment| attachment.spoiler);
            Attachment::create_with_spoiler(
                tx,
                "ScheduledMessage",
                self.id,
                "attachments",
                blob_id,
                spoiler,
            )?;
        }
        Ok(())
    }

    pub fn set_attachment_spoilers(&mut self, tx: &mut Tx<'_>, flags: &[bool]) -> Result<()> {
        let files = self.attachment_slots(tx.conn())?;
        if flags.len() != files.len() {
            let mut errors = Errors::default();
            errors.add("attachment_spoilers", "must have one flag per file");
            return errors.into_result();
        }
        let mut changed = false;
        for (attachment, &spoiler) in files.iter().zip(flags) {
            if attachment.spoiler != spoiler {
                tx.conn().execute_cached(
                    "UPDATE active_storage_attachments SET spoiler=? WHERE id=?",
                    params![spoiler, attachment.id],
                )?;
                changed = true;
            }
        }
        if changed {
            tx.conn().execute_cached(
                "UPDATE scheduled_messages SET updated_at=? WHERE id=?",
                params![tx.now(), self.id],
            )?;
            *self = Self::find(tx.conn(), self.id)?;
            self.emit_change(tx, false);
        }
        Ok(())
    }

    /// Reads the checksums of the files [`Self::dispatch`] is about to check, before its write:
    /// large files take a while to read.
    pub async fn stored_checksums(db: &Database, id: i64) -> Result<StoredChecksums> {
        let Some(service) = db.env().attachment_service.clone() else {
            return Ok(StoredChecksums::new());
        };
        let keys: Vec<(i64, String)> = db
            .read(move |conn| {
                query_all(
                    conn,
                    "SELECT b.id,b.key FROM active_storage_attachments a JOIN active_storage_blobs b ON b.id=a.blob_id WHERE a.record_type='ScheduledMessage' AND a.record_id=? AND a.name='attachments' AND b.checksum IS NOT NULL",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await?;
        if keys.is_empty() {
            return Ok(StoredChecksums::new());
        }
        // One that can't be read is left out, for the dispatch to say why.
        tokio::task::spawn_blocking(move || {
            keys.into_iter()
                .filter_map(|(id, key)| {
                    let checksum = campfire_storage::key::checksum_file(&service.path_for(&key));
                    Some((id, checksum.ok()?))
                })
                .collect()
        })
        .await
        .map_err(|error| crate::Error::Other(error.to_string()))
    }

    fn dispatch_files(
        &self,
        tx: &Tx<'_>,
        read: &StoredChecksums,
    ) -> Result<std::result::Result<Vec<i64>, String>> {
        let slots = self.attachment_slots(tx.conn())?;
        if slots.is_empty() {
            return Ok(Ok(Vec::new()));
        }
        let Some(service) = &tx.env().attachment_service else {
            return Ok(Err("attachment storage is unavailable".into()));
        };
        let limit = crate::Account::first(tx.conn())?
            .map_or(super::account::DEFAULT_UPLOAD_LIMIT_BYTES, |account| {
                account.settings().upload_limit_bytes()
            });
        let mut ids = Vec::with_capacity(slots.len());
        for attachment in slots {
            let Some(blob) = campfire_storage::Blob::find(tx.conn(), attachment.blob_id)
                .map_err(|error| crate::Error::Other(error.to_string()))?
            else {
                return Ok(Err("an attachment no longer exists".into()));
            };
            if blob
                .metadata
                .get("uploader_id")
                .and_then(campfire_storage::Json::as_i64)
                != Some(self.user_id)
            {
                return Ok(Err(
                    "an attachment is no longer owned by its scheduler".into()
                ));
            }
            let path = service.path_for(&blob.key);
            let received = match std::fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() => metadata.len(),
                Ok(_) => return Ok(Err("an attachment no longer exists".into())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Err("an attachment no longer exists".into()));
                }
                Err(error) => return Err(crate::Error::Other(error.to_string())),
            };
            if blob.byte_size < 0 || blob.byte_size > limit || received > limit as u64 {
                return Ok(Err("an attachment exceeds the current upload limit".into()));
            }
            if received != blob.byte_size as u64 {
                return Ok(Err(
                    "an attachment's size no longer matches its upload".into()
                ));
            }
            if let Some(checksum) = &blob.checksum {
                let stored = match read.get(&blob.id) {
                    Some(checksum) => Ok(checksum.clone()),
                    None => campfire_storage::key::checksum_file(&path),
                };
                let received_checksum = match stored {
                    Ok(checksum) => checksum,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Ok(Err("an attachment no longer exists".into()));
                    }
                    Err(error) => return Err(crate::Error::Other(error.to_string())),
                };
                if &received_checksum != checksum {
                    return Ok(Err(
                        "an attachment's checksum no longer matches its upload".into()
                    ));
                }
            }
            ids.push(blob.id);
        }
        Ok(Ok(ids))
    }

    fn reply_visible(
        conn: &Connection,
        source: &Message,
        user_id: i64,
        room_id: i64,
        thread_id: Option<i64>,
    ) -> Result<bool> {
        Ok(source.room_id == room_id
            && source.thread_id == thread_id
            && crate::models::message_quote::visible(conn, source, user_id)?)
    }

    /// Only a source still visible in this draft's stream can be shown as its reply preview.
    pub fn reply_target(&self, conn: &Connection) -> Result<Option<Message>> {
        let Some(id) = self.reply_to_message_id else {
            return Ok(None);
        };
        let Some(source) = Message::find_by_id(conn, id)? else {
            return Ok(None);
        };
        Ok(
            Self::reply_visible(conn, &source, self.user_id, self.room_id, self.thread_id)?
                .then_some(source),
        )
    }

    fn accessible_room(&self, conn: &Connection) -> Result<Option<Room>> {
        let Some(user) = User::find_by_id(conn, self.user_id)? else {
            return Ok(None);
        };
        let Some(room) = Room::find_by_id(conn, self.room_id)? else {
            return Ok(None);
        };
        if !user.is_active()
            || user.is_bot()
            || room.deleted()
            || Membership::find_by_room_and_user(conn, self.room_id, self.user_id)?.is_none()
        {
            return Ok(None);
        }
        if let Some(id) = self.thread_id {
            let Some(thread) = ChannelThread::find_by_id(conn, id)? else {
                return Ok(None);
            };
            if thread.room_id != self.room_id || !thread.readable_by(conn, self.user_id)? {
                return Ok(None);
            }
        }
        Ok(Some(room))
    }

    pub fn sendable(&self, conn: &Connection) -> Result<bool> {
        let Some(room) = self.accessible_room(conn)? else {
            return Ok(false);
        };
        room.allows_poster(conn, self.user_id)
    }

    /// Page-scoped sendability, using the same association rules as `sendable`.
    /// Dispatch still rechecks inside its writer. JSON keeps bind count fixed
    /// regardless of the number of visible drafts.
    pub fn sendable_ids(
        conn: &Connection,
        rows: &[Self],
    ) -> Result<std::collections::HashSet<i64>> {
        if rows.is_empty() {
            return Ok(Default::default());
        }
        let ids = rows.iter().map(|row| row.id).collect::<Vec<_>>();
        Ok(query_all(
            conn,
            &format!(
                "SELECT DISTINCT s.id FROM scheduled_messages s
             JOIN users u ON u.id=s.user_id JOIN rooms r ON r.id=s.room_id
             JOIN memberships m ON m.room_id=s.room_id AND m.user_id=s.user_id
             LEFT JOIN channel_threads t ON t.id=s.thread_id
             WHERE s.id IN (SELECT value FROM json_each(?))
             AND u.status=? AND u.role IN (?,?) AND r.deleted_at IS NULL
             AND (r.type='Rooms::Direct' OR r.posting_mode='normal' OR
                  CASE WHEN EXISTS (SELECT 1 FROM agents a WHERE a.user_id=u.id)
                       THEN r.posting_mode='agent_only'
                       ELSE r.posting_mode='human_only' OR (r.posting_mode='admin_only' AND u.role=?)
                  END)
             AND (s.thread_id IS NULL OR (t.room_id=s.room_id AND {}))",
                crate::models::channel_thread::readable_by_sql("s.thread_id", "s.user_id")
            ),
            params![
                serde_json::json!(ids).to_string(),
                crate::models::user::Status::Active as i64,
                crate::Role::Member as i64,
                crate::Role::Administrator as i64,
                crate::Role::Administrator as i64
            ],
            |row| row.get(0),
        )?
        .into_iter()
        .collect())
    }

    pub fn drop(&mut self, tx: &mut Tx<'_>, reason: Option<&str>, now: Timestamp) -> Result<()> {
        self.drop_inner(tx, reason, now, true)
    }

    fn drop_inner(
        &mut self,
        tx: &mut Tx<'_>,
        reason: Option<&str>,
        now: Timestamp,
        announce: bool,
    ) -> Result<()> {
        tx.conn().execute_cached("UPDATE scheduled_messages SET dropped_at = ?, drop_reason = ?, updated_at = ? WHERE id = ?",
            params![now, reason, tx.now(), self.id])?;
        if announce {
            ActivityItem::refresh_unread(
                tx,
                self.user_id,
                "ScheduledMessage",
                self.id,
                "scheduled_message_dropped",
            )?;
        } else {
            ActivityItem::refresh_unread_quietly(
                tx,
                self.user_id,
                "ScheduledMessage",
                self.id,
                "scheduled_message_dropped",
            )?;
        }
        *self = Self::find(tx.conn(), self.id)?;
        if announce {
            self.emit_change(tx, false);
        }
        Ok(())
    }

    pub fn destroy(&self, tx: &mut Tx<'_>) -> Result<()> {
        self.replace_attachments(tx, &[])?;
        ActivityItem::destroy_for_source(tx, "ScheduledMessage", self.id)?;
        tx.conn()
            .execute_cached("DELETE FROM scheduled_messages WHERE id = ?", [self.id])?;
        self.emit_change(tx, true);
        Ok(())
    }

    /// Prepend to thread destruction, before the FK clears the stream identity. Sent history
    /// stays sent; pending rows become dropped history and retain their private inbox source.
    /// An import's undo (`importing`) tells no other tab, as it broadcasts nothing else (and
    /// keeps a thread with a pending reply, so finds none to drop).
    pub(crate) fn drop_for_thread(tx: &mut Tx<'_>, thread_id: i64, importing: bool) -> Result<()> {
        let pending = query_all(
            tx.conn(),
            "SELECT * FROM scheduled_messages WHERE thread_id = ? AND sent_at IS NULL AND dropped_at IS NULL ORDER BY id",
            [thread_id],
            Self::from_row,
        )?;
        for mut row in pending {
            row.drop_inner(tx, Some("its thread was deleted"), tx.now(), !importing)?;
        }
        if importing {
            return Ok(());
        }
        // The thread's foreign key nulls `thread_id` on the sent and dropped ones too.
        let settled = query_all(
            tx.conn(),
            "SELECT * FROM scheduled_messages WHERE thread_id = ? AND (sent_at IS NOT NULL OR dropped_at IS NOT NULL)",
            [thread_id],
            Self::from_row,
        )?;
        for row in settled {
            row.emit_change(tx, false);
        }
        Ok(())
    }

    /// `due_candidates`: includes soft-deleted rooms so stranded drafts drop, but excludes
    /// inactive/bot authors. A live claim at the exact five-minute boundary is still held.
    pub fn due_candidate_ids(conn: &Connection, now: Timestamp) -> Result<Vec<i64>> {
        query_all(
            conn,
            "SELECT s.id FROM scheduled_messages s JOIN users u ON u.id = s.user_id JOIN rooms r ON r.id = s.room_id WHERE s.sent_at IS NULL AND s.dropped_at IS NULL AND s.send_at <= ? AND (s.claimed_at IS NULL OR s.claimed_at < ?) AND u.status = 0 AND u.role != 2 ORDER BY s.id",
            params![now, now.ago(STALE_CLAIM_AFTER)],
            |r| r.get(0),
        )
    }

    /// `dispatch_item!` / `dispatch_now!`. One real SQLite transaction is the critical section:
    /// a failure rolls back the claim, post and history, leaving the next tick able to retry.
    ///
    /// The claim never outlives the transaction (it commits with the post, or a release puts it
    /// back), so other readers never see it change on its own and it sends no `scheduled.changed`.
    ///
    /// `read` is [`Self::stored_checksums`]; a file it leaves out is read here.
    pub fn dispatch(
        tx: &mut Tx<'_>,
        id: i64,
        now: Timestamp,
        immediate: bool,
        read: &StoredChecksums,
    ) -> Result<bool> {
        let count = tx.conn().execute_cached(
            "UPDATE scheduled_messages SET claimed_at = ?, updated_at = ? WHERE id = ? AND sent_at IS NULL AND dropped_at IS NULL AND (claimed_at IS NULL OR claimed_at < ?) AND (? OR send_at <= ?)",
            params![now, now, id, now.ago(STALE_CLAIM_AFTER), immediate, now])?;
        if count != 1 {
            return Ok(false);
        }
        let mut scheduled = Self::find(tx.conn(), id)?;
        // Rails rechecks after the SQL claim. SQLite's textual <= can select
        // wide future years, as well as a time moved after candidate selection.
        if !immediate && scheduled.send_at > now {
            tx.conn().execute_cached(
                "UPDATE scheduled_messages SET claimed_at = NULL WHERE id = ?",
                [id],
            )?;
            return Ok(false);
        }

        let Some(room) = scheduled.accessible_room(tx.conn())? else {
            let reason = Room::find_by_id(tx.conn(), scheduled.room_id)?
                .filter(Room::deleted)
                .map(|_| "its room was deleted");
            scheduled.drop(tx, reason, now)?;
            return Ok(false);
        };
        if !room.allows_poster(tx.conn(), scheduled.user_id)? {
            scheduled.drop(tx, Some(room.posting_mode.refusal()), now)?;
            return Ok(false);
        }
        let thread = scheduled
            .thread_id
            .map(|id| ChannelThread::find(tx.conn(), id))
            .transpose()?;
        if thread.as_ref().is_some_and(|t| t.locked_at.is_some()) {
            tx.conn().execute_cached(
                "UPDATE scheduled_messages SET claimed_at = NULL WHERE id = ?",
                [id],
            )?;
            return Ok(false);
        }
        let reply_source = scheduled
            .reply_to_message_id
            .map(|id| Message::find_by_id(tx.conn(), id))
            .transpose()?
            .flatten();
        if let Some(source) = &reply_source
            && !Self::reply_visible(
                tx.conn(),
                source,
                scheduled.user_id,
                scheduled.room_id,
                scheduled.thread_id,
            )?
        {
            scheduled.drop(
                tx,
                Some("reply target is no longer visible in the same conversation"),
                now,
            )?;
            return Ok(false);
        }
        let reply_id = reply_source.map(|message| message.id);
        let attachment_blob_ids = match scheduled.dispatch_files(tx, read)? {
            Ok(ids) => ids,
            Err(reason) => {
                scheduled.drop(tx, Some(&reason), now)?;
                return Ok(false);
            }
        };
        let attachment_spoilers =
            scheduled.attachment_spoilers_for(tx.conn(), &attachment_blob_ids)?;
        let attrs = NewMessage {
            attachment_spoilers,
            room_id: scheduled.room_id,
            creator_id: scheduled.user_id,
            thread_id: scheduled.thread_id,
            reply_to_message_id: reply_id,
            markdown_source: Some(scheduled.markdown_source.clone())
                .filter(|source| !source.trim().is_empty()),
            attachment_blob_ids,
            ..Default::default()
        };
        // Validate before thread joins/reopening mutate state. SQL/rendering failures propagate
        // and roll the transaction back rather than converting transient errors into drops.
        let errors = Message::validate(tx.conn(), &attrs)?;
        if !errors.is_empty() {
            scheduled.drop(tx, Some(&errors.full_messages().join(", ")), now)?;
            return Ok(false);
        }
        let message = match thread {
            Some(mut thread) => thread.post_message(tx, scheduled.user_id, attrs)?,
            None => Message::create(tx, attrs)?,
        };
        // The sent message now owns these blobs; deleting history must not purge them.
        for (_, blob) in message.attachments(tx.conn())? {
            tx.conn().execute_cached(
                "UPDATE active_storage_blobs SET metadata=json_remove(metadata, '$.scheduled_by') WHERE id=?",
                [blob.id],
            )?;
        }
        tx.conn().execute_cached("DELETE FROM active_storage_attachments WHERE record_type='ScheduledMessage' AND record_id=? AND name='attachments'", [id])?;
        super::message_attachment_processing::schedule_message(tx, &message)?;
        tx.conn().execute_cached("UPDATE scheduled_messages SET sent_at = ?, sent_message_id = ?, updated_at = ? WHERE id = ?",
            params![now, message.id, tx.now(), id])?;
        scheduled.emit_change(tx, false);
        tx.emit_after_commit(Event::broadcast(&Broadcast::MessageCreated {
            message_id: message.id,
        }));
        if message.thread_id.is_none() {
            let mentioned_ids: Vec<_> = message
                .mentionees(tx.conn(), tx.rich_text())?
                .iter()
                .map(|user| user.id)
                .collect();
            let user_ids = Membership::for_room(tx.conn(), message.room_id)?
                .into_iter()
                .filter(|member| {
                    member.involvement != Some(crate::Involvement::Muted)
                        || mentioned_ids.contains(&member.user_id)
                })
                .map(|member| member.user_id)
                .collect();
            tx.emit_after_commit(Event::broadcast(&Broadcast::UnreadRoom {
                user_ids,
                room_id: message.room_id,
                message_id: Some(message.id),
                author_id: message.creator_id,
            }));
        }
        // Human root posts fan out to legacy bots; thread posts never do.
        crate::models::bot_webhook_fanout::deliver(tx, &message)?;
        Ok(true)
    }

    /// Per-row error isolation, ready for WS3's periodic task to call in a blocking worker.
    pub fn dispatch_due(db: &Database, now: Timestamp) -> Result<Vec<i64>> {
        let ids = db.read_blocking(|conn| Self::due_candidate_ids(conn, now))?;
        let mut sent = Vec::new();
        for id in ids {
            match db.write_blocking(move |tx| {
                Self::dispatch(tx, id, now, false, &StoredChecksums::new())
            }) {
                Ok(true) => sent.push(id),
                Ok(false) => {}
                Err(error) => tracing::error!(id, %error, "Scheduled message failed"),
            }
        }
        Ok(sent)
    }
}
