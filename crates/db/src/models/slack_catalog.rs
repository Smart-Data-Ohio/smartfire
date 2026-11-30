use super::slack::SlackConnection;
use crate::{Connection, Error, Result, Timestamp, Tx};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlackTimeWindow {
    OneWeek,
    OneMonth,
    TwoMonths,
    ThreeMonths,
    SixMonths,
}

impl SlackTimeWindow {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OneWeek => "1w",
            Self::OneMonth => "1m",
            Self::TwoMonths => "2m",
            Self::ThreeMonths => "3m",
            Self::SixMonths => "6m",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "1w" => Some(Self::OneWeek),
            "1m" => Some(Self::OneMonth),
            "2m" => Some(Self::TwoMonths),
            "3m" => Some(Self::ThreeMonths),
            "6m" => Some(Self::SixMonths),
            _ => None,
        }
    }

    pub fn oldest_timestamp(self, now: Timestamp) -> Timestamp {
        let span = match self {
            Self::OneWeek => jiff::Span::new().days(7),
            Self::OneMonth => jiff::Span::new().months(1),
            Self::TwoMonths => jiff::Span::new().months(2),
            Self::ThreeMonths => jiff::Span::new().months(3),
            Self::SixMonths => jiff::Span::new().months(6),
        };
        let oldest = now
            .jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .checked_sub(span)
            .expect("Slack import date within the UTC calendar");
        Timestamp::from_jiff(oldest.timestamp())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogKind {
    Workspace,
    Personal,
}

impl CatalogKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Personal => "personal",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl ScanStatus {
    fn parse(value: String) -> rusqlite::Result<Self> {
        match value.as_str() {
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CatalogConversation {
    pub id: String,
    pub name: String,
    pub is_im: bool,
    pub is_mpim: bool,
    pub is_private: bool,
    pub num_members: Option<i64>,
    pub user: Option<String>,
    pub member_ids: Vec<String>,
    pub self_dm: bool,
    pub last_message_at: String,
}

impl CatalogConversation {
    pub fn key(&self, viewer: i64) -> String {
        if self.self_dm {
            format!("notes:{viewer}:{}", self.id)
        } else {
            self.id.clone()
        }
    }
}

#[derive(Debug)]
pub struct SlackCatalogScan {
    pub id: i64,
    pub status: ScanStatus,
    pub include_private: bool,
    pub progress: ScanProgress,
    pub active_count: i64,
    pub error: Option<String>,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

#[derive(Clone, Debug, Default)]
pub struct ScanProgress {
    pub checked_count: i64,
    pub total_count: i64,
    pub skipped_empty: i64,
    pub skipped_stale: i64,
    pub items: Vec<CatalogConversation>,
}

impl SlackCatalogScan {
    pub fn latest(
        conn: &Connection,
        grant: &SlackConnection,
        kind: CatalogKind,
    ) -> Result<Option<Self>> {
        Ok(conn.query_row(
            "SELECT id,status,include_private,checked_count,total_count,skipped_empty,skipped_stale,
                    CASE WHEN status='completed' THEN items END,error,started_at,finished_at,json_array_length(items)
             FROM slack_catalog_scans WHERE slack_workspace_id=? AND user_id=? AND kind=?
                AND slack_connection_id=? ORDER BY id DESC LIMIT 1",
            params![grant.slack_workspace_id, grant.user_id, kind.as_str(), grant.id],
            |row| {
                let items = match row.get::<_, Option<String>>(7)? {
                    Some(items) => serde_json::from_str(&items).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(error))
                    })?,
                    None => vec![],
                };
                Ok(Self {
                    id: row.get(0)?,
                    status: ScanStatus::parse(row.get(1)?)?,
                    include_private: row.get(2)?,
                    progress: ScanProgress {
                        checked_count: row.get(3)?,
                        total_count: row.get(4)?,
                        skipped_empty: row.get(5)?,
                        skipped_stale: row.get(6)?,
                        items,
                    },
                    error: row.get(8)?,
                    started_at: row.get(9)?,
                    finished_at: row.get(10)?,
                    active_count: row.get(11)?,
                })
            },
        ).optional()?)
    }

    pub fn sweep(tx: &Tx<'_>) -> Result<Vec<i64>> {
        let now = tx.now();
        let mut stmt = tx.conn().prepare(
            "UPDATE slack_catalog_scans SET status='failed',error='Scan stopped responding. Start a new scan.',finished_at=?,updated_at=?
             WHERE status='running' AND updated_at<? RETURNING id",
        )?;
        Ok(stmt
            .query_map(
                params![now, now, now.ago(jiff::SignedDuration::from_secs(300))],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn cancel(tx: &Tx<'_>, grant: &SlackConnection, kind: CatalogKind) -> Result<Vec<i64>> {
        let mut stmt = tx.conn().prepare(
            "UPDATE slack_catalog_scans SET status='cancelled',finished_at=?,updated_at=?
             WHERE slack_workspace_id=? AND user_id=? AND kind=? AND status='running' RETURNING id",
        )?;
        Ok(stmt
            .query_map(
                params![
                    tx.now(),
                    tx.now(),
                    grant.slack_workspace_id,
                    grant.user_id,
                    kind.as_str()
                ],
                |row| row.get(0),
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn create(
        tx: &Tx<'_>,
        grant: &SlackConnection,
        kind: CatalogKind,
        include_private: bool,
    ) -> Result<i64> {
        Ok(tx.conn().query_row(
            "INSERT INTO slack_catalog_scans (slack_workspace_id,slack_connection_id,user_id,kind,include_private,started_at,created_at,updated_at)
             VALUES (?,?,?,?,?,?,?,?) RETURNING id",
            params![grant.slack_workspace_id, grant.id, grant.user_id, kind.as_str(),
                include_private, tx.now(), tx.now(), tx.now()],
            |row| row.get(0),
        )?)
    }

    pub fn running(tx: &Tx<'_>, id: i64, grant: &SlackConnection) -> Result<bool> {
        Ok(tx.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM slack_catalog_scans s JOIN slack_connections c ON c.id=s.slack_connection_id
             WHERE s.id=? AND s.status='running' AND c.id=? AND c.updated_at=? AND c.disconnected_reason IS NULL)",
            params![id, grant.id, grant.updated_at], |row| row.get(0),
        )?)
    }

    pub fn touch_heartbeat(tx: &Tx<'_>, id: i64) -> Result<()> {
        tx.conn().execute(
            "UPDATE slack_catalog_scans SET updated_at=? WHERE id=? AND status='running'",
            params![tx.now(), id],
        )?;
        Ok(())
    }

    pub fn persist(tx: &Tx<'_>, id: i64, progress: &ScanProgress, complete: bool) -> Result<()> {
        let items =
            serde_json::to_string(&progress.items).map_err(|e| Error::Other(e.to_string()))?;
        tx.conn().execute(
            "UPDATE slack_catalog_scans SET checked_count=?,total_count=?,skipped_empty=?,skipped_stale=?,items=?,
             status=?,finished_at=?,updated_at=? WHERE id=? AND status='running'",
            params![progress.checked_count, progress.total_count, progress.skipped_empty, progress.skipped_stale,
                items, if complete { "completed" } else { "running" }, complete.then(|| tx.now()), tx.now(), id],
        )?;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct SlackWorkspaceUser {
    pub slack_user_id: String,
    pub display_name: String,
    pub email: Option<String>,
    pub is_bot: bool,
    pub is_deleted: bool,
    pub is_restricted: bool,
    pub raw_json: String,
}

pub struct SlackWorkspaceProfile {
    pub slack_user_id: String,
    pub display_name: String,
    pub email: Option<String>,
    pub is_bot: bool,
    pub is_deleted: bool,
}

impl SlackWorkspaceUser {
    pub fn list(conn: &Connection, workspace: i64, since: Option<Timestamp>) -> Result<Vec<Self>> {
        let mut stmt = conn.prepare(
            "SELECT slack_user_id,display_name,email,is_bot,is_deleted,is_restricted,raw_json
             FROM slack_workspace_users WHERE slack_workspace_id=? AND (? IS NULL OR synced_at>=?)",
        )?;
        Ok(stmt
            .query_map(params![workspace, since, since], |row| {
                Ok(Self {
                    slack_user_id: row.get(0)?,
                    display_name: row.get(1)?,
                    email: row.get(2)?,
                    is_bot: row.get(3)?,
                    is_deleted: row.get(4)?,
                    is_restricted: row.get(5)?,
                    raw_json: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn list_for_ids(
        conn: &Connection,
        workspace: i64,
        ids: &[&str],
    ) -> Result<Vec<SlackWorkspaceProfile>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        let ids = serde_json::to_string(ids).expect("string keys serialize");
        let mut stmt = conn.prepare_cached(
            "SELECT slack_user_id,display_name,email,is_bot,is_deleted
             FROM slack_workspace_users WHERE slack_workspace_id=?
               AND slack_user_id IN (SELECT value FROM json_each(?))",
        )?;
        Ok(stmt
            .query_map(params![workspace, ids], |row| {
                Ok(SlackWorkspaceProfile {
                    slack_user_id: row.get(0)?,
                    display_name: row.get(1)?,
                    email: row.get(2)?,
                    is_bot: row.get(3)?,
                    is_deleted: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn replace(tx: &Tx<'_>, workspace: i64, users: &[Self]) -> Result<()> {
        tx.conn().execute(
            "DELETE FROM slack_workspace_users WHERE slack_workspace_id=?",
            [workspace],
        )?;
        Self::upsert(tx, workspace, users)
    }

    pub fn upsert(tx: &Tx<'_>, workspace: i64, users: &[Self]) -> Result<()> {
        let now = tx.now();
        let mut stmt = tx.conn().prepare(
            "INSERT INTO slack_workspace_users (slack_workspace_id,slack_user_id,display_name,email,is_bot,is_deleted,is_restricted,raw_json,synced_at)
             VALUES (?,?,?,?,?,?,?,?,?) ON CONFLICT(slack_workspace_id,slack_user_id) DO UPDATE SET
             display_name=excluded.display_name,email=excluded.email,is_bot=excluded.is_bot,is_deleted=excluded.is_deleted,
             is_restricted=excluded.is_restricted,raw_json=excluded.raw_json,synced_at=excluded.synced_at",
        )?;
        for user in users {
            stmt.execute(params![
                workspace,
                user.slack_user_id,
                user.display_name,
                user.email,
                user.is_bot,
                user.is_deleted,
                user.is_restricted,
                user.raw_json,
                now
            ])?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct SlackImportCoverage {
    pub room_id: i64,
    pub room_name: String,
    pub action: String,
    pub window_preset: SlackTimeWindow,
    pub oldest_ts: f64,
    pub newest_ts: f64,
    pub imported_by: String,
    pub imported_by_self: bool,
    pub imported_at: Timestamp,
    pub run_id: i64,
}

impl SlackImportCoverage {
    pub fn summary_for_keys(
        conn: &Connection,
        workspace: i64,
        viewer: i64,
        keys: &[String],
    ) -> Result<HashMap<String, Self>> {
        Self::summary(conn, workspace, viewer, keys, false)
    }

    pub fn summary_for_member_keys(
        conn: &Connection,
        workspace: i64,
        viewer: i64,
        keys: &[String],
    ) -> Result<HashMap<String, Self>> {
        Self::summary(conn, workspace, viewer, keys, true)
    }

    fn summary(
        conn: &Connection,
        workspace: i64,
        viewer: i64,
        keys: &[String],
        require_membership: bool,
    ) -> Result<HashMap<String, Self>> {
        let keys = serde_json::to_string(keys).expect("string keys serialize");
        let mut stmt = conn.prepare(
            "WITH visible AS (
                SELECT c.*, COALESCE(NULLIF(TRIM(r.name),''), '') AS room_name,
                    COALESCE(NULLIF(TRIM(u.nickname),''), u.name) AS importer
                FROM slack_import_coverages c
                JOIN slack_imports i ON i.id=c.slack_import_id
                JOIN rooms r ON r.id=c.room_id JOIN users u ON u.id=c.imported_by_user_id
                WHERE c.slack_workspace_id=? AND c.conversation_key IN (SELECT value FROM json_each(?))
                  AND i.status='completed' AND r.deleted_at IS NULL
                  AND (c.conversation_key NOT LIKE 'notes:%' OR c.imported_by_user_id=?)
                  AND (NOT ? OR EXISTS (SELECT 1 FROM memberships m WHERE m.room_id=r.id AND m.user_id=?))
            ), ranked AS (
                SELECT *, ROW_NUMBER() OVER (PARTITION BY conversation_key ORDER BY created_at DESC, id DESC) AS latest,
                    FIRST_VALUE(window_preset) OVER (
                        PARTITION BY conversation_key ORDER BY CASE window_preset
                            WHEN '6m' THEN 5 WHEN '3m' THEN 4 WHEN '2m' THEN 3 WHEN '1m' THEN 2 ELSE 1 END DESC
                    ) AS widest_preset,
                    MIN(oldest_ts) OVER (PARTITION BY conversation_key) AS covered_oldest,
                    MAX(newest_ts) OVER (PARTITION BY conversation_key) AS covered_newest
                FROM visible
            )
            SELECT conversation_key,room_id,room_name,action,widest_preset,covered_oldest,covered_newest,
                importer,imported_by_user_id,created_at,slack_import_id FROM ranked WHERE latest=1",
        )?;
        Ok(stmt
            .query_map(
                params![workspace, keys, viewer, require_membership, viewer],
                |row| {
                    let preset: String = row.get(4)?;
                    Ok((
                        row.get(0)?,
                        Self {
                            room_id: row.get(1)?,
                            room_name: row.get(2)?,
                            action: row.get(3)?,
                            window_preset: SlackTimeWindow::parse(&preset)
                                .ok_or(rusqlite::Error::InvalidQuery)?,
                            oldest_ts: row.get(5)?,
                            newest_ts: row.get(6)?,
                            imported_by: row.get(7)?,
                            imported_by_self: row.get::<_, i64>(8)? == viewer,
                            imported_at: row.get(9)?,
                            run_id: row.get(10)?,
                        },
                    ))
                },
            )?
            .collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_use_utc_calendar_months_and_clamp_month_ends() {
        let now = Timestamp::from_jiff("2026-08-31T12:34:56.123456Z".parse().unwrap());
        for (name, expected) in [
            ("1w", "2026-08-24T12:34:56.123456Z"),
            ("1m", "2026-07-31T12:34:56.123456Z"),
            ("2m", "2026-06-30T12:34:56.123456Z"),
            ("3m", "2026-05-31T12:34:56.123456Z"),
            ("6m", "2026-02-28T12:34:56.123456Z"),
        ] {
            let window = SlackTimeWindow::parse(name).unwrap();
            assert_eq!(window.as_str(), name);
            assert_eq!(
                window.oldest_timestamp(now).jiff(),
                expected.parse().unwrap()
            );
        }
    }
}
