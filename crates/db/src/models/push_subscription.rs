//! `reference/app/models/push/subscription.rb`, and the subscriber queries of
//! `reference/app/models/room/message_pusher.rb`. Delivery lives in the app.

use rusqlite::{Connection, Row, params};

use crate::database::Tx;
use crate::error::{Errors, OptionalExt, Result};
use crate::models::{
    DeviceClass, Membership, Message, NotificationKind, NotificationPolicy, Room, User,
    UserStatusSettings, WorkspacePresenceLease,
};
use crate::rich_text::RichText;
use crate::sql::{self, CachedStatements, placeholders, query_all, query_one};
use crate::time::Timestamp;

/// `Push::Subscription::PERMITTED_ENDPOINT_HOSTS`
pub const PERMITTED_ENDPOINT_HOSTS: &[&str] = &[
    "jmt17.google.com",
    "fcm.googleapis.com",
    "updates.push.services.mozilla.com",
    "web.push.apple.com",
    "notify.windows.com",
];

#[derive(Debug, Clone, PartialEq)]
pub struct PushSubscription {
    pub id: i64,
    pub user_id: i64,
    pub endpoint: Option<String>,
    pub p256dh_key: Option<String>,
    pub auth_key: Option<String>,
    pub user_agent: Option<String>,
    pub device_class: Option<DeviceClass>,
    /// The session that last enrolled it; `None` for one saved before sessions were recorded.
    pub session_id: Option<i64>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Durable Rust adapter for the pinned Rails controller's inline test delivery. Capture the
/// random UUID and absolute request path at enqueue, then read the subscription/badge at run.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TestNotificationJob {
    pub subscription_id: i64,
    pub user_id: i64,
    pub body: String,
    pub path: String,
}
impl crate::Job for TestNotificationJob {
    const CLASS: &'static str = "Push::Subscription::TestNotificationJob";
}

/// Only an active account's devices are notified.
const ACTIVE_OWNER: &str =
    r#""push_subscriptions"."user_id" IN (SELECT id FROM users WHERE status = 0)"#;

/// How long a payload's title and body may be, counted as the bytes they take in the JSON
/// message. An encrypted Web Push record holds at most 4096 bytes: 4078 of JSON once the padding
/// and tag are in, and the icon, path and badge take under 150 of that.
pub const MAX_PAYLOAD_TITLE_BYTES: usize = 256;
pub const MAX_PAYLOAD_BODY_BYTES: usize = 3072;

/// What `Room::MessagePusher#build_payload` sends.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PushPayload {
    pub title: String,
    pub body: String,
    pub path: String,
    pub tag: Option<String>,
}

impl PushPayload {
    /// Rails does not truncate Web Push payloads. The transport rejects oversized records.
    pub fn new(title: String, body: String, path: String, tag: Option<String>) -> Self {
        Self {
            title,
            body,
            path,
            tag,
        }
    }
    /// Legacy explicit truncation helper. Smartfire's production pushers use [`Self::new`].
    pub fn fitted(title: String, body: String, path: String) -> Self {
        Self {
            title: truncate_json_string(title, MAX_PAYLOAD_TITLE_BYTES),
            body: truncate_json_string(body, MAX_PAYLOAD_BODY_BYTES),
            path,
            tag: None,
        }
    }
}

impl PushSubscription {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            user_id: row.get("user_id")?,
            endpoint: row.get("endpoint")?,
            p256dh_key: row.get("p256dh_key")?,
            auth_key: row.get("auth_key")?,
            user_agent: row.get("user_agent")?,
            device_class: row.get("device_class")?,
            session_id: row.get("session_id")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    /// An unsaved subscription, for validation.
    pub fn new(
        user_id: i64,
        endpoint: Option<&str>,
        p256dh_key: Option<&str>,
        auth_key: Option<&str>,
        user_agent: Option<&str>,
    ) -> Self {
        Self {
            id: 0,
            user_id,
            endpoint: endpoint.map(Into::into),
            p256dh_key: p256dh_key.map(Into::into),
            auth_key: auth_key.map(Into::into),
            user_agent: user_agent.map(Into::into),
            device_class: None,
            session_id: None,
            created_at: Timestamp::from_second(0),
            updated_at: Timestamp::from_second(0),
        }
    }

