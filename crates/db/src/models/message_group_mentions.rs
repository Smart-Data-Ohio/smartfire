//! The audience is resolved once per newly added source kind, in the message transaction.
use std::collections::{BTreeSet, HashSet};

use campfire_richtext::markdown::{GroupMention, group_mentions};
use rusqlite::{Connection, params};

use super::{agent::Agent, agent_access, direct_room_agent, workspace_presence_lease::Presence};
use crate::sql::CachedStatements;
use crate::{
    ChannelThread, Involvement, Membership, Message, Result, Room, ThreadInvolvement, Timestamp,
    Tx, User, UserStatusSettings, WorkspacePresenceLease,
};

pub const CONFIRMATION_THRESHOLD: usize = 6;

pub fn person(conn: &Connection, user_id: i64) -> Result<bool> {
    Ok(author(conn, user_id)? == Author::Person)
}

/// Who is posting, as far as group mentions care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Author {
    Person,
    Agent,
    Other,
}

/// Every group word a person may use.
pub const ALL_KINDS: [GroupMention; 6] = [
    GroupMention::Channel,
    GroupMention::Here,
    GroupMention::Everyone,
    GroupMention::Agents,
    GroupMention::Humans,
    GroupMention::MyAgents,
];

impl Author {
    /// Agents may call on the people and agents they work with; the room-wide words, and
    /// agents of one's own, stay a person's.
    pub fn kinds(self) -> &'static [GroupMention] {
        match self {
            Self::Person => &ALL_KINDS,
            Self::Agent => &[GroupMention::Agents, GroupMention::Humans],
            Self::Other => &[],
        }
    }
}

pub fn author(conn: &Connection, user_id: i64) -> Result<Author> {
    let Some(user) = User::find_by_id(conn, user_id)?.filter(User::is_active) else {
        return Ok(Author::Other);
    };
    Ok(match Agent::for_user(conn, user_id)? {
        Some(agent) if agent.active(conn)? => Author::Agent,
        None if !user.is_bot() => Author::Person,
        _ => Author::Other,
    })
}

#[derive(Default)]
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

/// A public channel thread starts without followers. Agents can already read it via the room.
pub fn new_public_thread(
    conn: &Connection,
    room_id: i64,
    author: i64,
    source: &str,
) -> Result<Audience> {
    let mut kinds = kinds(source)?;
    kinds.retain(|kind| matches!(kind, GroupMention::Agents | GroupMention::MyAgents));
    if kinds.is_empty() {
        return Ok(Audience::default());
    }
    let recipients = agents(conn, room_id, None, author, &kinds)?;
    Ok(Audience { kinds, recipients })
}

pub fn resolve(
    conn: &Connection,
    room_id: i64,
    thread_id: Option<i64>,
    author: i64,
    source: &str,
    now: Timestamp,
) -> Result<Audience> {
    let mut audience = Audience {
        kinds: kinds(source)?,
        recipients: Vec::new(),
    };
    if audience.kinds.is_empty() {
        return Ok(audience);
    }
    let allowed = self::author(conn, author)?.kinds();
    let (agent_kinds, people_kinds): (Vec<_>, Vec<_>) = audience
        .kinds
        .iter()
        .copied()
        .filter(|kind| allowed.contains(kind))
        .partition(|kind| matches!(kind, GroupMention::Agents | GroupMention::MyAgents));
    if !people_kinds.is_empty() {
        audience.recipients = people(conn, room_id, thread_id, author, &people_kinds, now)?;
    }
    if !agent_kinds.is_empty() {
        let recipients = agents(conn, room_id, thread_id, author, &agent_kinds)?;
        audience.recipients.extend(recipients);
    }
    Ok(audience)
}

/// The members a people word reaches, by their own notification choices.
fn people(
    conn: &Connection,
    room_id: i64,
    thread_id: Option<i64>,
    author: i64,
    kinds: &[GroupMention],
    now: Timestamp,
) -> Result<Vec<(GroupMention, i64)>> {
    let mut recipients = Vec::new();
    let room = Room::find(conn, room_id)?;
    let members = Membership::for_room_with_users(conn, room_id)?;
    let ids = members
        .iter()
        .map(|(member, _)| member.user_id)
        .collect::<Vec<_>>();
    let agents: HashSet<i64> = Agent::for_users(conn, &ids)?
        .into_iter()
        .map(|agent| agent.user_id)
        .collect();
    let settings = UserStatusSettings::for_ids(conn, &ids)?;
    let followers = thread_id
        .map(|id| thread_followers(conn, room_id, id))
        .transpose()?;
    let presence = if kinds.contains(&GroupMention::Here) {
        WorkspacePresenceLease::presence_by_user_id(conn, &ids, now)?
    } else {
        Default::default()
    };
    // Someone who ignores the author stays in, as for a personal mention: whoever reads the
    // audience keeps it from reaching them, and the author's count doesn't give them away.
    for (member, user) in members {
        let (Some(user), Some(settings)) = (user, settings.get(&member.user_id)) else {
            continue;
        };
        let preferences = &settings.notification_preferences;
        if user.id == author
            || !user.is_active()
            || user.is_bot()
            || agents.contains(&user.id)
            || !matches!(
                preferences.involvement(room_id, member.involvement),
                Some(Involvement::Mentions | Involvement::Everything)
            )
            || preferences.muted_for_room(&member, &room, now)
            || followers
                .as_ref()
                .is_some_and(|followers| !followers.contains(&user.id))
        {
            continue;
        }
        // Quiet hours don't show, so they only silence the push.
        let online = presence.get(&user.id) == Some(&Presence::Online)
            && settings.effective_presence(Presence::Online) == Presence::Online
            && !settings.manual_dnd_active(now)
            && !settings.out_of_office(now);
        for &kind in kinds {
            if kind != GroupMention::Here || online {
                recipients.push((kind, user.id));
            }
        }
    }
    Ok(recipients)
}

