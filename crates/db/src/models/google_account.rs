//! `app/models/google_account.rb`: the optional Calendar/Drive grant, separate from identity.
use crate::{Connection, Result, Timestamp, Tx, User};
use rails_compat::{
    Secrets,
    ar_encryption::ArEncryption,
    calendar_credentials::{self, Snapshot},
};
use rusqlite::{OptionalExtension, Row, params};
pub const CALENDAR_SCOPE: &str = "https://www.googleapis.com/auth/calendar.events";
pub const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
pub const UNREADABLE_TOKEN_REASON: &str = "The stored token could not be read; reconnect";
#[derive(Clone)]
pub struct GoogleAccount {
    pub id: i64,
    pub user_id: i64,
    pub email: String,
    pub google_subject: Option<String>,
    pub scopes: Option<String>,
    pub disconnected_reason: Option<String>,
    pub access_token_expires_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    access_token: Option<String>,
    refresh_token: Option<String>,
}
// Deliberately no Debug: neither encrypted nor plaintext tokens belong in logs.
pub struct ConnectionGrant {
    pub user_id: i64,
    pub email: String,
    pub google_subject: Option<String>,
    pub access_token: Option<String>,
    pub access_token_expires_at: Option<Timestamp>,
    pub refresh_token: Option<String>,
    pub scopes: Option<String>,
}
impl GoogleAccount {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get("id")?,
            user_id: r.get("user_id")?,
            email: r.get("email")?,
            google_subject: r.get("google_subject")?,
            scopes: r.get("scopes")?,
            disconnected_reason: r.get("disconnected_reason")?,
            access_token: r.get("access_token")?,
            refresh_token: r.get("refresh_token")?,
            access_token_expires_at: r.get("access_token_expires_at")?,
            created_at: r.get("created_at")?,
            updated_at: r.get("updated_at")?,
        })
    }
    pub fn find(conn: &Connection, id: i64) -> Result<Option<Self>> {
        Ok(conn
            .query_row(
                "SELECT * FROM google_accounts WHERE id=?",
                [id],
                Self::from_row,
            )
            .optional()?)
    }
    pub fn for_user(conn: &Connection, user_id: i64) -> Result<Option<Self>> {
        Ok(conn
            .query_row(
                "SELECT * FROM google_accounts WHERE user_id=?",
                [user_id],
                Self::from_row,
            )
            .optional()?)
    }
    /// Calendar::PushChannel.includes(user: :google_account), in bounded find_each batches.
    pub fn for_users(conn: &Connection, user_ids: &[i64]) -> Result<Vec<Self>> {
        let mut accounts = Vec::new();
        for ids in user_ids.chunks(1000) {
            accounts.extend(crate::sql::query_all(
                conn,
                &format!(
                    "SELECT * FROM google_accounts WHERE user_id IN ({})",
                    crate::sql::placeholders(ids.len())
                ),
                rusqlite::params_from_iter(ids),
                Self::from_row,
            )?);
        }
        Ok(accounts)
    }
    pub fn connected(&self) -> bool {
        self.disconnected_reason
            .as_deref()
            .is_none_or(campfire_richtext::ruby::is_blank)
    }
    pub fn calendar(&self) -> bool {
        self.scopes
            .as_deref()
            .is_none_or(campfire_richtext::ruby::is_blank)
            || self
                .scopes
                .as_deref()
                .is_some_and(|s| s.split_ascii_whitespace().any(|s| s == CALENDAR_SCOPE))
    }
    pub fn drive(&self) -> bool {
        self.scopes
            .as_deref()
            .is_some_and(|s| s.split_ascii_whitespace().any(|s| s == DRIVE_SCOPE))
    }
    pub fn access_token(
        &self,
        enc: &ArEncryption,
    ) -> std::result::Result<Option<String>, rails_compat::ar_encryption::DecryptionError> {
        self.access_token
            .as_deref()
            .map(|s| enc.decrypt(s))
            .transpose()
    }
    pub fn refresh_token(
        &self,
        enc: &ArEncryption,
    ) -> std::result::Result<Option<String>, rails_compat::ar_encryption::DecryptionError> {
        self.refresh_token
            .as_deref()
            .map(|s| enc.decrypt(s))
            .transpose()
    }
    pub fn usable(&mut self, tx: &Tx<'_>, enc: &ArEncryption) -> Result<bool> {
        if !self.connected() {
            return Ok(false);
        }
        match self.refresh_token(enc) {
            Ok(token) => Ok(token
                .as_deref()
                .is_some_and(|s| !campfire_richtext::ruby::is_blank(s))),
            Err(_) => {
                self.mark_disconnected(tx, UNREADABLE_TOKEN_REASON)?;
                Ok(false)
            }
        }
    }
    pub fn access_token_expired(
        &self,
        enc: &ArEncryption,
        now: Timestamp,
    ) -> std::result::Result<bool, rails_compat::ar_encryption::DecryptionError> {
        Ok(self
            .access_token(enc)?
            .as_deref()
            .is_none_or(campfire_richtext::ruby::is_blank)
            || self.access_token_expires_at.is_none_or(|at| at <= now))
    }
    pub fn cleanup_snapshot(&self, secrets: &Secrets, now: jiff::Timestamp) -> Option<String> {
        let enc = ArEncryption::new(secrets);
        let refresh_token = self.refresh_token(&enc).ok()?;
        if refresh_token
            .as_deref()
            .is_none_or(campfire_richtext::ruby::is_blank)
        {
            return None;
        }
        Some(calendar_credentials::encrypt(
            secrets,
            &Snapshot {
                access_token: self.access_token(&enc).ok()?,
                refresh_token,
                access_token_expires_at: self.access_token_expires_at.map(Timestamp::jiff),
            },
            now,
        ))
    }
    fn validate(tx: &Tx<'_>, user_id: i64, email: &str) -> Result<()> {
        let mut errors = crate::Errors::default();
        if User::find_by_id(tx.conn(), user_id)?.is_none() {
            errors.add("user", "must exist");
        }
        if campfire_richtext::ruby::is_blank(email) {
            errors.add("email", "can't be blank");
        }
        errors.into_result()
    }
    /// Validate a new record before persistence, including Rails' user_id uniqueness.
    pub fn validate_new(conn: &Connection, grant: &ConnectionGrant) -> Result<crate::Errors> {
        let mut errors = crate::Errors::default();
        if User::find_by_id(conn, grant.user_id)?.is_none() {
            errors.add("user", "must exist");
        }
        if campfire_richtext::ruby::is_blank(&grant.email) {
            errors.add("email", "can't be blank");
        }
        if Self::for_user(conn, grant.user_id)?.is_some() {
            errors.add("user_id", "has already been taken");
        }
        Ok(errors)
    }

    /// Direct model creation is distinct from OAuth's connection upsert.
    pub fn create(tx: &Tx<'_>, enc: &ArEncryption, grant: ConnectionGrant) -> Result<Self> {
        Self::validate_new(tx.conn(), &grant)?.into_result()?;
        let now = tx.now();
        let access = grant.access_token.as_deref().map(|s| enc.encrypt(s));
        let refresh = grant.refresh_token.as_deref().map(|s| enc.encrypt(s));
        let google_subject = grant
            .google_subject
            .filter(|s| !campfire_richtext::ruby::is_blank(s));
        tx.conn().execute("INSERT INTO google_accounts(user_id,email,google_subject,access_token,access_token_expires_at,refresh_token,scopes,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?)", params![grant.user_id,grant.email,google_subject,access,grant.access_token_expires_at,refresh,grant.scopes,now,now])?;
        Ok(Self::for_user(tx.conn(), grant.user_id)?.expect("created account"))
    }
    /// Callback assignment preserves an existing refresh token/scope only for the same connected
    /// Google subject when Google omits them.
    ///
    /// Every save stores a new grant: a kept refresh token is encrypted afresh, so a refresh or
    /// rejection that started from the replaced row ([`Self::grant_condition`]) no longer
    /// matches it. A grant for another Google account, or replacing one whose account is
    /// unknown, also drops the member's calendar entries: their copies live in the previous
    /// account's calendar, where the new grant can't see them.
    pub fn save_connection(
        tx: &Tx<'_>,
        enc: &ArEncryption,
        mut grant: ConnectionGrant,
    ) -> Result<Self> {
        Self::validate(tx, grant.user_id, &grant.email)?;
        let old = Self::for_user(tx.conn(), grant.user_id)?;
        grant.google_subject = grant
            .google_subject
            .filter(|s| !campfire_richtext::ruby::is_blank(s));
        // Omitted refresh tokens and scopes carry over only for the same connected Google
        // subject: another subject's grant must not inherit, say, Drive access.
        let same_subject = old.as_ref().is_some_and(|account| {
            account.connected()
                && account
                    .google_subject
                    .as_deref()
                    .is_some_and(|subject| grant.google_subject.as_deref() == Some(subject))
        });
        let refresh = match grant
            .refresh_token
            .take()
            .filter(|s| !campfire_richtext::ruby::is_blank(s))
        {
            Some(refresh) => refresh,
            None => old
                .as_ref()
                .filter(|_| same_subject)
                .and_then(|account| account.refresh_token(enc).ok().flatten())
                .filter(|s| !campfire_richtext::ruby::is_blank(s))
                .ok_or(crate::Error::GoogleRefreshTokenMissing)?,
        };
        let Some(old) = old else {
            grant.refresh_token = Some(refresh);
            grant.scopes = grant
                .scopes
                .filter(|s| !campfire_richtext::ruby::is_blank(s));
            return Self::create(tx, enc, grant);
        };
        if old.google_subject.is_none() || old.google_subject != grant.google_subject {
            super::google_entry::delete_all_for_user(tx, grant.user_id)?;
        }
        let scopes = grant
            .scopes
            .filter(|s| !campfire_richtext::ruby::is_blank(s))
            .or_else(|| old.scopes.clone().filter(|_| same_subject));
        let access = grant.access_token.as_deref().map(|s| enc.encrypt(s));
        let refresh = enc.encrypt(&refresh);
        let now = tx.now();
        tx.conn().execute("INSERT INTO google_accounts(user_id,email,google_subject,access_token,access_token_expires_at,refresh_token,scopes,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(user_id) DO UPDATE SET email=excluded.email,google_subject=excluded.google_subject,access_token=excluded.access_token,access_token_expires_at=excluded.access_token_expires_at,refresh_token=excluded.refresh_token,scopes=excluded.scopes,disconnected_reason=NULL,updated_at=excluded.updated_at",params![grant.user_id,grant.email,grant.google_subject,access,grant.access_token_expires_at,refresh,scopes,now,now])?;
        Ok(Self::for_user(tx.conn(), grant.user_id)?.expect("saved account"))
    }
    /// Whether this account and `other`, say the snapshot a request was sent with, address the
    /// same Google calendar: the same Google subject. A legacy row without a subject can't be
    /// told apart from another account's, so it matches only its own grant.
    pub fn same_calendar(&self, other: &Self) -> bool {
        self.user_id == other.user_id
            && match (&self.google_subject, &other.google_subject) {
                (Some(subject), Some(other_subject)) => subject == other_subject,
                (None, None) => self.refresh_token == other.refresh_token,
                _ => false,
            }
    }
    /// The row still holds the grant this snapshot was read with: the same refresh token and
    /// Google subject. A reconnect (or a disconnect that clears the row) since then supersedes it.
    fn grant_condition(&self) -> (&'static str, [&dyn rusqlite::ToSql; 2]) {
        (
            "refresh_token IS ? AND google_subject IS ?",
            [&self.refresh_token, &self.google_subject],
        )
    }
    /// A refresh replaces only access and expiry; GoogleAccount never rotates refresh here.
    ///
    /// Returns `false`, changing nothing, when the row no longer holds this snapshot's grant: a
    /// refresh still in flight when the member reconnected must not overwrite the new grant.
    pub fn refresh_access(
        &mut self,
        tx: &Tx<'_>,
        enc: &ArEncryption,
        token: Option<&str>,
        expires_at: Timestamp,
    ) -> Result<bool> {
        Self::validate(tx, self.user_id, &self.email)?;
        let (condition, grant) = self.grant_condition();
        // Active Record compares plaintext to this instance's snapshot. A delayed
        // refresh may change only expiry, so it must not overwrite a newer token.
        let access_changed =
            self.access_token(enc).ok().as_ref() != Some(&token.map(str::to_owned));
        let expiry_changed = self.access_token_expires_at != Some(expires_at);
        if !access_changed && !expiry_changed {
            return self.current(tx);
        }
        let now = tx.now();
        let encrypted = access_changed
            .then(|| token.map(|s| enc.encrypt(s)))
            .flatten();
        let mut columns = Vec::new();
        let mut values: Vec<&dyn rusqlite::ToSql> = Vec::new();
        if access_changed {
            columns.push("access_token=?");
            values.push(&encrypted);
        }
        if expiry_changed {
            columns.push("access_token_expires_at=?");
            values.push(&expires_at);
        }
        if self.updated_at != now {
            columns.push("updated_at=?");
            values.push(&now);
        }
        values.push(&self.id);
        values.extend(grant);
        let updated = tx.conn().execute(
            &format!(
                "UPDATE google_accounts SET {} WHERE id=? AND {condition}",
                columns.join(",")
            ),
            rusqlite::params_from_iter(values),
        )?;
        if updated == 0 {
            return Ok(false);
        }
        if access_changed {
            self.access_token = encrypted;
        }
        if expiry_changed {
            self.access_token_expires_at = Some(expires_at);
        }
        self.updated_at = now;
        Ok(true)
    }
    /// Disconnects the grant this snapshot holds. Returns `false`, changing nothing, when a
    /// reconnect has since replaced it (see [`Self::refresh_access`]).
    pub fn mark_disconnected(&mut self, tx: &Tx<'_>, reason: &str) -> Result<bool> {
        Self::validate(tx, self.user_id, &self.email)?;
        if self.disconnected_reason.as_deref() == Some(reason) {
            return self.current(tx);
        }
        let now = tx.now();
        let (condition, [refresh, subject]) = self.grant_condition();
        let updated = tx.conn().execute(
            &format!(
                "UPDATE google_accounts SET disconnected_reason=?,updated_at=? WHERE id=? AND {condition}"
            ),
            params![reason, now, self.id, refresh, subject],
        )?;
        if updated == 0 {
            return Ok(false);
        }
        self.disconnected_reason = Some(reason.into());
        self.updated_at = now;
        Ok(true)
    }
    /// Whether the row still holds this snapshot's grant.
    fn current(&self, tx: &Tx<'_>) -> Result<bool> {
        let (condition, [refresh, subject]) = self.grant_condition();
        Ok(tx.conn().query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM google_accounts WHERE id=? AND {condition})"),
            params![self.id, refresh, subject],
            |row| row.get(0),
        )?)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NewUser, tests::TestDb};
    fn grant(tx: &mut Tx<'_>) -> Result<ConnectionGrant> {
        let user = User::create(
            tx,
            NewUser {
                name: "Alice".into(),
                email_address: Some("alice@smartdata.net".into()),
                ..Default::default()
            },
        )?;
        Ok(ConnectionGrant {
            user_id: user.id,
            email: "alice@smartdata.net".into(),
            google_subject: Some("sub-alice".into()),
            access_token: Some("FAKE-access".into()),
            access_token_expires_at: Some(tx.now()),
            refresh_token: Some("FAKE-refresh".into()),
            scopes: None,
        })
    }
    #[test]
    fn reads_rails_written_google_columns() {
        let v: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../vectors/rails_compat_smartfire.json"
        ))
        .unwrap();
        let secrets = Secrets::new(v["secret_key_base"].as_str().unwrap());
        let enc = ArEncryption::new(&secrets);
        let db = TestDb::new();
        db.write(move |tx| {
            let g = grant(tx)?;
            let mut a = GoogleAccount::save_connection(tx, &enc, g)?;
            for fixture in v["ar_encryption"]["encryptions"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|f| f["model"] == "GoogleAccount")
            {
                if fixture["attribute"] == "access_token" {
                    a.access_token = Some(fixture["ciphertext"].as_str().unwrap().into());
                    assert_eq!(
                        a.access_token(&enc).unwrap().as_deref(),
                        fixture["value"].as_str()
                    );
                } else {
                    a.refresh_token = Some(fixture["ciphertext"].as_str().unwrap().into());
                    assert_eq!(
                        a.refresh_token(&enc).unwrap().as_deref(),
                        fixture["value"].as_str()
                    );
                }
            }
            Ok(())
        });
    }
    #[test]
    fn credentials_are_encrypted_and_cleanup_expires_in_one_day() {
        let db = TestDb::with_clock(
            crate::TestClock::frozen_at(Timestamp::from_jiff(
                "2026-09-23T12:00:00Z".parse().unwrap(),
            )),
            4,
        );
        let secrets = Secrets::new("FAKE-connection-secret");
        let enc = ArEncryption::new(&secrets);
        db.write(move |tx| {
            let mut grant = grant(tx)?;
            let expires_at =
                Timestamp::from_jiff(tx.now().jiff() + jiff::SignedDuration::from_hours(1));
            grant.access_token_expires_at = Some(expires_at);
            let account = GoogleAccount::save_connection(tx, &enc, grant)?;
            let raw: String = tx.conn().query_row(
                "SELECT refresh_token FROM google_accounts WHERE id=?",
                [account.id],
                |row| row.get(0),
            )?;
            assert_ne!(raw, "FAKE-refresh");
            let mut account = GoogleAccount::for_user(tx.conn(), account.user_id)?.unwrap();
            assert_eq!(
                account.refresh_token(&enc).unwrap().as_deref(),
                Some("FAKE-refresh")
            );
            assert!(account.usable(tx, &enc)?);
            assert!(!account.access_token_expired(&enc, tx.now()).unwrap());
            assert!(account.refresh_token.as_deref().unwrap().starts_with('{'));
            assert!(
                !account
                    .refresh_token
                    .as_deref()
                    .unwrap()
                    .contains("FAKE-refresh")
            );
            let blob = account.cleanup_snapshot(&secrets, tx.now().jiff()).unwrap();
            assert!(!blob.contains("FAKE-refresh"));
            let snapshot =
                calendar_credentials::decrypt_snapshot(&secrets, &blob, tx.now().jiff()).unwrap();
            assert_eq!(snapshot.refresh_token.as_deref(), Some("FAKE-refresh"));
            assert_eq!(snapshot.access_token.as_deref(), Some("FAKE-access"));
            assert_eq!(snapshot.access_token_expires_at, Some(expires_at.jiff()));
            assert!(
                calendar_credentials::decrypt(
                    &secrets,
                    &blob,
                    tx.now().jiff() + jiff::SignedDuration::from_hours(24)
                )
                .is_none()
            );
            // GoogleCalendarTestHelper#corrupt_google_token! changes the persisted envelope,
            // then reloads the model before asking for a cleanup snapshot.
            let mut tampered = raw.into_bytes();
            let middle = tampered.len() / 2;
            tampered[middle] = if tampered[middle] == b'A' { b'B' } else { b'A' };
            tx.conn().execute(
                "UPDATE google_accounts SET refresh_token=? WHERE id=?",
                params![String::from_utf8(tampered).unwrap(), account.id],
            )?;
            let account = GoogleAccount::for_user(tx.conn(), account.user_id)?.unwrap();
            assert!(
                account
                    .cleanup_snapshot(&secrets, tx.now().jiff())
                    .is_none()
            );
            Ok(())
        });
    }
    #[test]
    fn unreadable_grant_disconnects_without_disclosing_tokens_and_reconnect_heals_it() {
        let db = TestDb::new();
        let secrets = Secrets::new("FAKE-original-key");
        let enc = ArEncryption::new(&secrets);
        db.write(move |tx| {
            let mut grant = grant(tx)?;
            let id = grant.user_id;
            let account = GoogleAccount::save_connection(tx, &enc, grant)?;
            let raw: String = tx.conn().query_row(
                "SELECT refresh_token FROM google_accounts WHERE id=?",
                [account.id],
                |row| row.get(0),
            )?;
            let mut tampered = raw.into_bytes();
            let middle = tampered.len() / 2;
            tampered[middle] = if tampered[middle] == b'A' { b'B' } else { b'A' };
            tx.conn().execute(
                "UPDATE google_accounts SET refresh_token=? WHERE id=?",
                params![String::from_utf8(tampered).unwrap(), account.id],
            )?;
            let mut account = GoogleAccount::for_user(tx.conn(), id)?.unwrap();
            assert!(!account.usable(tx, &enc)?);
            let account = GoogleAccount::for_user(tx.conn(), id)?.unwrap();
            assert_eq!(
                account.disconnected_reason.as_deref(),
                Some(UNREADABLE_TOKEN_REASON)
            );
            assert!(!account.connected());
            assert!(
                account
                    .cleanup_snapshot(&secrets, tx.now().jiff())
                    .is_none()
            );
            grant = ConnectionGrant {
                user_id: id,
                email: account.email.clone(),
                google_subject: Some("sub-alice".into()),
                access_token: Some("FAKE-new-access".into()),
                access_token_expires_at: None,
                refresh_token: Some("FAKE-new-refresh".into()),
                scopes: Some(DRIVE_SCOPE.into()),
            };
            let account = GoogleAccount::save_connection(tx, &enc, grant)?;
            assert!(account.connected());
            assert!(account.drive());
            assert!(!account.calendar());
            Ok(())
        });
    }
    #[test]
    fn drive_grant_tracks_each_persisted_scope_set() {
        let db = TestDb::new();
        let enc = ArEncryption::new(&Secrets::new("FAKE-drive-scope-key"));
        db.write(move |tx| {
            let g = grant(tx)?;
            let account = GoogleAccount::save_connection(tx, &enc, g)?;
            let account = GoogleAccount::for_user(tx.conn(), account.user_id)?.unwrap();
            assert!(!account.drive());
            for (scopes, expected) in [
                (format!("openid email {CALENDAR_SCOPE}"), false),
                (format!("openid email {CALENDAR_SCOPE} {DRIVE_SCOPE}"), true),
                (
                    format!(
                        "openid email {CALENDAR_SCOPE} https://www.googleapis.com/auth/drive.metadata.readonly"
                    ),
                    false,
                ),
            ] {
                let grant = ConnectionGrant {
                    user_id: account.user_id,
                    email: account.email.clone(),
                    google_subject: account.google_subject.clone(),
                    access_token: account.access_token(&enc).unwrap(),
                    access_token_expires_at: account.access_token_expires_at,
                    refresh_token: None,
                    scopes: Some(scopes.clone()),
                };
                GoogleAccount::save_connection(tx, &enc, grant)?;
                let account = GoogleAccount::for_user(tx.conn(), account.user_id)?.unwrap();
                assert_eq!(account.drive(), expected, "{scopes}");
            }
            Ok(())
        });
    }
    #[test]
    fn omitted_refresh_scope_are_preserved_and_rows_validate_association_presence_uniqueness() {
        let db = TestDb::new();
        let enc = ArEncryption::new(&Secrets::new("FAKE-key"));
        db.write(move |tx| {
            let mut g = grant(tx)?;
            g.scopes = Some(format!("{CALENDAR_SCOPE} {DRIVE_SCOPE}"));
            let a = GoogleAccount::save_connection(tx, &enc, g)?;
            let g = ConnectionGrant {
                user_id: a.user_id,
                email: a.email.clone(),
                google_subject: a.google_subject.clone(),
                access_token: None,
                access_token_expires_at: None,
                refresh_token: None,
                scopes: None,
            };
            let a = GoogleAccount::save_connection(tx, &enc, g)?;
            assert_eq!(
                a.refresh_token(&enc).unwrap().as_deref(),
                Some("FAKE-refresh")
            );
            assert!(a.calendar() && a.drive());
            // Different subject (e.g. reassigned Workspace email) cannot reuse stored refresh token.
            let reassigned = ConnectionGrant {
                user_id: a.user_id,
                email: a.email.clone(),
                google_subject: Some("sub-new-owner".into()),
                access_token: Some("FAKE-access-2".into()),
                access_token_expires_at: None,
                refresh_token: None,
                scopes: None,
            };
            assert!(matches!(
                GoogleAccount::save_connection(tx, &enc, reassigned),
                Err(crate::Error::GoogleRefreshTokenMissing)
            ));
            // A disconnected account cannot resurrect its rejected refresh token without a new one.
            let mut disconnected = a.clone();
            disconnected.mark_disconnected(tx, "Google rejected the connection")?;
            let reconnect_without_refresh = ConnectionGrant {
                user_id: a.user_id,
                email: a.email.clone(),
                google_subject: a.google_subject.clone(),
                access_token: Some("FAKE-access-3".into()),
                access_token_expires_at: None,
                refresh_token: None,
                scopes: None,
            };
            assert!(matches!(
                GoogleAccount::save_connection(tx, &enc, reconnect_without_refresh),
                Err(crate::Error::GoogleRefreshTokenMissing)
            ));
            // A legacy row with NULL google_subject must obtain a fresh refresh token once.
            tx.conn().execute(
                "UPDATE google_accounts SET disconnected_reason=NULL, google_subject=NULL WHERE id=?",
                [a.id],
            )?;
            let legacy = ConnectionGrant {
                user_id: a.user_id,
                email: a.email.clone(),
                google_subject: Some("sub-alice".into()),
                access_token: Some("FAKE-access-4".into()),
                access_token_expires_at: None,
                refresh_token: None,
                scopes: None,
            };
            assert!(matches!(
                GoogleAccount::save_connection(tx, &enc, legacy),
                Err(crate::Error::GoogleRefreshTokenMissing)
            ));
            assert_eq!(
                tx.conn().query_row(
                    "SELECT COUNT(*) FROM google_accounts WHERE user_id=?",
                    [a.user_id],
                    |r| r.get::<_, i64>(0)
                )?,
                1
            );
            for (id, email) in [(-1, "alice@smartdata.net"), (a.user_id, " ")] {
                let g = ConnectionGrant {
                    user_id: id,
                    email: email.into(),
                    google_subject: None,
                    access_token: None,
                    access_token_expires_at: None,
                    refresh_token: None,
                    scopes: None,
                };
                assert!(matches!(
                    GoogleAccount::save_connection(tx, &enc, g),
                    Err(crate::Error::RecordInvalid(_))
                ));
            }
            Ok(())
        });
    }
    #[test]
    fn a_delayed_refresh_or_rejection_never_touches_a_reconnected_grant() {
        let db = TestDb::new();
        let enc = ArEncryption::new(&Secrets::new("FAKE-key"));
        db.write(move |tx| {
            let mut g = grant(tx)?;
            g.scopes = Some(format!("{CALENDAR_SCOPE} {DRIVE_SCOPE}"));
            // The snapshot a refresh for subject A starts from.
            let a = GoogleAccount::save_connection(tx, &enc, g)?;
            // The member reconnects as subject B while that refresh is in flight.
            let b = GoogleAccount::save_connection(
                tx,
                &enc,
                ConnectionGrant {
                    user_id: a.user_id,
                    email: a.email.clone(),
                    google_subject: Some("sub-bob".into()),
                    access_token: Some("FAKE-access-bob".into()),
                    access_token_expires_at: Some(tx.now()),
                    refresh_token: Some("FAKE-refresh-bob".into()),
                    scopes: None,
                },
            )?;
            assert!(
                b.calendar() && !b.drive(),
                "B's grant never inherits A's Drive scope"
            );

            let mut delayed = a.clone();
            let later = Timestamp::from_jiff(tx.now().jiff() + jiff::SignedDuration::from_hours(1));
            assert!(!delayed.refresh_access(tx, &enc, Some("FAKE-access-alice-2"), later)?);
            assert_eq!(
                delayed.access_token(&enc).unwrap().as_deref(),
                Some("FAKE-access"),
                "a superseded snapshot keeps what it had"
            );
            assert!(!delayed.clone().refresh_access(
                tx,
                &enc,
                Some("FAKE-access"),
                a.access_token_expires_at.unwrap()
            )?);
            assert!(!delayed.mark_disconnected(tx, "Google rejected the connection")?);
            assert!(delayed.connected());

            let stored = GoogleAccount::for_user(tx.conn(), a.user_id)?.unwrap();
            assert_eq!(stored.google_subject.as_deref(), Some("sub-bob"));
            assert_eq!(
                stored.access_token(&enc).unwrap().as_deref(),
                Some("FAKE-access-bob")
            );
            assert_eq!(stored.access_token_expires_at, b.access_token_expires_at);
            assert!(stored.connected());

            // B's own refresh and rejection still land.
            let mut current = stored.clone();
            assert!(current.refresh_access(tx, &enc, Some("FAKE-access-bob-2"), later)?);
            assert_eq!(current.access_token_expires_at, Some(later));
            assert!(current.mark_disconnected(tx, "Google rejected the connection")?);
            assert!(
                !GoogleAccount::for_user(tx.conn(), a.user_id)?
                    .unwrap()
                    .connected()
            );
            Ok(())
        });
    }
    /// Every save is a new grant, even one that reuses the stored refresh token: a refresh or
    /// rejection that read the row before it no longer matches, and can't touch it.
    #[test]
    fn every_reconnect_gives_the_grant_a_new_identity() {
        let db = TestDb::new();
        let enc = ArEncryption::new(&Secrets::new("FAKE-key"));
        db.write(move |tx| {
            let g = grant(tx)?;
            let regrant = |refresh: Option<&str>, scopes: Option<String>| ConnectionGrant {
                user_id: g.user_id,
                email: g.email.clone(),
                google_subject: g.google_subject.clone(),
                access_token: Some("FAKE-access-2".into()),
                access_token_expires_at: None,
                refresh_token: refresh.map(str::to_owned),
                scopes,
            };
            let upgrade = regrant(None, Some(format!("{CALENDAR_SCOPE} {DRIVE_SCOPE}")));
            let again = regrant(Some("FAKE-refresh"), None);
            let before = GoogleAccount::save_connection(tx, &enc, g)?;
            let upgraded = GoogleAccount::save_connection(tx, &enc, upgrade)?;
            assert_eq!(
                upgraded.refresh_token(&enc).unwrap().as_deref(),
                Some("FAKE-refresh")
            );
            assert_ne!(upgraded.refresh_token, before.refresh_token, "re-encrypted");
            assert!(upgraded.drive() && before.same_calendar(&upgraded));
            assert!(
                !before
                    .clone()
                    .mark_disconnected(tx, "Google rejected the connection")?
            );

            // The same refresh token, supplied again, is still a new grant.
            let again = GoogleAccount::save_connection(tx, &enc, again)?;
            assert_ne!(again.refresh_token, upgraded.refresh_token);
            let rejected = "Google rejected the connection";
            assert!(!upgraded.clone().mark_disconnected(tx, rejected)?);
            assert!(again.clone().mark_disconnected(tx, rejected)?);
            let stored = GoogleAccount::for_user(tx.conn(), again.user_id)?.unwrap();
            assert!(!stored.connected());
            Ok(())
        });
    }
    #[test]
    fn omitted_scopes_carry_over_only_for_the_same_google_subject() {
        let db = TestDb::new();
        let enc = ArEncryption::new(&Secrets::new("FAKE-key"));
        db.write(move |tx| {
            let mut g = grant(tx)?;
            g.scopes = Some(format!("{CALENDAR_SCOPE} {DRIVE_SCOPE}"));
            let a = GoogleAccount::save_connection(tx, &enc, g)?;
            let regrant = |subject: &str, refresh: &str| ConnectionGrant {
                user_id: a.user_id,
                email: a.email.clone(),
                google_subject: Some(subject.into()),
                access_token: Some("FAKE-access-new".into()),
                access_token_expires_at: None,
                refresh_token: Some(refresh.into()),
                scopes: None,
            };
            let same = GoogleAccount::save_connection(tx, &enc, regrant("sub-alice", "FAKE-r2"))?;
            assert!(same.drive(), "the same subject keeps its scopes");
            let other = GoogleAccount::save_connection(tx, &enc, regrant("sub-bob", "FAKE-r3"))?;
            assert_eq!(other.scopes, None);
            assert!(!other.drive());
            Ok(())
        });
    }
}
