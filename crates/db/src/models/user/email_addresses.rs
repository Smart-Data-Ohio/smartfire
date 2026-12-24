//! Confirmed addresses attached to a user. The primary address lives on users.
use std::collections::{HashMap, HashSet};

use rails_compat::email_address_confirmation::ConfirmationCursor;
use rusqlite::{Connection, Row, params};

use crate::sql::{CachedStatements, query_all, query_one};
use crate::{Error, Result, Timestamp, Tx, User};

use super::slack_placeholder::{
    claim_slack_placeholder, has_active_slack_import, is_unclaimed_slack_placeholder,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailAddress {
    pub id: i64,
    pub email_address: String,
    pub created_at: Timestamp,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Confirmation {
    Added,
    AddedAndClaimed { placeholder_id: i64 },
    AlreadyLinked,
    Taken,
    LimitReached,
    ImportInProgress,
}

enum PrimaryClaim {
    Free,
    Placeholder(i64),
    Taken,
}

#[derive(Debug)]
pub enum ExternalEmailMatch {
    Existing(Vec<User>),
    Taken,
}

const MAX_SECONDARIES: i64 = 10;

impl EmailAddress {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            email_address: row.get("email_address")?,
            created_at: row.get("created_at")?,
        })
    }

    pub fn for_user(conn: &Connection, user_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            "SELECT * FROM user_email_addresses WHERE user_id = ? ORDER BY id",
            [user_id],
            Self::from_row,
        )
    }

    pub fn by_address(conn: &Connection, address: &str) -> Result<Option<(i64, Self)>> {
        let normalized = normalize(address);
        let mut query = conn.prepare_cached("SELECT * FROM user_email_addresses ORDER BY id")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let email: String = row.get("email_address")?;
            if normalize(&email) == normalized {
                return Ok(Some((row.get("user_id")?, Self::from_row(row)?)));
            }
        }
        Ok(None)
    }

    pub fn find_owned(conn: &Connection, user_id: i64, id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            "SELECT * FROM user_email_addresses WHERE user_id = ? AND id = ?",
            params![user_id, id],
            Self::from_row,
        )
    }

    pub fn remove(tx: &Tx<'_>, user_id: i64, id: i64) -> Result<Option<Self>> {
        query_one(
            tx.conn(),
            "DELETE FROM user_email_addresses WHERE user_id = ? AND id = ? RETURNING *",
            params![user_id, id],
            Self::from_row,
        )
    }

    pub fn confirmation_cursor(conn: &Connection) -> Result<ConfirmationCursor> {
        Ok(conn.query_row_cached(
            "SELECT coalesce((SELECT max(id) FROM audit_logs), 0),
                    coalesce((SELECT max(id) FROM email_address_deactivations), 0)",
            [],
            |row| {
                Ok(ConfirmationCursor {
                    audit_id: row.get(0)?,
                    deactivation_id: row.get(1)?,
                })
            },
        )?)
    }

    /// A release retires older requests for its address, even from a previous owner.
    pub fn confirmation_retired(
        conn: &Connection,
        user_id: i64,
        address: &str,
        cursor: ConfirmationCursor,
    ) -> Result<bool> {
        let normalized = normalize(address);
        let deactivated: bool = conn.query_row_cached(
            "SELECT EXISTS (
               SELECT 1 FROM email_address_deactivations
               WHERE id > ?1 AND (user_id = ?2 OR ?3 IN (SELECT value FROM json_each(released_addresses)))
             )",
            params![cursor.deactivation_id, user_id, normalized],
            |row| row.get(0),
        )?;
        if deactivated {
            return Ok(true);
        }
        // Older releases can also be recorded in the audit log's deactivation details.
        let mut query = conn.prepare_cached(
            "SELECT action = 'user.deactivate' AND target_id IS ?1, CASE action
                      WHEN 'user.email_address.remove' THEN json_extract(details, '$.email_address')
                      WHEN 'user.email.change' THEN json_extract(details, '$.email_address.before')
                      WHEN 'user.deactivate' THEN released.value
                    END
             FROM audit_logs
             LEFT JOIN json_each(CASE WHEN action = 'user.deactivate'
                  THEN json_extract(details, '$.released_email_addresses') END) AS released
             WHERE audit_logs.id > ?2 AND target_type = 'User'
               AND action IN ('user.email_address.remove', 'user.email.change', 'user.deactivate')",
        )?;
        let mut rows = query.query(params![user_id, cursor.audit_id])?;
        while let Some(row) = rows.next()? {
            let owner_deactivated: bool = row.get(0)?;
            let removed: Option<String> = row.get(1)?;
            if owner_deactivated || removed.is_some_and(|address| normalize(&address) == normalized)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether something other than the member's own word ties this address to them: a mail
    /// confirmation, their Google sign-in, an administrator allowing the address, or the Slack
    /// directory their imported account came from. An address typed at sign-up or in the profile
    /// is unproven until one of these happens.
    pub fn ownership_proven(conn: &Connection, user_id: i64, address: &str) -> Result<bool> {
        let normalized = normalize(address);
        let proven = query_all(
            conn,
            "SELECT email_address FROM user_email_addresses WHERE user_id = ?1
             UNION ALL
             SELECT email FROM google_identities WHERE user_id = ?1
             UNION ALL
             SELECT email_address FROM users
             WHERE id = ?1 AND email_address IS NOT NULL AND email_self_changed_at IS NULL
               AND (google_email_link_allowed
                    OR EXISTS (SELECT 1 FROM slack_import_records
                               WHERE slack_kind = 'user' AND record_type = 'User'
                                 AND record_id = ?1 AND created_record = 1))",
            [user_id],
            |row| row.get::<_, String>(0),
        )?;
        if proven.iter().any(|known| normalize(known) == normalized) {
            return Ok(true);
        }
        // Making a confirmed address primary leaves its confirmation only in the audit log.
        let primary = User::find_by_id(conn, user_id)?.and_then(|user| user.email_address);
        if primary.is_none_or(|primary| normalize(&primary) != normalized) {
            return Ok(false);
        }
        let confirmed = query_all(
            conn,
            "SELECT id, json_extract(details, '$.email_address') FROM audit_logs
             WHERE target_type = 'User' AND target_id = ? AND action = 'user.email_address.add'
             ORDER BY id DESC",
            [user_id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
        )?
        .into_iter()
        .find(|(_, added)| {
            added
                .as_deref()
                .is_some_and(|added| normalize(added) == normalized)
        });
        let Some((audit_id, _)) = confirmed else {
            return Ok(false);
        };
        // The log has everything that took the address from this member since. The separate list
        // of deactivations can't be ordered against it, and may hold an earlier owner's release.
        let cursor = ConfirmationCursor {
            audit_id,
            deactivation_id: i64::MAX,
        };
        Ok(!Self::confirmation_retired(conn, user_id, address, cursor)?)
    }

    pub fn is_available(conn: &Connection, address: &str) -> Result<bool> {
        Ok(!primary_conflict_for_secondary(conn, address, None)?
            && Self::by_address(conn, address)?.is_none())
    }

    /// A confirmation email can prove ownership of an unclaimed Slack address.
    pub fn is_available_for(conn: &Connection, user_id: i64, address: &str) -> Result<bool> {
        Ok(Self::by_address(conn, address)?.is_none()
            && !matches!(primary_claim(conn, user_id, address)?, PrimaryClaim::Taken))
    }

    /// The immediate writer transaction serializes claims against primary and secondary writes.
    pub fn confirm(tx: &mut Tx<'_>, user: &User, address: &str) -> Result<Confirmation> {
        let address = address.trim();
        if let Some((owner, _)) = Self::by_address(tx.conn(), address)? {
            return Ok(if owner == user.id {
                Confirmation::AlreadyLinked
            } else {
                Confirmation::Taken
            });
        }
        if user
            .email_address
            .as_deref()
            .is_some_and(|primary| normalize(primary) == normalize(address))
        {
            return Ok(Confirmation::AlreadyLinked);
        }
        let primary = primary_claim(tx.conn(), user.id, address)?;
        if matches!(primary, PrimaryClaim::Taken) {
            return Ok(Confirmation::Taken);
        }
        let count: i64 = tx.conn().query_row_cached(
            "SELECT count(*) FROM user_email_addresses WHERE user_id = ?",
            [user.id],
            |row| row.get(0),
        )?;
        if count >= MAX_SECONDARIES {
            return Ok(Confirmation::LimitReached);
        }
        let result = if let PrimaryClaim::Placeholder(placeholder_id) = primary {
            if has_active_slack_import(tx.conn(), None)? {
                return Ok(Confirmation::ImportInProgress);
            }
            let placeholder = User::find(tx.conn(), placeholder_id)?;
            claim_slack_placeholder(tx, user, &placeholder)?;
            Confirmation::AddedAndClaimed { placeholder_id }
        } else {
            Confirmation::Added
        };
        let now = tx.now();
        tx.conn().execute_cached(
            "INSERT INTO user_email_addresses (user_id, email_address, created_at, updated_at)
             VALUES (?, ?, ?, ?)",
            params![user.id, address, now, now],
        )?;
        Ok(result)
    }
}

pub(super) fn record_deactivation(
    tx: &Tx<'_>,
    user_id: i64,
    released_addresses: &[String],
) -> Result<()> {
    let addresses: Vec<_> = released_addresses
        .iter()
        .map(|address| normalize(address))
        .collect();
    tx.conn().execute_cached(
        "INSERT INTO email_address_deactivations (user_id, released_addresses) VALUES (?, ?)",
        params![user_id, serde_json::json!(addresses).to_string()],
    )?;
    Ok(())
}

/// Primary writes retain SQLite's ASCII comparison between primary addresses.
pub(super) fn primary_conflict(
    conn: &Connection,
    address: &str,
    except: Option<i64>,
) -> Result<bool> {
    // SQLite's trim defaults to ASCII space. Use the same whitespace as str::trim.
    const WHITESPACE: &str = concat!(
        "\t\n\x0b\x0c\r \u{85}\u{a0}\u{1680}",
        "\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}",
        "\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}",
    );
    Ok(conn.query_row_cached(
        "SELECT EXISTS (
            SELECT 1 FROM users WHERE trim(email_address, ?3) = ?1 COLLATE NOCASE
            AND (?2 IS NULL OR id != ?2)
        )",
        params![address.trim(), except, WHITESPACE],
        |row| row.get(0),
    )?)
}

