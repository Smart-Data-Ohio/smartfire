//! Preservation verifier for `script/admin/verify-additive-sqlite-migration`.
use rusqlite::{
    Connection, OpenFlags,
    types::{Value, ValueRef},
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

type Object = (&'static str, &'static str);
const BOARDS_AND_WORK: &str = "20261229013000";

struct Retirement {
    version: &'static str,
    tables: &'static [&'static str],
    columns: &'static [Object],
    indexes: &'static [Object],
    foreign_keys: &'static [(&'static str, &'static str, &'static str)],
    triggers: &'static [Object],
}

const RETIREMENTS: &[Retirement] = &[
    Retirement {
        version: "20261228235000",
        tables: &[
            // Both foreign keys on this ledger point into the retired schema.
            "agent_exposures",
            "swarm_agent_epochs",
            "swarm_board_agents",
            "swarm_boards",
            "swarm_budget_entries",
            "swarm_budgets",
            "swarm_dependencies",
            "swarm_item_links",
            "swarm_item_payloads",
            "swarm_items",
            "swarm_leases",
            "swarm_output_counters",
            "swarm_receipts",
            "swarm_reports",
            "swarm_review_approvals",
            "swarm_task_attempts",
            "swarm_task_events",
            "swarm_tasks",
        ],
        columns: &[],
        indexes: &[],
        foreign_keys: &[],
        triggers: &[
            ("agents", "agents_personal_block_enrolled"),
            ("agents", "swarm_agent_authority_lost"),
            ("agents", "swarm_agent_deleted"),
            ("memberships", "swarm_membership_removed"),
            ("users", "swarm_user_authority_lost"),
        ],
    },
    Retirement {
        version: BOARDS_AND_WORK,
        tables: &[
            "board_sla_nudges",
            "board_sla_rules",
            "board_stale_digests",
            "board_tag_assignments",
            "board_tags",
            "thread_tags",
            "work_handoffs",
            "work_thread_events",
            "work_thread_links",
        ],
        columns: &[
            ("rooms", "tags_required"),
            ("rooms", "default_board_tag_id"),
            ("channel_threads", "result_markdown"),
            ("channel_threads", "result_updated_at"),
            ("channel_threads", "result_updated_by_id"),
            ("channel_threads", "run_url"),
            ("channel_threads", "work_owner_id"),
            ("channel_threads", "work_status"),
            ("channel_threads", "work_status_changed_at"),
            ("channel_threads", "client_post_id"),
            ("messages", "board_post_opener"),
            ("agents", "daily_board_post_cap"),
            ("agent_steps", "channel_thread_id"),
        ],
        indexes: &[
            (
                "channel_threads",
                "index_channel_threads_on_room_and_work_status_and_activity",
            ),
            ("channel_threads", "index_channel_threads_on_work_owner_id"),
            (
                "channel_threads",
                "index_channel_threads_on_room_creator_client_post_id",
            ),
            ("agent_steps", "index_agent_steps_on_channel_thread_id"),
        ],
        foreign_keys: &[
            ("channel_threads", "work_owner_id", "users"),
            ("rooms", "default_board_tag_id", "board_tags"),
        ],
        triggers: &[
            (
                "channel_threads",
                "activity_revision_channel_threads_insert",
            ),
            (
                "channel_threads",
                "activity_revision_channel_threads_update",
            ),
            (
                "channel_threads",
                "activity_revision_channel_threads_delete",
            ),
        ],
    },
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Input(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("{0}")]
    Mismatch(String),
}

