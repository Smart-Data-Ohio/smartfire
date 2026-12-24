//! Calendar push authentication and durable producer seams (`app/models/calendar/push_channel.rb`).
use super::google_account::GoogleAccount;
use crate::{Connection, Event, Job, Result, Tx, User};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

// Argument names come from Rails. SyncEntry/MeetLink match WS14e; MeetingRefresh matches WS17.
#[derive(Debug, Serialize, Deserialize)]
pub struct SyncEntryJob {
    pub event_id: i64,
    pub user_id: i64,
}
impl Job for SyncEntryJob {
    const CLASS: &'static str = "Calendar::SyncEntryJob";
}
#[derive(Debug, Serialize, Deserialize)]
pub struct InboundSyncJob(pub (i64,));
impl Job for InboundSyncJob {
    const CLASS: &'static str = "Calendar::InboundSyncJob";
}
#[derive(Debug, Serialize, Deserialize)]
pub struct MeetLinkJob {
    pub event_id: i64,
}
impl Job for MeetLinkJob {
    const CLASS: &'static str = "Calendar::MeetLinkJob";
}
#[derive(Debug, Serialize, Deserialize)]
pub struct WatchChannelJob(pub (i64,));
impl Job for WatchChannelJob {
    const CLASS: &'static str = "Calendar::WatchChannelJob";
}
/// The remote copies' Google event IDs, the encrypted credential snapshot, the removed account's
/// id, and whose calendar held the copies. Jobs queued before the owner was recorded have only
/// the first three.
#[derive(Debug, Serialize)]
pub struct DisconnectCleanupJob(
    pub  (
        Vec<String>,
        serde_json::Value,
        Option<i64>,
        Option<CleanupOwner>,
    ),
);
impl Job for DisconnectCleanupJob {
    const CLASS: &'static str = "Calendar::DisconnectCleanupJob";
}
impl<'de> Deserialize<'de> for DisconnectCleanupJob {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Arguments {
            Owned(
                (
                    Vec<String>,
                    serde_json::Value,
                    Option<i64>,
                    Option<CleanupOwner>,
                ),
            ),
            Legacy((Vec<String>, serde_json::Value, Option<i64>)),
        }
        Ok(Self(match Arguments::deserialize(deserializer)? {
            Arguments::Owned(arguments) => arguments,
            Arguments::Legacy((ids, credentials, account_id)) => {
                (ids, credentials, account_id, None)
            }
        }))
    }
}
/// The member a disconnect cleanup is for, and the Google account whose calendar held the
/// remote copies. A reconnect inserts a new account row, so the cleanup finds what is live now
/// by member, not by the removed row's id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupOwner {
    pub user_id: i64,
    pub google_subject: Option<String>,
}
impl CleanupOwner {
    /// Whose calendar `account`'s remote copies are in.
    pub fn of(account: &GoogleAccount) -> Self {
        Self {
            user_id: account.user_id,
            google_subject: account.google_subject.clone(),
        }
    }
}
#[derive(Debug, Serialize, Deserialize)]
pub struct MeetingRefreshJob {
    pub user_id: i64,
}
impl Job for MeetingRefreshJob {
    const CLASS: &'static str = "Calendar::MeetingRefreshJob";
}
// RemoteDeleteJob already lives in room_delete and serializes [user_id, google_event_id].