/// Secondary claims must also be unambiguous under password-reset matching.
pub(super) fn primary_conflict_for_secondary(
    conn: &Connection,
    address: &str,
    except: Option<i64>,
) -> Result<bool> {
    Ok(!primary_matches(conn, address, except, 1)?.is_empty())
}

fn primary_claim(conn: &Connection, user_id: i64, address: &str) -> Result<PrimaryClaim> {
    let matches = primary_matches(conn, address, None, 2)?;
    Ok(match matches.as_slice() {
        [] => PrimaryClaim::Free,
        &[id] if id != user_id && is_unclaimed_slack_placeholder(conn, id)? => {
            PrimaryClaim::Placeholder(id)
        }
        _ => PrimaryClaim::Taken,
    })
}

fn primary_matches(
    conn: &Connection,
    address: &str,
    except: Option<i64>,
    limit: usize,
) -> Result<Vec<i64>> {
    let normalized = normalize(address);
    let mut query = conn.prepare_cached(
        "SELECT id, email_address FROM users
         WHERE email_address IS NOT NULL AND (?1 IS NULL OR id != ?1)",
    )?;
    let mut rows = query.query([except])?;
    let mut matches = Vec::new();
    while let Some(row) = rows.next()? {
        if normalize(&row.get::<_, String>(1)?) == normalized {
            matches.push(row.get(0)?);
            if matches.len() == limit {
                break;
            }
        }
    }
    Ok(matches)
}