/// Both inputs are opened read-only. Output follows our Ruby verifier's MATCH/ADDITIVE contract.
/// Only migrations applied between these snapshots can retire schema objects.
pub fn verify(before: &Path, after: &Path) -> Result<String, Error> {
    let before_meta = std::fs::metadata(before)?;
    let after_meta = std::fs::metadata(after)?;
    if !before_meta.is_file() || !after_meta.is_file() {
        return Err(Error::Input("inputs must be regular database files".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before_meta.dev() == after_meta.dev() && before_meta.ino() == after_meta.ino() {
            return Err(same_file());
        }
    }
    if std::fs::canonicalize(before)? == std::fs::canonicalize(after)? {
        return Err(same_file());
    }
    let before = readonly(before)?;
    let after = readonly(after)?;
    let mut output = String::new();
    let mut mismatches = 0;
    for (label, conn) in [("before", &before), ("after", &after)] {
        if rows(conn, "PRAGMA quick_check")? == [vec![Value::Text("ok".into())]] {
            output.push_str(&format!("{label}: integrity MATCH\n"));
        } else {
            mismatch(
                &mut output,
                &mut mismatches,
                label,
                "integrity check failed",
            );
        }
    }
    let before_tables = table_names(&before)?;
    let after_tables = table_names(&after)?;
    let before_versions = crate::schema::applied_versions(&before)?;
    let after_versions = crate::schema::applied_versions(&after)?;
    let retirements: Vec<_> = after_versions
        .difference(&before_versions)
        .filter(|_| !before_versions.is_empty())
        .filter_map(|version| RETIREMENTS.iter().find(|entry| entry.version == version))
        .collect();
    let drop_boards = retirements.iter().any(|r| r.version == BOARDS_AND_WORK);
    let mut preserved = 0;
    let mut additive_columns = 0;
    for table in &before_tables {
        if !after_tables.contains(table) {
            if retirements
                .iter()
                .any(|entry| entry.tables.contains(&table.as_str()))
            {
                let count: i64 = before.query_row(
                    &format!("SELECT count(*) FROM {}", quote(table)),
                    [],
                    |r| r.get(0),
                )?;
                output.push_str(&format!("{table}: retired (rows {count})\n"));
            } else {
                mismatch(&mut output, &mut mismatches, table, "table is missing");
            }
            continue;
        }
        preserved += 1;
        let mut columns = rows(&before, &format!("PRAGMA table_xinfo({})", quote(table)))?;
        let after_columns = rows(&after, &format!("PRAGMA table_xinfo({})", quote(table)))?;
        let original_count = columns.len();
        columns.retain(|column| {
            let Value::Text(name) = &column[1] else {
                return true;
            };
            !retirements
                .iter()
                .any(|r| r.columns.contains(&(table, name)))
                || after_columns.iter().any(|current| current[1] == column[1])
        });
        // Rebuilding or dropping a column shifts the cids in both xinfo pragmas.
        let shifted = columns.len() != original_count;
        let start = usize::from(shifted);
        let mut schema_matches = columns.iter().all(|column| {
            after_columns
                .iter()
                .any(|current| current[start..] == column[start..])
        });
        let mut retired_schema = shifted;
        let after_indexes = indexes(&after, table, shifted)?;
        for (name, signature) in indexes(&before, table, shifted)? {
            match after_indexes.get(&name) {
                Some(current) => schema_matches &= *current == signature,
                None if retirements
                    .iter()
                    .any(|r| r.indexes.contains(&(table, &name))) =>
                {
                    retired_schema = true;
                }
                None => schema_matches = false,
            }
        }
        let after_foreign_keys = foreign_keys(&after, table)?;
        for (key, count) in foreign_keys(&before, table)? {
            if let Some(current) = after_foreign_keys.get(&key) {
                schema_matches &= *current >= count;
            } else if let [column] = key.as_slice()
                && column.to.as_deref() == Some("id")
                && retirements.iter().any(|r| {
                    r.foreign_keys
                        .contains(&(table, &column.from, &column.target))
                })
                && !after_foreign_keys
                    .keys()
                    .flatten()
                    .any(|c| c.from == column.from)
            {
                retired_schema = true;
            } else {
                schema_matches = false;
            }
        }
        let after_triggers = triggers(&after, table)?;
        for (name, sql) in triggers(&before, table)? {
            let trigger = (table.as_str(), name.as_str());
            match after_triggers.get(&name) {
                Some(current)
                    if drop_boards
                        && matches!(
                            trigger,
                            (
                                "agent_grants",
                                "personal_agent_grant_insert" | "personal_agent_grant_update"
                            ) | ("agents", "personal_agent_kind_update")
                        ) =>
                {
                    let expected = sql.replace(",'manage_threads'", "");
                    schema_matches &= *current == expected;
                    retired_schema |= *current == expected && sql != expected;
                }
                Some(current) => schema_matches &= *current == sql,
                None if retirements.iter().any(|r| r.triggers.contains(&trigger)) => {
                    retired_schema = true;
                }
                None => schema_matches = false,
            }
        }
        if retired_schema {
            output.push_str(&format!("{table}: retired (schema)\n"));
        }
        if !schema_matches {
            mismatch(
                &mut output,
                &mut mismatches,
                table,
                "preexisting schema changed",
            );
        }
        let names = columns
            .iter()
            .map(|column| match &column[1] {
                Value::Text(name) => Ok(name.as_str()),
                _ => Err(Error::Input("invalid column metadata".into())),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let converts_boards = drop_boards
            && table == "rooms"
            && names.contains(&"type")
            && before.query_row(
                "SELECT EXISTS(SELECT 1 FROM rooms WHERE type='Rooms::Board')",
                [],
                |row| row.get::<_, bool>(0),
            )?;
        let select = |convert_boards: bool| {
            let projection = names
                .iter()
                .map(|&name| {
                    if convert_boards && name == "type" {
                        "CASE WHEN type = 'Rooms::Board' THEN 'Rooms::Closed' ELSE type END"
                            .to_owned()
                    } else {
                        quote(name)
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("SELECT {projection} FROM {}", quote(table))
        };
        let old_rows = fingerprints(&before, &select(converts_boards))?;
        let new_rows = fingerprints(&after, &select(false));
        let data_matches = new_rows.as_ref().is_ok_and(|new| old_rows == *new);
        if converts_boards && data_matches {
            output.push_str(&format!("{table}: retired (values)\n"));
        }
        if !data_matches {
            mismatch(
                &mut output,
                &mut mismatches,
                table,
                "preexisting row data changed",
            );
        }
        output.push_str(&format!(
            "{table}: rows {} -> {}, schema {}, data {}\n",
            old_rows.len(),
            new_rows.map(|rows| rows.len()).unwrap_or(0),
            verdict(schema_matches),
            verdict(data_matches)
        ));
        additive_columns += after_columns.len().saturating_sub(columns.len());
    }
    if mismatches == 0 {
        output.push_str(&format!(
            "MATCH: {preserved} preexisting tables preserved\nADDITIVE: {} tables, {additive_columns} columns\n",
            after_tables.iter().filter(|t| !before_tables.contains(t)).count()
        ));
        Ok(output)
    } else {
        output.push_str(&format!(
            "MISMATCH: {mismatches} preservation checks failed\n"
        ));
        Err(Error::Mismatch(output))
    }
}

pub fn readonly(path: &Path) -> Result<Connection, Error> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(std::time::Duration::from_millis(
        crate::schema::BUSY_TIMEOUT_MS,
    ))?;
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
fn same_file() -> Error {
    Error::Mismatch(
        "inputs: before and after must be separate database files MISMATCH\nMISMATCH: 1 preservation check failed\n"
            .into(),
    )
}
fn verdict(value: bool) -> &'static str {
    if value { "MATCH" } else { "MISMATCH" }
}
fn mismatch(output: &mut String, count: &mut usize, scope: &str, reason: &str) {
    *count += 1;
    output.push_str(&format!("{scope}: {reason} MISMATCH\n"));
}

fn rows(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<Vec<Value>>> {
    let mut stmt = conn.prepare(sql)?;
    let count = stmt.column_count();
    stmt.query_map([], |row| (0..count).map(|i| row.get(i)).collect())?
        .collect()
}

fn table_names(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    conn.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name NOT IN ('ar_internal_metadata', 'schema_migrations') ORDER BY name")?
        .query_map([], |r| r.get(0))?.collect()
}

fn indexes(
    conn: &Connection,
    table: &str,
    shifted: bool,
) -> rusqlite::Result<BTreeMap<String, Vec<Vec<Value>>>> {
    let mut signatures = BTreeMap::new();
    for row in rows(conn, &format!("PRAGMA index_list({})", quote(table)))? {
        let Value::Text(name) = &row[1] else { continue };
        let mut signature = vec![row[2..].to_vec()];
        for mut column in rows(conn, &format!("PRAGMA index_xinfo({})", quote(name)))? {
            if shifted && matches!(column[1], Value::Integer(cid) if cid >= 0) {
                column[1] = Value::Null;
            }
            signature.push(column);
        }
        signatures.insert(name.clone(), signature);
    }
    Ok(signatures)
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ForeignKeyColumn {
    seq: i64,
    target: String,
    from: String,
    to: Option<String>,
    on_update: String,
    on_delete: String,
    match_type: String,
}

fn foreign_keys(
    conn: &Connection,
    table: &str,
) -> rusqlite::Result<BTreeMap<Vec<ForeignKeyColumn>, usize>> {
    let mut groups: BTreeMap<i64, Vec<ForeignKeyColumn>> = BTreeMap::new();
    let mut stmt = conn.prepare(&format!("PRAGMA foreign_key_list({})", quote(table)))?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        groups
            .entry(row.get("id")?)
            .or_default()
            .push(ForeignKeyColumn {
                seq: row.get("seq")?,
                target: row.get("table")?,
                from: row.get("from")?,
                to: row.get("to")?,
                on_update: row.get("on_update")?,
                on_delete: row.get("on_delete")?,
                match_type: row.get("match")?,
            });
    }
    let mut counts = BTreeMap::new();
    for mut key in groups.into_values() {
        key.sort_by_key(|column| column.seq);
        *counts.entry(key).or_insert(0) += 1;
    }
    Ok(counts)
}

fn triggers(conn: &Connection, table: &str) -> rusqlite::Result<BTreeMap<String, String>> {
    conn.prepare("SELECT name, sql FROM sqlite_schema WHERE type='trigger' AND tbl_name=?")?
        .query_map([table], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

fn fingerprints(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<[u8; 32]>> {
    let mut stmt = conn.prepare(sql)?;
    let count = stmt.column_count();
    let mut digests: Vec<[u8; 32]> = stmt
        .query_map([], |row| {
            let mut digest = Sha256::new();
            for i in 0..count {
                // Matches the Ruby verifier's N/I/F/B/S + Q> length + typed bytes.
                let value = row.get_ref(i)?;
                let (tag, bytes): (u8, Vec<u8>) = match value {
                    ValueRef::Null => (b'N', Vec::new()),
                    ValueRef::Integer(n) => (b'I', n.to_be_bytes().to_vec()),
                    ValueRef::Real(n) => (b'F', n.to_be_bytes().to_vec()),
                    ValueRef::Text(bytes) => (b'S', bytes.to_vec()),
                    // Our pinned sqlite3 gem returns persisted BLOBs as String, not SQLite3::Blob.
                    // The Ruby verifier therefore fingerprints both TEXT and BLOB bytes as S.
                    ValueRef::Blob(bytes) => (b'S', bytes.to_vec()),
                };
                digest.update([tag]);
                digest.update((bytes.len() as u64).to_be_bytes());
                digest.update(bytes);
            }
            Ok(digest.finalize().into())
        })?
        .collect::<rusqlite::Result<_>>()?;
    digests.sort_unstable();
    Ok(digests)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Connection, SystemClock, schema};

    fn databases() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let before = dir.path().join("before.sqlite3");
        let after = dir.path().join("after.sqlite3");
        let mut conn = Connection::open(&before).unwrap();
        schema::prepare(&mut conn, "production", &SystemClock).unwrap();
        conn.execute_batch("CREATE TABLE ws18_data(id INTEGER PRIMARY KEY, text_value TEXT, blob_value BLOB, int_value INTEGER, float_value REAL); INSERT INTO ws18_data VALUES (1, 'preserve', X'00ff', 42, 1.25); CREATE INDEX ws18_index ON ws18_data(text_value); CREATE TRIGGER ws18_trigger AFTER INSERT ON ws18_data BEGIN SELECT 1; END;").unwrap();
        drop(conn);
        std::fs::copy(&before, &after).unwrap();
        (dir, before, after)
    }

    fn retirement() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let (dir, before, after) = databases();
        let conn = Connection::open(&before).unwrap();
        for migration in crate::migrations::catalog() {
            if matches!(
                migration.version.as_str(),
                "20261203033000" | "20261203083000"
            ) {
                conn.execute_batch(&migration.sql).unwrap();
            }
        }
        conn.execute(
            "DELETE FROM schema_migrations WHERE version='20261228235000'",
            [],
        )
        .unwrap();
        drop(conn);
        std::fs::copy(&before, &after).unwrap();
        let mut conn = Connection::open(&after).unwrap();
        assert_eq!(
            crate::migrations::migrate(&mut conn).unwrap(),
            ["20261228235000"]
        );
        (dir, before, after)
    }

    #[test]
    fn accepts_only_the_objects_retired_by_the_migration() {
        let (_dir, before, after) = retirement();
        let report = verify(&before, &after).unwrap();
        assert_eq!(report.matches(": retired (rows ").count(), 18);
        assert!(report.contains("ws18_data: rows 1 -> 1, schema MATCH, data MATCH"));
    }

    #[test]
    fn rejects_retirement_without_a_newly_applied_version() {
        let (_dir, before, after) = retirement();
        for (path, sql) in [
            (
                &before,
                "INSERT INTO schema_migrations VALUES ('20261228235000')",
            ),
            (
                &after,
                "DELETE FROM schema_migrations WHERE version='20261228235000'",
            ),
            (
                &before,
                "DELETE FROM schema_migrations WHERE version='20261228235000'",
            ),
            (
                &after,
                "INSERT INTO schema_migrations VALUES ('29990101000000')",
            ),
        ] {
            Connection::open(path).unwrap().execute(sql, []).unwrap();
            let Err(Error::Mismatch(report)) = verify(&before, &after) else {
                panic!("accepted retirement after {sql}");
            };
            assert!(report.contains("swarm_boards: table is missing"));
            assert!(report.contains("agents: preexisting schema changed"));
        }
    }

    #[test]
    fn retirement_still_checks_live_tables_and_their_triggers() {
        let (_dir, before, after) = retirement();
        Connection::open(&before)
            .unwrap()
            .execute_batch("CREATE TRIGGER keep_agent AFTER INSERT ON agents BEGIN SELECT 1; END;")
            .unwrap();
        Connection::open(&after)
            .unwrap()
            .execute_batch("DROP TABLE ws18_data;")
            .unwrap();
        let Err(Error::Mismatch(report)) = verify(&before, &after) else {
            panic!("accepted loss of a live table and trigger");
        };
        assert!(report.contains("ws18_data: table is missing"));
        assert!(report.contains("agents: preexisting schema changed"));
        assert!(report.contains("MISMATCH: 2 preservation checks failed"));
    }

    #[test]
    fn retired_objects_that_remain_must_still_match() {
        let (_dir, before, after) = retirement();
        Connection::open(&after)
            .unwrap()
            .execute_batch(
                "CREATE TABLE swarm_boards(id INTEGER);
                 CREATE TRIGGER swarm_agent_deleted AFTER DELETE ON agents BEGIN SELECT 1; END;",
            )
            .unwrap();
        let Err(Error::Mismatch(report)) = verify(&before, &after) else {
            panic!("accepted changes to retained objects");
        };
        assert!(report.contains("swarm_boards: preexisting schema changed"));
        assert!(report.contains("agents: preexisting schema changed"));
    }

    fn boards() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let before = dir.path().join("before.sqlite3");
        let after = dir.path().join("after.sqlite3");
        let catalog = crate::migrations::catalog();
        let index = catalog
            .iter()
            .position(|m| m.version == BOARDS_AND_WORK)
            .unwrap();
        let dump = schema::generate(&catalog[..index]).unwrap();
        let conn = Connection::open(&before).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        conn.execute_batch(&dump.schema_sql).unwrap();
        for version in dump.schema_migrations.lines() {
            conn.execute("INSERT INTO schema_migrations VALUES (?)", [version])
                .unwrap();
        }
        conn.execute_batch("
            INSERT INTO rooms(id,type,name,creator_id,created_at,updated_at,tags_required)
            VALUES (1,'Rooms::Board','Plans',1,1,1,1), (2,'Rooms::Open','General',1,1,1,0);
            INSERT INTO thread_tags(channel_thread_id,name,created_at,updated_at) VALUES (1,'blue',1,1);
            INSERT INTO agent_steps(agent_id,channel_thread_id,name,created_at,updated_at) VALUES (1,1,'old',1,1);
            UPDATE sqlite_sequence SET seq=99 WHERE name='rooms';
        ").unwrap();
        drop(conn);
        std::fs::copy(&before, &after).unwrap();
        let conn = Connection::open(&after).unwrap();
        conn.pragma_update(None, "foreign_keys", false).unwrap();
        conn.execute_batch(&catalog[index].sql).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations VALUES (?)",
            [BOARDS_AND_WORK],
        )
        .unwrap();
        (dir, before, after)
    }

    #[test]
    fn retires_board_data_and_converts_only_boards() {
        let (_dir, before, after) = boards();
        let report = verify(&before, &after).unwrap();
        assert_eq!(report.matches(": retired (rows ").count(), 9);
        assert!(report.contains("thread_tags: retired (rows 1)"));
        assert!(report.contains("agent_steps: rows 1 -> 1, schema MATCH, data MATCH"));
        assert!(report.contains("ADDITIVE: 0 tables, 0 columns"));
        let conn = Connection::open(&after).unwrap();
        assert_eq!(
            rows(&conn, "SELECT type FROM rooms ORDER BY id").unwrap(),
            [
                vec![Value::Text("Rooms::Closed".into())],
                vec![Value::Text("Rooms::Open".into())]
            ]
        );
        assert_eq!(
            rows(&conn, "SELECT seq FROM sqlite_sequence WHERE name='rooms'").unwrap(),
            [vec![Value::Integer(99)]]
        );
        assert!(matches!(verify(&after, &before), Err(Error::Mismatch(_))));
        let copy = after.with_extension("copy");
        std::fs::copy(&after, &copy).unwrap();
        for (left, right) in [(&after, &copy), (&copy, &after)] {
            assert!(!verify(left, right).unwrap().contains(": retired"));
        }
    }

    #[test]
    fn boards_retirement_is_scoped_to_new_versions_with_a_baseline() {
        let (_dir, before, after) = boards();
        for (path, sql) in [
            (
                &before,
                "INSERT INTO schema_migrations VALUES ('20261229013000')",
            ),
            (&before, "DROP TABLE schema_migrations"),
            (
                &after,
                "DELETE FROM schema_migrations WHERE version='20261229013000'",
            ),
        ] {
            Connection::open(path).unwrap().execute_batch(sql).unwrap();
            let Err(Error::Mismatch(report)) = verify(&before, &after) else {
                panic!("accepted {sql}")
            };
            assert!(report.contains("thread_tags: table is missing"));
            assert!(report.contains("rooms: preexisting schema changed"));
            assert!(!report.contains(": retired"));
        }
    }

    #[test]
    fn board_migration_cannot_lose_other_objects_or_change_retained_values() {
        let (_dir, before, after) = boards();
        for sql in [
            "DROP TABLE agent_steps",
            "ALTER TABLE rooms DROP COLUMN topic",
            "DROP INDEX index_rooms_on_inbound_email_token",
            "DROP TRIGGER channel_thread_visibility_valid",
            "DROP TRIGGER personal_agent_grant_update",
            "UPDATE rooms SET type='Rooms::Open' WHERE id=1",
            "UPDATE rooms SET type='Rooms::Closed' WHERE id=2",
            "UPDATE rooms SET name='changed'",
            "DELETE FROM agent_steps",
        ] {
            let copy = after.with_extension("copy");
            std::fs::copy(&after, &copy).unwrap();
            Connection::open(&copy).unwrap().execute_batch(sql).unwrap();
            assert!(
                matches!(verify(&before, &copy), Err(Error::Mismatch(_))),
                "accepted {sql}"
            );
        }
        for (path, definition) in [(&before, "REFERENCES users(id)"), (&after, "")] {
            Connection::open(path)
                .unwrap()
                .execute_batch(&format!(
                    "ALTER TABLE rooms ADD COLUMN extra INTEGER {definition}"
                ))
                .unwrap();
        }
        let Err(Error::Mismatch(report)) = verify(&before, &after) else {
            panic!("accepted foreign key loss")
        };
        assert!(report.contains("rooms: preexisting schema changed"));
    }

    #[test]
    fn retained_personal_agent_triggers_cannot_change_other_capabilities() {
        let (_dir, before, after) = boards();
        for (table, name) in [
            ("agent_grants", "personal_agent_grant_insert"),
            ("agents", "personal_agent_kind_update"),
        ] {
            let copy = after.with_extension("copy");
            std::fs::copy(&after, &copy).unwrap();
            let conn = Connection::open(&copy).unwrap();
            let sql = triggers(&conn, table).unwrap()[name].replace(",'react'", "");
            conn.execute_batch(&format!("DROP TRIGGER {name}; {sql}"))
                .unwrap();
            let Err(Error::Mismatch(report)) = verify(&before, &copy) else {
                panic!("accepted a second capability change to {name}");
            };
            assert!(report.contains(&format!("{table}: preexisting schema changed")));
        }
    }

    fn board_change(before_sql: &str, after_sql: &str) -> Result<String, Error> {
        let dir = tempfile::tempdir()?;
        let before = dir.path().join("before.sqlite3");
        let after = dir.path().join("after.sqlite3");
        for (path, sql) in [(&before, before_sql), (&after, after_sql)] {
            let conn = Connection::open(path)?;
            conn.execute_batch(
                "CREATE TABLE schema_migrations(version TEXT PRIMARY KEY);
                 INSERT INTO schema_migrations VALUES ('20261228235000');",
            )?;
            conn.execute_batch(sql)?;
        }
        Connection::open(&after)?.execute(
            "INSERT INTO schema_migrations VALUES (?)",
            [BOARDS_AND_WORK],
        )?;
        verify(&before, &after)
    }

    #[test]
    fn retained_work_owner_foreign_key_must_keep_its_delete_action() {
        let original = "CREATE TABLE channel_threads(work_owner_id INTEGER REFERENCES users(id));";
        let changed = "CREATE TABLE channel_threads(
            work_owner_id INTEGER REFERENCES users(id) ON DELETE SET NULL
        );";
        let Err(Error::Mismatch(report)) = board_change(original, changed) else {
            panic!("accepted a changed ON DELETE action");
        };
        assert!(report.contains("channel_threads: preexisting schema changed"));
        assert!(
            !board_change(original, original)
                .unwrap()
                .contains(": retired")
        );
    }

    #[test]
    fn shifted_column_must_keep_type_nullability_and_default() {
        let original =
            "CREATE TABLE rooms(tags_required INTEGER, name TEXT NOT NULL DEFAULT 'abc');";
        for definition in [
            "BLOB NOT NULL DEFAULT 'abc'",
            "TEXT DEFAULT 'abc'",
            "TEXT NOT NULL DEFAULT 'xyz'",
        ] {
            let changed = format!("CREATE TABLE rooms(name {definition});");
            let Err(Error::Mismatch(report)) = board_change(original, &changed) else {
                panic!("accepted retained column change to {definition}");
            };
            assert!(report.contains("rooms: preexisting schema changed"));
        }
    }

    #[test]
    fn reports_retirements_even_when_no_table_is_dropped() {
        for (original, changed) in [
            (
                "CREATE TABLE rooms(tags_required INTEGER, name TEXT);",
                "CREATE TABLE rooms(name TEXT);",
            ),
            (
                "CREATE TABLE agent_steps(channel_thread_id INTEGER);
                 CREATE INDEX index_agent_steps_on_channel_thread_id ON agent_steps(channel_thread_id);",
                "CREATE TABLE agent_steps(channel_thread_id INTEGER);",
            ),
            (
                "CREATE TABLE channel_threads(work_owner_id INTEGER REFERENCES users(id));",
                "CREATE TABLE channel_threads(work_owner_id INTEGER);",
            ),
            (
                "CREATE TABLE channel_threads(id INTEGER);
                 CREATE TRIGGER activity_revision_channel_threads_insert
                 AFTER INSERT ON channel_threads BEGIN SELECT 1; END;",
                "CREATE TABLE channel_threads(id INTEGER);",
            ),
            (
                "CREATE TABLE agent_grants(id INTEGER);
                 CREATE TRIGGER personal_agent_grant_insert BEFORE INSERT ON agent_grants
                 BEGIN SELECT 'react','manage_threads'; END;",
                "CREATE TABLE agent_grants(id INTEGER);
                 CREATE TRIGGER personal_agent_grant_insert BEFORE INSERT ON agent_grants
                 BEGIN SELECT 'react'; END;",
            ),
            (
                "CREATE TABLE rooms(type TEXT); INSERT INTO rooms VALUES('Rooms::Board');",
                "CREATE TABLE rooms(type TEXT); INSERT INTO rooms VALUES('Rooms::Closed');",
            ),
        ] {
            let report = board_change(original, changed).unwrap();
            assert!(report.contains(": retired"), "{original}\n{report}");
            assert!(report.ends_with(
                "MATCH: 1 preexisting tables preserved\nADDITIVE: 0 tables, 0 columns\n"
            ));
            assert!(!board_change(changed, changed).unwrap().contains(": retired"));
        }
    }

    #[test]
    fn accepts_additive_tables_columns_and_rails_metadata_changes() {
        let (_dir, before, after) = databases();
        Connection::open(&after).unwrap().execute_batch("ALTER TABLE ws18_data ADD COLUMN optional TEXT; CREATE TABLE ws18_new(id INTEGER); INSERT INTO schema_migrations VALUES ('29990101000000');").unwrap();
        let output = verify(&before, &after).unwrap();
        assert!(output.contains("MATCH:"));
        assert!(output.contains("ADDITIVE: 1 tables, 1 columns"));
    }

    #[test]
    fn rejects_table_column_index_trigger_and_row_loss() {
        for sql in [
            "DROP TABLE ws18_data;",
            "ALTER TABLE ws18_data DROP COLUMN blob_value;",
            "DROP INDEX ws18_index;",
            "DROP TRIGGER ws18_trigger;",
            "UPDATE ws18_data SET text_value='changed';",
            "DELETE FROM ws18_data;",
            "INSERT INTO ws18_data VALUES (2, 'extra', NULL, 0, 0.0);",
        ] {
            let (_dir, before, after) = databases();
            Connection::open(&after)
                .unwrap()
                .execute_batch(sql)
                .unwrap();
            assert!(verify(&before, &after).is_err(), "failed to reject {sql}");
        }
    }

    #[test]
    fn refuses_same_file_and_missing_database_without_creating_it() {
        let (_dir, before, after) = databases();
        assert!(verify(&before, &before).is_err());
        let alias = after.with_file_name("alias.sqlite3");
        std::fs::hard_link(&before, &alias).unwrap();
        assert!(verify(&before, &alias).is_err());
        let missing = after.with_file_name("missing.sqlite3");
        assert!(verify(&before, &missing).is_err());
        assert!(!missing.exists());
    }

    #[test]
    fn persisted_blob_and_text_bytes_share_the_reference_fingerprint() {
        let (_dir, before, after) = databases();
        Connection::open(&after)
            .unwrap()
            .execute_batch("UPDATE ws18_data SET blob_value=CAST(blob_value AS TEXT);")
            .unwrap();
        assert!(verify(&before, &after).is_ok());
    }

    #[test]
    fn foreign_keys_keep_grouping_actions_and_ignore_temporary_ids() {
        for (constraints, accepted) in [
            (
                "FOREIGN KEY (creator_id) REFERENCES users(id), FOREIGN KEY (message_id) REFERENCES messages(id)",
                true,
            ),
            (
                "FOREIGN KEY (creator_id) REFERENCES users(id) ON DELETE SET NULL",
                false,
            ),
            ("FOREIGN KEY (message_id) REFERENCES messages(id)", false),
        ] {
            let (_dir, before, after) = databases();
            for path in [&before, &after] {
                Connection::open(path).unwrap().execute_batch("CREATE TABLE ws18_children(id INTEGER PRIMARY KEY, creator_id INTEGER, message_id INTEGER, FOREIGN KEY(creator_id) REFERENCES users(id));").unwrap();
            }
            Connection::open(&after).unwrap().execute_batch(&format!("DROP TABLE ws18_children; CREATE TABLE ws18_children(id INTEGER PRIMARY KEY, creator_id INTEGER, message_id INTEGER, {constraints});")).unwrap();
            assert_eq!(verify(&before, &after).is_ok(), accepted, "{constraints}");
        }
        let (_dir, before, after) = databases();
        Connection::open(&before).unwrap().execute_batch("CREATE TABLE ws18_children(a INTEGER, b INTEGER, FOREIGN KEY(a,b) REFERENCES users(id,email_address));").unwrap();
        Connection::open(&after).unwrap().execute_batch("CREATE TABLE ws18_children(a INTEGER, b INTEGER, FOREIGN KEY(a) REFERENCES users(id), FOREIGN KEY(b) REFERENCES users(email_address));").unwrap();
        assert!(verify(&before, &after).is_err());
    }
}