    pub fn find(conn: &Connection, id: i64) -> Result<Self> {
        query_one(
            conn,
            r#"SELECT * FROM "push_subscriptions" WHERE "push_subscriptions"."id" = ? LIMIT 1"#,
            [id],
            Self::from_row,
        )?
        .or_not_found("Push::Subscription")
    }

    pub fn count(conn: &Connection) -> Result<i64> {
        sql::count(conn, r#"SELECT COUNT(*) FROM "push_subscriptions""#, [])
    }

    pub fn for_user(conn: &Connection, user_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            &format!(
                r#"SELECT * FROM "push_subscriptions" WHERE "push_subscriptions"."user_id" = ? AND {ACTIVE_OWNER}"#
            ),
            [user_id],
            Self::from_row,
        )
    }

    pub fn for_users(conn: &Connection, user_ids: &[i64]) -> Result<Vec<Self>> {
        if user_ids.is_empty() {
            return Ok(Vec::new());
        }
        query_all(
            conn,
            &format!(
                "SELECT * FROM push_subscriptions WHERE user_id IN ({}) AND {ACTIVE_OWNER}",
                placeholders(user_ids.len())
            ),
            rusqlite::params_from_iter(user_ids),
            Self::from_row,
        )
    }
    pub fn for_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<Self>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        query_all(
            conn,
            &format!(
                "SELECT * FROM push_subscriptions WHERE id IN ({}) AND {ACTIVE_OWNER} ORDER BY id",
                placeholders(ids.len())
            ),
            rusqlite::params_from_iter(ids),
            Self::from_row,
        )
    }

    /// `user.push_subscriptions.find_by(endpoint:, p256dh_key:, auth_key:)`
    pub fn find_for_user_by_keys(
        conn: &Connection,
        user_id: i64,
        endpoint: &str,
        p256dh_key: &str,
        auth_key: &str,
    ) -> Result<Option<Self>> {
        query_one(
            conn,
            r#"SELECT * FROM "push_subscriptions" WHERE "push_subscriptions"."user_id" = ? AND "push_subscriptions"."endpoint" = ? AND "push_subscriptions"."p256dh_key" = ? AND "push_subscriptions"."auth_key" = ? LIMIT 1"#,
            params![user_id, endpoint, p256dh_key, auth_key],
            Self::from_row,
        )
    }

    /// `create`: validates (see [`PushSubscription::validate`]) then inserts.
    pub fn create(
        tx: &mut Tx<'_>,
        subscription: &PushSubscription,
        resolve: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        subscription.validate(resolve).into_result()?;
        let now = tx.now();
        let id: i64 = tx.conn().query_row_cached(
            r#"INSERT INTO "push_subscriptions" ("auth_key", "created_at", "endpoint", "p256dh_key", "updated_at", "user_agent", "user_id", "device_class", "session_id") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING "id""#,
            params![subscription.auth_key, now, subscription.endpoint, subscription.p256dh_key, now, subscription.user_agent, subscription.user_id, subscription.device_class, subscription.session_id],
            |r| r.get(0),
        )?;
        Ok(Self {
            id,
            created_at: now,
            updated_at: now,
            ..subscription.clone()
        })
    }

    /// Enrolled again, by `session`, which it goes with from now on. A subscription older than
    /// that session counts as made now, for [`Self::destroy_for_session`].
    pub fn touch_for_device(
        &self,
        tx: &mut Tx<'_>,
        device_class: Option<DeviceClass>,
        session: Option<&crate::Session>,
    ) -> Result<()> {
        tx.conn().execute_cached(
            "UPDATE push_subscriptions SET updated_at=?1, device_class=COALESCE(?2,device_class), \
             session_id=COALESCE(?5,session_id), \
             created_at=CASE WHEN created_at < ?4 THEN ?1 ELSE created_at END \
             WHERE id=?3 AND (?2 IS NULL OR device_class IS NOT ?2 OR created_at < ?4 \
               OR session_id IS NOT COALESCE(?5,session_id))",
            params![
                tx.now(),
                device_class,
                self.id,
                session.map(|session| session.created_at),
                session.map(|session| session.id)
            ],
        )?;
        Ok(())
    }

    pub fn device_class(&self) -> DeviceClass {
        self.device_class.unwrap_or(DeviceClass::Unknown)
    }

    pub fn destroy(&self, tx: &mut Tx<'_>) -> Result<()> {
        tx.conn().execute_cached(
            r#"DELETE FROM "push_subscriptions" WHERE "push_subscriptions"."id" = ?"#,
            [self.id],
        )?;
        Ok(())
    }

    /// `Push::Subscription.destroy_by(endpoint:, user_id:)`; whether it removed a subscription.
    pub fn destroy_by_endpoint(tx: &mut Tx<'_>, user_id: i64, endpoint: &str) -> Result<bool> {
        let ids: Vec<i64> = query_all(
            tx.conn(),
            r#"SELECT "push_subscriptions"."id" FROM "push_subscriptions" WHERE "push_subscriptions"."endpoint" = ? AND "push_subscriptions"."user_id" = ?"#,
            params![endpoint, user_id],
            |r| r.get(0),
        )?;
        for &id in &ids {
            tx.conn().execute_cached(
                r#"DELETE FROM "push_subscriptions" WHERE "push_subscriptions"."id" = ?"#,
                [id],
            )?;
        }
        Ok(!ids.is_empty())
    }

    /// Delete a member's subscriptions, all but the one at `kept_endpoint` (the browser that stays
    /// signed in). Returns how many went.
    pub fn destroy_for_user(
        tx: &mut Tx<'_>,
        user_id: i64,
        kept_endpoint: Option<&str>,
    ) -> Result<usize> {
        Ok(tx.conn().execute_cached(
            "DELETE FROM push_subscriptions WHERE user_id = ?1 AND (?2 IS NULL OR endpoint IS NOT ?2)",
            params![user_id, kept_endpoint],
        )?)
    }

    /// As [`Self::destroy_for_user`], for the subscriptions `session` enrolled.
    pub fn destroy_enrolled_by(
        tx: &mut Tx<'_>,
        session_id: i64,
        kept_endpoint: Option<&str>,
    ) -> Result<usize> {
        Ok(tx.conn().execute_cached(
            "DELETE FROM push_subscriptions WHERE session_id = ?1 AND (?2 IS NULL OR endpoint IS NOT ?2)",
            params![session_id, kept_endpoint],
        )?)
    }

    /// Delete what `session` enrolled, and what it may have: a subscription that names no session,
    /// or one that ended, goes when it was made while this session was in use, from its sign-in
    /// until its last recorded activity could next have moved. Returns how many of those uncertain
    /// ones went, as they may be other devices'.
    pub fn destroy_for_session(
        tx: &mut Tx<'_>,
        session: &crate::Session,
        kept_endpoint: Option<&str>,
    ) -> Result<usize> {
        Self::destroy_enrolled_by(tx, session.id, kept_endpoint)?;
        let until = session
            .last_active_at
            .since(super::session::ACTIVITY_REFRESH_RATE);
        Ok(tx.conn().execute_cached(
            "DELETE FROM push_subscriptions WHERE user_id = ?1 AND (?2 IS NULL OR endpoint IS NOT ?2) \
             AND created_at >= ?3 AND created_at <= ?4 \
             AND NOT EXISTS (SELECT 1 FROM sessions WHERE sessions.id = push_subscriptions.session_id)",
            params![session.user_id, kept_endpoint, session.created_at, until],
        )?)
    }

    /// The badge for a notification: `user.memberships.unread.count`.
    pub fn badge(&self, conn: &Connection, now: Timestamp) -> Result<i64> {
        Membership::unread_count(conn, self.user_id, now)
    }

    /// Validations: endpoint present, then `validate_endpoint_url`. `resolve` is
    /// `RestrictedHTTP::PrivateNetworkGuard.resolve` (None for private or unresolvable).
    pub fn validate(&self, resolve: &dyn Fn(&str) -> Option<String>) -> Errors {
        let mut errors = Errors::default();
        let endpoint = self.endpoint.as_deref().unwrap_or("");
        if endpoint.trim().is_empty() {
            errors.add("endpoint", "can't be blank");
        }
        match EndpointUri::parse(endpoint) {
            None => errors.add("endpoint", "is not a valid URL"),
            Some(uri) if uri.scheme != "https" => errors.add("endpoint", "must use HTTPS"),
            Some(uri) if uri.port != Some(443) => {
                errors.add("endpoint", "must use the default HTTPS port")
            }
            Some(uri) if !permitted_endpoint_host(&uri.host) => {
                errors.add("endpoint", "is not a permitted push service")
            }
            Some(_) if self.resolved_endpoint_ip(resolve).is_none() => {
                errors.add("endpoint", "resolves to a private or invalid IP address")
            }
            Some(_) => {}
        }
        errors
    }

    /// `resolved_endpoint_ip`: only for a permitted https:443 endpoint.
    pub fn resolved_endpoint_ip(&self, resolve: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        let uri = EndpointUri::parse(self.endpoint.as_deref()?)?;
        if uri.scheme == "https" && uri.port == Some(443) && permitted_endpoint_host(&uri.host) {
            resolve(&uri.host)
        } else {
            None
        }
    }

    // Room::MessagePusher

    /// `build_payload`: direct rooms show the sender; others the room and "Sender: body".
    pub fn payload_for(
        conn: &Connection,
        rich_text: &dyn RichText,
        room: &Room,
        message: &Message,
    ) -> Result<PushPayload> {
        let creator = message.creator(conn)?;
        let body = message.notification_text(conn, rich_text)?;
        let path = format!("/rooms/{}", room.id);
        let (title, body) = if room.direct() {
            (creator.display_name().to_owned(), body)
        } else {
            (
                room.name.clone().unwrap_or_default(),
                format!("{}: {body}", creator.display_name()),
            )
        };
        Ok(PushPayload {
            title,
            body,
            path,
            tag: Some(format!("room-{}", room.id)),
        })
    }

    /// `push_subscriptions_for_users_involved_in_everything`
    pub fn for_users_involved_in_everything(
        conn: &Connection,
        room_id: i64,
        creator_id: i64,
        now: Timestamp,
    ) -> Result<Vec<Self>> {
        let visible = super::ignore_policy::visible_sql("memberships.user_id", "?3");
        query_all(
            conn,
            &format!(
                r#"SELECT "push_subscriptions".* FROM "push_subscriptions" INNER JOIN "users" ON "users"."id" = "push_subscriptions"."user_id" INNER JOIN "memberships" ON "memberships"."user_id" = "users"."id" WHERE ("memberships"."connected_at" IS NULL OR "memberships"."connected_at" < ?) AND "memberships"."room_id" = ? AND "memberships"."user_id" != ? AND "memberships"."involvement" = 'everything' AND {ACTIVE_OWNER} AND {visible}"#
            ),
            params![Membership::connection_cutoff(now), room_id, creator_id],
            Self::from_row,
        )
    }

    /// `push_subscriptions_for_mentionable_users(message.mentionees)`
    pub fn for_mentioned_users(
        conn: &Connection,
        room_id: i64,
        creator_id: i64,
        mentionee_ids: &[i64],
        now: Timestamp,
    ) -> Result<Vec<Self>> {
        if mentionee_ids.is_empty() {
            return Ok(Vec::new());
        }
        let visible = super::ignore_policy::visible_sql("memberships.user_id", "?3");
        let sql = format!(
            r#"SELECT "push_subscriptions".* FROM "push_subscriptions" INNER JOIN "users" ON "users"."id" = "push_subscriptions"."user_id" INNER JOIN "memberships" ON "memberships"."user_id" = "users"."id" WHERE ("memberships"."connected_at" IS NULL OR "memberships"."connected_at" < ?) AND "memberships"."room_id" = ? AND "memberships"."user_id" != ? AND "memberships"."involvement" IN ('mentions', 'muted') AND "push_subscriptions"."user_id" IN ({}) AND {ACTIVE_OWNER} AND {visible}"#,
            placeholders(mentionee_ids.len())
        );
        let mut values: Vec<rusqlite::types::Value> = vec![
            Membership::connection_cutoff(now).to_db().into(),
            room_id.into(),
            creator_id.into(),
        ];
        values.extend(
            mentionee_ids
                .iter()
                .map(|id| rusqlite::types::Value::from(*id)),
        );
        query_all(
            conn,
            &sql,
            rusqlite::params_from_iter(values),
            Self::from_row,
        )
    }

    /// `Room::MessagePusher`'s policy over every visible member but the author: the members
    /// `message` notifies, before ignores, presence and devices narrow them to pushes.
    pub fn room_notified(
        conn: &Connection,
        rich_text: &dyn RichText,
        message: &Message,
        now: Timestamp,
        among: &[i64],
    ) -> Result<Vec<Membership>> {
        if among.is_empty() {
            return Ok(Vec::new());
        }
        let mentionee_ids: Vec<i64> = message
            .pushed_mentionees(conn, rich_text)?
            .iter()
            .map(|u: &User| u.id)
            .collect();
        let reply_author_id = match message.reply_to_message_id {
            Some(id) if message.reply_notify_author => {
                Message::find_by_id(conn, id)?.map(|m| m.creator_id)
            }
            _ => None,
        };
        let room = Room::find(conn, message.room_id)?;
        // The policy below decides; this leaves out members it can't notify, before their settings
        // are read: they follow mentions at most, the message doesn't name or answer them, and
        // their preferences hold no level of their own for the room.
        let addressed: Vec<i64> = mentionee_ids
            .iter()
            .copied()
            .chain(reply_author_id)
            .collect();
        let members = query_all(
            conn,
            "SELECT m.* FROM json_each(?4) reachable CROSS JOIN memberships m \
             WHERE m.room_id=?1 AND m.user_id=reachable.value AND m.user_id!=?2 \
             AND (m.involvement IS NULL OR m.involvement!='invisible') \
             AND (m.involvement='everything' OR m.user_id IN (SELECT value FROM json_each(?3)) \
             OR EXISTS(SELECT 1 FROM users u WHERE u.id=m.user_id \
             AND instr(u.inbox_preferences, '\"' || m.room_id || '\"')))",
            params![
                message.room_id,
                message.creator_id,
                serde_json::json!(addressed).to_string(),
                serde_json::json!(among).to_string()
            ],
            Membership::from_row,
        )?;
        let ids: Vec<i64> = members.iter().map(|m| m.user_id).collect();
        let users = UserStatusSettings::for_ids(conn, &ids)?;
        let exceptions =
            super::notification_policy::dnd_exceptions_for(conn, &ids, Some(message.creator_id))?;
        Ok(members
            .into_iter()
            .filter(|m| {
                NotificationPolicy {
                    room_id: Some(message.room_id),
                    room_mute_scope: Some(crate::RoomMuteScope::from_membership(m, &room)),
                    recipient: users.get(&m.user_id),
                    kind: NotificationKind::RoomMessage,
                    room_involvement: Some(m.involvement),
                    thread_involvement: None,
                    mentioned: mentionee_ids.contains(&m.user_id),
                    reply_to_recipient: reply_author_id == Some(m.user_id),
                    keyword_matched: false,
                    dnd_exception: exceptions.contains(&m.user_id),
                    now,
                }
                .push()
            })
            .collect())
    }

    /// `Room::MessagePusher#push`: the devices of the notified members who aren't watching the
    /// room live, so an everything follower who is also mentioned or replied to receives one
    /// notification per device.
    pub fn pushes_for(
        conn: &Connection,
        rich_text: &dyn RichText,
        message: &Message,
        now: Timestamp,
    ) -> Result<(PushPayload, Vec<Self>)> {
        let room = Room::find(conn, message.room_id)?;
        let payload = Self::payload_for(conn, rich_text, &room, message)?;
        let with_devices: Vec<i64> = query_all(
            conn,
            "SELECT DISTINCT p.user_id FROM push_subscriptions p JOIN memberships m \
             ON m.room_id=? AND m.user_id=p.user_id ORDER BY p.user_id",
            [message.room_id],
            |row| row.get(0),
        )?;
        if with_devices.is_empty() {
            return Ok((payload, Vec::new()));
        }
        let cutoff = Membership::connection_cutoff(now);
        let blockers = super::ignore_policy::blockers_of(conn, message.creator_id)?;
        let away: Vec<i64> = Self::room_notified(conn, rich_text, message, now, &with_devices)?
            .into_iter()
            .filter(|m| !blockers.contains(&m.user_id))
            .filter(|m| m.connected_at.is_none_or(|at| at < cutoff))
            .map(|m| m.user_id)
            .collect();
        Ok((
            payload,
            Self::route_message(conn, Self::for_users(conn, &away)?, now)?,
        ))
    }
    pub fn route_message(
        conn: &Connection,
        subscriptions: Vec<Self>,
        now: Timestamp,
    ) -> Result<Vec<Self>> {
        let ids: Vec<i64> = subscriptions
            .iter()
            .filter(|s| s.device_class() == DeviceClass::Mobile)
            .map(|s| s.user_id)
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        let activity = WorkspacePresenceLease::activity_by_user_id(conn, &ids, now)?;
        Ok(subscriptions
            .into_iter()
            .filter(|s| {
                s.device_class() != DeviceClass::Mobile
                    || !activity.get(&s.user_id).is_some_and(|a| a.active_desktop)
            })
            .collect())
    }
}

