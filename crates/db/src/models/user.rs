//! `reference/app/models/user.rb` and `user/*.rb` (Role, Bot, Bannable, Mentionable; Avatar
//! and Transferable are signed ids, which live in `rails_compat`).

mod destruction;
pub mod email_addresses;
pub mod icon;
pub mod lifecycle;
pub mod removal;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, Row, params};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::database::{Snapshot, Tx};
use crate::error::{OptionalExt, Result};
use crate::events::Event;
use crate::models::{Ban, Membership, Message, OpenRoomGrants, Session, Webhook};
use crate::sql::{self, CachedStatements, field, query_all, query_one};
use crate::time::Timestamp;

pub mod presentation;
pub mod profile_settings;
pub mod slack_placeholder;

/// `enum :role, %i[ member administrator bot ]`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Role {
    #[default]
    Member = 0,
    Administrator = 1,
    Bot = 2,
    /// A message author scoped by a channel webhook, never a user account.
    WebhookAuthor = 3,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Member => "member",
            Role::Administrator => "administrator",
            Role::Bot => "bot",
            Role::WebhookAuthor => "webhook_author",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "member" => Some(Role::Member),
            "administrator" => Some(Role::Administrator),
            "bot" => Some(Role::Bot),
            _ => None,
        }
    }
}

/// `enum :status, %i[ active deactivated banned ], default: :active`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Status {
    #[default]
    Active = 0,
    Deactivated = 1,
    Banned = 2,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Active => "active",
            Status::Deactivated => "deactivated",
            Status::Banned => "banned",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "active" => Some(Status::Active),
            "deactivated" => Some(Status::Deactivated),
            "banned" => Some(Status::Banned),
            _ => None,
        }
    }
}

macro_rules! integer_enum_sql {
    ($ty:ty, $($variant:path = $value:literal),+) => {
        impl ToSql for $ty {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                Ok(ToSqlOutput::from(*self as i64))
            }
        }

        impl FromSql for $ty {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                match value.as_i64()? {
                    $($value => Ok($variant),)+
                    other => Err(FromSqlError::OutOfRange(other)),
                }
            }
        }
    };
}

integer_enum_sql!(
    Role,
    Role::Member = 0,
    Role::Administrator = 1,
    Role::Bot = 2,
    Role::WebhookAuthor = 3
);
integer_enum_sql!(
    Status,
    Status::Active = 0,
    Status::Deactivated = 1,
    Status::Banned = 2
);

#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email_address: Option<String>,
    pub password_digest: Option<String>,
    pub role: Role,
    pub status: Status,
    pub bio: Option<String>,
    pub icon_name: Option<String>,
    /// SHA-256 hex of the bot token (`User::Bot`). The plaintext `bot_token` column is retired:
    /// never written except to clear it, never read.
    pub bot_token_digest: Option<String>,
    /// `plain_bot_token`: the token, known only on the value that just created or reset it.
    /// Never persisted.
    pub plain_bot_token: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub pronouns: Option<String>,
    pub nickname: Option<String>,
}

pub struct ResolvedSignInAddress {
    pub user: User,
    pub email_address: String,
    pub secondary_id: Option<i64>,
}

/// Attributes for `User.create!`.
#[derive(Debug, Clone, Default)]
pub struct NewUser {
    pub name: String,
    pub email_address: Option<String>,
    /// `has_secure_password`'s `password=`, already hashed.
    pub password_digest: Option<PasswordDigest>,
    pub role: Role,
    pub bio: Option<String>,
    pub icon_name: Option<String>,
    pub bot_token_digest: Option<String>,
    pub pronouns: Option<String>,
    pub nickname: Option<String>,
}

/// Attributes for `user.update`. `None` leaves an attribute alone.
#[derive(Debug, Clone, Default)]
pub struct UserChanges {
    pub name: Option<String>,
    pub email_address: Option<Option<String>>,
    pub password_digest: Option<PasswordDigest>,
    pub role: Option<Role>,
    pub status: Option<Status>,
    pub bio: Option<Option<String>>,
    pub icon_name: Option<Option<String>>,
    pub time_zone: Option<Option<String>>,
    /// A submitted zone key is an explicit choice even when its value is filtered or nil.
    pub time_zone_explicit: Option<bool>,
    /// `Users::ProfilesController`: blocks Google email auto-linking after a self-change.
    pub email_self_changed_at: Option<Timestamp>,
    /// Administrator vouching clears the self-change marker and permits email linking.
    pub allow_google_email_link: bool,
    pub pronouns: Option<Option<String>>,
    pub nickname: Option<Option<String>>,
}

/// The longest `name`, `bio` and `email_address` a write may store. Everyone's client loads names,
/// and most queries load the whole row.
pub const NAME_LIMIT: usize = 100;
pub const BIO_LIMIT: usize = 200;
pub const EMAIL_ADDRESS_LIMIT: usize = 255;

const INSERT: &str = r#"INSERT INTO "users" ("bio", "bot_token_digest", "created_at", "email_address", "icon_name", "name", "password_digest", "role", "status", "updated_at", "pronouns", "nickname") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING "id""#;

fn profile_text(
    value: Option<String>,
    field: &'static str,
    limit: usize,
) -> Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    let mut errors = crate::Errors::default();
    if value.chars().any(char::is_control) {
        errors.add(field, "must not contain control characters");
    }
    let value = value.trim();
    if value.chars().count() > limit {
        errors.add(
            field,
            format!("is too long (maximum is {limit} characters)"),
        );
    }
    errors.into_result()?;
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

impl User {
    pub fn display_name(&self) -> &str {
        self.nickname.as_deref().unwrap_or(&self.name)
    }