#[derive(Debug)]
pub struct PushChannel {
    pub id: i64,
    pub user_id: i64,
    pub channel_id: String,
    pub token_digest: String,
}
impl PushChannel {
    pub fn for_channel(conn: &Connection, channel: &str) -> Result<Option<Self>> {
        Ok(conn.query_row("SELECT id,user_id,channel_id,token_digest FROM calendar_push_channels WHERE channel_id=? LIMIT 1",[channel],|r|Ok(Self {id:r.get(0)?,user_id:r.get(1)?,channel_id:r.get(2)?,token_digest:r.get(3)?})).optional()?)
    }
    /// Rails validates the associated user, unique user_id, and present channel/digest.
    pub fn create(tx: &Tx<'_>, user_id: i64, channel_id: &str, token_digest: &str) -> Result<Self> {
        let mut errors = crate::Errors::default();
        if User::find_by_id(tx.conn(), user_id)?.is_none() {
            errors.add("user", "must exist");
        }
        if campfire_richtext::ruby::is_blank(channel_id) {
            errors.add("channel_id", "can't be blank");
        }
        if campfire_richtext::ruby::is_blank(token_digest) {
            errors.add("token_digest", "can't be blank");
        }
        if tx.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM calendar_push_channels WHERE user_id=?)",
            [user_id],
            |r| r.get::<_, bool>(0),
        )? {
            errors.add("user_id", "has already been taken");
        }
        errors.into_result()?;
        let now = tx.now();
        tx.conn().execute("INSERT INTO calendar_push_channels(user_id,channel_id,token_digest,created_at,updated_at) VALUES(?,?,?,?,?)",rusqlite::params![user_id,channel_id,token_digest,now,now])?;
        Ok(Self {
            id: tx.conn().last_insert_rowid(),
            user_id,
            channel_id: channel_id.into(),
            token_digest: token_digest.into(),
        })
    }
    pub fn digest(token: &str) -> String {
        Sha256::digest(token.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    pub fn token_matches(&self, token: &str) -> bool {
        !campfire_richtext::ruby::is_blank(token)
            && !campfire_richtext::ruby::is_blank(&self.token_digest)
            && bool::from(
                Self::digest(token)
                    .as_bytes()
                    .ct_eq(self.token_digest.as_bytes()),
            )
    }
    pub fn claim(&self, tx: &Tx<'_>, number: &str) -> Result<bool> {
        let number = crate::models::google_calendar::message_number(number)?;
        if number <= 0 {
            return Ok(false);
        }
        Ok(tx.conn().execute("UPDATE calendar_push_channels SET last_message_number=?,last_notification_at=? WHERE id=? AND last_message_number<?",rusqlite::params![number,tx.now(),self.id,number])?==1)
    }
}
pub fn message_number(value: &str) -> Result<i64> {
    // String#to_i accepts underscores between decimal digits, and stops at other suffixes.
    let value = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (negative, value) = if let Some(v) = value.strip_prefix('-') {
        (true, v)
    } else {
        (false, value.strip_prefix('+').unwrap_or(value))
    };
    let bytes = value.as_bytes();
    let mut index = 0;
    let mut n = Some(0i64);
    while index < bytes.len() {
        let digit = bytes[index];
        if digit.is_ascii_digit() {
            n = n.and_then(|n| n.checked_mul(10)?.checked_add(i64::from(digit - b'0')));
        } else if digit == b'_'
            && index > 0
            && bytes[index - 1].is_ascii_digit()
            && bytes.get(index + 1).is_some_and(u8::is_ascii_digit)
        {
        } else {
            break;
        }
        index += 1;
    }
    if negative {
        Ok(-n.unwrap_or(i64::MAX))
    } else {
        n.ok_or_else(|| crate::Error::Other("Calendar message number out of SQLite range".into()))
    }
}

/// The channel a notification is for, or the status that refuses it.
pub fn notified_channel(
    conn: &Connection,
    channel_id: &str,
    token: &str,
) -> Result<std::result::Result<PushChannel, u16>> {
    let Some(channel) = PushChannel::for_channel(conn, channel_id)? else {
        return Ok(Err(404));
    };
    Ok(if channel.token_matches(token) {
        Ok(channel)
    } else {
        Err(403)
    })
}
pub fn notification(
    tx: &mut Tx<'_>,
    channel_id: &str,
    token: &str,
    state: &str,
    number: &str,
) -> Result<u16> {
    let channel = match notified_channel(tx.conn(), channel_id, token)? {
        Ok(channel) => channel,
        Err(status) => return Ok(status),
    };
    match state {
        "exists" if channel.claim(tx, number)? => {
            tx.emit_after_commit(Event::job(&InboundSyncJob((channel.user_id,))));
            tx.emit_after_commit(Event::job(&MeetingRefreshJob {
                user_id: channel.user_id,
            }));
        }
        "not_exists" => {
            tx.conn().execute(
                "DELETE FROM calendar_push_channels WHERE id=?",
                [channel.id],
            )?;
            tx.emit_after_commit(Event::job(&WatchChannelJob((channel.user_id,))));
        }
        _ => {}
    }
    Ok(200)
}
/// `PushChannel.watch_for!` saves a fresh identity only after Google's watch succeeds.
pub fn replace_watch(
    tx: &mut Tx<'_>,
    user_id: i64,
    channel_id: &str,
    digest: &str,
    resource_id: Option<&str>,
    expires: Option<crate::Timestamp>,
) -> Result<()> {
    let mut errors = crate::Errors::default();
    if User::find_by_id(tx.conn(), user_id)?.is_none() {
        errors.add("user", "must exist");
    }
    if campfire_richtext::ruby::is_blank(channel_id) {
        errors.add("channel_id", "can't be blank");
    }
    if campfire_richtext::ruby::is_blank(digest) {
        errors.add("token_digest", "can't be blank");
    }
    errors.into_result()?;
    tx.conn().execute("INSERT INTO calendar_push_channels(user_id,channel_id,token_digest,resource_id,expires_at,last_message_number,created_at,updated_at) VALUES(?,?,?,?,?,0,?,?) ON CONFLICT(user_id) DO UPDATE SET channel_id=excluded.channel_id,token_digest=excluded.token_digest,resource_id=excluded.resource_id,expires_at=excluded.expires_at,last_message_number=0,last_error=NULL,updated_at=excluded.updated_at",rusqlite::params![user_id,channel_id,digest,resource_id,expires,tx.now(),tx.now()])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ruby_message_number_prefixes() {
        for (v, n) in [
            ("2abc", 2),
            ("  +3.5", 3),
            ("-9", -9),
            ("garbage", 0),
            ("", 0),
        ] {
            assert_eq!(message_number(v).unwrap(), n);
        }
    }
    #[test]
    fn digest_and_tokens_are_exact_and_nonblank() {
        let c = PushChannel {
            id: 1,
            user_id: 1,
            channel_id: "fixture".into(),
            token_digest: PushChannel::digest("fixture-token"),
        };
        assert!(c.token_matches("fixture-token"));
        assert!(!c.token_matches("wrong"));
        assert!(!c.token_matches(" "));
    }
}
