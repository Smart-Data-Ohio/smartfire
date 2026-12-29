//! Shared versioned Markdown channel doc, one per alive room.
//!
//! Reads default to an empty v0 doc before the first save. Writes run inside a single writer
//! transaction with optimistic concurrency control (`base_version`) and append-only version
//! history (`room_doc_versions`). Saving a doc is silent: it sends no mention notifications,
//! never marks rooms unread, and never joins users to rooms.

use rusqlite::{Row, params};
use serde::{Deserialize, Serialize};

use crate::sql::{query_all, query_one};
use crate::{Connection, Errors, Result, Room, Timestamp, Tx};

/// Maximum normalized UTF-8 body length (64 KiB).
pub const MAX_BODY_BYTES: usize = 65_536;
/// Default page size for version history listings.
pub const DEFAULT_VERSIONS_LIMIT: usize = 50;
/// Maximum page size for version history listings.
pub const MAX_VERSIONS_LIMIT: usize = 100;

/// Current state of a room's shared Markdown doc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomDoc {
    pub room_id: i64,
    pub body: String,
    pub version: i64,
    pub updated_by_id: Option<i64>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// One append-only snapshot of a room's doc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomDocVersion {
    pub id: i64,
    pub room_id: i64,
    pub version: i64,
    pub body: String,
    pub author_id: Option<i64>,
    pub created_at: Timestamp,
}

/// Paginated version history, newest first (`version DESC`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomDocVersionPage {
    pub versions: Vec<RoomDocVersion>,
    pub has_more: bool,
    pub next_before_version: Option<i64>,
}

/// Outcome of an optimistic-locking update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    Saved { doc: RoomDoc, changed: bool },
    Conflict { current: RoomDoc },
    Invalid(Errors),
}

/// After-commit broadcast emitted whenever a room doc's version advances.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomDocChanged {
    pub room_id: i64,
}

impl crate::events::Broadcast for RoomDocChanged {
    const KIND: &'static str = "RoomDoc#updated";
}

impl RoomDoc {
    pub fn empty(room_id: i64) -> Self {
        Self {
            room_id,
            body: String::new(),
            version: 0,
            updated_by_id: None,
            created_at: None,
            updated_at: None,
        }
    }

    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            room_id: row.get("room_id")?,
            body: row.get("body")?,
            version: row.get("version")?,
            updated_by_id: row.get("updated_by_id")?,
            created_at: Some(row.get("created_at")?),
            updated_at: Some(row.get("updated_at")?),
        })
    }

    /// Normalizes CR and CRLF line endings to LF.
    pub fn normalize_body(raw: &str) -> String {
        if !raw.contains('\r') {
            return raw.to_owned();
        }
        raw.replace("\r\n", "\n").replace('\r', "\n")
    }

    /// Reads the stored doc for `room_id`, or the default empty v0 doc before first save.
    pub fn find(conn: &Connection, room_id: i64) -> Result<Self> {
        Ok(query_one(
            conn,
            "SELECT room_id, body, version, updated_by_id, created_at, updated_at
             FROM room_docs WHERE room_id = ?1",
            [room_id],
            Self::from_row,
        )?
        .unwrap_or_else(|| Self::empty(room_id)))
    }

    /// Reads the doc for an alive room; returns `None` if the room is absent or soft-deleted.
    pub fn find_alive(conn: &Connection, room_id: i64) -> Result<Option<Self>> {
        let Some(room) = Room::find_by_id(conn, room_id)? else {
            return Ok(None);
        };
        if room.deleted_at.is_some() {
            return Ok(None);
        }
        Self::find(conn, room_id).map(Some)
    }

    /// Atomically validates, checks optimistic lock, and updates the room's doc.
    ///
    /// Returns [`UpdateOutcome::Conflict`] with the latest doc on `base_version` mismatch.
    /// Returns [`UpdateOutcome::Saved`] with `changed: false` on idempotent no-op without
    /// bumping `version`, adding a history row, or broadcasting.
    pub fn update(
        tx: &mut Tx<'_>,
        room_id: i64,
        author_id: Option<i64>,
        raw_body: &str,
        base_version: i64,
    ) -> Result<UpdateOutcome> {
        let body = Self::normalize_body(raw_body);
        let mut errors = Errors::default();
        if body.contains('\0') {
            errors.add("body", "cannot contain NUL bytes");
        }
        if body.len() > MAX_BODY_BYTES {
            errors.add(
                "body",
                format!("is too long (maximum is {MAX_BODY_BYTES} bytes)"),
            );
        }
        if base_version < 0 {
            errors.add("base_version", "must be greater than or equal to 0");
        }
        if !errors.is_empty() {
            return Ok(UpdateOutcome::Invalid(errors));
        }

        let Some(room) = Room::find_by_id(tx.conn(), room_id)? else {
            return Err(crate::Error::RecordNotFound("Room"));
        };
        if room.deleted_at.is_some() {
            return Err(crate::Error::RecordNotFound("Room"));
        }

        let current = Self::find(tx.conn(), room_id)?;
        if base_version <= current.version && current.body == body {
            return Ok(UpdateOutcome::Saved {
                doc: current,
                changed: false,
            });
        }
        if current.version != base_version {
            return Ok(UpdateOutcome::Conflict { current });
        }

        let next_version = current.version + 1;
        let now = tx.now();
        let created_at = current.created_at.unwrap_or(now);

        tx.conn().execute(
            "INSERT INTO room_docs (room_id, body, version, updated_by_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(room_id) DO UPDATE SET
               body = excluded.body,
               version = excluded.version,
               updated_by_id = excluded.updated_by_id,
               updated_at = excluded.updated_at",
            params![room_id, body, next_version, author_id, created_at, now],
        )?;
        tx.conn().execute(
            "INSERT INTO room_doc_versions (room_id, version, body, author_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![room_id, next_version, body, author_id, now],
        )?;
        tx.broadcast_after_commit_once(&RoomDocChanged { room_id });

        Ok(UpdateOutcome::Saved {
            doc: Self {
                room_id,
                body,
                version: next_version,
                updated_by_id: author_id,
                created_at: Some(created_at),
                updated_at: Some(now),
            },
            changed: true,
        })
    }

    /// Lists saved versions newest-first (`version DESC`), paginated by `before_version`.
    pub fn versions(
        conn: &Connection,
        room_id: i64,
        before_version: Option<i64>,
        limit: usize,
    ) -> Result<RoomDocVersionPage> {
        let limit = limit.clamp(1, MAX_VERSIONS_LIMIT);
        let mut versions = query_all(
            conn,
            "SELECT id, room_id, version, body, author_id, created_at
             FROM room_doc_versions
             WHERE room_id = ?1 AND (?2 IS NULL OR version < ?2)
             ORDER BY version DESC
             LIMIT ?3",
            params![room_id, before_version, (limit + 1) as i64],
            RoomDocVersion::from_row,
        )?;
        let has_more = versions.len() > limit;
        versions.truncate(limit);
        let next_before_version = has_more
            .then(|| versions.last().map(|version| version.version))
            .flatten();
        Ok(RoomDocVersionPage {
            versions,
            has_more,
            next_before_version,
        })
    }
}

impl RoomDocVersion {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            room_id: row.get("room_id")?,
            version: row.get("version")?,
            body: row.get("body")?,
            author_id: row.get("author_id")?,
            created_at: row.get("created_at")?,
        })
    }
}