    /// A `SELECT "users".*` row.
    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Self::from_prefixed_row(row, "")
    }

    pub(crate) fn projection(table: &str, prefix: &str) -> String {
        [
            "id",
            "name",
            "email_address",
            "password_digest",
            "role",
            "status",
            "bio",
            "icon_name",
            "bot_token_digest",
            "created_at",
            "updated_at",
            "pronouns",
            "nickname",
        ]
        .into_iter()
        .map(|name| format!("{table}.{name} AS {prefix}{name}"))
        .collect::<Vec<_>>()
        .join(",")
    }

    pub(crate) fn from_prefixed_row(row: &Row<'_>, prefix: &str) -> rusqlite::Result<Self> {
        macro_rules! field {
            ($name:literal) => {
                if prefix.is_empty() {
                    field(row, $name)?
                } else {
                    row.get(format!("{prefix}{}", $name).as_str())?
                }
            };
        }
        Ok(Self {
            id: field!("id"),
            name: field!("name"),
            email_address: field!("email_address"),
            password_digest: field!("password_digest"),
            role: field!("role"),
            status: field!("status"),
            bio: field!("bio"),
            icon_name: field!("icon_name"),
            bot_token_digest: field!("bot_token_digest"),
            plain_bot_token: None,
            created_at: field!("created_at"),
            updated_at: field!("updated_at"),
            pronouns: field!("pronouns"),
            nickname: field!("nickname"),
        })
    }

    // Finders and scopes

    pub fn find(conn: &Connection, id: i64) -> Result<Self> {
        Self::find_by_id(conn, id)?.or_not_found("User")
    }

    pub fn find_by_id(conn: &Connection, id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."id" = ? LIMIT 1"#,
            [id],
            Self::from_row,
        )
    }

    /// Read additional facts from the same complete row, without reloading the user.
    pub fn find_by_id_with<T>(
        conn: &Connection,
        id: i64,
        mut project: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Option<(Self, T)>> {
        query_one(
            conn,
            r#"SELECT * FROM users WHERE id=? LIMIT 1"#,
            [id],
            |row| Ok((Self::from_row(row)?, project(row)?)),
        )
    }

    /// `User.active.find(id)`
    pub fn find_active(conn: &Connection, id: i64) -> Result<Self> {
        query_one(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."status" = 0 AND "users"."id" = ? LIMIT 1"#,
            [id],
            Self::from_row,
        )?
        .or_not_found("User")
    }

    pub fn find_by_email_address(conn: &Connection, email_address: &str) -> Result<Option<Self>> {
        query_one(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."email_address" = ? LIMIT 1"#,
            [email_address],
            Self::from_row,
        )
    }

    pub fn all(conn: &Connection) -> Result<Vec<Self>> {
        query_all(conn, r#"SELECT * FROM "users""#, [], Self::from_row)
    }

    pub fn count(conn: &Connection) -> Result<i64> {
        sql::count(conn, r#"SELECT COUNT(*) FROM "users""#, [])
    }

    /// `User.where(id: ids)`
    pub fn where_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."id" IN (SELECT value FROM json_each(?))"#,
            [serde_json::json!(ids).to_string()],
            Self::from_row,
        )
    }

    /// `User.active.ordered`
    pub fn active_ordered(conn: &Connection) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."status" = 0 ORDER BY LOWER(name)"#,
            [],
            Self::from_row,
        )
    }

    /// `User.active`
    pub fn active(conn: &Connection) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."status" = 0"#,
            [],
            Self::from_row,
        )
    }

    /// `User.active.filtered_by(query).ordered`
    pub fn active_filtered_by_ordered(conn: &Connection, query: &str) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."status" = 0 AND (name like ?) ORDER BY LOWER(name)"#,
            [format!("%{query}%")],
            Self::from_row,
        )
    }

    /// `User.active.ordered.without_bots`
    pub fn active_ordered_without_bots(conn: &Connection) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."status" = 0 AND "users"."role" != 2 ORDER BY LOWER(name)"#,
            [],
            Self::from_row,
        )
    }

    /// `User.active_bots.ordered`
    pub fn active_bots_ordered(conn: &Connection) -> Result<Vec<Self>> {
        query_all(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."status" = 0 AND "users"."role" = 2 ORDER BY LOWER(name)"#,
            [],
            Self::from_row,
        )
    }

    /// `User.active_bots.find(id)`
    pub fn find_active_bot(conn: &Connection, id: i64) -> Result<Self> {
        query_one(conn, r#"SELECT * FROM "users" WHERE "users"."status" = 0 AND "users"."role" = 2 AND "users"."id" = ? LIMIT 1"#, [id], Self::from_row)?
            .or_not_found("User")
    }

    /// `User.active.find_by(email_address:)`: an exact primary address lookup.
    pub fn find_active_by_email_address(
        conn: &Connection,
        email_address: &str,
    ) -> Result<Option<Self>> {
        query_one(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."status" = 0 AND "users"."email_address" = ? LIMIT 1"#,
            [email_address],
            Self::from_row,
        )
    }

    /// Resolve a primary or confirmed secondary for password sign-in and reset delivery.
    /// Exact matches take precedence. A normalized match must name one active account across
    /// both address sources. Callers check eligibility after resolving.
    pub fn find_active_by_sign_in_address(
        conn: &Snapshot<'_>,
        address: &str,
    ) -> Result<Option<ResolvedSignInAddress>> {
        if email_addresses::trim(address).is_empty() {
            return Ok(None);
        }
        if let Some(user) = Self::find_active_by_email_address(conn, address)? {
            return Ok(Some(ResolvedSignInAddress {
                user,
                email_address: address.to_owned(),
                secondary_id: None,
            }));
        }
        // Use the secondary NOCASE index and require exact spelling.
        let exact_secondary = query_one(
            conn,
            "SELECT users.*, link.id AS secondary_id
             FROM user_email_addresses link JOIN users ON users.id = link.user_id
             WHERE link.email_address = ?1 COLLATE NOCASE AND link.email_address = ?1
               AND users.status = 0",
            [address],
            |row| {
                Ok(ResolvedSignInAddress {
                    user: Self::from_row(row)?,
                    email_address: address.to_owned(),
                    secondary_id: Some(row.get("secondary_id")?),
                })
            },
        )?;
        if exact_secondary.is_some() {
            return Ok(exact_secondary);
        }

        let normalized = email_addresses::normalize(address);
        let mut query = conn.prepare_cached(
            "SELECT id AS user_id, email_address, NULL AS secondary_id
             FROM users WHERE status = 0 AND email_address IS NOT NULL
             UNION ALL
             SELECT users.id, link.email_address, link.id
             FROM user_email_addresses link JOIN users ON users.id = link.user_id
             WHERE users.status = 0
             ORDER BY secondary_id",
        )?;
        let mut rows = query.query([])?;
        let mut candidate = None;
        let mut ambiguous = false;
        // Scan every address so the position of a collision cannot shorten the lookup.
        while let Some(row) = rows.next()? {
            let email_address: String = row.get("email_address")?;
            if email_addresses::normalize(&email_address) != normalized {
                continue;
            }
            let user_id: i64 = row.get("user_id")?;
            match candidate {
                Some((owner, _, _)) => ambiguous |= owner != user_id,
                None => candidate = Some((user_id, email_address, row.get("secondary_id")?)),
            }
        }
        let Some((user_id, email_address, secondary_id)) = candidate.filter(|_| !ambiguous) else {
            return Ok(None);
        };
        Ok(Some(ResolvedSignInAddress {
            user: Self::find(conn, user_id)?,
            email_address,
            secondary_id,
        }))
    }

    /// The password half of `User.active.authenticate_by(email_address:, password:)`, given
    /// what [`User::find_active_by_sign_in_address`] found. Blocking (bcrypt), so it runs with no
    /// connection held. A blank password returns nil before the lookup in Rails; callers skip
    /// the lookup for one too.
    pub fn authenticated(candidate: Option<Self>, password: &str) -> Option<Self> {
        if password.is_empty() {
            return None;
        }
        match candidate {
            Some(user) => user.authenticate(password).then_some(user),
            None => {
                // authenticate_by hashes anyway so a missing account takes as long as a wrong password.
                let _ = bcrypt::verify(password, DUMMY_DIGEST);
                None
            }
        }
    }

    /// `User.authenticate_bot(bot_key)` (`app/models/user/bot.rb`): the key is `"<id>-<token>"`,
    /// and the token's SHA-256 digest is compared in constant time with `bot_token_digest`. The
    /// plaintext `bot_token` column is never consulted, so a bot without a digest can't
    /// authenticate until its key is reset.
    pub fn authenticate_bot(conn: &Connection, bot_key: &str) -> Result<Option<Self>> {
        // `bot_key.to_s.split("-", 2)`: the token keeps any further dashes.
        let (id, token) = bot_key.split_once('-').unwrap_or((bot_key, ""));
        if is_blank(id) || is_blank(token) || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(None);
        }
        // `find_by(id:)` casts "007" to 7; an id past the integer range finds nothing.
        let Ok(id) = id.parse::<i64>() else {
            return Ok(None);
        };
        let Some(bot) = query_one(
            conn,
            r#"SELECT * FROM "users" WHERE "users"."status" = 0 AND "users"."role" = 2 AND "users"."id" = ? LIMIT 1"#,
            [id],
            Self::from_row,
        )?
        else {
            return Ok(None);
        };
        if super::agent_access::is_personal_user(conn, bot.id)? {
            return Ok(None);
        }
        let Some(digest) = bot.bot_token_digest.as_deref().filter(|d| !is_blank(d)) else {
            return Ok(None);
        };
        Ok(secure_compare(digest.as_bytes(), digest_bot_token(token).as_bytes()).then_some(bot))
    }

    // Creating

    /// Checks a new account's texts, for callers that must refuse them before other writes.
    pub fn validate_lengths(
        name: &str,
        email_address: Option<&str>,
        bio: Option<&str>,
    ) -> Result<()> {
        let mut errors = crate::Errors::default();
        errors.limit_length("name", Some(name), None, NAME_LIMIT);
        errors.limit_length("email_address", email_address, None, EMAIL_ADDRESS_LIMIT);
        errors.limit_length("bio", bio, None, BIO_LIMIT);
        errors.into_result()
    }

    /// The start of a name or bio from another service, which can't be sent back for a shorter one.
    pub fn clip(text: &str, limit: usize) -> String {
        text.chars().take(limit).collect()
    }

    /// `User.create!`: inserts, then grants memberships to every open room after commit.
    pub fn create(tx: &mut Tx<'_>, attributes: NewUser) -> Result<Self> {
        Self::create_with_open_room_grant(tx, attributes, true)
    }

    /// Slack's claimable human placeholders and deactivated historical authors.
    /// The status is assigned on creation, so deactivated authors never receive open rooms.
    pub fn create_slack_placeholder(
        tx: &mut Tx<'_>,
        attributes: NewUser,
        active: bool,
        time_zone: Option<&str>,
        link_allowed: bool,
    ) -> Result<Self> {
        let zone = time_zone.filter(|name| {
            active && crate::slash_commands::time_parser::known_zone(name).is_some()
        });
        let user = Self::create_with_open_room_grant(tx, attributes, active)?;
        tx.conn().execute_cached(
            "UPDATE users SET status = ?, time_zone = ?, google_email_link_allowed = ? WHERE id = ?",
            params![if active { Status::Active } else { Status::Deactivated }, zone, link_allowed, user.id])?;
        Self::find(tx.conn(), user.id)
    }

    /// User.create_bot!(skip_open_room_grant: true), used by RoomMailbox.
    pub fn create_email_bot(tx: &mut Tx<'_>) -> Result<Self> {
        Self::create_integration_bot(tx, "Email")
    }

    /// `User.create_bot!(name:, skip_open_room_grant: true)` for integration bots.
    pub fn create_integration_bot(tx: &mut Tx<'_>, name: &str) -> Result<Self> {
        let token = generate_bot_token();
        Self::create_with_open_room_grant(
            tx,
            NewUser {
                name: name.into(),
                role: Role::Bot,
                bot_token_digest: Some(digest_bot_token(&token)),
                ..Default::default()
            },
            false,
        )
    }

    pub(crate) fn create_webhook_author(tx: &mut Tx<'_>, name: &str) -> Result<Self> {
        Self::create_with_open_room_grant(
            tx,
            NewUser {
                name: name.into(),
                role: Role::WebhookAuthor,
                ..Default::default()
            },
            false,
        )
    }

    pub(crate) fn create_with_open_room_grant(
        tx: &mut Tx<'_>,
        mut attributes: NewUser,
        grant: bool,
    ) -> Result<Self> {
        Self::validate_lengths(
            &attributes.name,
            attributes.email_address.as_deref(),
            attributes.bio.as_deref(),
        )?;
        attributes.pronouns = profile_text(attributes.pronouns, "pronouns", 40)?;
        attributes.nickname = profile_text(attributes.nickname, "nickname", 32)?;
        attributes.icon_name = icon::normalize_name(attributes.icon_name.as_deref());
        icon::validate(tx.conn(), attributes.icon_name.as_deref())?.into_result()?;
        let now = tx.now();
        if let Some(address) = attributes.email_address.as_deref() {
            email_addresses::check_primary(tx, None, address)?;
        }
        let password_digest = attributes.password_digest.map(PasswordDigest::into_string);
        let id: i64 = tx.conn().query_row_cached(
            INSERT,
            params![
                attributes.bio,
                attributes.bot_token_digest,
                now,
                attributes.email_address,
                attributes.icon_name,
                attributes.name,
                password_digest,
                attributes.role,
                if attributes.role == Role::WebhookAuthor {
                    Status::Deactivated
                } else {
                    Status::Active
                },
                now,
                attributes.pronouns,
                attributes.nickname
            ],
            |r| r.get(0),
        )?;
        if grant && attributes.role != Role::WebhookAuthor {
            tx.after_commit(move |tx| grant_membership_to_open_rooms(tx, id));
        }
        Self::find(tx.conn(), id)
    }

    /// `User.create_bot!`: stores the token's digest alone; the returned bot knows its key
    /// (`plain_bot_token`) until it's dropped.
    pub fn create_bot(tx: &mut Tx<'_>, name: &str, webhook_url: Option<&str>) -> Result<Self> {
        Self::create_bot_with_attributes(
            tx,
            NewUser {
                name: name.into(),
                ..Default::default()
            },
            webhook_url,
        )
    }

    /// Bot creation with the same normalized/validated fields as ordinary User creation.
    pub fn create_bot_with_attributes(
        tx: &mut Tx<'_>,
        attributes: NewUser,
        webhook_url: Option<&str>,
    ) -> Result<Self> {
        Self::create_bot_with_grants(tx, attributes, webhook_url, OpenRoomGrants::AfterCommit)
    }

    /// Creates a bot and controls when its default open-room memberships are written.
    pub fn create_bot_with_grants(
        tx: &mut Tx<'_>,
        mut attributes: NewUser,
        webhook_url: Option<&str>,
        grants: OpenRoomGrants,
    ) -> Result<Self> {
        let token = generate_bot_token();
        attributes.role = Role::Bot;
        attributes.bot_token_digest = Some(digest_bot_token(&token));
        let mut user = Self::create_with_open_room_grant(
            tx,
            attributes,
            grants == OpenRoomGrants::AfterCommit,
        )?;
        if grants == OpenRoomGrants::InTransaction {
            grant_membership_to_open_rooms(tx, user.id)?;
        }
        user.plain_bot_token = Some(token);
        if let Some(url) = webhook_url {
            Webhook::create(tx, user.id, Some(url))?;
        }
        Ok(user)
    }

    // Updating

    /// `Users::TimeZonesController`: auto-detection only fills an unset, non-explicit choice.
    /// Use the same User validations as the other settings writes, including persisted fields.
    pub fn detect_browser_time_zone(
        tx: &Tx<'_>,
        user_id: i64,
        zone: &str,
    ) -> Result<Option<String>> {
        let (saved, explicit): (Option<String>, bool) = tx.conn().query_row(
            "SELECT time_zone,time_zone_explicit FROM users WHERE id=?",
            [user_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if crate::slash_commands::time_parser::known_zone(zone).is_some()
            && !explicit
            && saved
                .as_deref()
                .is_none_or(|zone| zone.chars().all(char::is_whitespace))
        {
            crate::slash_commands::user_settings::update(
                tx,
                user_id,
                serde_json::json!({"time_zone":zone}),
            )?;
        }
        Self::saved_time_zone(tx.conn(), user_id)
    }

    pub fn saved_time_zone(conn: &Connection, user_id: i64) -> Result<Option<String>> {
        Ok(
            conn.query_row_cached("SELECT time_zone FROM users WHERE id=?", [user_id], |row| {
                row.get(0)
            })?,
        )
    }

    /// `Current.user.touch(:tour_completed_at)`: refresh both stamps, skipping validations.
    pub fn complete_tour(tx: &Tx<'_>, user_id: i64) -> Result<()> {
        let now = tx.now();
        let revision = Self::revision_for_touch(tx, user_id, now)?;
        tx.conn().execute(
            "UPDATE users SET tour_completed_at=?,updated_at=? WHERE id=?",
            params![now, revision, user_id],
        )?;
        Ok(())
    }

    /// `user.update(attributes)`: writes only what changed, and nothing at all (not even
    /// `updated_at`) when nothing did.
    pub fn update(&mut self, tx: &mut Tx<'_>, changes: UserChanges) -> Result<()> {
        let pronouns = changes
            .pronouns
            .map(|value| profile_text(value, "pronouns", 40))
            .transpose()?;
        let nickname = changes
            .nickname
            .map(|value| profile_text(value, "nickname", 32))
            .transpose()?;
        let plain_bot_token = self.plain_bot_token.clone();
        self.reload(tx.conn())?;
        self.plain_bot_token = plain_bot_token;
        self.ensure_account_user()?;
        let mut errors = crate::Errors::default();
        errors.limit_length(
            "name",
            changes.name.as_deref(),
            Some(&self.name),
            NAME_LIMIT,
        );
        errors.limit_length(
            "bio",
            changes.bio.as_ref().and_then(Option::as_deref),
            Some(self.bio.as_deref().unwrap_or("")),
            BIO_LIMIT,
        );
        // Deactivation adds a marker to the address it already has.
        if changes.status != Some(Status::Deactivated) {
            errors.limit_length(
                "email_address",
                changes.email_address.as_ref().and_then(Option::as_deref),
                Some(self.email_address.as_deref().unwrap_or("")),
                EMAIL_ADDRESS_LIMIT,
            );
        }
        errors.into_result()?;
        let email_change = changes
            .email_address
            .filter(|email| *email != self.email_address);
        if let Some(address) = email_change.as_ref().and_then(Option::as_deref) {
            match email_addresses::check_primary(tx, Some(self.id), address) {
                Ok(None) => {}
                Ok(Some(_)) => {
                    return Err(email_addresses::invalid_primary(
                        "This address is already linked to your account. Use Make primary under Email addresses.",
                    ));
                }
                Err(error) if error.is_record_not_unique() => {
                    return Err(email_addresses::invalid_primary("is already taken"));
                }
                Err(error) => return Err(error),
            }
        }
        if changes.role == Some(Role::WebhookAuthor) {
            return Err(crate::Error::RecordNotFound("User"));
        }
        // `User::StatusSettings`: blank Not set normalizes to nil; unknown zones fail save.
        let zone = changes
            .time_zone
            .map(|zone| zone.filter(|value| !campfire_richtext::ruby::is_blank(value)));
        let current_zone: Option<String> =
            tx.conn()
                .query_row_cached("SELECT time_zone FROM users WHERE id=?", [self.id], |r| {
                    r.get(0)
                })?;
        // Rails validates the effective zone on every save, including an unchanged
        // persisted value; no other field or security marker may bypass that validation.
        if zone
            .as_ref()
            .unwrap_or(&current_zone)
            .as_deref()
            .filter(|name| !campfire_richtext::ruby::is_blank(name))
            .is_some_and(|name| crate::slash_commands::time_parser::known_zone(name).is_none())
        {
            let mut errors = crate::Errors::default();
            errors.add("time_zone", "is not a valid time zone");
            return Err(crate::Error::RecordInvalid(errors));
        }
        let icon = changes
            .icon_name
            .map(|name| icon::normalize_name(name.as_deref()));
        if let Some(name) = &icon
            && *name != self.icon_name
        {
            icon::validate(tx.conn(), name.as_deref())?.into_result()?;
        }
        let mut sets: Vec<(&str, Box<dyn rusqlite::ToSql>)> = Vec::new();
        if let Some(value) = pronouns.filter(|value| *value != self.pronouns) {
            sets.push(("pronouns", Box::new(value)));
        }
        if let Some(value) = nickname.filter(|value| *value != self.nickname) {
            sets.push(("nickname", Box::new(value)));
        }
        if let Some(name) = icon.filter(|name| *name != self.icon_name) {
            self.icon_name = name.clone();
            sets.push(("icon_name", Box::new(name)));
        }
        if let Some(name) = changes.name.filter(|n| *n != self.name) {
            self.name = name.clone();
            sets.push(("name", Box::new(name)));
        }
        if let Some(email) = email_change {
            self.email_address = email.clone();
            sets.push(("email_address", Box::new(email)));
        }
        if let Some(digest) = changes.password_digest.map(PasswordDigest::into_string) {
            self.password_digest = Some(digest.clone());
            sets.push(("password_digest", Box::new(digest)));
        }
        if let Some(role) = changes.role.filter(|r| *r != self.role) {
            self.role = role;
            sets.push(("role", Box::new(role)));
        }
        if let Some(status) = changes.status.filter(|s| *s != self.status) {
            if status != Status::Active {
                crate::models::huddle_grant::HuddleGrant::revoke_for_user(
                    tx,
                    self.id,
                    &crate::models::room_delete::HuddleConfig::from_env(),
                )?;
                crate::models::AgentGrant::revoke_for_user(tx, self.id)?;
            }
            self.status = status;
            sets.push(("status", Box::new(status)));
        }
        if let Some(bio) = changes.bio.filter(|b| *b != self.bio) {
            self.bio = bio.clone();
            sets.push(("bio", Box::new(bio)));
        }
        if let Some(at) = changes.email_self_changed_at {
            sets.push(("email_self_changed_at", Box::new(at)));
        }
        if changes.allow_google_email_link {
            let (at, allowed): (Option<Timestamp>, bool) = tx.conn().query_row(
                "SELECT email_self_changed_at,google_email_link_allowed FROM users WHERE id=?",
                [self.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if at.is_some() {
                sets.push(("email_self_changed_at", Box::new(None::<Timestamp>)));
            }
            if !allowed {
                sets.push(("google_email_link_allowed", Box::new(true)));
            }
        }
        // These profile preferences are not part of the compact User projection. Compare
        // stored values so an unchanged assignment doesn't touch updated_at (Rails dirty tracking).
        if let Some(zone) = zone
            && zone != current_zone
        {
            sets.push(("time_zone", Box::new(zone)));
        }
        if let Some(explicit) = changes.time_zone_explicit {
            let current: Option<bool> = tx.conn().query_row(
                "SELECT time_zone_explicit FROM users WHERE id=?",
                [self.id],
                |r| r.get(0),
            )?;
            if current != Some(explicit) {
                sets.push(("time_zone_explicit", Box::new(explicit)));
            }
        }
        if sets.is_empty() {
            return Ok(());
        }
        // Rails stamps `updated_at = now`, even when a frozen clock repeats the stored value, and
        // classic responses hash it (the avatar ETag is `users/<id>-<updated_at>`). Keep that
        // value; only never move it backwards past a later persisted change. Two different rows
        // can therefore share a revision (a ban and its unban on a repeated clock); the SPA
        // orders those by request observation (`mergeUserList` in frontend/src/store/ordering.ts).
        let revision = Self::revision_for_touch(tx, self.id, tx.now())?;
        sets.push(("updated_at", Box::new(revision)));
        let assignments: Vec<String> = sets.iter().map(|(c, _)| format!(r#""{c}" = ?"#)).collect();
        let sql = format!(
            r#"UPDATE "users" SET {} WHERE "users"."id" = ?"#,
            assignments.join(", ")
        );
        let mut values: Vec<&dyn rusqlite::ToSql> = sets.iter().map(|(_, v)| v.as_ref()).collect();
        values.push(&self.id);
        tx.conn().execute_cached(&sql, values.as_slice())?;
        let plain_bot_token = self.plain_bot_token.clone();
        self.reload(tx.conn())?;
        self.plain_bot_token = plain_bot_token;
        Ok(())
    }

    /// Consume the confirmed row in the same transaction as the primary email change.
    pub fn promote_email_address(&mut self, tx: &mut Tx<'_>, id: i64) -> Result<Option<String>> {
        self.reload(tx.conn())?;
        self.ensure_account_user()?;
        let linked = email_addresses::EmailAddress::find_owned(tx.conn(), self.id, id)?
            .ok_or(crate::Error::RecordNotFound("EmailAddress"))?;
        let previous = self.email_address.clone();
        if let Some(address) = previous
            .as_deref()
            .filter(|address| !address.trim().is_empty())
            && email_addresses::primary_conflict_for_secondary(tx.conn(), address, Some(self.id))?
        {
            return Err(email_addresses::invalid_primary(
                "can't be changed because another account uses your current primary address",
            ));
        }
        if email_addresses::primary_conflict_for_secondary(
            tx.conn(),
            &linked.email_address,
            Some(self.id),
        )? {
            return Err(email_addresses::invalid_primary("is already taken"));
        }
        email_addresses::EmailAddress::remove(tx, self.id, id)?;
        self.update(
            tx,
            UserChanges {
                email_address: Some(Some(linked.email_address)),
                ..Default::default()
            },
        )?;
        Ok(previous)
    }

    pub(crate) fn revision_for_touch(
        tx: &Tx<'_>,
        user_id: i64,
        now: Timestamp,
    ) -> Result<Timestamp> {
        let previous = tx.conn().query_row(
            "SELECT updated_at FROM users WHERE id=?",
            [user_id],
            |row| row.get::<_, Timestamp>(0),
        )?;
        Ok(now.max(previous))
    }

    pub fn set_icon_name(&mut self, tx: &mut Tx<'_>, name: Option<&str>) -> Result<()> {
        self.update(
            tx,
            UserChanges {
                icon_name: Some(name.map(str::to_owned)),
                ..Default::default()
            },
        )
    }

    /// `update_bot!`: the webhook first, then the user, in one transaction.
    pub fn update_bot(
        &mut self,
        tx: &mut Tx<'_>,
        changes: UserChanges,
        webhook_url: Option<&str>,
    ) -> Result<()> {
        Self::find(tx.conn(), self.id)?.ensure_account_user()?;
        if webhook_url.is_some_and(|url| !url.trim().is_empty())
            && super::agent_access::is_personal_user(tx.conn(), self.id)?
        {
            let mut errors = crate::Errors::default();
            errors.add("webhook_url", "is not available to personal agents");
            errors.into_result()?;
        }
        let webhook = Webhook::find_by_user(tx.conn(), self.id)?;
        match (webhook_url.filter(|u| !u.trim().is_empty()), webhook) {
            (Some(url), Some(mut webhook)) => webhook.update_url(tx, url)?,
            (Some(url), None) => {
                Webhook::create(tx, self.id, Some(url))?;
            }
            (None, Some(webhook)) => webhook.destroy(tx)?,
            (None, None) => {}
        }
        self.update(tx, changes)
    }

    /// `reset_bot_key`: a new token, invalidating the old key. `update! bot_token: nil,
    /// bot_token_digest:` stores the digest alone and clears any retired plaintext; the new key
    /// is known on `self` afterwards.
    pub fn reset_bot_key(&mut self, tx: &mut Tx<'_>) -> Result<String> {
        Self::find(tx.conn(), self.id)?.ensure_account_user()?;
        if super::agent_access::is_personal_user(tx.conn(), self.id)? {
            let mut errors = crate::Errors::default();
            errors.add("bot_key", "is not available to personal agents");
            errors.into_result()?;
        }
        let token = generate_bot_token();
        let digest = digest_bot_token(&token);
        let now = tx.now();
        let revision = Self::revision_for_touch(tx, self.id, now)?;
        tx.conn().execute_cached(
            r#"UPDATE "users" SET "bot_token" = NULL, "bot_token_digest" = ?, "updated_at" = ? WHERE "users"."id" = ?"#,
            params![digest, revision, self.id],
        )?;
        self.reload(tx.conn())?;
        self.plain_bot_token = Some(token);
        Ok(self.bot_key())
    }

    /// `deactivate`: disconnects sockets first (mid-transaction, as Rails does), then removes
    /// non-direct memberships, push subscriptions, searches and sessions, and scrambles the
    /// email address.
    pub fn deactivate(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.deactivate_with_audit(tx, &super::audit_log::Context::default())
    }
    pub fn deactivate_with_audit(
        &mut self,
        tx: &mut Tx<'_>,
        audit: &super::audit_log::Context,
    ) -> Result<()> {
        self.close_remote_connections(tx, false);
        // An agent's approvals leave their owners' and admins' inboxes with its user.
        let approvals = crate::sql::query_all(
            tx.conn(),
            "SELECT a.id FROM agent_approvals a JOIN agents g ON g.id = a.agent_id WHERE g.user_id = ? AND a.action!='swarm.review_report'",
            [self.id],
            |row| row.get::<_, i64>(0),
        )?;
        crate::ActivityItem::emit_hidden_for_sources(tx, "AgentApproval", &approvals)?;
        let hosted_stages = super::stage::hosted_room_ids(tx, self.id)?;
        super::stream::Stream::end_for_user(tx, self.id)?;
        let conn = tx.conn();
        conn.execute_cached(
            r#"DELETE FROM "memberships" WHERE ("memberships"."id") IN (SELECT "memberships"."id" FROM "memberships" INNER JOIN "rooms" AS "room" ON "room"."id" = "memberships"."room_id" WHERE "memberships"."user_id" = ? AND "room"."type" != ?)"#,
            params![self.id, "Rooms::Direct"],
        )?;
        for room_id in hosted_stages {
            super::stage::host_departed(
                tx,
                room_id,
                self.id,
                &super::room_delete::HuddleConfig::from_env(),
            )?;
        }
        let conn = tx.conn();
        conn.execute_cached(
            r#"DELETE FROM "push_subscriptions" WHERE "push_subscriptions"."user_id" = ?"#,
            [self.id],
        )?;
        conn.execute_cached(
            r#"DELETE FROM "searches" WHERE "searches"."user_id" = ?"#,
            [self.id],
        )?;
        conn.execute_cached("DELETE FROM two_factor_setup_secrets WHERE session_id IN (SELECT id FROM sessions WHERE user_id=?)", [self.id])?;
        conn.execute_cached(
            r#"DELETE FROM "sessions" WHERE "sessions"."user_id" = ?"#,
            [self.id],
        )?;
        for disconnect in tx.env().user_deactivation_hooks.clone() {
            disconnect(tx, self)?;
        }
        conn.execute_cached("DELETE FROM user_devices WHERE user_id = ?", [self.id])?;
        lifecycle::deactivate(tx, self.id, audit)?;
        let mut released_addresses: Vec<String> = query_all(
            conn,
            "DELETE FROM user_email_addresses WHERE user_id = ? RETURNING email_address",
            [self.id],
            |row| row.get(0),
        )?;
        let previous: Option<String> = conn.query_row_cached(
            "SELECT email_address FROM users WHERE id=?",
            [self.id],
            |row| row.get(0),
        )?;
        let email = previous.as_ref().map(|address| {
            let uuid = sql::uuid();
            address.replace('@', &format!("-deactivated-{uuid}@"))
        });
        if previous != email {
            released_addresses.extend(previous);
        }
        // app/models/user.rb: manual OOO cannot survive account deactivation.
        conn.execute_cached(
            "UPDATE users SET ooo_until=NULL, ooo_note=NULL, ooo_broadcast=NULL WHERE id=?",
            [self.id],
        )?;
        self.update(
            tx,
            UserChanges {
                status: Some(Status::Deactivated),
                email_address: Some(email),
                ..Default::default()
            },
        )?;
        email_addresses::record_deactivation(tx, self.id, &released_addresses)
    }

    /// `User::Bannable#ban`
    pub fn ban(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        self.ban_with_audit(tx, &super::audit_log::Context::default())
    }
    pub fn ban_with_audit(
        &mut self,
        tx: &mut Tx<'_>,
        audit: &super::audit_log::Context,
    ) -> Result<()> {
        // create_bans_from_sessions: `sessions.pluck(:ip_address).compact_blank.uniq`
        let ips: Vec<Option<String>> = query_all(
            tx.conn(),
            r#"SELECT "sessions"."ip_address" FROM "sessions" WHERE "sessions"."user_id" = ?"#,
            [self.id],
            |r| r.get(0),
        )?;
        let mut seen = Vec::new();
        for ip in ips.into_iter().flatten().filter(|ip| !ip.trim().is_empty()) {
            if !seen.contains(&ip) {
                Ban::create(tx, self.id, &ip)?;
                seen.push(ip);
            }
        }
        // apply_ban
        self.close_remote_connections(tx, false);
        super::stream::Stream::end_for_user(tx, self.id)?;
        for session in self.sessions(tx.conn())? {
            session.destroy(tx)?;
        }
        super::PushSubscription::destroy_for_user(tx, self.id, None)?;
        tx.emit_after_commit(Event::RemoveBannedContent { user_id: self.id });
        super::agent_lifecycle::suspend_owned(tx, self.id, audit)?;
        self.update(
            tx,
            UserChanges {
                status: Some(Status::Banned),
                ..Default::default()
            },
        )
    }

    pub fn unban(&mut self, tx: &mut Tx<'_>) -> Result<()> {
        Self::find(tx.conn(), self.id)?.ensure_account_user()?;
        tx.conn().execute_cached(
            r#"DELETE FROM "bans" WHERE "bans"."user_id" = ?"#,
            [self.id],
        )?;
        self.update(
            tx,
            UserChanges {
                status: Some(Status::Active),
                ..Default::default()
            },
        )
    }

    /// `remove_banned_content`: destroys every message the user wrote. Returns them so the
    /// caller can `broadcast_remove` each one.
    pub fn remove_banned_content(&self, tx: &mut Tx<'_>) -> Result<Vec<Message>> {
        let messages = Message::by_creator(tx.conn(), self.id)?;
        for message in &messages {
            message.destroy(tx)?;
        }
        Ok(messages)
    }

    /// `reset_remote_connections`: disconnect this user's sockets and let them reconnect.
    pub fn reset_remote_connections(&self, tx: &mut Tx<'_>) {
        self.close_remote_connections(tx, true);
    }

    /// After commit: a connection authenticating meanwhile then either finds the sessions gone or
    /// is already listening for this (see `campfire_cable`'s connection setup).
    fn close_remote_connections(&self, tx: &mut Tx<'_>, reconnect: bool) {
        tx.emit_after_commit(Event::DisconnectUser {
            user_id: self.id,
            reconnect,
        });
    }

    /// `deliver_webhook_later(message)`: only bots with a webhook.
    pub fn deliver_webhook_later(&self, tx: &mut Tx<'_>, message_id: i64) -> Result<()> {
        if Webhook::find_by_user(tx.conn(), self.id)?.is_some() {
            tx.emit_after_commit(Event::DeliverWebhook {
                bot_id: self.id,
                message_id,
            });
        }
        Ok(())
    }

    // Associations

    pub fn memberships(&self, conn: &Connection) -> Result<Vec<Membership>> {
        Membership::for_user(conn, self.id)
    }

    pub fn sessions(&self, conn: &Connection) -> Result<Vec<Session>> {
        Session::for_user(conn, self.id)
    }

    pub fn webhook(&self, conn: &Connection) -> Result<Option<Webhook>> {
        Webhook::find_by_user(conn, self.id)
    }

    pub fn webhook_url(&self, conn: &Connection) -> Result<Option<String>> {
        Ok(self.webhook(conn)?.and_then(|w| w.url))
    }

    // Attributes

    /// `name.scan(/\b\w/).join`. Ruby's `\w` is ASCII-only, but `\b` treats any Unicode
    /// letter or digit as a word character, so "Émile" contributes nothing.
    pub fn initials(&self) -> String {
        static WORD: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"\A[\p{Alphabetic}\p{Mark}\p{Number}\p{Connector_Punctuation}\p{Join_Control}]\z",
            )
            .unwrap()
        });
        let mut initials = String::new();
        let mut previous_word = false;
        for c in self.display_name().chars() {
            if (c.is_ascii_alphanumeric() || c == '_') && !previous_word {
                initials.push(c);
            }
            previous_word = WORD.is_match(c.encode_utf8(&mut [0; 4]));
        }
        initials
    }

    /// `[ name, bio ].compact_blank.join(" – ")`
    pub fn title(&self) -> String {
        [Some(self.display_name()), self.bio.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" – ")
    }

    /// `plain_bot_key`: the full key while it's still known (just created or reset).
    pub fn plain_bot_key(&self) -> Option<String> {
        self.plain_bot_token
            .as_deref()
            .filter(|token| !is_blank(token))
            .map(|token| format!("{}-{token}", self.id))
    }

    /// `bot_key`: the full key while it's still known, otherwise [`BOT_KEY_PLACEHOLDER`]. Stored
    /// bots never reveal their key.
    pub fn bot_key(&self) -> String {
        self.plain_bot_key()
            .unwrap_or_else(|| BOT_KEY_PLACEHOLDER.to_string())
    }

    /// `can_administer?(record)`: administrators, the record's creator, or a new record.
    pub fn can_administer(&self, record_creator_id: Option<i64>, record_is_new: bool) -> bool {
        self.is_administrator() || record_creator_id == Some(self.id) || record_is_new
    }

    /// `has_secure_password`'s `authenticate`.
    pub fn authenticate(&self, password: &str) -> bool {
        match self.password_digest.as_deref() {
            Some(digest) if !digest.is_empty() => bcrypt::verify(password, digest).unwrap_or(false),
            _ => false,
        }
    }

    /// Rails `email_change_requested?`: strip, then Unicode `casecmp?`. The submitted
    /// value is still saved verbatim; only the security check uses this comparison.
    pub fn email_change_requested(&self, submitted: &str) -> bool {
        use campfire_richtext::ruby::strip;
        rails_compat::unicode::fold(strip(submitted))
            != rails_compat::unicode::fold(strip(self.email_address.as_deref().unwrap_or("")))
    }

    /// Google-provisioned accounts have no existing password to confirm.
    pub fn current_password_confirmed(&self, submitted: &str) -> bool {
        self.password_digest
            .as_deref()
            .is_none_or(campfire_richtext::ruby::is_blank)
            || self.authenticate(submitted)
    }

    pub fn is_member(&self) -> bool {
        self.role == Role::Member
    }

    pub fn is_administrator(&self) -> bool {
        self.role == Role::Administrator
    }

    pub fn is_bot(&self) -> bool {
        matches!(self.role, Role::Bot | Role::WebhookAuthor)
    }

    fn ensure_account_user(&self) -> Result<()> {
        if self.role == Role::WebhookAuthor {
            return Err(crate::Error::RecordNotFound("User"));
        }
        Ok(())
    }

    pub fn is_active(&self) -> bool {
        self.status == Status::Active && self.role != Role::WebhookAuthor
    }

    pub fn is_deactivated(&self) -> bool {
        self.status == Status::Deactivated
    }

    pub fn is_banned(&self) -> bool {
        self.status == Status::Banned
    }

    /// `attachable_plain_text_representation`
    pub fn attachable_plain_text_representation(&self) -> String {
        format!("@{}", self.display_name())
    }

    pub fn reload(&mut self, conn: &Connection) -> Result<()> {
        *self = Self::find(conn, self.id)?;
        Ok(())
    }
}

/// `MENTION_CONTENT_TYPE`
pub const MENTION_CONTENT_TYPE: &str = "application/vnd.campfire.mention";

/// `User::Bot::BOT_KEY_PLACEHOLDER`
pub const BOT_KEY_PLACEHOLDER: &str = "BOT_KEY";

/// `User.generate_bot_token`
pub fn generate_bot_token() -> String {
    sql::alphanumeric(12)
}

/// `User.digest_bot_token(token)`: `Digest::SHA256.hexdigest(token.to_s)`.
pub fn digest_bot_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// `ActiveSupport::SecurityUtils.secure_compare`: false for different lengths, otherwise a
/// comparison whose time doesn't depend on where the inputs differ (`subtle`'s `ct_eq`, which
/// like Rails lets only the length leak).
pub fn secure_compare(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

/// `blank?` for a string: empty or whitespace only.
fn is_blank(s: &str) -> bool {
    s.chars().all(char::is_whitespace)
}

/// A password hashed for `password_digest`. Hashing takes about 250 ms at cost 12, so it's done
/// before the write that saves it, never on the writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswordDigest(String);

impl PasswordDigest {
    /// `BCrypt::Password.create(password, cost:)`. Blocking.
    pub fn create(password: &str, cost: u32) -> Result<Self> {
        password_digest(password, cost).map(Self)
    }

    /// [`PasswordDigest::create`] on the blocking pool.
    pub async fn hash(password: String, cost: u32) -> Result<Self> {
        tokio::task::spawn_blocking(move || Self::create(&password, cost))
            .await
            .map_err(|e| crate::Error::Other(e.to_string()))?
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

/// `BCrypt::Password.create(password, cost:)`, in the `$2a$` format bcrypt-ruby writes.
pub fn password_digest(password: &str, cost: u32) -> Result<String> {
    bcrypt::hash_with_result(password, cost)
        .map(|parts| parts.format_for_version(bcrypt::Version::TwoA))
        .map_err(|e| crate::Error::Other(e.to_string()))
}

const DUMMY_DIGEST: &str = "$2a$12$FiKmSp4UhLvSB4Sd/ZUjQunyKP6.NjDRHdr5LnKUVk.BUn4Mq12WS";

/// `after_create_commit :grant_membership_to_open_rooms`: `Rooms::Open.alive` (`app/models/user.rb`).
fn grant_membership_to_open_rooms(tx: &mut Tx<'_>, user_id: i64) -> Result<()> {
    if super::agent_access::is_personal_user(tx.conn(), user_id)? {
        return Ok(());
    }
    let sqlite_now = tx.env().sqlite_now_sql();
    let room_ids: Vec<i64> = query_all(
        tx.conn(),
        r#"SELECT "rooms"."id" FROM "rooms" WHERE "rooms"."type" = ? AND "rooms"."deleted_at" IS NULL"#,
        ["Rooms::Open"],
        |r| r.get(0),
    )?;
    for room_ids in room_ids.chunks(crate::models::room::MEMBERSHIP_INSERT_BATCH) {
        let rows: Vec<String> = room_ids
            .iter()
            .map(|_| format!("({sqlite_now}, ?, {sqlite_now}, ?)"))
            .collect();
        let sql = format!(
            r#"INSERT INTO "memberships" ("created_at","room_id","updated_at","user_id") VALUES {} ON CONFLICT  DO NOTHING RETURNING "id""#,
            rows.join(", ")
        );
        let values: Vec<i64> = room_ids
            .iter()
            .flat_map(|room_id| [*room_id, user_id])
            .collect();
        let mut stmt = tx.conn().prepare(&sql)?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        while rows.next()?.is_some() {}
    }
    Ok(())
}

pub mod status_form;