pub(super) fn invalid_primary(message: &str) -> Error {
    let mut errors = crate::Errors::default();
    errors.add("email_address", message);
    Error::RecordInvalid(errors)
}

/// Returns the linked row id if the submitted address is already a secondary of this user.
pub(super) fn check_primary(tx: &Tx<'_>, owner: Option<i64>, address: &str) -> Result<Option<i64>> {
    let linked = EmailAddress::by_address(tx.conn(), address)?;
    if primary_conflict(tx.conn(), address, owner)?
        || linked.as_ref().is_some_and(|(id, _)| Some(*id) != owner)
    {
        // The existing callers handle the same uniqueness error as the primary column's index.
        return Err(Error::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE),
            Some("UNIQUE constraint failed: users.email_address".into()),
        )));
    }
    Ok(linked.map(|(_, secondary)| secondary.id))
}

/// Address comparisons ignore Unicode whitespace and the NUL padding stripped by Rails.
pub fn trim(address: &str) -> &str {
    address.trim_matches(|c: char| c.is_whitespace() || c == '\0')
}

/// Shared by address claims, password sign-in, reset delivery, and the per-inbox request limit.
pub fn normalize(address: &str) -> String {
    let address = trim(address);
    if address.is_ascii() {
        address.to_ascii_lowercase()
    } else {
        rails_compat::unicode::fold(address)
    }
}

