//! `reference/app/models/message.rb` and `message/*.rb` (Attachment, Mentionee, Pagination,
//! Searchable; Broadcasts belong to the app, except the thread indicator and quote cards, which
//! are emitted as [`Event::Broadcast`]).

use std::collections::HashSet;
use std::fmt::Write;

use rusqlite::{Connection, Row, params};

use crate::database::Tx;
use crate::error::{Errors, OptionalExt, Result};
use crate::events::Event;
use crate::models::{Attachment, Blob, Boost, ChannelThread, RichTextRecord, Room, Sound, User};
use crate::rich_text::{RichText, mention_token_names};
use crate::sql::{self, CachedStatements, field, placeholders, query_all, query_one};
use crate::time::Timestamp;

/// `Message::Pagination::PAGE_SIZE`
pub const PAGE_SIZE: i64 = 40;

/// `Message::Markdown::SOURCE_LIMIT`: the longest Markdown source (and forward note).
pub const SOURCE_LIMIT: usize = 50_000;

/// The longest HTML body a writer may give a message. HTML is longer than the text it shows, and
/// each mention or attachment in it adds a few hundred characters.
pub const BODY_LIMIT: usize = 4 * SOURCE_LIMIT;

/// The longest id a client may give its message: far more than a UUID.
pub const CLIENT_MESSAGE_ID_LIMIT: usize = 1_000;

/// What a reader sees for a stored body that can't be rendered (`messages/_unrenderable`).
pub const UNRENDERABLE_TEXT: &str = "This message can't be shown.";

/// `DriveAttachment::MAX_PER_MESSAGE`
pub const DRIVE_ATTACHMENTS_PER_MESSAGE: usize = 10;

pub const ATTACHMENTS_PER_MESSAGE: usize = 10;

const RECORD_TYPE: &str = "Message";

struct PreparedBody {
    html: String,
    plain: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: i64,
    pub room_id: i64,
    pub creator_id: i64,
    pub sticker_id: Option<i64>,
    pub sticker_name: Option<String>,
    pub client_message_id: String,
    /// The `ChannelThread` the message was posted in; nil on the room's root timeline.
    pub thread_id: Option<i64>,
    /// A quiet timeline note: rendered, but never unread, pushed, delivered or indexed.
    pub system_note: bool,
    /// Still being written by an agent: every noisy side effect waits for the finalize.
    pub streaming: bool,
    pub streaming_updated_at: Option<Timestamp>,
    pub stream_broadcast_at: Option<Timestamp>,
    pub markdown_source: Option<String>,
    pub action: bool,
    pub edited_at: Option<Timestamp>,
    pub embeds_suppressed: bool,
    pub reply_to_message_id: Option<i64>,
    pub reply_target_deleted_at: Option<Timestamp>,
    pub reply_notify_author: bool,
    pub forwarded_from_message_id: Option<i64>,
    pub forwarded_at: Option<Timestamp>,
    pub forward_note: Option<String>,
    pub forwarded_markdown: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Attributes for `room.messages.create!` / `create_with_attachment!`.
#[derive(Debug, Clone, Default)]
pub struct NewMessage {
    pub room_id: i64,
    pub creator_id: i64,
    pub sticker_id: Option<i64>,
    /// The retained name for a forward of a deleted sticker. New catalog references fill it on save.
    pub sticker_name: Option<String>,
    /// Defaults to a random UUID (`before_create`; "Bots don't care").
    pub client_message_id: Option<String>,
    /// The stored Action Text body, if one was assigned.
    pub body: Option<String>,
    /// The body comes from a stored message, so `BODY_LIMIT` doesn't apply.
    pub copied_body: bool,
    /// An already-saved blob to attach as `attachment`.
    pub attachment_blob_id: Option<i64>,
    /// Already-saved blobs for the `attachments` slot, in insertion order.
    pub attachment_blob_ids: Vec<i64>,
    /// Flags in file order, including the single slot first when present. Empty means public.
    pub attachment_spoilers: Vec<bool>,
    /// Posts into a thread instead of the room's root timeline.
    pub thread_id: Option<i64>,
    pub system_note: bool,
    /// Generated announcements can name a human creator without being authored messages.
    pub suppress_group_mentions: bool,
    /// Copied here on someone else's behalf, whose right to post the caller has checked. The
    /// room's posting mode doesn't apply to the named creator.
    pub relayed: bool,
    /// Text another service wrote: it names people and groups without mentioning them.
    /// Incoming webhook posts always count as such.
    pub outside_text: bool,
    pub streaming: bool,
    /// Markdown source: rendered into the body before validation (`render_markdown_body`).
    pub markdown_source: Option<String>,
    /// A `/me` action.
    pub action: bool,
    pub embeds_suppressed: bool,
    pub reply_to_message_id: Option<i64>,
    /// Whether the replied-to author is notified; the column defaults to true.
    pub reply_notify_author: Option<bool>,
    pub forwarded_from_message_id: Option<i64>,
    pub forwarded_at: Option<Timestamp>,
    pub forward_note: Option<String>,
    pub forwarded_markdown: bool,
    /// Google Drive file ids (`drive_attachments.build(file_id:)`).
    pub drive_file_ids: Vec<String>,
    pub webhook: Option<crate::models::channel_webhook::WebhookMessage>,
}

/// Attributes assigned to a saved message (`message.update!(...)`); `None` leaves one alone.
#[derive(Debug, Clone, Default)]
pub struct MessageChanges {
    pub attachment_spoilers: Option<Vec<bool>>,
    pub remove_attachment_ids: Vec<i64>,
    pub add_attachment_blob_ids: Vec<i64>,
    pub mention_inviter_id: Option<i64>,
    /// Rendered into the body before validation, like a new message's.
    pub markdown_source: Option<String>,
    /// The human edit endpoint assigns nil when switching back to a legacy body.
    pub clear_markdown_source: bool,
    /// Rendered non-mention attachments retained during a legacy-to-Markdown edit.
    pub legacy_attachment_snapshot: Option<String>,
    pub client_message_id: Option<Option<String>>,
    pub reply_to_message_id: Option<Option<i64>>,
    pub reply_notify_author: Option<bool>,
    /// A legacy (Action Text) body.
    pub body: Option<String>,
    /// The body comes from a stored message, so `BODY_LIMIT` doesn't apply.
    pub copied_body: bool,
    pub forward_note: Option<Option<String>>,
    pub embeds_suppressed: Option<bool>,
    /// The whole Drive set (`apply_drive_file_ids!`): ids missing from it are destroyed, new
    /// ones built, the rest kept.
    pub drive_file_ids: Option<Vec<String>>,
    /// Diffs against the saved Drive set, in the writer transaction.
    pub remove_drive_file_ids: Vec<String>,
    pub add_drive_file_ids: Vec<String>,
    /// Whether the body is a forwarded Markdown snapshot. Left `None`, a save that writes a new
    /// body ends it, as that body never came from the Markdown renderer's snapshot; an
    /// announcement copy takes its source's.
    pub forwarded_markdown: Option<bool>,
}

/// The message list a page is cut from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeline {
    /// `room.root_messages`: the room's messages outside threads, which every room timeline
    /// pages through (`MessagesController`, `RoomsController`, `Rooms::RefreshesController`).
    Room(i64),
    /// `thread.messages` (`ChannelThread`).
    Thread(i64),
}

impl Timeline {
    /// The `WHERE` condition and its one bound value.
    fn condition(self) -> (&'static str, i64) {
        match self {
            Timeline::Room(room_id) => (
                r#""messages"."room_id" = ? AND "messages"."thread_id" IS NULL"#,
                room_id,
            ),
            Timeline::Thread(thread_id) => (r#""messages"."thread_id" = ?"#, thread_id),
        }
    }
}

/// `scope :ordered, -> { order(:created_at, :id) }`: the id breaks ties, so page windows agree
/// with the `(created_at, id)` cursors.
const ORDERED: &str = r#"ORDER BY "messages"."created_at" ASC, "messages"."id" ASC"#;
/// `ordered.last(n)` reverses `ordered` and takes the first n.
const ORDERED_REVERSE: &str = r#"ORDER BY "messages"."created_at" DESC, "messages"."id" DESC"#;
/// `Message::Pagination`'s `before(message)` and `after(message)`: tuple comparisons, so
/// messages sharing a timestamp at a page edge are neither skipped nor repeated.
const BEFORE: &str = "(messages.created_at, messages.id) < (?, ?)";
const AFTER: &str = "(messages.created_at, messages.id) > (?, ?)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    Attachment,
    Sound,
    Text,
}

impl ContentType {
    pub fn name(self) -> &'static str {
        match self {
            ContentType::Attachment => "attachment",
            ContentType::Sound => "sound",
            ContentType::Text => "text",
        }
    }
}

const SELECT_IN_ROOM: &str =
    r#"SELECT "messages".* FROM "messages" WHERE "messages"."room_id" = ?"#;

/// `user.reachable_messages`: through `user.rooms`, so alive rooms only (`app/models/user.rb`).
const SELECT_REACHABLE: &str = r#"SELECT "messages".* FROM "messages" INNER JOIN "rooms" ON "messages"."room_id" = "rooms"."id" INNER JOIN "memberships" ON "rooms"."id" = "memberships"."room_id""#;