/// The live agents an agent word reaches: those that can read the conversation, members or
/// taking part in the 1:1. `@myagents` keeps only the author's own.
fn agents(
    conn: &Connection,
    room_id: i64,
    thread_id: Option<i64>,
    author: i64,
    kinds: &[GroupMention],
) -> Result<Vec<(GroupMention, i64)>> {
    let member_ids: Vec<i64> = crate::sql::query_all(
        conn,
        "SELECT user_id FROM memberships WHERE room_id=? ORDER BY user_id",
        [room_id],
        |r| r.get(0),
    )?;
    let mut candidates = Agent::for_users(conn, &member_ids)?;
    candidates.extend(direct_room_agent::participants(conn, room_id)?);
    let thread = thread_id
        .map(|id| ChannelThread::find(conn, id))
        .transpose()?;
    let mut recipients = Vec::new();
    for agent in candidates {
        if agent.user_id == author
            || agent.paused()
            || !agent.active(conn)?
            || !agent_access::capability_for_agent(conn, agent.id, "read_messages", Some(room_id))?
        {
            continue;
        }
        if let Some(thread) = &thread
            && !agent_access::thread_readable(conn, &agent, thread)?
        {
            continue;
        }
        for &kind in kinds {
            if kind != GroupMention::MyAgents || agent.owner_id == Some(author) {
                recipients.push((kind, agent.user_id));
            }
        }
    }
    Ok(recipients)
}

/// Unfollowing a thread leaves a `mentions` membership, which only a personal mention reaches.
fn thread_followers(conn: &Connection, room_id: i64, thread_id: i64) -> Result<HashSet<i64>> {
    Ok(crate::sql::query_all(
        conn,
        &format!(
            "SELECT thread_memberships.user_id FROM thread_memberships JOIN channel_threads ON channel_threads.id=thread_memberships.thread_id WHERE thread_memberships.thread_id=? AND channel_threads.room_id=? AND thread_memberships.involvement=? AND {}",
            crate::channel_thread::readable_by_sql(
                "thread_memberships.thread_id",
                "thread_memberships.user_id"
            )
        ),
        params![thread_id, room_id, ThreadInvolvement::Everything.name()],
        |r| r.get(0),
    )?
    .into_iter()
    .collect())
}

/// Whether `source` mentions a group `previous` didn't.
pub fn adds_kind(previous: &str, source: &str) -> Result<bool> {
    let previous = kinds(previous)?;
    Ok(kinds(source)?.iter().any(|kind| !previous.contains(kind)))
}

fn kinds(source: &str) -> Result<Vec<GroupMention>> {
    group_mentions(source).map_err(|error| crate::Error::Other(error.to_string()))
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
    let previous = kinds(previous_source.unwrap_or(""))?;
    let current = kinds(source)?;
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
            tx.conn().execute_cached(
                "INSERT INTO message_group_mentions(message_id,kind,user_id,added_by_edit) VALUES (?,?,?,?)",
                params![message.id, kind.name(), user, previous_source.is_some()],
            )?;
        }
    }
    Ok(())
}

/// Whether the message mentions a group, even one that reached nobody.
pub fn used(conn: &Connection, message: &Message) -> Result<bool> {
    Ok(crate::sql::exists(
        conn,
        "SELECT 1 FROM message_group_mentions WHERE message_id=?",
        [message.id],
    )? || (!kinds(message.markdown_source.as_deref().unwrap_or(""))?.is_empty()
        && enabled(conn, message.id)?))
}

/// The saved audience still in the room, as for a personal mention. For a push, only what the
/// message was sent with: an edit adds a group mention quietly, even before the push goes out.
pub fn recipients(conn: &Connection, message: &Message, push: bool) -> Result<Vec<User>> {
    let ids = crate::sql::query_all(
        conn,
        "SELECT DISTINCT user_id FROM message_group_mentions WHERE message_id=? AND NOT (? AND added_by_edit) ORDER BY user_id",
        params![message.id, push],
        |r| r.get(0),
    )?;
    super::message::mentionees_in_room(conn, message.room_id, &ids)
}
