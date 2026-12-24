//! `reference/app/models/boost.rb`

use rusqlite::{Connection, Row, params};

use crate::database::Tx;
use crate::error::{Errors, OptionalExt, Result};
use crate::models::Message;
use crate::sql::{CachedStatements, query_all, query_one};
use crate::time::Timestamp;

/// The longest free text of a boost, and the longest icon name between a shortcode's colons.
pub const CONTENT_LIMIT: usize = 16;
pub const SHORTCODE_LIMIT: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub struct Boost {
    pub id: i64,
    pub message_id: i64,
    pub booster_id: i64,
    pub content: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Boost {
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            message_id: row.get("message_id")?,
            booster_id: row.get("booster_id")?,
            content: row.get("content")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    pub fn find(conn: &Connection, id: i64) -> Result<Self> {
        query_one(
            conn,
            r#"SELECT * FROM "boosts" WHERE "boosts"."id" = ? LIMIT 1"#,
            [id],
            Self::from_row,
        )?
        .or_not_found("Boost")
    }

    pub fn for_message(conn: &Connection, message_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT "boosts".* FROM "boosts" WHERE "boosts"."message_id" = ?"#,
            [message_id],
            Self::from_row,
        )
    }

    /// `message.boosts.ordered`
    pub fn for_message_ordered(conn: &Connection, message_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT "boosts".* FROM "boosts" WHERE "boosts"."message_id" = ? ORDER BY "boosts"."created_at" ASC"#,
            [message_id],
            Self::from_row,
        )
    }

    pub fn for_messages_ordered(conn: &Connection, ids: &[i64]) -> Result<Vec<Self>> {
        query_all(
            conn,
            "SELECT * FROM boosts WHERE message_id IN (SELECT value FROM json_each(?)) ORDER BY message_id, created_at, id",
            [serde_json::to_string(ids).expect("ids serialize")],
            Self::from_row,
        )
    }

    /// `message.boosts.find_by!(id:, booster:)`
    pub fn find_by_message_and_booster(
        conn: &Connection,
        message_id: i64,
        id: i64,
        booster_id: i64,
    ) -> Result<Self> {
        query_one(
            conn,
            r#"SELECT "boosts".* FROM "boosts" WHERE "boosts"."message_id" = ? AND "boosts"."id" = ? AND "boosts"."booster_id" = ? LIMIT 1"#,
            [message_id, id, booster_id],
            Self::from_row,
        )?
        .or_not_found("Boost")
    }

    /// Refuses content longer than an emoji, a few words or a `:shortcode:`. Callers check before
    /// they take the writer, and [`Self::create`] checks again.
    pub fn check_content(content: &str) -> Result<()> {
        let content = campfire_richtext::ruby::strip(content);
        let shortcode = content
            .strip_prefix(':')
            .and_then(|name| name.strip_suffix(':'))
            .filter(|name| {
                (1..=SHORTCODE_LIMIT).contains(&name.len())
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            });
        let mut errors = Errors::default();
        if shortcode.is_none() {
            errors.limit_length("content", Some(content), None, CONTENT_LIMIT);
        }
        errors.into_result()
    }

    /// `message.boosts.create!(content:, booster:)`: touches the message (and so the room).
    pub fn create(
        tx: &mut Tx<'_>,
        message_id: i64,
        booster_id: i64,
        content: &str,
    ) -> Result<Self> {
        Self::check_content(content)?;
        let content = tx
            .rich_text()
            .resolve_boost_content(tx.conn(), content)
            .map_err(crate::Error::Other)?;
        let now = tx.now();
        let id: i64 = tx.conn().query_row_cached(
            r#"INSERT INTO "boosts" ("booster_id", "content", "created_at", "message_id", "updated_at") VALUES (?, ?, ?, ?, ?) RETURNING "id""#,
            params![booster_id, content, now, message_id, now],
            |r| r.get(0),
        )?;
        Message::find(tx.conn(), message_id)?.touch(tx)?;
        Ok(Self {
            id,
            message_id,
            booster_id,
            content,
            created_at: now,
            updated_at: now,
        })
    }

    /// `Messages::BoostsController#create` under the message lock. The HTTP/icon adapter
    /// supplies the canonical content and reaction predicate; every old duplicate from this
    /// booster is removed in the same transaction before the next toggle can create one row.
    pub fn toggle_reaction(
        tx: &mut Tx<'_>,
        message_id: i64,
        booster_id: i64,
        content: &str,
        reaction: bool,
    ) -> Result<()> {
        Message::find(tx.conn(), message_id)?;
        let existing = if reaction {
            Self::for_message(tx.conn(), message_id)?
                .into_iter()
                .filter(|boost| boost.booster_id == booster_id && boost.content == content)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        if existing.is_empty() {
            Self::create(tx, message_id, booster_id, content)?;
        } else {
            for boost in existing {
                boost.destroy(tx)?;
            }
        }
        Ok(())
    }

    /// `destroy!`: touches the message (and so the room).
    pub fn destroy(&self, tx: &mut Tx<'_>) -> Result<()> {
        self.delete_row(tx)?;
        Message::find(tx.conn(), self.message_id)?.touch(tx)
    }

    /// The delete alone, for a message being destroyed (its touch is moot).
    pub(crate) fn delete_row(&self, tx: &Tx<'_>) -> Result<()> {
        tx.conn()
            .execute_cached(r#"DELETE FROM "boosts" WHERE "boosts"."id" = ?"#, [self.id])?;
        Ok(())
    }
}