impl Message {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: field(row, "id")?,
            room_id: field(row, "room_id")?,
            creator_id: field(row, "creator_id")?,
            sticker_id: field(row, "sticker_id")?,
            sticker_name: field(row, "sticker_name")?,
            client_message_id: field(row, "client_message_id")?,
            thread_id: field(row, "thread_id")?,
            system_note: field(row, "system_note")?,
            streaming: field(row, "streaming")?,
            streaming_updated_at: field(row, "streaming_updated_at")?,
            stream_broadcast_at: field(row, "stream_broadcast_at")?,
            markdown_source: field(row, "markdown_source")?,
            action: field(row, "action")?,
            edited_at: field(row, "edited_at")?,
            embeds_suppressed: field(row, "embeds_suppressed")?,
            reply_to_message_id: field(row, "reply_to_message_id")?,
            reply_target_deleted_at: field(row, "reply_target_deleted_at")?,
            reply_notify_author: field(row, "reply_notify_author")?,
            forwarded_from_message_id: field(row, "forwarded_from_message_id")?,
            forwarded_at: field(row, "forwarded_at")?,
            forward_note: field(row, "forward_note")?,
            forwarded_markdown: field(row, "forwarded_markdown")?,
            created_at: field(row, "created_at")?,
            updated_at: field(row, "updated_at")?,
        })
    }

    pub fn find(conn: &Connection, id: i64) -> Result<Self> {
        Self::find_by_id(conn, id)?.or_not_found("Message")
    }

    pub fn find_by_id(conn: &Connection, id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            r#"SELECT * FROM "messages" WHERE "messages"."id" = ? LIMIT 1"#,
            [id],
            Self::from_row,
        )
    }
    /// Batched association preload, preserving the same rows as `find_by_id`.
    pub fn for_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        query_all(
            conn,
            r#"SELECT * FROM "messages" WHERE id IN (SELECT value FROM json_each(?))"#,
            [serde_json::json!(ids).to_string()],
            Self::from_row,
        )
    }

    /// `Message.last`
    pub fn last(conn: &Connection) -> Result<Option<Self>> {
        query_one(
            conn,
            r#"SELECT * FROM "messages" ORDER BY "messages"."id" DESC LIMIT 1"#,
            [],
            Self::from_row,
        )
    }

    pub fn count(conn: &Connection) -> Result<i64> {
        sql::count(conn, r#"SELECT COUNT(*) FROM "messages""#, [])
    }

    /// `user.messages`
    pub fn by_creator(conn: &Connection, creator_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT "messages".* FROM "messages" WHERE "messages"."creator_id" = ?"#,
            [creator_id],
            Self::from_row,
        )
    }

    /// `ordered`
    pub fn ordered(conn: &Connection) -> Result<Vec<Self>> {
        query_all(
            conn,
            &format!(r#"SELECT "messages".* FROM "messages" {ORDERED}"#),
            [],
            Self::from_row,
        )
    }

    /// `room.messages`
    pub fn for_room(conn: &Connection, room_id: i64) -> Result<Vec<Self>> {
        query_all(conn, SELECT_IN_ROOM, [room_id], Self::from_row)
    }

    /// `room.messages.find(id)`
    pub fn find_in_room(conn: &Connection, room_id: i64, id: i64) -> Result<Self> {
        let sql = format!(r#"{SELECT_IN_ROOM} AND "messages"."id" = ? LIMIT 1"#);
        query_one(conn, &sql, [room_id, id], Self::from_row)?.or_not_found("Message")
    }

    /// `room.root_messages.count` (bot API pagination excludes replies).
    pub fn count_roots_in_room(conn: &Connection, room_id: i64) -> Result<i64> {
        sql::count(
            conn,
            r#"SELECT COUNT(*) FROM "messages" WHERE "room_id" = ? AND "thread_id" IS NULL"#,
            [room_id],
        )
    }

    /// `room.messages.count`
    pub fn count_in_room(conn: &Connection, room_id: i64) -> Result<i64> {
        sql::count(
            conn,
            r#"SELECT COUNT(*) FROM "messages" WHERE "messages"."room_id" = ?"#,
            [room_id],
        )
    }

    /// `Current.user.reachable_messages.find(id)`
    pub fn find_reachable(conn: &Connection, user_id: i64, id: i64) -> Result<Self> {
        let sql = format!(
            r#"{SELECT_REACHABLE} WHERE "rooms"."deleted_at" IS NULL AND "memberships"."user_id" = ? AND "messages"."id" = ? LIMIT 1"#
        );
        let message =
            query_one(conn, &sql, [user_id, id], Self::from_row)?.or_not_found("Message")?;
        if let Some(thread_id) = message.thread_id
            && !ChannelThread::find(conn, thread_id)?.readable_by(conn, user_id)?
        {
            return Err(crate::Error::RecordNotFound("Message"));
        }
        Ok(message)
    }

    // Message::Pagination (`app/models/message/pagination.rb`)

    /// `root_messages.find(id)` / `thread.messages.find(id)`
    pub fn find_in(conn: &Connection, timeline: Timeline, id: i64) -> Result<Self> {
        let (condition, value) = timeline.condition();
        let sql = format!(
            r#"SELECT "messages".* FROM "messages" WHERE {condition} AND "messages"."id" = ? LIMIT 1"#
        );
        query_one(conn, &sql, [value, id], Self::from_row)?.or_not_found("Message")
    }

    /// The page of `timeline` matching `filter` (bound to `values`), `ordered` and cut to
    /// `PAGE_SIZE`: the first page, or the last (still oldest first).
    fn page(
        conn: &Connection,
        timeline: Timeline,
        filter: &str,
        values: Vec<rusqlite::types::Value>,
        last: bool,
    ) -> Result<Vec<Self>> {
        let (condition, value) = timeline.condition();
        let order = if last { ORDERED_REVERSE } else { ORDERED };
        let sql = format!(
            r#"SELECT "messages".* FROM "messages" WHERE {condition}{filter} {order} LIMIT {PAGE_SIZE}"#
        );
        let values = std::iter::once(rusqlite::types::Value::from(value)).chain(values);
        let rows = query_all(
            conn,
            &sql,
            rusqlite::params_from_iter(values),
            Self::from_row,
        )?;
        Ok(if last { reversed(rows) } else { rows })
    }

    fn cursor(message: &Message) -> Vec<rusqlite::types::Value> {
        vec![message.created_at.to_db().into(), message.id.into()]
    }

    /// `last_page`: `ordered.last(40)`, the newest 40, oldest first.
    pub fn last_page(conn: &Connection, timeline: Timeline) -> Result<Vec<Self>> {
        Self::page(conn, timeline, "", Vec::new(), true)
    }

    /// `first_page`: `ordered.first(40)`
    pub fn first_page(conn: &Connection, timeline: Timeline) -> Result<Vec<Self>> {
        Self::page(conn, timeline, "", Vec::new(), false)
    }

    /// `page_before(message)`: `before(message).last_page`
    pub fn page_before(
        conn: &Connection,
        timeline: Timeline,
        message: &Message,
    ) -> Result<Vec<Self>> {
        Self::page(
            conn,
            timeline,
            &format!(" AND ({BEFORE})"),
            Self::cursor(message),
            true,
        )
    }

    /// `page_after(message)`: `after(message).first_page`
    pub fn page_after(
        conn: &Connection,
        timeline: Timeline,
        message: &Message,
    ) -> Result<Vec<Self>> {
        Self::page(
            conn,
            timeline,
            &format!(" AND ({AFTER})"),
            Self::cursor(message),
            false,
        )
    }

    /// [`Message::page_before`] for a cursor whose message is gone (deleted since it was handed
    /// out): the page before its id. Messages created here get increasing ids, so this is the
    /// page the cursor gave; elsewhere (imports) it's the nearest page by id.
    pub fn page_before_id(conn: &Connection, timeline: Timeline, id: i64) -> Result<Vec<Self>> {
        Self::page(
            conn,
            timeline,
            r#" AND ("messages"."id" < ?)"#,
            vec![id.into()],
            true,
        )
    }

    /// [`Message::page_after`] for a cursor whose message is gone: the page after its id.
    pub fn page_after_id(conn: &Connection, timeline: Timeline, id: i64) -> Result<Vec<Self>> {
        Self::page(
            conn,
            timeline,
            r#" AND ("messages"."id" > ?)"#,
            vec![id.into()],
            false,
        )
    }

    /// `page_around(message)`: up to 40 before, the message, up to 40 after.
    pub fn page_around(
        conn: &Connection,
        timeline: Timeline,
        message: &Message,
    ) -> Result<Vec<Self>> {
        let mut page = Self::page_before(conn, timeline, message)?;
        page.push(message.clone());
        page.extend(Self::page_after(conn, timeline, message)?);
        Ok(page)
    }

    /// `page_created_since(time)`: `where("created_at > ?", time).first_page`
    pub fn page_created_since(
        conn: &Connection,
        timeline: Timeline,
        time: Timestamp,
    ) -> Result<Vec<Self>> {
        Self::page(
            conn,
            timeline,
            " AND (created_at > ?)",
            vec![time.to_db().into()],
            false,
        )
    }

    /// `without(excluding).page_updated_since(time)`: `where("updated_at > ?", time).last_page`
    pub fn page_updated_since(
        conn: &Connection,
        timeline: Timeline,
        time: Timestamp,
        excluding: &[i64],
    ) -> Result<Vec<Self>> {
        let mut filter = String::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        if !excluding.is_empty() {
            filter = format!(
                r#" AND "messages"."id" NOT IN ({})"#,
                placeholders(excluding.len())
            );
            values.extend(excluding.iter().map(|id| rusqlite::types::Value::from(*id)));
        }
        filter.push_str(" AND (updated_at > ?)");
        values.push(time.to_db().into());
        Self::page(conn, timeline, &filter, values, true)
    }

    /// `before(message).exists?`
    pub fn exists_before(conn: &Connection, timeline: Timeline, message: &Message) -> Result<bool> {
        Self::exists_in(conn, timeline, BEFORE, message)
    }

    /// `after(message).exists?`
    pub fn exists_after(conn: &Connection, timeline: Timeline, message: &Message) -> Result<bool> {
        Self::exists_in(conn, timeline, AFTER, message)
    }

    fn exists_in(
        conn: &Connection,
        timeline: Timeline,
        comparison: &str,
        message: &Message,
    ) -> Result<bool> {
        let (condition, value) = timeline.condition();
        let sql = format!(
            r#"SELECT 1 AS one FROM "messages" WHERE {condition} AND ({comparison}) LIMIT 1"#
        );
        sql::exists(conn, &sql, params![value, message.created_at, message.id])
    }

    /// `paged?`: more than a page (`count > PAGE_SIZE`). Asks whether a row exists past the
    /// first page rather than counting the whole timeline, which grows without bound.
    pub fn paged(conn: &Connection, timeline: Timeline) -> Result<bool> {
        let (condition, value) = timeline.condition();
        let sql =
            format!(r#"SELECT 1 FROM "messages" WHERE {condition} LIMIT 1 OFFSET {PAGE_SIZE}"#);
        sql::exists(conn, &sql, [value])
    }

    // Message::Searchable

    /// Our `SearchQuery` grammar applied to a live room, returned oldest first.
    pub fn search_in_room(conn: &Connection, room_id: i64, query: &str) -> Result<Vec<Self>> {
        super::search_query::SearchQuery::parse(query).messages_in_room(conn, room_id)
    }

    /// The first bounded reachable search window. Subsequent windows use
    /// `SearchQuery::messages_for_user` with an accessible message cursor.
    pub fn search_reachable(conn: &Connection, user_id: i64, query: &str) -> Result<Vec<Self>> {
        Ok(super::search_query::SearchQuery::parse(query)
            .messages_for_user(conn, user_id, jiff::tz::TimeZone::UTC, None)?
            .messages)
    }

    // Creating, updating, destroying

    /// `room.messages.create!` (or `create_with_attachment!` given a blob). Before validation a
    /// Markdown source is rendered into the body (`render_markdown_body`); then the validations,
    /// and inside the transaction: the message, its body (which touches the message), its
    /// attachment and Drive attachments, the room touch, and a thread reply's counter refresh
    /// (`after_create :refresh_thread_messages_count`).
    ///
    /// Rails' index, unread, reference and stale-thread bookkeeping runs here in the same
    /// SQLite transaction as the write, so failure rolls it all back. Broadcasts and job wakes
    /// run after commit in Rails' order: unread, push, then the final thread indicator.
    /// Not ported here, for their owners: agent deliveries
    /// (WS11), activity items (WS12), and the Slack importer's `importing` flag (WS16).
    /// App-owned reference domains register in Env; their failures roll back this write.
    pub fn create(tx: &mut Tx<'_>, attributes: NewMessage) -> Result<Self> {
        Self::create_with_options(tx, attributes, None, false)
    }

    /// Slack's `importing: true` plus `ActiveRecord::Base.no_touching`: keep validation,
    /// rendering, mention resolution, search and DB references; suppress delivery and touches.
    pub fn create_imported(
        tx: &mut Tx<'_>,
        attributes: NewMessage,
        created_at: Timestamp,
        edited_at: Option<Timestamp>,
    ) -> Result<Self> {
        Self::create_with_options(tx, attributes, Some((created_at, edited_at)), false)
    }

    /// A quiet root note with already-loaded Rails belongs_to associations. Only their
    /// existence reads are skipped; rendering, validation, touches and callbacks stay shared.
    pub(crate) fn create_quiet_note(
        tx: &mut Tx<'_>,
        room: &Room,
        creator: &User,
        body: String,
    ) -> Result<Self> {
        Self::create_with_options(
            tx,
            NewMessage {
                room_id: room.id,
                creator_id: creator.id,
                system_note: true,
                body: Some(body),
                ..Default::default()
            },
            None,
            true,
        )
    }

    fn create_with_options(
        tx: &mut Tx<'_>,
        mut attributes: NewMessage,
        imported_time: Option<(Timestamp, Option<Timestamp>)>,
        loaded_associations: bool,
    ) -> Result<Self> {
        let importing = imported_time.is_some();
        // Imports keep history and system notes aren't posts; every authored post is checked.
        if !importing
            && !attributes.system_note
            && !attributes.relayed
            && let Some(room) = Room::find_by_id(tx.conn(), attributes.room_id)?
        {
            room.check_poster(tx.conn(), attributes.creator_id)?;
        }
        if attributes.outside_text
            || matches!(
                attributes.webhook,
                Some(crate::models::channel_webhook::WebhookMessage::Post { .. })
            )
        {
            attributes.suppress_group_mentions = true;
            attributes.markdown_source = attributes
                .markdown_source
                .as_deref()
                .map(campfire_richtext::markdown::literal_person_mentions);
        }
        let authored = !importing
            && !attributes.suppress_group_mentions
            && !attributes.system_note
            && attributes.webhook.is_none()
            && attributes.forwarded_from_message_id.is_none()
            && attributes.forwarded_at.is_none();
        let author = if authored {
            super::message_group_mentions::author(tx.conn(), attributes.creator_id)?
        } else {
            super::message_group_mentions::Author::Other
        };
        let groups_enabled = author != super::message_group_mentions::Author::Other;
        let joining_author_id = (author == super::message_group_mentions::Author::Person
            && !attributes.streaming)
            .then_some(attributes.creator_id);
        let mut prepared = Self::rendered_body(tx, &attributes, joining_author_id)?;
        if let Some(body) = &mut prepared {
            let kept = match attributes.markdown_source {
                Some(_) => author.kinds(),
                None => &[],
            };
            body.html =
                campfire_richtext::markdown::literal_group_mentions_except(&body.html, kept);
        }
        let body = prepared.as_ref().map(|body| body.html.as_str());
        Self::validate_with_associations(tx.conn(), &attributes, true, loaded_associations)?
            .into_result()?;
        for blob_id in attributes
            .attachment_blob_id
            .iter()
            .chain(&attributes.attachment_blob_ids)
        {
            if !Blob::reusable_by(tx.conn(), *blob_id, attributes.creator_id, "Message")? {
                let mut errors = Errors::default();
                errors.add("attachment", "is inaccessible");
                return Err(crate::Error::RecordInvalid(errors));
            }
        }
        let now = tx.now();
        let client_message_id = attributes
            .client_message_id
            .clone()
            .unwrap_or_else(|| tx.env().message_uuid());
        // `before_save :touch_streaming_activity, if: :streaming?`
        let streaming_updated_at = attributes.streaming.then_some(now);
        let id: i64 = tx.conn().query_row_cached(
            r#"INSERT INTO "messages" ("group_mentions_enabled", "action", "client_message_id", "created_at", "creator_id", "embeds_suppressed", "forward_note", "forwarded_at", "forwarded_from_message_id", "forwarded_markdown", "markdown_source", "reply_notify_author", "reply_to_message_id", "room_id", "streaming", "streaming_updated_at", "system_note", "thread_id", "updated_at", "sticker_id", "sticker_name") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING "id""#,
            params![
                groups_enabled,
                attributes.action,
                client_message_id,
                imported_time.map_or(now, |(created, _)| created),
                attributes.creator_id,
                attributes.embeds_suppressed,
                attributes.forward_note,
                attributes.forwarded_at,
                attributes.forwarded_from_message_id,
                attributes.forwarded_markdown,
                attributes.markdown_source,
                attributes.reply_notify_author.unwrap_or(true),
                attributes.reply_to_message_id,
                attributes.room_id,
                attributes.streaming,
                streaming_updated_at,
                attributes.system_note,
                attributes.thread_id,
                now,
                attributes.sticker_id,
                match attributes.sticker_id {
                    Some(id) => Some(crate::models::sticker::Sticker::find(tx.conn(), id)?.name),
                    None => attributes.sticker_name.clone(),
                }
            ],
            |r| r.get(0),
        )?;
        let mut message = Self::find(tx.conn(), id)?;
        if let Some(input) = &attributes.webhook {
            crate::models::channel_webhook::ChannelWebhook::record_message(tx, &message, input)?;
        }
        if let Some((_, edited_at)) = imported_time {
            tx.conn().execute_cached(
                "UPDATE messages SET edited_at = ? WHERE id = ?",
                params![edited_at, id],
            )?;
            message.edited_at = edited_at;
        }
        let mut indicator_threads = Vec::new();
        if let Some(thread_id) = message
            .thread_id
            .filter(|_| message.thread_reply() && !importing)
        {
            ChannelThread::refresh_messages_count(tx, thread_id)?;
            indicator_threads.push(thread_id);
        }

        let mut touched = false;
        if let Some(body) = body {
            RichTextRecord::create(tx, RECORD_TYPE, id, "body", body)?;
            touched = true;
        }
        if let Some(blob_id) = attributes.attachment_blob_id {
            Attachment::create_with_spoiler(
                tx,
                RECORD_TYPE,
                id,
                "attachment",
                blob_id,
                attributes
                    .attachment_spoilers
                    .first()
                    .copied()
                    .unwrap_or(false),
            )?;
            touched = true;
        }
        for (index, &blob_id) in attributes.attachment_blob_ids.iter().enumerate() {
            let offset = usize::from(attributes.attachment_blob_id.is_some());
            Attachment::create_with_spoiler(
                tx,
                RECORD_TYPE,
                id,
                "attachments",
                blob_id,
                attributes
                    .attachment_spoilers
                    .get(index + offset)
                    .copied()
                    .unwrap_or(false),
            )?;
            touched = true;
        }
        for file_id in &attributes.drive_file_ids {
            tx.conn().execute_cached(
                r#"INSERT INTO "drive_attachments" ("created_at", "file_id", "message_id") VALUES (?, ?, ?)"#,
                params![tx.now(), file_id, id],
            )?;
            touched = true;
        }
        if touched {
            message.updated_at = Self::touch_row(tx, id)?;
        }
        if !importing {
            Room::touch(tx, message.room_id)?;
        }

        if !message.streaming {
            // Join before @myagents snapshots the participants in this same message.
            if let (Some(author_id), Some(body)) = (joining_author_id, body) {
                let named = tx
                    .rich_text()
                    .try_mentioned_user_ids(tx.conn(), body)
                    .map_err(crate::Error::Other)?;
                super::direct_room_agent::add_mentioned(tx, message.room_id, author_id, &named)?;
            }
            super::message_group_mentions::reconcile(tx, &message, None)?;
            if !importing {
                message.invite_mentionees(tx, message.creator_id)?;
            }
            // Bookkeeping commits with the message (lead decision, round 2). Receive only
            // queues its broadcasts here; push persistence stays in this same transaction.
            message.create_in_index(tx, prepared.as_ref())?;
            if !importing {
                let received_at = message.receive_in_conversation(tx)?;
                if !message.system_note {
                    crate::ActivityItem::record_message_at(
                        tx,
                        &message,
                        received_at.unwrap_or_else(|| tx.now()),
                    )?;
                    tx.model_callback(crate::callbacks::Phase::MessageActivity, message.id)?;
                }
            }
            if importing {
                crate::models::message_reference::sync(tx, &message)?;
                message.sync_external_references(tx, false)?;
            } else if loaded_associations {
                // A new quiet note still owns the exact body just persisted above.
                message.sync_all_references_with_body(tx, Some(body.unwrap_or("")))?;
            } else {
                message.sync_all_references(tx)?;
            }
            if !importing {
                message.push_later_in_conversation(tx);
            }
        }
        if message.thread_id.is_some() && !importing {
            // `close_stale_sibling_threads`: with no scheduled sweep, thread writes persist the
            // room's archive state.
            ChannelThread::close_stale_in(tx, Some(message.room_id))?;
        }
        if !importing {
            if message.thread_reply() {
                super::summary::thread_message_changed(tx, &message)?;
            }
            crate::models::agent_delivery::enqueue_for_message(tx, &message)?;
            // Read the final counter after commit. Rails sends unread, push, then indicator.
            tx.after_commit(move |tx| {
                ChannelThread::broadcast_thread_indicators(tx, &indicator_threads)
            });
        }
        Ok(message)
    }

    /// Network-card owners plug into the real create/edit callbacks through the app sink.
    /// WS11 calls this only after deciding a finalized stream may fan out; a quiet finalize
    /// must not warm previews. Import callers pass false to retain DB references without fetches.
    pub fn sync_external_references(&self, tx: &mut Tx<'_>, enqueue: bool) -> Result<()> {
        use crate::callbacks::Phase;
        for sync in tx.env().message_reference_syncs.clone() {
            sync(tx, self, enqueue)?;
        }
        let sink = tx.env().sink.clone();
        for phase in [
            Phase::MessageFizzyReferences,
            Phase::MessageTwitterReferences,
            Phase::MessageEventReferences,
            Phase::MessageLinkReferences,
        ] {
            if phase == Phase::MessageEventReferences {
                crate::models::calendar_event::references::sync(tx, self)?;
            }
            sink.sync_message_reference_phase(tx, self, phase, enqueue)?;
        }
        Ok(())
    }

    /// RoomMailbox's Markdown entry point; all validation, rendering and callbacks use `create`.
    pub fn create_markdown(
        tx: &mut Tx<'_>,
        mut attributes: NewMessage,
        source: &str,
    ) -> Result<Self> {
        attributes.markdown_source = Some(source.to_owned());
        Self::create(tx, attributes)
    }

    /// `render_markdown_body`: the body a Markdown source renders to, when it's within the
    /// limit (a longer one fails validation instead); otherwise the body given, likewise.
    fn rendered_body(
        tx: &Tx<'_>,
        attributes: &NewMessage,
        joining_author_id: Option<i64>,
    ) -> Result<Option<PreparedBody>> {
        match &attributes.markdown_source {
            Some(source) if source.chars().count() <= SOURCE_LIMIT => {
                let rendered = tx
                    .rich_text()
                    .render_markdown(tx.conn(), source, attributes.room_id, joining_author_id)
                    .map_err(crate::error::Error::Other)?;
                // Assigning Markdown to Rails' Action Text body canonicalizes before save.
                Ok(Some(Self::prepare_body(tx, &rendered, true)?))
            }
            Some(_) => Ok(None),
            None if Self::given_body_too_long(attributes) => Ok(None),
            None => attributes
                .body
                .as_deref()
                .map(|body| Self::prepare_body(tx, body, false))
                .transpose(),
        }
    }

    /// Whether the body is the writer's own, not rendered from Markdown or copied, and too long.
    fn given_body_too_long(attributes: &NewMessage) -> bool {
        attributes.markdown_source.is_none()
            && !attributes.copied_body
            && attributes
                .body
                .as_deref()
                .is_some_and(|body| longer_than(body, BODY_LIMIT))
    }

    /// Refuses a new message's body over `BODY_LIMIT`. Callers that parse a body before the model
    /// does check it first.
    pub fn check_body_length(body: &str) -> Result<()> {
        if longer_than(body, BODY_LIMIT) {
            return Err(body_too_long());
        }
        Ok(())
    }

    /// Refuses an edited body over `BODY_LIMIT`, unless the message already holds one as long.
    pub fn check_edited_body_length(&self, conn: &Connection, body: &str) -> Result<()> {
        if longer_than(body, BODY_LIMIT)
            && longer_than(
                body,
                self.body_html(conn)?.unwrap_or_default().chars().count(),
            )
        {
            return Err(body_too_long());
        }
        Ok(())
    }

    fn prepare_body(tx: &Tx<'_>, body: &str, markdown: bool) -> Result<PreparedBody> {
        let text = tx.rich_text();
        let body = text
            .try_canonicalize_html(tx.conn(), body)
            .map_err(crate::Error::Other)?;
        // Resolve before committing: index/receive callbacks must not hide renderer failures
        // after the originating row has already committed.
        let names = |id| {
            User::find_by_id(tx.conn(), id)
                .ok()
                .flatten()
                .map(|u| u.display_name().to_owned())
        };
        let plain = if markdown {
            text.try_markdown_plain_text(tx.conn(), &body, &names)
        } else {
            text.try_to_plain_text(tx.conn(), &body, &names)
        }
        .map_err(crate::Error::Other)?;
        text.try_mentioned_user_ids(tx.conn(), &body)
            .map_err(crate::Error::Other)?;
        Ok(PreparedBody { html: body, plain })
    }

    /// The validations of `app/models/message.rb` for a new message.
    pub fn validate(conn: &Connection, attributes: &NewMessage) -> Result<Errors> {
        Self::validate_attributes(conn, attributes, true)
    }

    /// The validations, for a new record or (`new_record` false) a saved one being updated to
    /// `attributes`.
    fn validate_attributes(
        conn: &Connection,
        attributes: &NewMessage,
        new_record: bool,
    ) -> Result<Errors> {
        Self::validate_with_associations(conn, attributes, new_record, false)
    }

    fn validate_attachment_count(count: usize, errors: &mut Errors) {
        if count > ATTACHMENTS_PER_MESSAGE {
            errors.add(
                "attachments",
                format!("are limited to {ATTACHMENTS_PER_MESSAGE} per message"),
            );
        }
    }

    fn requires_content(attributes: &NewMessage) -> bool {
        !attributes.streaming
            && attributes.attachment_blob_id.is_none()
            && attributes.attachment_blob_ids.is_empty()
            && attributes.drive_file_ids.is_empty()
            && attributes.sticker_id.is_none()
            && attributes.sticker_name.is_none()
            && attributes
                .webhook
                .as_ref()
                .is_none_or(|input| input.embeds().as_array().is_none_or(Vec::is_empty))
    }

    fn validate_with_associations(
        conn: &Connection,
        attributes: &NewMessage,
        new_record: bool,
        loaded_associations: bool,
    ) -> Result<Errors> {
        let mut errors = Errors::default();
        let file_count = attributes.attachment_blob_ids.len()
            + usize::from(attributes.attachment_blob_id.is_some());
        Self::validate_attachment_count(file_count, &mut errors);
        if !attributes.attachment_spoilers.is_empty()
            && attributes.attachment_spoilers.len() != file_count
        {
            errors.add("attachment_spoilers", "must have one flag per file");
        }
        // `belongs_to :room` and `:creator` (required)
        if !loaded_associations && Room::find_by_id(conn, attributes.room_id)?.is_none() {
            errors.add("room", "must exist");
        }
        if !loaded_associations && User::find_by_id(conn, attributes.creator_id)?.is_none() {
            errors.add("creator", "must exist");
        }
        if let Some(id) = attributes.sticker_id
            && !conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM stickers WHERE id=?)",
                [id],
                |row| row.get::<_, bool>(0),
            )?
        {
            errors.add("sticker_id", "must exist");
        }
        // `DriveAttachment`'s own validations, through the autosaved association (declared, so
        // run, before the message's). Duplicates within one message are left to the unique index,
        // as Rails' uniqueness check only sees saved rows.
        for file_id in &attributes.drive_file_ids {
            if file_id.trim().is_empty() {
                errors.add("drive_attachments.file_id", "can't be blank");
            }
            if !valid_drive_file_id(file_id) {
                errors.add("drive_attachments.file_id", "is invalid");
            }
        }
        // `validates :markdown_source, length: { maximum: SOURCE_LIMIT }`
        if let Some(source) = &attributes.markdown_source
            && source.chars().count() > SOURCE_LIMIT
        {
            errors.add(
                "markdown_source",
                format!("is too long (maximum is {SOURCE_LIMIT} characters)"),
            );
        }
        if new_record && Self::given_body_too_long(attributes) {
            errors.add("body", too_long(BODY_LIMIT));
        }
        if new_record
            && attributes
                .client_message_id
                .as_deref()
                .is_some_and(|id| longer_than(id, CLIENT_MESSAGE_ID_LIMIT))
        {
            errors.add("client_message_id", too_long(CLIENT_MESSAGE_ID_LIMIT));
        }
        // `markdown_source_or_attachment`, if `requires_body?` (Markdown, not streaming)
        if let Some(source) = &attributes.markdown_source
            && source.trim().is_empty()
            && Self::requires_content(attributes)
        {
            errors.add("markdown_source", "can't be blank");
        }
        // `drive_attachments_within_limit`
        if attributes.drive_file_ids.len() > DRIVE_ATTACHMENTS_PER_MESSAGE {
            errors.add(
                "drive_attachments",
                format!("are limited to {DRIVE_ATTACHMENTS_PER_MESSAGE} per message"),
            );
        }
        // `validate_conversation_links`
        let thread = match attributes.thread_id {
            Some(thread_id) => ChannelThread::find_by_id(conn, thread_id)?,
            None => None,
        };
        if let Some(thread) = &thread
            && thread.room_id != attributes.room_id
        {
            errors.add("thread", "must belong to the message room");
        }
        if let Some(source) = attributes
            .reply_to_message_id
            .map(|id| Self::find_by_id(conn, id))
            .transpose()?
            .flatten()
        {
            let same_stream = match attributes.thread_id {
                None => source.thread_id.is_none(),
                Some(thread_id) => {
                    source.thread_id == Some(thread_id)
                        || thread.as_ref().is_some_and(|thread| {
                            thread.parent_message_id == Some(source.id)
                                && source.thread_id.is_none()
                        })
                }
            };
            if source.room_id != attributes.room_id || !same_stream {
                errors.add("reply_to_message", "must be in the same conversation");
            }
        }
        // `validate_forward_metadata` (new records only: deleting the source nullifies the link
        // and leaves `forwarded_at`)
        match (
            attributes.forwarded_from_message_id,
            attributes.forwarded_at,
        ) {
            (Some(_), None) if new_record => {
                errors.add("forwarded_at", "must be present for a forwarded message")
            }
            (None, Some(_)) if new_record => errors.add(
                "forwarded_from_message",
                "must be present for a forwarded message",
            ),
            _ => {}
        }
        // `validates :forward_note, length: { maximum: SOURCE_LIMIT }`
        if let Some(note) = &attributes.forward_note
            && note.chars().count() > SOURCE_LIMIT
        {
            errors.add(
                "forward_note",
                format!("is too long (maximum is {SOURCE_LIMIT} characters)"),
            );
        }
        Ok(errors)
    }

    /// `thread_reply?`: what `ChannelThread#messages_count` counts.
    pub fn thread_reply(&self) -> bool {
        self.thread_id.is_some() && !self.system_note && !self.streaming
    }

    /// Rails validates the saved false -> true transition on every update.
    /// Compare the persisted row, so a stale or manually edited model cannot
    /// bypass the stream's irreversible finalization claim.
    fn validate_streaming_state(&self, conn: &Connection) -> Result<()> {
        if self.streaming && !Self::find(conn, self.id)?.streaming {
            let mut errors = Errors::default();
            errors.add("streaming", "cannot resume once finalized");
            return errors.into_result();
        }
        Ok(())
    }

    /// `before_save :touch_streaming_activity, if: :streaming?`: every save while streaming
    /// restarts the finalize sweep's inactivity clock. That's a saved change, so it touches the
    /// room too (`belongs_to :room, touch: true`), even when nothing else changed. (`touch` isn't
    /// a save, so boosts don't restart the clock.) `save_touches_test` holds each save path to
    /// Rails' answer.
    fn touch_streaming_activity(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.validate_streaming_state(tx.conn())?;
        if !self.streaming {
            return Ok(());
        }
        let now = tx.now();
        tx.conn().execute_cached(
            r#"UPDATE "messages" SET "streaming_updated_at" = ?, "updated_at" = ? WHERE "messages"."id" = ?"#,
            params![now, now, self.id],
        )?;
        self.streaming_updated_at = Some(now);
        self.updated_at = now;
        Room::touch(tx, self.room_id)
    }

    /// `message.update!(body:)`: the body changes, which touches the message and its room;
    /// the search index follows after commit. A streaming message is saved even when the body
    /// is unchanged, which restarts its activity clock and touches the room.
    pub fn update_body(&mut self, tx: &mut Tx<'_>, body: &str) -> Result<()> {
        let body = Self::prepare_body(tx, body, self.markdown())?.html;
        let body = body.as_str();
        self.touch_streaming_activity(tx)?;
        let (record, publication) = self.body_with_publication(tx.conn())?;
        match record {
            Some(record) if record.body.as_deref() == Some(body) => return Ok(()),
            Some(mut record) => record.update_body(tx, body)?,
            None => {
                RichTextRecord::create(tx, RECORD_TYPE, self.id, "body", body)?;
            }
        }
        // The new body replaces a forwarded Markdown snapshot (`save_changes`).
        if self.forwarded_markdown {
            tx.conn().execute_cached(
                r#"UPDATE "messages" SET "forwarded_markdown" = ? WHERE "messages"."id" = ?"#,
                params![false, self.id],
            )?;
            self.forwarded_markdown = false;
        }
        self.touch(tx)?;
        if !self.streaming {
            self.sync_external_references(tx, true)?;
            super::summary::thread_message_changed(tx, self)?;
        }
        crate::models::announcement::enqueue_update(tx, publication)?;
        Ok(())
    }

    /// The edit endpoints' save (`MessagesController#update`,
    /// `ChannelThreadMessagesController#update`): assign `changes`, stamp `edited_at` only when
    /// the text itself changes (`body_content_will_change?`), then save. Reactions, tombstones,
    /// card fetches, attachment-only and identical saves never mark a message "(edited)". The
    /// controllers' presentation and card broadcasts are WS8b's.
    pub fn edit(&mut self, tx: &mut Tx<'_>, changes: MessageChanges) -> Result<()> {
        self.save_changes(tx, changes, true)
    }

    /// `update!(...)`: a save that never stamps `edited_at`.
    pub fn update(&mut self, tx: &mut Tx<'_>, changes: MessageChanges) -> Result<()> {
        self.save_changes(tx, changes, false)
    }

    /// `MessageEmbedSuppressionsController#create`: `update!(embeds_suppressed: true) unless
    /// embeds_suppressed?`.
    pub fn suppress_embeds(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        if self.embeds_suppressed {
            return Ok(());
        }
        self.update(
            tx,
            MessageChanges {
                embeds_suppressed: Some(true),
                ..Default::default()
            },
        )
    }

    /// `body_content_will_change?`: a new Markdown source, or a body whose HTML changes when
    /// either side has any text (a blank body assigned to an attachment-only message isn't a
    /// text change).
    pub fn body_content_will_change(
        &self,
        conn: &Connection,
        rich_text: &dyn RichText,
        changes: &MessageChanges,
    ) -> Result<bool> {
        let has_text = |html| Self::body_has_plain_text(conn, rich_text, html);
        if self.markdown_source_will_change(changes) {
            if self.markdown_source.is_none()
                && changes
                    .markdown_source
                    .as_ref()
                    .is_some_and(|source| source.trim().is_empty())
            {
                return has_text(&self.body_html(conn)?.unwrap_or_default());
            }
            return Ok(true);
        }
        let Some(body) = &changes.body else {
            return Ok(false);
        };
        let previous = self.body_html(conn)?.unwrap_or_default();
        if *body == previous {
            return Ok(false);
        }
        Ok(has_text(body)? || has_text(&previous)?)
    }

    fn body_has_plain_text(
        conn: &Connection,
        rich_text: &dyn RichText,
        html: &str,
    ) -> Result<bool> {
        let names = |id| {
            User::find_by_id(conn, id)
                .ok()
                .flatten()
                .map(|u| u.display_name().to_owned())
        };
        rich_text
            .try_to_plain_text(conn, html, &names)
            .map(|text| !text.trim().is_empty())
            .map_err(crate::Error::Other)
    }

    fn markdown_source_will_change(&self, changes: &MessageChanges) -> bool {
        (changes.clear_markdown_source && self.markdown_source.is_some())
            || changes
                .markdown_source
                .as_ref()
                .is_some_and(|source| self.markdown_source.as_ref() != Some(source))
    }

    /// `save!` of assigned changes. A changed Markdown source re-renders the body
    /// (`render_markdown_body`); the validations run as for an update; the message and its room
    /// are touched when anything changed (or always while streaming); the search index follows
    /// in this transaction (Rails' `after_update_commit :update_in_index` is moved here so a
    /// failed renderer cannot leave a partially processed write).
    fn save_changes(
        &mut self,
        tx: &mut Tx<'_>,
        changes: MessageChanges,
        stamp_edited: bool,
    ) -> Result<()> {
        self.validate_streaming_state(tx.conn())?;
        let conn = tx.conn();
        if let Some(body) = changes.body.as_deref().filter(|_| !changes.copied_body) {
            self.check_edited_body_length(conn, body)?;
        }
        let content_changes =
            stamp_edited && self.body_content_will_change(conn, tx.rich_text(), &changes)?;
        let previous_group_source = self.markdown_source.clone();
        let markdown_source = if changes.clear_markdown_source {
            None
        } else if self.markdown_source_will_change(&changes) {
            changes.markdown_source.clone()
        } else {
            self.markdown_source.clone()
        };
        let body = match &changes.markdown_source {
            Some(source) if self.markdown_source_will_change(&changes) => {
                if source.chars().count() <= SOURCE_LIMIT {
                    let rendered = tx
                        .rich_text()
                        .render_markdown(conn, source, self.room_id, None)
                        .map_err(crate::error::Error::Other)?;
                    Some(
                        [Some(rendered), changes.legacy_attachment_snapshot.clone()]
                            .into_iter()
                            .flatten()
                            .filter(|body| !body.chars().all(char::is_whitespace))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    )
                } else {
                    None
                }
            }
            _ => changes.body.clone(),
        };
        let groups_enabled = super::message_group_mentions::enabled(conn, self.id)?;
        let kept = if !groups_enabled || markdown_source.is_none() {
            &[][..]
        } else {
            super::message_group_mentions::author(conn, self.creator_id)?.kinds()
        };
        let body = body
            .map(|body| campfire_richtext::markdown::literal_group_mentions_except(&body, kept));
        let body = body
            .as_deref()
            .map(|body| {
                Self::prepare_body(tx, body, markdown_source.is_some())
                    .map(|prepared| prepared.html)
            })
            .transpose()?;
        let (current_body, publication) = self.body_with_publication(conn)?;
        let current_body = current_body.and_then(|record| record.body);
        let body = body.filter(|body| current_body.as_deref() != Some(body.as_str()));
        // A forward of a Markdown message renders as Markdown (tables, task lists) only while its
        // body is the forwarded snapshot. Any body written here, HTML from an edit endpoint or a
        // bot, or a new Markdown source, replaces the snapshot, so it no longer counts as one.
        let forwarded_markdown = changes
            .forwarded_markdown
            .unwrap_or(self.forwarded_markdown && body.is_none());
        let references_changed =
            !self.streaming && (markdown_source != self.markdown_source || body.is_some());
        let current_drive_ids = drive_file_ids(conn, self.id)?;
        let mut drive_file_ids = changes
            .drive_file_ids
            .unwrap_or_else(|| current_drive_ids.clone());
        drive_file_ids.retain(|id| !changes.remove_drive_file_ids.contains(id));
        add_drive_file_ids(&mut drive_file_ids, changes.add_drive_file_ids);
        let forward_note = changes
            .forward_note
            .clone()
            .unwrap_or_else(|| self.forward_note.clone());
        let embeds_suppressed = changes.embeds_suppressed.unwrap_or(self.embeds_suppressed);
        let client_message_id = changes
            .client_message_id
            .clone()
            .unwrap_or_else(|| Some(self.client_message_id.clone()));
        let reply_to_message_id = changes
            .reply_to_message_id
            .unwrap_or(self.reply_to_message_id);
        let reply_notify_author = changes
            .reply_notify_author
            .unwrap_or(self.reply_notify_author);

        let (kept, removed): (Vec<_>, Vec<_>) = self
            .attachments(conn)?
            .into_iter()
            .map(|(attachment, _)| attachment)
            .partition(|attachment| !changes.remove_attachment_ids.contains(&attachment.id));
        let mut blob_ids = kept.iter().map(|file| file.blob_id).collect::<Vec<_>>();
        let added = changes.add_attachment_blob_ids;
        let mut errors = Errors::default();
        for &id in &added {
            if blob_ids.contains(&id) {
                errors.add("attachments", "include a duplicate file");
                break;
            }
            blob_ids.push(id);
        }
        let count = kept.len() + added.len();
        let flags = changes.attachment_spoilers.unwrap_or_else(|| {
            let mut flags = kept.iter().map(|file| file.spoiler).collect::<Vec<_>>();
            flags.resize(count, false);
            flags
        });
        if flags.len() != count {
            errors.add("attachment_spoilers", "must have one flag per file");
        }
        errors.into_result()?;
        let spoilers_changed = kept
            .iter()
            .zip(&flags)
            .any(|(file, &flag)| file.spoiler != flag);
        let attributes = NewMessage {
            room_id: self.room_id,
            creator_id: self.creator_id,
            sticker_id: self.sticker_id,
            sticker_name: self.sticker_name.clone(),
            client_message_id: client_message_id.clone(),
            body: body.clone(),
            copied_body: changes.copied_body,
            attachment_spoilers: flags.clone(),
            attachment_blob_id: None,
            attachment_blob_ids: blob_ids,
            thread_id: self.thread_id,
            system_note: self.system_note,
            suppress_group_mentions: !groups_enabled,
            relayed: false,
            outside_text: false,
            streaming: self.streaming,
            markdown_source: markdown_source.clone(),
            action: self.action,
            embeds_suppressed,
            reply_to_message_id,
            reply_notify_author: Some(reply_notify_author),
            forwarded_from_message_id: self.forwarded_from_message_id,
            forwarded_at: self.forwarded_at,
            forward_note: forward_note.clone(),
            forwarded_markdown,
            drive_file_ids: drive_file_ids.clone(),
            webhook: crate::models::channel_webhook::ChannelWebhook::message_snapshot(
                conn, self.id,
            )?,
        };
        let mut errors = Self::validate_attributes(conn, &attributes, false)?;
        let drive_changed = drive_file_ids != current_drive_ids;
        if attributes.markdown_source.is_none()
            && (!removed.is_empty() || (drive_changed && !changes.remove_drive_file_ids.is_empty()))
            && Self::requires_content(&attributes)
            && !Self::body_has_plain_text(
                conn,
                tx.rich_text(),
                body.as_deref()
                    .or(current_body.as_deref())
                    .unwrap_or_default(),
            )?
        {
            errors.add("body", "can't be blank");
        }
        errors.into_result()?;

        let now = tx.now();
        let edited_at = if content_changes {
            Some(now)
        } else {
            self.edited_at
        };
        let columns_changed = markdown_source != self.markdown_source
            || client_message_id.as_deref() != Some(self.client_message_id.as_str())
            || reply_to_message_id != self.reply_to_message_id
            || reply_notify_author != self.reply_notify_author
            || forward_note != self.forward_note
            || embeds_suppressed != self.embeds_suppressed
            || forwarded_markdown != self.forwarded_markdown
            || edited_at != self.edited_at;
        if !(columns_changed
            || body.is_some()
            || drive_changed
            || spoilers_changed
            || !removed.is_empty()
            || !added.is_empty()
            || self.streaming)
        {
            return Ok(());
        }
        let previous_mentionees = if !self.streaming
            && !self.system_note
            && (references_changed || forward_note != self.forward_note)
        {
            Some(
                self.mentionees(tx.conn(), tx.rich_text())?
                    .into_iter()
                    .map(|user| user.id)
                    .collect::<Vec<_>>(),
            )
        } else {
            None
        };
        let streaming_updated_at = if self.streaming {
            Some(now)
        } else {
            self.streaming_updated_at
        };
        tx.conn().execute_cached(
            r#"UPDATE "messages" SET "markdown_source" = ?, "client_message_id" = ?, "reply_to_message_id" = ?, "reply_notify_author" = ?, "forward_note" = ?, "embeds_suppressed" = ?, "forwarded_markdown" = ?, "edited_at" = ?, "streaming_updated_at" = ?, "updated_at" = ? WHERE "messages"."id" = ?"#,
            params![markdown_source, client_message_id, reply_to_message_id, reply_notify_author, forward_note, embeds_suppressed, forwarded_markdown, edited_at, streaming_updated_at, now, self.id],
        )?;
        if let Some(body) = &body {
            match RichTextRecord::find_for(tx.conn(), RECORD_TYPE, self.id, "body")? {
                Some(mut record) => record.update_body(tx, body)?,
                None => {
                    RichTextRecord::create(tx, RECORD_TYPE, self.id, "body", body)?;
                }
            }
        }
        for file in &removed {
            file.delete(tx)?;
        }
        for blob_id in removed
            .into_iter()
            .map(|file| file.blob_id)
            .filter(|id| !attributes.attachment_blob_ids.contains(id))
            .collect::<std::collections::BTreeSet<_>>()
        {
            tx.emit_after_commit(Event::PurgeBlob { blob_id });
        }
        for (file, &spoiler) in kept
            .iter()
            .zip(&flags)
            .filter(|(file, flag)| file.spoiler != **flag)
        {
            tx.conn().execute_cached(
                "UPDATE active_storage_attachments SET spoiler=? WHERE id=?",
                params![spoiler, file.id],
            )?;
        }
        let name = if count == 1 {
            "attachment"
        } else {
            "attachments"
        };
        for (blob_id, spoiler) in added.into_iter().zip(flags.into_iter().skip(kept.len())) {
            Attachment::create_with_spoiler(tx, RECORD_TYPE, self.id, name, blob_id, spoiler)?;
            super::message_attachment_processing::schedule(tx, self.id, blob_id);
        }
        if drive_changed {
            for file_id in current_drive_ids
                .iter()
                .filter(|id| !drive_file_ids.contains(id))
            {
                tx.conn().execute_cached(
                    r#"DELETE FROM "drive_attachments" WHERE "drive_attachments"."message_id" = ? AND "drive_attachments"."file_id" = ?"#,
                    params![self.id, file_id],
                )?;
            }
            for file_id in drive_file_ids
                .iter()
                .filter(|id| !current_drive_ids.contains(id))
            {
                tx.conn().execute_cached(
                    r#"INSERT INTO "drive_attachments" ("created_at", "file_id", "message_id") VALUES (?, ?, ?)"#,
                    params![now, file_id, self.id],
                )?;
            }
        }
        Room::touch(tx, self.room_id)?;
        self.reload(tx.conn())?;
        super::message_group_mentions::reconcile(
            tx,
            self,
            Some(previous_group_source.as_deref().unwrap_or("")),
        )?;
        if references_changed {
            tx.emit_after_commit(Event::job(
                &crate::models::message_reference::QuoteCardsRefreshJob {
                    source_message_id: self.id,
                },
            ));
        }
        if !self.streaming {
            self.invite_mentionees(tx, changes.mention_inviter_id.unwrap_or(self.creator_id))?;
            self.update_in_index(tx)?;
            if references_changed {
                self.sync_all_references(tx)?;
            }
            if let Some(previous) = previous_mentionees {
                crate::ActivityItem::reconcile_message_mentions(tx, self, &previous)?;
            }
            super::summary::thread_message_changed(tx, self)?;
        }
        crate::models::announcement::enqueue_update(tx, publication)?;
        Ok(())
    }

    /// Compatibility entry point for import callers; both owners use the real save hook.
    pub fn sync_integration_references(
        &self,
        tx: &mut Tx<'_>,
        enqueue_fetches: bool,
    ) -> Result<()> {
        self.sync_external_references(tx, enqueue_fetches)
    }

    /// `drive_attachments.map(&:file_id)`, in id order.
    pub fn drive_file_ids(&self, conn: &Connection) -> Result<Vec<String>> {
        drive_file_ids(conn, self.id)
    }

    /// `touch` (from a boost, or the body): the message, its room and its index atomically.
    pub fn touch(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.updated_at = Self::touch_row(tx, self.id)?;
        Room::touch(tx, self.room_id)?;
        if !self.streaming {
            self.update_in_index(tx)?;
        }
        Ok(())
    }

    pub(crate) fn touch_row(tx: &Tx<'_>, id: i64) -> Result<Timestamp> {
        let now = tx.now();
        tx.conn().execute_cached(
            r#"UPDATE "messages" SET "updated_at" = ? WHERE "messages"."id" = ?"#,
            params![now, id],
        )?;
        Ok(now)
    }

    /// `update!(attachment: blob or nil)`: `has_one_attached` replaces the attachment. The old
    /// one is destroyed (its blob purged after commit, `dependent: :purge_later`) and each
    /// attachment change touches the message (`belongs_to :record, touch: true`), and so its room.
    /// A streaming message saves even with no attachment change (`touch_streaming_activity`).
    pub fn replace_attachment(&mut self, tx: &mut Tx<'_>, blob_id: Option<i64>) -> Result<()> {
        self.replace_attachment_for(tx, blob_id, self.creator_id)
    }

    pub fn replace_attachment_for(
        &mut self,
        tx: &mut Tx<'_>,
        blob_id: Option<i64>,
        actor_id: i64,
    ) -> Result<()> {
        if let Some(blob_id) = blob_id
            && !Blob::reusable_by(tx.conn(), blob_id, actor_id, "Message")?
        {
            let mut errors = Errors::default();
            errors.add("attachment", "is inaccessible");
            return Err(crate::Error::RecordInvalid(errors));
        }
        let (current, publication) = crate::models::announcement::record_with_publication(
            tx.conn(),
            self.id,
            "active_storage_attachments",
            "attachment",
            Attachment::from_row,
        )?;
        let grouped_blob_ids: Vec<_> = self
            .attachments(tx.conn())?
            .into_iter()
            .filter(|(attachment, _)| attachment.name == "attachments")
            .map(|(attachment, _)| attachment.blob_id)
            .collect();
        // Retaining a grouped blob leaves the legacy slot alone, with one row per blob.
        let retaining_grouped = blob_id.is_some_and(|id| grouped_blob_ids.contains(&id));
        let blob_id = if retaining_grouped {
            current.as_ref().map(|attachment| attachment.blob_id)
        } else {
            blob_id
        }
        .filter(|id| !grouped_blob_ids.contains(id));
        let changed = current.as_ref().map(|attachment| attachment.blob_id) != blob_id;
        let mut errors = Errors::default();
        Self::validate_attachment_count(
            grouped_blob_ids.len() + usize::from(blob_id.is_some()),
            &mut errors,
        );
        errors.into_result()?;
        self.touch_streaming_activity(tx)?;
        if let Some(attachment) = current {
            if Some(attachment.blob_id) == blob_id {
                if !retaining_grouped {
                    super::message_attachment_processing::schedule(tx, self.id, attachment.blob_id);
                }
                return Ok(());
            }
            attachment.delete(tx)?;
            if !grouped_blob_ids.contains(&attachment.blob_id) {
                tx.emit_after_commit(Event::PurgeBlob {
                    blob_id: attachment.blob_id,
                });
            }
            self.touch(tx)?;
        }
        if let Some(blob_id) = blob_id {
            Attachment::create(tx, RECORD_TYPE, self.id, "attachment", blob_id)?;
            self.touch(tx)?;
            super::message_attachment_processing::schedule(tx, self.id, blob_id);
        }
        if changed {
            crate::models::announcement::enqueue_update(tx, publication)?;
        }
        Ok(())
    }

    /// `destroy`: `capture_quote_referencing_ids` and `preserve_reply_tombstones` (both
    /// prepended), then the dependents in declaration order: its attachment (blob purged later),
    /// boosts, poll, pins, saved items, activity items, the
    /// reference rows of every kind, Drive attachments, agent steps and the body; then the
    /// message, and the room is touched. Its replies, forwards and thread lose their link through
    /// the foreign keys (`ON DELETE SET NULL`), as `dependent: :nullify` would. A thread reply
    /// refreshes its thread's counter unless the room is being torn down
    /// (`destroyed_with_conversation?`).
    ///
    /// The index entry and quoting-message timestamps change in this transaction. After
    /// commit their quote cards are replaced and the thread indicator is re-broadcast.
    pub fn destroy(&self, tx: &mut Tx<'_>) -> Result<()> {
        let with_conversation = Room::find(tx.conn(), self.room_id)?.deleted();
        self.destroy_inner(tx, with_conversation, false)
    }

    /// `destroy` from the thread's `dependent: :destroy`: the thread's counter row goes with it,
    /// so no recount.
    pub(crate) fn destroy_with_conversation(&self, tx: &mut Tx<'_>) -> Result<()> {
        self.destroy_inner(tx, true, false)
    }

    /// `message.importing = true; message.destroy!`: retain dependency cleanup,
    /// tombstones, the counter and search removal, without quote or thread broadcasts.
    pub fn destroy_imported(&self, tx: &mut Tx<'_>) -> Result<()> {
        let with_conversation = Room::find(tx.conn(), self.room_id)?.deleted();
        self.destroy_inner(tx, with_conversation, true)
    }

    pub(crate) fn destroy_imported_with_conversation(&self, tx: &mut Tx<'_>) -> Result<()> {
        self.destroy_inner(tx, true, true)
    }

    fn destroy_inner(
        &self,
        tx: &mut Tx<'_>,
        with_conversation: bool,
        importing: bool,
    ) -> Result<()> {
        let (body, publication) = self.body_with_publication(tx.conn())?;
        crate::models::announcement::enqueue_delete(tx, publication)?;
        let quoting_ids = crate::models::message_reference::incoming_ids(tx.conn(), self.id)?;
        let now = tx.now();
        tx.conn().execute_cached(
            r#"UPDATE "messages" SET "reply_to_message_id" = NULL, "reply_target_deleted_at" = ?, "updated_at" = ? WHERE "messages"."reply_to_message_id" = ?"#,
            params![now, now, self.id],
        )?;
        if let Some(avatar) =
            Attachment::find_for(tx.conn(), RECORD_TYPE, self.id, "webhook_avatar")?
        {
            avatar.delete(tx)?;
            tx.emit_after_commit(Event::PurgeBlob {
                blob_id: avatar.blob_id,
            });
        }
        for (attachment, _) in self.attachments(tx.conn())? {
            attachment.delete(tx)?;
            tx.emit_after_commit(Event::PurgeBlob {
                blob_id: attachment.blob_id,
            });
        }
        for boost in Boost::for_message(tx.conn(), self.id)? {
            boost.delete_row(tx)?;
        }
        crate::models::Poll::destroy_for_message(tx, self.id)?;
        crate::models::MessagePin::destroy_for_message(tx, self)?;
        crate::models::SavedItem::destroy_for_message(tx, self.id, importing)?;
        // A Slack import's undo broadcasts nothing, so tells no other tab either.
        if importing {
            crate::ActivityItem::delete_for_source(tx, "Message", self.id)?;
        } else {
            crate::ActivityItem::destroy_for_source(tx, "Message", self.id)?;
            crate::ScheduledMessage::emit_linked_to_message(tx, self.id)?;
        }
        // The reference rows (none has destroy callbacks of its own), Drive attachments and
        // agent steps, in declaration order.
        for sql in [
            r#"DELETE FROM "github_pull_request_references" WHERE "message_id" = ?"#,
            r#"DELETE FROM "fizzy_card_references" WHERE "message_id" = ?"#,
            r#"DELETE FROM "twitter_post_references" WHERE "message_id" = ?"#,
            r#"DELETE FROM "event_references" WHERE "message_id" = ?"#,
            r#"DELETE FROM "message_references" WHERE "message_id" = ?"#,
            r#"DELETE FROM "message_references" WHERE "referenced_message_id" = ?"#,
            r#"DELETE FROM "link_embed_references" WHERE "message_id" = ?"#,
            r#"DELETE FROM "drive_attachments" WHERE "message_id" = ?"#,
            r#"DELETE FROM "agent_steps" WHERE "message_id" = ?"#,
        ] {
            tx.conn().execute_cached(sql, [self.id])?;
        }
        if let Some(body) = body {
            body.delete(tx)?;
        }
        super::spin_off::message_removed(tx, self.id, importing)?;
        if !with_conversation && !importing {
            super::summary::thread_message_changed(tx, self)?;
        }
        tx.conn().execute_cached(
            r#"DELETE FROM "messages" WHERE "messages"."id" = ?"#,
            [self.id],
        )?;
        let mut indicator_threads = Vec::new();
        if let Some(thread_id) = self
            .thread_id
            .filter(|_| self.thread_reply() && !with_conversation)
        {
            ChannelThread::refresh_messages_count(tx, thread_id)?;
            indicator_threads.push(thread_id);
        }
        Room::touch(tx, self.room_id)?;
        remove_from_index(tx, self.id)?;
        if !importing {
            crate::models::message_reference::removed_source(tx, quoting_ids)?;
            tx.after_commit(move |tx| {
                ChannelThread::broadcast_thread_indicators(tx, &indicator_threads)
            });
        }
        Ok(())
    }

    /// `receive_in_conversation`: the thread's, or the room's.
    fn receive_in_conversation(&self, tx: &mut Tx<'_>) -> Result<Option<Timestamp>> {
        match self.thread_id {
            Some(thread_id) => {
                ChannelThread::receive(tx, thread_id, self)?;
                Ok(None)
            }
            None => Room::receive(tx, self.room_id, self).map(Some),
        }
    }

    /// The push job `receive_in_conversation` enqueues, written in the message's transaction
    /// (see [`Room::push_later`]).
    fn push_later_in_conversation(&self, tx: &mut Tx<'_>) {
        match self.thread_id {
            Some(thread_id) => ChannelThread::push_later(tx, thread_id, self),
            None => Room::push_later(tx, self.room_id, self),
        }
        if !self.system_note {
            tx.emit_after_commit(Event::broadcast(
                &crate::models::notification_push::MessageNotified {
                    message_id: self.id,
                },
            ));
        }
    }

    /// `create_in_index`: never for a system note.
    fn create_in_index(&self, tx: &Tx<'_>, prepared: Option<&PreparedBody>) -> Result<()> {
        if self.system_note {
            return Ok(());
        }
        let html = self.body_html(tx.conn())?;
        // Keep the callback's read and the blank-body filename fallback. Reuse validation's
        // plain text only when the persisted body is identical and has no live dependencies.
        let body = match prepared {
            Some(body)
                if html.as_deref() == Some(&body.html)
                    && !body.plain.trim().is_empty()
                    && !body.html.to_ascii_lowercase().contains("attachment")
                    && !body.html.to_ascii_lowercase().contains("<im") =>
            {
                self.display_text(body.plain.clone())
            }
            _ => self.indexed_text(tx.conn(), tx.rich_text(), html.as_deref())?,
        };
        tx.conn().execute_cached(
            "insert into message_search_index(rowid, body) values (?, ?)",
            params![self.id, body],
        )?;
        Ok(())
    }

    pub(crate) fn update_in_index(&self, tx: &Tx<'_>) -> Result<()> {
        let body = self.written_text(tx.conn(), tx.rich_text())?;
        tx.conn().execute_cached(
            "update message_search_index set body = ? where rowid = ?",
            params![body, self.id],
        )?;
        Ok(())
    }

    // Attributes and associations

    pub fn room(&self, conn: &Connection) -> Result<Room> {
        Room::find(conn, self.room_id)
    }

    pub fn creator(&self, conn: &Connection) -> Result<User> {
        User::find(conn, self.creator_id)
    }

    pub fn boosts(&self, conn: &Connection) -> Result<Vec<Boost>> {
        Boost::for_message_ordered(conn, self.id)
    }

    pub fn body(&self, conn: &Connection) -> Result<Option<RichTextRecord>> {
        RichTextRecord::find_for(conn, RECORD_TYPE, self.id, "body")
    }

    fn body_with_publication(
        &self,
        conn: &Connection,
    ) -> Result<(Option<RichTextRecord>, Option<i64>)> {
        crate::models::announcement::record_with_publication(
            conn,
            self.id,
            "action_text_rich_texts",
            "body",
            RichTextRecord::from_row,
        )
    }

    /// `message.body.body` as stored HTML, if any.
    pub fn body_html(&self, conn: &Connection) -> Result<Option<String>> {
        Ok(self.body(conn)?.and_then(|b| b.body))
    }

    /// The attachment and its blob, if attached.
    pub fn attachment(&self, conn: &Connection) -> Result<Option<(Attachment, Blob)>> {
        Ok(self.attachments(conn)?.into_iter().next())
    }

    /// Every file, including the legacy single slot, ordered by attachment id.
    pub fn attachments(&self, conn: &Connection) -> Result<Vec<(Attachment, Blob)>> {
        let legacy = Attachment::find_for(conn, RECORD_TYPE, self.id, "attachment")?;
        let mut attachments = query_all(
            conn,
            "SELECT * FROM active_storage_attachments WHERE record_type='Message' AND record_id=? AND name='attachments' ORDER BY id",
            [self.id],
            Attachment::from_row,
        )?;
        attachments.extend(legacy);
        attachments.sort_by_key(|attachment| attachment.id);
        attachments
            .into_iter()
            .map(|attachment| {
                let blob = attachment.blob(conn)?;
                Ok((attachment, blob))
            })
            .collect()
    }

    pub fn attachment_summary(&self, conn: &Connection) -> Result<String> {
        Ok(self.filenames(conn)?.join(", "))
    }

    fn filenames(&self, conn: &Connection) -> Result<Vec<String>> {
        Ok(self
            .attachments(conn)?
            .into_iter()
            .map(|(_, blob)| campfire_storage::Filename::new(blob.filename).to_string())
            .collect())
    }

    /// `plain_text_body`: the body's plain text (`Markdown.plain_text` for a Markdown message),
    /// else the attachment filenames, else ""; a forward note goes first, a blank line between.
    /// A stored body that can't be rendered reads as `UNRENDERABLE_TEXT`, so it doesn't take the
    /// list, notification or job it's part of down with it.
    pub fn plain_text_body(&self, conn: &Connection, rich_text: &dyn RichText) -> Result<String> {
        self.readable_text(conn, rich_text, None)
    }

    /// `plain_text_body` for a push notification: the same text, except that a file-only
    /// message's filenames are bounded by `NOTIFICATION_FILENAME_BYTES` (web push rejects a
    /// record over 4096 bytes, so a long list would deliver nothing).
    pub fn notification_text(&self, conn: &Connection, rich_text: &dyn RichText) -> Result<String> {
        self.readable_text(conn, rich_text, Some(NOTIFICATION_FILENAME_BYTES))
    }

    /// `budget`: `Some` bounds a file-only summary by `bounded_filenames`; `None` keeps every name.
    fn readable_text(
        &self,
        conn: &Connection,
        rich_text: &dyn RichText,
        budget: Option<usize>,
    ) -> Result<String> {
        let text = self
            .rendered_text(conn, rich_text, self.body_html(conn)?.as_deref())
            .unwrap_or_else(|error| self.unrenderable_text(&error));
        self.text_or_filenames(conn, text, budget)
    }

    /// `plain_text_body` for a write: a body that can't be rendered fails it.
    pub(crate) fn written_text(
        &self,
        conn: &Connection,
        rich_text: &dyn RichText,
    ) -> Result<String> {
        self.indexed_text(conn, rich_text, self.body_html(conn)?.as_deref())
    }

    /// `written_text` of a body already read.
    fn indexed_text(
        &self,
        conn: &Connection,
        rich_text: &dyn RichText,
        html: Option<&str>,
    ) -> Result<String> {
        let text = self
            .rendered_text(conn, rich_text, html)
            .map_err(crate::Error::Other)?;
        self.text_or_filenames(conn, text, None)
    }

    /// Logs why the body can't be rendered, and gives the text shown for it.
    pub fn unrenderable_text(&self, error: &dyn std::fmt::Display) -> String {
        tracing::warn!(message_id = self.id, %error, "message body can't be rendered");
        UNRENDERABLE_TEXT.into()
    }

    fn rendered_text(
        &self,
        conn: &Connection,
        rich_text: &dyn RichText,
        html: Option<&str>,
    ) -> std::result::Result<String, String> {
        let Some(html) = html else {
            return Ok(String::new());
        };
        let names = |id| {
            User::find_by_id(conn, id)
                .ok()
                .flatten()
                .map(|u| u.display_name().to_owned())
        };
        if self.markdown() {
            rich_text.try_markdown_plain_text(conn, html, &names)
        } else {
            rich_text.try_to_plain_text(conn, html, &names)
        }
    }

    fn text_or_filenames(
        &self,
        conn: &Connection,
        mut text: String,
        budget: Option<usize>,
    ) -> Result<String> {
        if text.trim().is_empty() {
            text = match budget {
                Some(budget) => bounded_filenames(&self.filenames(conn)?, budget),
                None => self.attachment_summary(conn)?,
            };
        }
        Ok(self.display_text(text))
    }

    /// Apply the retained sticker name and forward note after rendering text and filenames.
    pub fn display_text(&self, mut text: String) -> String {
        if text.trim().is_empty()
            && let Some(name) = &self.sticker_name
        {
            text = format!("Sticker: {name}");
        }
        match self
            .forward_note
            .as_deref()
            .filter(|note| !note.trim().is_empty())
        {
            Some(note) if text.trim().is_empty() => note.to_string(),
            Some(note) => format!("{note}\n\n{text}"),
            None => text,
        }
    }

    /// `markdown?`
    pub fn markdown(&self) -> bool {
        self.markdown_source.is_some()
    }

    /// Whether the body is still the Markdown render a forward snapshotted, so it may render as
    /// Markdown (tables, task lists). `forwarded_markdown` alone isn't enough: before edits
    /// cleared it (`save_changes`), an HTML edit over the snapshot left it set. `edited_at` tells
    /// those rows apart. The edit endpoints (human, thread, bot) stamp it whenever they change a
    /// body's text (`body_content_will_change`), and it arrived in the same migration as
    /// `forwarded_markdown`, so no forward predates it. `updated_at` can't tell: boosts, card
    /// fetches and reply tombstones touch it without changing the body. An edited forward renders
    /// as any HTML body does.
    ///
    /// One older row still passes: a forward of such an edited forward, made before the forwarder
    /// checked this, inherited the flag with no `edited_at` of its own. Nothing on the row or its
    /// chain proves which it is. `forwarded_from_message_id` is nulled when the source is
    /// deleted, which also happens to every forward of a deleted Markdown message, and `edited_at`
    /// keeps only the last edit, so it can't say whether the source was edited before the copy
    /// was taken. Rejecting every chain that can't be checked would drop tables from forwards
    /// whose source was later deleted or edited, which a snapshot is meant to survive. So such a
    /// row keeps the Markdown allowlist, and `markdown::constrain_body_markup` bounds what that
    /// grants: the elements only Markdown adds (a table's, a checkbox) carry no attribute but the
    /// values `markdown::render` writes, and Markdown's extra attributes (`align`, `start`,
    /// `target`, `rel`, its classes) only those values too. Every other attribute is one Action
    /// Text keeps on any HTML body. What's left is arrangement comrak wouldn't produce, such as a
    /// checkbox outside a list or a list inside a cell, which only changes layout.
    pub fn forwarded_markdown_snapshot(&self) -> bool {
        self.forwarded_markdown && self.edited_at.is_none()
    }

    /// `thread_message?`
    pub fn thread_message(&self) -> bool {
        self.thread_id.is_some()
    }

    /// `reply?`: a reply, or the tombstone of one whose source was deleted.
    pub fn reply(&self) -> bool {
        self.reply_to_message_id.is_some() || self.reply_target_deleted_at.is_some()
    }

    /// `forwarded?`
    pub fn forwarded(&self) -> bool {
        self.forwarded_at.is_some()
    }

    /// `content_type`
    pub fn content_type(&self, conn: &Connection, rich_text: &dyn RichText) -> Result<ContentType> {
        if self.attachment(conn)?.is_some() {
            Ok(ContentType::Attachment)
        } else if self.sound(conn, rich_text)?.is_some() {
            Ok(ContentType::Sound)
        } else {
            Ok(ContentType::Text)
        }
    }

    /// `sound`: a body of exactly `/play <name>` naming a built-in sound.
    pub fn sound(
        &self,
        conn: &Connection,
        rich_text: &dyn RichText,
    ) -> Result<Option<&'static Sound>> {
        Ok(sound_in(&self.plain_text_body(conn, rich_text)?))
    }

    /// `mentionees`: mentioned users who are members of the room. A forward's body is a
    /// snapshot whose mentions never notify anyone; only its note's `@[Name]` tokens do, each
    /// naming exactly one active member of the destination room (`forward_note_mentionees`).
    pub(super) fn parent_room_mentionees(
        &self,
        conn: &Connection,
        rich_text: &dyn RichText,
    ) -> Result<Vec<User>> {
        if self.forwarded() {
            return forward_note_mentionees(
                conn,
                self.room_id,
                self.forward_note.as_deref().unwrap_or(""),
            );
        }
        let ids = match self.body_html(conn)? {
            Some(html) => rich_text
                .try_mentioned_user_ids(conn, &html)
                .map_err(crate::Error::Other)?,
            None => Vec::new(),
        };
        mentionees_in_room(conn, self.room_id, &ids)
    }

    pub fn mentionees(&self, conn: &Connection, rich_text: &dyn RichText) -> Result<Vec<User>> {
        self.mentionees_for(conn, rich_text, false)
    }

    /// `mentionees`, for the push the message was sent with.
    pub fn pushed_mentionees(
        &self,
        conn: &Connection,
        rich_text: &dyn RichText,
    ) -> Result<Vec<User>> {
        self.mentionees_for(conn, rich_text, true)
    }

    fn mentionees_for(
        &self,
        conn: &Connection,
        rich_text: &dyn RichText,
        push: bool,
    ) -> Result<Vec<User>> {
        let mut candidates = self.parent_room_mentionees(conn, rich_text)?;
        let named: HashSet<i64> = candidates.iter().map(|user| user.id).collect();
        candidates.extend(
            super::message_group_mentions::recipients(conn, self, push)?
                .into_iter()
                .filter(|user| !named.contains(&user.id)),
        );
        if let Some(thread_id) = self.thread_id
            && !candidates.is_empty()
        {
            let ids: Vec<i64> = candidates.iter().map(|user| user.id).collect();
            let readers = ChannelThread::readers_among(conn, thread_id, &ids)?;
            candidates.retain(|user| readers.contains(&user.id));
        }
        Ok(candidates)
    }

    fn invite_mentionees(&self, tx: &mut Tx<'_>, actor_id: i64) -> Result<()> {
        let Some(thread_id) = self.thread_id else {
            return Ok(());
        };
        let thread = ChannelThread::find(tx.conn(), thread_id)?;
        if thread.visibility != crate::models::channel_thread::ThreadVisibility::Private
            || self.system_note
        {
            return Ok(());
        }
        if !thread.readable_by(tx.conn(), actor_id)? {
            return Ok(());
        }
        for user in self.parent_room_mentionees(tx.conn(), tx.rich_text())? {
            if user.is_active() {
                thread.add_access_member(tx, actor_id, user.id)?;
            }
        }
        Ok(())
    }

    /// `Message.find_duplicate(room:, creator:, client_message_id:)`: the message this user
    /// already posted in the room with that client id, so a retried create returns it rather
    /// than posting twice. (No unique index backs it: production holds duplicates.)
    pub fn find_duplicate(
        conn: &Connection,
        room_id: i64,
        creator_id: i64,
        client_message_id: &str,
    ) -> Result<Option<Self>> {
        if client_message_id.trim().is_empty() {
            return Ok(None);
        }
        query_one(
            conn,
            r#"SELECT "messages".* FROM "messages" WHERE "messages"."room_id" = ? AND "messages"."creator_id" = ? AND "messages"."client_message_id" = ? LIMIT 1"#,
            params![room_id, creator_id, client_message_id],
            Self::from_row,
        )
    }

    /// [`Self::find_duplicate`] in every room, for an `Idempotency-Key`: it names one message per
    /// creator. Clients that send only `client_message_id` may reuse one between rooms, so a match
    /// in `room_id` comes first. `CROSS JOIN` keeps `rooms` outermost, which makes each room one
    /// lookup in `index_messages_on_room_creator_client_id` rather than a scan of the creator's
    /// messages.
    pub fn find_duplicate_in_any_room(
        conn: &Connection,
        room_id: Option<i64>,
        creator_id: i64,
        client_message_id: &str,
    ) -> Result<Option<Self>> {
        query_one(
            conn,
            r#"SELECT "messages".* FROM "rooms" CROSS JOIN "messages" ON "messages"."room_id" = "rooms"."id" WHERE "messages"."creator_id" = ? AND "messages"."client_message_id" = ? ORDER BY "messages"."room_id" IS ? DESC, "messages"."id" LIMIT 1"#,
            params![creator_id, client_message_id, room_id],
            Self::from_row,
        )
    }

    /// `thread.messages`: the thread's messages, `ordered`.
    pub fn in_thread(conn: &Connection, thread_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            &format!(
                r#"SELECT "messages".* FROM "messages" WHERE "messages"."thread_id" = ? {ORDERED}"#
            ),
            [thread_id],
            Self::from_row,
        )
    }

    /// `claim_stream_finalized!`: flips `streaming` off with a conditional claim, so a finalize
    /// racing another (the overdue sweep, a retry) wins once; the loser gets false. A finished
    /// thread stream joins its thread's reply count, and the indicator is broadcast after commit.
    /// The rest of `finalize_stream!` (the deferred side effects) is WS11's.
    pub fn claim_stream_finalized(&mut self, tx: &mut Tx<'_>) -> Result<bool> {
        let claimed = self.claim_stream_finalized_without_indicator(tx)?;
        if claimed
            && self.thread_reply()
            && let Some(thread_id) = self.thread_id
        {
            tx.after_commit(move |tx| ChannelThread::broadcast_thread_indicators(tx, &[thread_id]));
        }
        Ok(claimed)
    }

    pub(crate) fn claim_stream_finalized_without_indicator(
        &mut self,
        tx: &mut Tx<'_>,
    ) -> Result<bool> {
        let now = tx.now();
        let claimed = tx.conn().execute_cached(
            r#"UPDATE "messages" SET "streaming" = 0, "updated_at" = ? WHERE "messages"."id" = ? AND "messages"."streaming" = 1"#,
            params![now, self.id],
        )? == 1;
        if claimed {
            self.reload(tx.conn())?;
            if let Some(thread_id) = self.thread_id.filter(|_| self.thread_reply()) {
                ChannelThread::refresh_messages_count(tx, thread_id)?;
                super::summary::thread_message_changed(tx, self)?;
            }
        }
        Ok(claimed)
    }

    /// `sync_all_references`, in the Rails declaration order. Peer adapters
    /// implement their import/fetch policy; no network I/O runs here.
    pub fn sync_all_references(&self, tx: &mut Tx<'_>) -> Result<()> {
        self.sync_all_references_with_body(tx, None)
    }

    fn sync_all_references_with_body(&self, tx: &mut Tx<'_>, body: Option<&str>) -> Result<()> {
        use crate::callbacks::Phase;
        for phase in [
            Phase::MessageGithubReferences,
            Phase::MessageFizzyReferences,
            Phase::MessageTwitterReferences,
            Phase::MessageEventReferences,
        ] {
            self.sync_reference_phase_with_body(tx, phase, true, body)?;
        }
        match body {
            Some(body) => crate::models::message_reference::sync_from_body(tx, self, body)?,
            None => crate::models::message_reference::sync(tx, self)?,
        }
        self.sync_reference_phase_with_body(tx, Phase::MessageLinkReferences, true, body)
    }

    fn sync_reference_phase_with_body(
        &self,
        tx: &mut Tx<'_>,
        phase: crate::callbacks::Phase,
        enqueue: bool,
        body: Option<&str>,
    ) -> Result<()> {
        tx.model_callback(phase, self.id)?;
        if phase == crate::callbacks::Phase::MessageGithubReferences {
            for sync in tx.env().message_reference_syncs.clone() {
                sync(tx, self, enqueue)?;
            }
        }
        if phase == crate::callbacks::Phase::MessageEventReferences {
            match body {
                Some(body) => {
                    let plain = self.indexed_text(tx.conn(), tx.rich_text(), Some(body))?;
                    crate::models::calendar_event::references::sync_from_plain_text(
                        tx, self, &plain,
                    )?;
                }
                None => crate::models::calendar_event::references::sync(tx, self)?,
            }
        }
        let sink = tx.env().sink.clone();
        sink.sync_message_reference_phase(tx, self, phase, enqueue)
    }

    /// Claim first, like Rails' `update_all`, then run the deferred callbacks.
    /// A callback exception preserves the claim and earlier effects. The writer
    /// returns it after commit; a durable enqueue error still rolls the entire
    /// write back through Tx::persist_error (the fixed queue-atomicity decision).
    pub fn finalize_stream(&mut self, tx: &mut Tx<'_>) -> Result<bool> {
        if !self.claim_stream_finalized_without_indicator(tx)? {
            return Ok(false);
        }
        let effects = (|| {
            let agent = crate::Agent::for_user(tx.conn(), self.creator_id)?;
            let allowed = match &agent {
                None => false,
                Some(agent) => {
                    agent.active(tx.conn())?
                        && match agent.kind {
                            crate::AgentKind::Personal => crate::models::agent_access::may_post(
                                tx.conn(),
                                agent,
                                self.room_id,
                                self.thread_id,
                            )?,
                            crate::AgentKind::Workspace => Room::find(tx.conn(), self.room_id)?
                                .allows_poster(tx.conn(), self.creator_id)?,
                        }
                }
            };
            if !allowed {
                return self.finalize_claimed_stream_quietly(tx);
            }
            super::message_group_mentions::reconcile(tx, self, None)?;
            self.invite_mentionees(tx, self.creator_id)?;
            self.create_in_index(tx, None)?;
            let received_at = self.receive_in_conversation(tx)?;
            self.push_later_in_conversation(tx);
            if !self.system_note {
                crate::ActivityItem::record_message_at(
                    tx,
                    self,
                    received_at.unwrap_or_else(|| tx.now()),
                )?;
                tx.model_callback(crate::callbacks::Phase::MessageActivity, self.id)?;
            }
            crate::models::agent_delivery::enqueue_for_message(tx, self)?;
            self.sync_all_references(tx)?;
            crate::models::bot_webhook_fanout::deliver(tx, self)?;
            if self.thread_id.is_none() && !self.system_note {
                crate::models::agent_posting::broadcast_unread_room(tx, self)?;
            }
            if let Some(mut agent) = crate::Agent::for_user(tx.conn(), self.creator_id)? {
                agent.clear_working_presence(tx)?;
            }
            self.broadcast_finalized_thread_indicator(tx);
            crate::models::agent_streaming::broadcast_final(tx, self)
        })();
        if let Err(error) = effects {
            tx.after_commit(move |_| Err(error));
        }
        Ok(true)
    }

    /// Quiet finalize is used by suspension even in locked threads. It claims
    /// once and broadcasts the final draft without indexing, receive or fanout.
    pub fn finalize_stream_quietly(&mut self, tx: &mut Tx<'_>) -> Result<bool> {
        if !self.claim_stream_finalized_without_indicator(tx)? {
            return Ok(false);
        }
        if let Err(error) = self.finalize_claimed_stream_quietly(tx) {
            tx.after_commit(move |_| Err(error));
        }
        Ok(true)
    }
    fn finalize_claimed_stream_quietly(&self, tx: &mut Tx<'_>) -> Result<()> {
        if let Some(mut agent) = crate::Agent::for_user(tx.conn(), self.creator_id)? {
            agent.clear_working_presence(tx)?;
        }
        self.broadcast_finalized_thread_indicator(tx);
        crate::models::agent_streaming::broadcast_final(tx, self)
    }
    fn broadcast_finalized_thread_indicator(&self, tx: &mut Tx<'_>) {
        if self.thread_reply()
            && let Some(thread_id) = self.thread_id
        {
            tx.after_commit(move |tx| ChannelThread::broadcast_thread_indicators(tx, &[thread_id]));
        }
    }

    pub fn reload(&mut self, conn: &Connection) -> Result<()> {
        *self = Self::find(conn, self.id)?;
        Ok(())
    }
}