/// `text`, cut short with an ellipsis if it takes more than `max_bytes` as a JSON string's
/// contents.
fn truncate_json_string(mut text: String, max_bytes: usize) -> String {
    const ELLIPSIS: char = '…';
    if text.chars().map(json_len).sum::<usize>() <= max_bytes {
        return text;
    }
    let mut used = ELLIPSIS.len_utf8();
    let cut = text
        .char_indices()
        .find(|(_, c)| {
            used += json_len(*c);
            used > max_bytes
        })
        .map_or(text.len(), |(index, _)| index);
    text.truncate(cut);
    text.push(ELLIPSIS);
    text
}

/// The bytes `c` takes in a JSON string: `"`, `\` and the short escapes take two, other
/// control characters six (`\u001f`).
fn json_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        c if c < ' ' => 6,
        c => c.len_utf8(),
    }
}

fn permitted_endpoint_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    !host.is_empty()
        && PERMITTED_ENDPOINT_HOSTS
            .iter()
            .any(|permitted| host == *permitted || host.ends_with(&format!(".{permitted}")))
}

/// The parts of `URI.parse(endpoint)` the validation looks at.
struct EndpointUri {
    scheme: String,
    host: String,
    port: Option<u16>,
}

impl EndpointUri {
    fn parse(endpoint: &str) -> Option<Self> {
        // URI::RFC3986_Parser (uri 1.1.1), rather than a browser URL parser:
        // path/authority/fragment escapes are strict and raw Unicode is rejected.
        if endpoint.is_empty() || !endpoint.is_ascii() {
            return None;
        }
        let (without_fragment, fragment) = endpoint
            .split_once('#')
            .map_or((endpoint, None), |(base, fragment)| (base, Some(fragment)));
        if fragment.is_some_and(|v| !uri_component(v, "/?:@")) {
            return None;
        }
        let (base, query) = without_fragment
            .split_once('?')
            .map_or((without_fragment, None), |(base, query)| {
                (base, Some(query))
            });
        let (scheme, rest) = match base.split_once(':') {
            Some((scheme, rest))
                if !scheme.is_empty()
                    && scheme.as_bytes()[0].is_ascii_alphabetic()
                    && scheme
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) =>
            {
                (scheme.to_ascii_lowercase(), rest)
            }
            _ => (String::new(), base),
        };
        let mut host = String::new();
        let mut port = match scheme.as_str() {
            "https" => Some(443),
            "http" => Some(80),
            _ => None,
        };
        let path = if let Some(rest) = rest.strip_prefix("//") {
            let (authority, path) = rest
                .find('/')
                .map_or((rest, ""), |index| (&rest[..index], &rest[index..]));
            let authority = if let Some((userinfo, authority)) = authority.split_once('@') {
                if !uri_component(userinfo, ":") {
                    return None;
                }
                authority
            } else {
                authority
            };
            let (hostname, explicit_port) = if authority.starts_with('[') {
                let end = authority.find(']')?;
                let address = &authority[1..end];
                let ipv_future = address
                    .strip_prefix('v')
                    .and_then(|a| a.split_once('.'))
                    .is_some_and(|(version, address)| {
                        !version.is_empty()
                            && version.bytes().all(|b| b.is_ascii_hexdigit())
                            && !address.is_empty()
                            && uri_component(address, ":")
                            && !address.contains('%')
                    });
                if address.parse::<std::net::Ipv6Addr>().is_err() && !ipv_future {
                    return None;
                }
                let suffix = &authority[end + 1..];
                let explicit_port = if suffix.is_empty() {
                    None
                } else {
                    Some(suffix.strip_prefix(':')?)
                };
                (&authority[..end + 1], explicit_port)
            } else if let Some((hostname, port)) = authority.split_once(':') {
                (hostname, Some(port))
            } else {
                (authority, None)
            };
            if !hostname.starts_with('[') && !uri_component(hostname, "") {
                return None;
            }
            host = hostname.to_owned();
            if let Some(explicit) = explicit_port {
                if !explicit.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                if !explicit.is_empty() {
                    // Ruby accepts arbitrary-size integer ports. Only 443 is permitted.
                    port = Some(if explicit.trim_start_matches('0') == "443" {
                        443
                    } else {
                        0
                    });
                }
            }
            path
        } else {
            if scheme.is_empty()
                && rest
                    .split('/')
                    .next()
                    .is_some_and(|first| first.contains(':'))
            {
                return None;
            }
            rest
        };
        if !uri_component(path, "/:@") {
            return None;
        }
        // Generic#query= removes TAB/CR/LF and escapes other ASCII bytes. It raises
        // for % followed by two non-hex characters, unlike strict path escapes.
        let opaque = !scheme.is_empty() && !rest.starts_with('/');
        if !opaque
            && query.is_some_and(|q| {
                let q: Vec<_> = q
                    .bytes()
                    .filter(|b| !matches!(b, b'\t' | b'\r' | b'\n'))
                    .collect();
                q.windows(3)
                    .any(|w| w[0] == b'%' && !w[1].is_ascii_hexdigit() && !w[2].is_ascii_hexdigit())
            })
        {
            return None;
        }
        Some(Self { scheme, host, port })
    }
}

// RFC3986 unreserved + sub-delimiters, with component-specific delimiters.
fn uri_component(value: &str, delimiters: &str) -> bool {
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            if !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
                || !bytes.next().is_some_and(|b| b.is_ascii_hexdigit())
            {
                return false;
            }
        } else if !(b.is_ascii_alphanumeric()
            || b"-._~!$&'()*+,;=".contains(&b)
            || delimiters.as_bytes().contains(&b))
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_by_json_escaped_length() {
        assert_eq!(truncate_json_string("short".into(), 5), "short");
        assert_eq!(truncate_json_string("longer".into(), 5), "lo…");
        assert_eq!(
            truncate_json_string("\u{1}".repeat(10), 16),
            format!("{}…", "\u{1}".repeat(2))
        );
        assert_eq!(truncate_json_string(r#"""""#.into(), 5), "\"…");
        assert_eq!(truncate_json_string("😀😀".into(), 7), "😀…");
    }
}
