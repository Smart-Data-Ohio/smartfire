//! Each person's own uploaded sounds, one of which can replace the new-message chime.

use rusqlite::{Row, params};

use crate::models::soundboard::AudioFacts;
use crate::{CachedStatements, Connection, Error, Errors, Result, Timestamp, Tx};

/// How many sounds one person may keep.
pub const CAPACITY: i64 = 20;

#[derive(Clone, Debug)]
pub struct NotificationSound {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    /// Playback volume, 0–100 percent.
    pub volume: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl NotificationSound {
    fn row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            user_id: row.get("user_id")?,
            name: row.get("name")?,
            volume: row.get("volume")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    /// The person's sounds, oldest first.
    pub fn list_for_user(conn: &Connection, user_id: i64) -> Result<Vec<Self>> {
        let mut statement =
            conn.prepare_cached("SELECT * FROM notification_sounds WHERE user_id=? ORDER BY id")?;
        Ok(statement
            .query_map([user_id], Self::row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// One of the person's own sounds; anyone else's reads as missing.
    pub fn find_for_user(conn: &Connection, user_id: i64, id: i64) -> Result<Self> {
        conn.query_row(
            "SELECT * FROM notification_sounds WHERE id=? AND user_id=?",
            [id, user_id],
            Self::row,
        )
        .map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Error::RecordNotFound("NotificationSound"),
            error => error.into(),
        })
    }

    /// What's wrong with adding a sound of this name, apart from its audio.
    pub fn errors(conn: &Connection, user_id: i64, name: &str) -> Result<Errors> {
        let mut errors = Errors::default();
        if !(1..=32).contains(&name.trim().chars().count()) {
            errors.add("name", "must be between 1 and 32 characters");
        }
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM notification_sounds WHERE user_id=?",
            [user_id],
            |row| row.get(0),
        )?;
        if count >= CAPACITY {
            errors.add(
                "base",
                "notification sound limit reached (limit: 20 sounds)",
            );
        }
        Ok(errors)
    }

    pub fn create(tx: &Tx<'_>, user_id: i64, name: &str, audio: &AudioFacts) -> Result<Self> {
        let name = name.trim();
        let mut errors = Self::errors(tx.conn(), user_id, name)?;
        errors.0.extend(audio.errors().0);
        errors.into_result()?;
        tx.conn().execute_cached(
            "INSERT INTO notification_sounds(user_id,name,created_at,updated_at) VALUES(?,?,?,?)",
            params![user_id, name, tx.now(), tx.now()],
        )?;
        Self::find_for_user(tx.conn(), user_id, tx.conn().last_insert_rowid())
    }

    /// Sets how loud the sound plays, 0–100 percent.
    pub fn set_volume(&self, tx: &Tx<'_>, volume: i64) -> Result<Self> {
        let mut errors = Errors::default();
        if !(0..=100).contains(&volume) {
            errors.add("volume", "must be between 0 and 100");
        }
        errors.into_result()?;
        tx.conn().execute_cached(
            "UPDATE notification_sounds SET volume=?,updated_at=? WHERE id=?",
            params![volume, tx.now(), self.id],
        )?;
        Self::find_for_user(tx.conn(), self.user_id, self.id)
    }

    pub fn destroy(&self, tx: &Tx<'_>) -> Result<()> {
        tx.conn()
            .execute_cached("DELETE FROM notification_sounds WHERE id=?", [self.id])?;
        Ok(())
    }
}