fn too_long(limit: usize) -> String {
    format!("is too long (maximum is {limit} characters)")
}

fn body_too_long() -> crate::Error {
    let mut errors = Errors::default();
    errors.add("body", too_long(BODY_LIMIT));
    crate::Error::RecordInvalid(errors)
}

/// Whether `text` has more than `limit` characters, without counting them all.
fn longer_than(text: &str, limit: usize) -> bool {
    text.len() > limit && text.chars().nth(limit).is_some()
}

fn drive_file_ids(conn: &Connection, message_id: i64) -> Result<Vec<String>> {
    query_all(
        conn,
        r#"SELECT "drive_attachments"."file_id" FROM "drive_attachments" WHERE "drive_attachments"."message_id" = ? ORDER BY "drive_attachments"."id" ASC"#,
        [message_id],
        |r| r.get(0),
    )
}

/// `forward_note_mentionees`: the note's `@[Name]` display names that identify exactly one active member
/// of the room, as those members.
pub fn forward_note_mentionees(conn: &Connection, room_id: i64, note: &str) -> Result<Vec<User>> {
    let mut unique = Vec::new();
    for name in mention_token_names(note) {
        if !unique.contains(&name) {
            unique.push(name);
        }
    }
    if unique.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        r#"WITH members AS (
            SELECT users.*, COALESCE(users.nickname, users.name) AS display_name
            FROM users INNER JOIN memberships ON users.id = memberships.user_id
            WHERE memberships.room_id = ? AND users.status = 0
        ) SELECT * FROM members WHERE display_name IN (
            SELECT display_name FROM members WHERE display_name IN ({})
            GROUP BY display_name HAVING COUNT(*) = 1
        )"#,
        placeholders(unique.len())
    );
    let mut values: Vec<rusqlite::types::Value> = vec![room_id.into()];
    values.extend(unique.into_iter().map(rusqlite::types::Value::from));
    query_all(
        conn,
        &sql,
        rusqlite::params_from_iter(values),
        User::from_row,
    )
}