/// Use the provider's legacy lookup key for primaries and compare the original spelling for
/// secondaries. The broader address-claim fold can block provisioning but can't match a user.
pub fn match_external_addresses(
    conn: &Connection,
    addresses: &[&str],
    primary_key: impl Fn(&str) -> String,
) -> Result<HashMap<String, ExternalEmailMatch>> {
    if addresses.is_empty() {
        return Ok(HashMap::new());
    }
    let keys: Vec<_> = addresses
        .iter()
        .map(|&address| {
            (
                address,
                primary_key(address),
                trim(address).to_ascii_lowercase(),
                normalize(address),
            )
        })
        .collect();
    let primary_keys: HashSet<_> = keys.iter().map(|(_, key, _, _)| key.as_str()).collect();
    let secondary_keys: HashSet<_> = keys.iter().map(|(_, _, key, _)| key.as_str()).collect();
    let collision_keys: HashSet<_> = keys.iter().map(|(_, _, _, key)| key.as_str()).collect();

    let mut query = conn.prepare_cached(
        "SELECT users.*, users.email_address AS matched_address, LOWER(users.email_address) AS primary_key
         FROM users WHERE users.email_address IS NOT NULL
         UNION ALL
         SELECT users.*, link.email_address AS matched_address, NULL AS primary_key
         FROM user_email_addresses link JOIN users ON users.id = link.user_id
         ORDER BY id",
    )?;
    let mut rows = query.query([])?;
    let mut primaries = HashMap::<_, Vec<_>>::new();
    let mut secondaries = HashMap::new();
    let mut taken = HashSet::new();
    while let Some(row) = rows.next()? {
        let address: String = row.get("matched_address")?;
        let folded = normalize(&address);
        if collision_keys.contains(folded.as_str()) {
            taken.insert(folded);
        }
        if let Some(key) = row.get::<_, Option<String>>("primary_key")? {
            if primary_keys.contains(key.as_str()) {
                primaries.entry(key).or_default().push(User::from_row(row)?);
            }
        } else {
            let key = trim(&address).to_ascii_lowercase();
            if secondary_keys.contains(key.as_str()) {
                secondaries.insert(key, User::from_row(row)?);
            }
        }
    }

    Ok(keys
        .into_iter()
        .filter_map(|(address, primary, secondary, folded)| {
            let outcome = if let Some(users) = primaries.get(&primary) {
                ExternalEmailMatch::Existing(users.clone())
            } else if let Some(user) = secondaries.get(&secondary) {
                ExternalEmailMatch::Existing(vec![user.clone()])
            } else if taken.contains(&folded) {
                ExternalEmailMatch::Taken
            } else {
                return None;
            };
            Some((address.to_owned(), outcome))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewUser, UserChanges, tests::TestDb};

    fn create(tx: &mut Tx<'_>, address: &str) -> Result<User> {
        User::create(
            tx,
            NewUser {
                name: "Member".into(),
                email_address: Some(address.into()),
                ..Default::default()
            },
        )
    }

    #[test]
    fn uniqueness_covers_both_sources_in_both_directions() {
        let db = TestDb::new();
        db.write(|tx| {
            let first = create(tx, "\u{a0} Primary@Example.test\t")?;
            let mut second = create(tx, "other@example.test")?;
            assert_eq!(
                EmailAddress::confirm(tx, &second, "PRIMARY@example.test")?,
                Confirmation::Taken
            );
            assert!(
                create(tx, "pRIMARY@example.test")
                    .unwrap_err()
                    .is_record_not_unique()
            );
            assert_eq!(
                EmailAddress::confirm(tx, &first, " Secondary@Example.test ")?,
                Confirmation::Added
            );
            assert_eq!(
                EmailAddress::confirm(tx, &second, "secondary@example.test")?,
                Confirmation::Taken
            );
            assert!(
                create(tx, "secondary@example.test")
                    .unwrap_err()
                    .is_record_not_unique()
            );
            let err = second
                .update(
                    tx,
                    UserChanges {
                        email_address: Some(Some("SECONDARY@EXAMPLE.TEST".into())),
                        ..Default::default()
                    },
                )
                .unwrap_err();
            assert!(matches!(err, Error::RecordInvalid(errors)
                if errors.on("email_address") == ["is already taken"]));
            let snapshot = crate::Snapshot::of_write(tx)?;
            for address in ["secondary@example.test", "primary@example.test"] {
                assert_eq!(
                    User::find_active_by_sign_in_address(&snapshot, address)?
                        .unwrap()
                        .user
                        .id,
                    first.id
                );
            }
            Ok(())
        });
    }

    #[test]
    fn update_compares_email_against_the_reloaded_user() {
        let db = TestDb::new();
        db.write(|tx| {
            let original = "original@example.test";
            let changed = "new@example.test";
            let make_change = |address: &str| UserChanges {
                email_address: Some(Some(address.into())),
                ..Default::default()
            };
            let mut stale = create(tx, original)?;
            let mut fresh = stale.clone();
            fresh.update(tx, make_change(changed))?;
            stale.update(tx, make_change(original))?;
            assert_eq!(
                User::find(tx.conn(), stale.id)?.email_address.as_deref(),
                Some(original)
            );
            Ok(())
        });
    }

    #[test]
    fn ownership_needs_more_than_a_typed_address() {
        use crate::audit_log::{AuditLog, Context, NewAuditLog, Target};

        let db = TestDb::new();
        db.write(|tx| {
            let mut user = create(tx, "typed@example.test")?;
            let id = user.id;
            let proven = |tx: &Tx<'_>, address: &str| {
                EmailAddress::ownership_proven(tx.conn(), id, address)
            };
            assert!(!proven(tx, "typed@example.test")?);

            // An administrator allows the address, then the member types another.
            user.update(
                tx,
                UserChanges {
                    allow_google_email_link: true,
                    ..Default::default()
                },
            )?;
            assert!(proven(tx, " Typed@Example.test ")?);
            assert!(!proven(tx, "other@example.test")?);
            let now = tx.now();
            user.update(
                tx,
                UserChanges {
                    email_address: Some(Some("other@example.test".into())),
                    email_self_changed_at: Some(now),
                    ..Default::default()
                },
            )?;
            assert!(!proven(tx, "other@example.test")?);
            assert!(!proven(tx, "typed@example.test")?);

            // Google vouches for its own address, whatever the primary is.
            tx.conn().execute(
                "INSERT INTO google_identities (user_id, subject, email, created_at, updated_at)
                 VALUES (?1, 'subject', 'google@example.test', ?2, ?2)",
                params![id, now],
            )?;
            assert!(proven(tx, "GOOGLE@example.test")?);
            assert!(!proven(tx, "other@example.test")?);

            // A confirmed address stays proven as the primary, whoever had it before, until it
            // is given up.
            create(tx, "mail@example.test")?.deactivate(tx)?;
            let audit = |tx: &Tx<'_>, user: &User, action: &str, changes| {
                AuditLog::record(
                    tx,
                    NewAuditLog {
                        action: action.into(),
                        target: Some(Target::from(user)),
                        changes: Some(changes),
                        ..Default::default()
                    },
                    &Context::default(),
                )
            };
            EmailAddress::confirm(tx, &user, "mail@example.test")?;
            assert!(proven(tx, "mail@example.test")?);
            audit(
                tx,
                &user,
                "user.email_address.add",
                serde_json::json!({"email_address": "mail@example.test"}),
            )?;
            let secondary = EmailAddress::for_user(tx.conn(), id)?.remove(0);
            user.promote_email_address(tx, secondary.id)?;
            assert!(proven(tx, "mail@example.test")?);
            audit(
                tx,
                &user,
                "user.email.change",
                serde_json::json!({"email_address": {"before": "mail@example.test", "after": "x"}}),
            )?;
            assert!(!proven(tx, "mail@example.test")?);

            // An imported account keeps the address Slack's directory gave it.
            let imported = User::create_slack_placeholder(
                tx,
                NewUser {
                    name: "Imported".into(),
                    email_address: Some("imported@example.test".into()),
                    ..Default::default()
                },
                true,
                None,
                false,
            )?;
            let imported_proven = |tx: &Tx<'_>| {
                EmailAddress::ownership_proven(tx.conn(), imported.id, "imported@example.test")
            };
            assert!(!imported_proven(tx)?);
            tx.conn().execute_batch("PRAGMA defer_foreign_keys = ON")?;
            tx.conn().execute(
                "INSERT INTO slack_workspaces (id, client_id, client_secret, created_at, updated_at)
                 VALUES (1, 'client', 'secret', ?1, ?1)",
                [now],
            )?;
            tx.conn().execute(
                "INSERT INTO slack_imports (id, slack_workspace_id, user_id, kind, mode, created_at, updated_at)
                 VALUES (1, 1, ?1, 'workspace', 'import', ?2, ?2)",
                params![id, now],
            )?;
            tx.conn().execute(
                "INSERT INTO slack_import_records (slack_workspace_id, slack_import_id, slack_kind,
                   slack_key, record_type, record_id, created_record, created_at, updated_at)
                 VALUES (1, 1, 'user', 'UIMPORTED', 'User', ?1, 1, ?2, ?2)",
                params![imported.id, now],
            )?;
            assert!(imported_proven(tx)?);
            Ok(())
        });
    }

    #[test]
    fn deactivation_releases_secondary_addresses() {
        let db = TestDb::new();
        db.write(|tx| {
            let mut first = create(tx, "first@example.test")?;
            let second = create(tx, "second@example.test")?;
            assert_eq!(
                EmailAddress::confirm(tx, &first, "linked@example.test")?,
                Confirmation::Added
            );
            first.deactivate(tx)?;
            assert!(EmailAddress::for_user(tx.conn(), first.id)?.is_empty());
            assert_eq!(
                EmailAddress::confirm(tx, &second, "linked@example.test")?,
                Confirmation::Added
            );
            Ok(())
        });
    }
}
