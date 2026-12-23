//! The audience is resolved once per newly added source kind, in the message transaction.
use std::collections::BTreeSet;

use campfire_richtext::markdown::{GroupMention, group_mentions};
use rusqlite::{Connection, params};

use super::{
    agent::Agent, ignore_policy, notification_policy::NotificationPreferences,
    workspace_presence_lease::Presence,
};
use crate::{
    ChannelThread, Involvement, Membership, Message, Result, Room, ThreadInvolvement,
    ThreadMembership, Timestamp, Tx, User, UserStatusSettings, WorkspacePresenceLease,
};

pub const CONFIRMATION_THRESHOLD: usize = 6;

pub fn person(conn: &Connection, user_id: i64) -> Result<bool> {
    let Some(user) = User::find_by_id(conn, user_id)? else {
        return Ok(false);
    };
    Ok(user.is_active() && !user.is_bot() && Agent::for_user(conn, user_id)?.is_none())
}

pub struct Audience {
    pub kinds: Vec<GroupMention>,
    pub recipients: Vec<(GroupMention, i64)>,
}

impl Audience {
    pub fn count(&self) -> usize {
        self.recipients
            .iter()
            .map(|(_, id)| *id)
            .collect::<BTreeSet<_>>()
            .len()
    }
}

pub fn resolve(
    conn: &Connection,
    room_id: i64,
    thread_id: Option<i64>,
    author: i64,
    source: &str,
    now: Timestamp,
) -> Result<Audience> {
    let kinds = group_mentions(source).map_err(|error| crate::Error::Other(error.to_string()))?;
    let mut audience = Audience {
        kinds,
        recipients: Vec::new(),
    };
    if audience.kinds.is_empty() || !person(conn, author)? {
        return Ok(audience);
    }
    let room = Room::find(conn, room_id)?;
    let thread = thread_id
        .map(|id| ChannelThread::find(conn, id))
        .transpose()?;
    let members = Membership::for_room_with_users(conn, room_id)?;
    let ids = members
        .iter()
        .map(|(member, _)| member.user_id)
        .collect::<Vec<_>>();
    let presence = if audience.kinds.contains(&GroupMention::Here) {
        WorkspacePresenceLease::presence_by_user_id(conn, &ids, now)?
    } else {
        Default::default()
    };
    for (member, user) in members {
        let Some(user) = user else { continue };
        let preferences = NotificationPreferences::load(conn, user.id)?;
        if user.id == author
            || !person(conn, user.id)?
            || !matches!(
                preferences.involvement(room_id, member.involvement),
                Some(Involvement::Mentions | Involvement::Everything)
            )
            || ignore_policy::ignored(conn, user.id, author)?
            || preferences.muted_for_room(&member, &room, now)
        {
            continue;
        }
        if let Some(thread) = &thread {
            if thread.room_id != room_id || !thread.readable_by(conn, user.id)? {
                continue;
            }
            let follower = ThreadMembership::find_by_thread_and_user(conn, thread.id, user.id)?;
            if !follower.is_some_and(|m| m.involvement != ThreadInvolvement::Nothing) {
                continue;
            }
        }
        let online = if presence.get(&user.id) == Some(&Presence::Online) {
            let settings = UserStatusSettings::find(conn, user.id)?;
            settings.effective_presence(Presence::Online) == Presence::Online
                && !settings.dnd_active(now)
                && !settings.out_of_office(now)
        } else {
            false
        };
        for &kind in &audience.kinds {
            if kind != GroupMention::Here || online {
                audience.recipients.push((kind, user.id));
            }
        }
    }
    Ok(audience)
}

pub fn enabled(conn: &Connection, message_id: i64) -> Result<bool> {
    let (enabled, author, excluded): (Option<bool>, i64, bool) = conn.query_row(
        "SELECT group_mentions_enabled, creator_id, system_note OR forwarded_at IS NOT NULL OR forwarded_from_message_id IS NOT NULL OR EXISTS (SELECT 1 FROM channel_webhook_messages WHERE message_id=messages.id) OR EXISTS (SELECT 1 FROM slack_import_records WHERE record_type='Message' AND record_id=messages.id) FROM messages WHERE id=?",
        [message_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    match enabled {
        Some(enabled) => Ok(enabled),
        // Older human messages can gain a new kind on edit. Imported and copied words stay literal.
        None => Ok(!excluded
            && !super::announcement::is_copy(conn, message_id)?
            && person(conn, author)?),
    }
}

pub fn reconcile(tx: &mut Tx<'_>, message: &Message, previous_source: Option<&str>) -> Result<()> {
    if !enabled(tx.conn(), message.id)? || message.streaming {
        return Ok(());
    }
    let source = message.markdown_source.as_deref().unwrap_or("");
    let previous = group_mentions(previous_source.unwrap_or(""))
        .map_err(|error| crate::Error::Other(error.to_string()))?;
    let current = group_mentions(source).map_err(|error| crate::Error::Other(error.to_string()))?;
    for kind in previous.iter().filter(|kind| !current.contains(kind)) {
        tx.conn().execute(
            "DELETE FROM message_group_mentions WHERE message_id=? AND kind=?",
            params![message.id, kind.name()],
        )?;
    }
    if current.iter().any(|kind| !previous.contains(kind)) {
        let audience = resolve(
            tx.conn(),
            message.room_id,
            message.thread_id,
            message.creator_id,
            source,
            tx.now(),
        )?;
        for (kind, user) in audience
            .recipients
            .into_iter()
            .filter(|(kind, _)| !previous.contains(kind))
        {
            tx.conn().execute(
                "INSERT INTO message_group_mentions(message_id,kind,user_id) VALUES (?,?,?)",
                params![message.id, kind.name(), user],
            )?;
        }
    }
    Ok(())
}

/// The saved audience still in the room, as for a personal mention.
pub fn recipients(conn: &Connection, message: &Message) -> Result<Vec<User>> {
    let ids = crate::sql::query_all(
        conn,
        "SELECT DISTINCT user_id FROM message_group_mentions WHERE message_id=? ORDER BY user_id",
        [message.id],
        |r| r.get(0),
    )?;
    super::message::mentionees_in_room(conn, message.room_id, &ids)
}