/// `room.users.where(id: ids)`
pub fn mentionees_in_room(conn: &Connection, room_id: i64, user_ids: &[i64]) -> Result<Vec<User>> {
    if user_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        r#"SELECT "users".* FROM "users" INNER JOIN "memberships" ON "users"."id" = "memberships"."user_id" WHERE "memberships"."room_id" = ? AND "users"."id" IN ({})"#,
        placeholders(user_ids.len())
    );
    let values: Vec<i64> = std::iter::once(room_id)
        .chain(user_ids.iter().copied())
        .collect();
    query_all(
        conn,
        &sql,
        rusqlite::params_from_iter(values),
        User::from_row,
    )
}

/// Appends the ids `current` lacks, up to one past the limit: enough for the message to refuse them.
pub(crate) fn add_drive_file_ids(current: &mut Vec<String>, added: Vec<String>) {
    for id in added {
        if current.len() > DRIVE_ATTACHMENTS_PER_MESSAGE {
            break;
        }
        if !current.contains(&id) {
            current.push(id);
        }
    }
}

/// `Google::DriveLink.valid_id?`: `/\A[A-Za-z0-9_-]{10,}\z/`, and no longer than any id Drive makes.
pub fn valid_drive_file_id(id: &str) -> bool {
    (10..=255).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The bytes a file-only push notification's filenames may take: web push caps a record at 4096.
pub const NOTIFICATION_FILENAME_BYTES: usize = 1000;

/// Joins `names` with ", " while they fit in `budget` bytes, then says how many were left out
/// ("and N more files"). A single name over the budget is cut on a character boundary and
/// marked "…".
pub fn bounded_filenames(names: &[String], budget: usize) -> String {
    let mut out = String::new();

    for (index, name) in names.iter().enumerate() {
        let separator = if index == 0 { "" } else { ", " };

        if out.len() + separator.len() + name.len() <= budget {
            out.push_str(separator);
            out.push_str(name);

            continue;
        }

        let rest = if index == 0 {
            let mut cut = budget.saturating_sub('…'.len_utf8()).min(name.len());

            while !name.is_char_boundary(cut) {
                cut -= 1;
            }

            out.push_str(&name[..cut]);
            out.push('…');

            names.len() - 1
        } else {
            names.len() - index
        };

        if rest > 0 {
            let noun = if rest == 1 { "file" } else { "files" };

            // Writing to a String cannot fail.
            let _ = write!(out, ", and {rest} more {noun}");
        }

        break;
    }

    out
}

/// `plain_text_body.match(/\A\/play (?<name>\w+)\z/)` then `Sound.find_by_name`.
pub fn sound_in(plain_text: &str) -> Option<&'static Sound> {
    let name = plain_text.strip_prefix("/play ")?;
    // `\z` allows no trailing newline; `\w` is ASCII word characters.
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    Sound::find_by_name(name)
}

fn remove_from_index(tx: &Tx<'_>, id: i64) -> Result<()> {
    tx.conn()
        .execute_cached("delete from message_search_index where rowid = ?", [id])?;
    Ok(())
}

fn reversed<T>(mut rows: Vec<T>) -> Vec<T> {
    rows.reverse();
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_only_summary_bounds_long_cjk_filenames_under_the_push_budget() {
        let names: Vec<String> = (0..10)
            .map(|i| format!("{}-{i}.txt", "漢".repeat(150)))
            .collect();

        let summary = bounded_filenames(&names, NOTIFICATION_FILENAME_BYTES);

        assert!(
            summary.len() <= NOTIFICATION_FILENAME_BYTES + 32,
            "{} bytes",
            summary.len()
        );
        assert!(summary.starts_with(&names[0]));
        assert!(summary.ends_with(", and 8 more files"), "{summary}");
    }

    #[test]
    fn short_file_list_is_joined_in_full() {
        let names = vec!["a.txt".to_string(), "b.txt".to_string()];

        assert_eq!(
            bounded_filenames(&names, NOTIFICATION_FILENAME_BYTES),
            "a.txt, b.txt"
        );
    }

    #[test]
    fn one_overlong_filename_is_cut_on_a_character_boundary() {
        let names = vec!["漢".repeat(400)];

        let summary = bounded_filenames(&names, NOTIFICATION_FILENAME_BYTES);

        assert!(
            summary.len() <= NOTIFICATION_FILENAME_BYTES,
            "{} bytes",
            summary.len()
        );
        assert!(summary.ends_with('…'));
    }
}
