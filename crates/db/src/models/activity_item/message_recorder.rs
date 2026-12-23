//! ActivityItems::Recorder's message candidates and keyword writer. WS12 owns other sources.
use crate::models::keyword_alert::matching_user_ids;
use crate::rich_text::RichText;
use crate::sql::{placeholders, query_all};
use crate::{
    ActivityItem, Involvement, Message, NotificationKind, NotificationPolicy, Result,
    ThreadInvolvement, Timestamp, Tx, UserStatusSettings,
};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageCandidate {
    pub user_id: i64,
    pub event_type: &'static str,
    /// True when the recipient is already live-connected and caught up on this root message
    /// (`Room::receive` advanced `last_read_message_id` while leaving `unread_at` null), so the
    /// activity record starts read rather than stranding an unread inbox ping.
    pub already_read: bool,
}
#[derive(Debug, Default)]
pub struct MessageCandidates {
    pub recipients: Vec<MessageCandidate>,
    /// Memberships are loaded only for root candidates or the thread's members.
    pub room_member_ids: Vec<i64>,
}

pub fn candidates(
    conn: &Connection,
    rich_text: &dyn RichText,
    message: &Message,
    now: Timestamp,
) -> Result<MessageCandidates> {
    let mentioned_ids: Vec<i64> = message
        .mentionees(conn, rich_text)?
        .iter()
        .map(|u| u.id)
        .collect();
    let mentioned: HashSet<i64> = mentioned_ids.iter().copied().collect();
    let reply_author = message
        .reply_to_message_id
        .map(|id| Message::find_by_id(conn, id))
        .transpose()?
        .flatten()
        .map(|m| m.creator_id);
    let text = message.plain_text_body(conn, rich_text)?;
    let threads: Vec<(i64, ThreadInvolvement)> = match message.thread_id {
        Some(id) => query_all(
            conn,
            &format!(
                "SELECT user_id,involvement FROM thread_memberships WHERE thread_id=? AND {}",
                crate::channel_thread::readable_by_sql(
                    "thread_memberships.thread_id",
                    "thread_memberships.user_id"
                )
            ),
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?,
        None => Vec::new(),
    };
    let mut ids: Vec<i64> = if message.thread_id.is_some() {
        threads.iter().map(|(id, _)| *id).collect()
    } else {
        mentioned_ids
    };
    let mut matched = Vec::new();
    if message.thread_id.is_none() {
        if let Some(id) = reply_author
            && !ids.contains(&id)
        {
            ids.push(id);
        }
        if !text.chars().all(char::is_whitespace) {
            let rows: Vec<(i64, String)> = query_all(
                conn,
                "SELECT user_id,phrase FROM keyword_alerts WHERE user_id IN (SELECT user_id FROM memberships WHERE room_id=?)",
                [message.room_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            matched = match_rows(rows, &text)?;
            for id in &matched {
                if !ids.contains(id) {
                    ids.push(*id);
                }
            }
        }
    }
    if ids.is_empty() {
        return Ok(MessageCandidates::default());
    }
    let cutoff = crate::Membership::connection_cutoff(now);
    let mut values: Vec<rusqlite::types::Value> = vec![
        message.room_id.into(),
        cutoff.to_db().into(),
        message.id.into(),
    ];
    values.extend(ids.iter().copied().map(rusqlite::types::Value::from));
    let room_rows: Vec<(i64, Option<Involvement>, crate::RoomMuteScope, bool)> = query_all(
        conn,
        &format!(
            "SELECT m.user_id, m.involvement, m.favorite_position IS NOT NULL, m.room_category_id, \
                    CASE WHEN r.type != 'Rooms::Direct' THEN r.workspace_category_id ELSE NULL END, \
                    COALESCE(m.unread_at IS NULL AND m.connected_at >= ?2 AND m.last_read_message_id = ?3, 0) \
             FROM memberships m \
             INNER JOIN rooms r ON r.id = m.room_id \
             WHERE m.room_id = ?1 AND m.user_id IN ({})",
            placeholders(ids.len())
        ),
        rusqlite::params_from_iter(values),
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                crate::RoomMuteScope {
                    favorited: r.get(2)?,
                    room_category_id: r.get(3)?,
                    workspace_category_id: r.get(4)?,
                },
                r.get(5)?,
            ))
        },
    )?;
    let rooms: HashMap<_, _> = room_rows
        .iter()
        .map(|(user_id, involvement, _, _)| (*user_id, *involvement))
        .collect();
    let scopes: HashMap<_, _> = room_rows
        .iter()
        .map(|(user_id, _, scope, _)| (*user_id, *scope))
        .collect();
    let caught_up: HashMap<_, _> = room_rows
        .iter()
        .map(|(user_id, _, _, caught_up)| (*user_id, *caught_up))
        .collect();
    let settings = UserStatusSettings::for_ids(conn, &ids)?;
    if message.thread_id.is_some() && !text.chars().all(char::is_whitespace) {
        let eligible: Vec<_> = threads
            .iter()
            .filter(|(id, involvement)| {
                *involvement != ThreadInvolvement::Nothing
                    && rooms
                        .get(id)
                        .is_some_and(|r| *r != Some(Involvement::Invisible))
                    && settings
                        .get(id)
                        .is_some_and(UserStatusSettings::active_human)
            })
            .map(|(id, _)| *id)
            .collect();
        if !eligible.is_empty() {
            let rows = query_all(
                conn,
                &format!(
                    "SELECT user_id,phrase FROM keyword_alerts WHERE user_id IN ({})",
                    placeholders(eligible.len())
                ),
                rusqlite::params_from_iter(eligible),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            matched = match_rows(rows, &text)?;
        }
    }
    let thread_map: HashMap<_, _> = threads.into_iter().collect();
    let mut recipients = Vec::new();
    for id in ids {
        if id == message.creator_id {
            continue;
        }
        let policy = NotificationPolicy {
            room_id: Some(message.room_id),
            room_mute_scope: scopes.get(&id).copied(),
            recipient: settings.get(&id),
            kind: if message.thread_id.is_some() {
                NotificationKind::ThreadMessage
            } else {
                NotificationKind::RoomMessage
            },
            room_involvement: rooms.get(&id).copied(),
            thread_involvement: thread_map.get(&id).copied(),
            mentioned: mentioned.contains(&id),
            reply_to_recipient: reply_author == Some(id) && message.reply_notify_author,
            keyword_matched: matched.contains(&id),
            dnd_exception: false,
            now,
        };
        if let Some(event_type) = policy.inbox_event_type() {
            recipients.push(MessageCandidate {
                user_id: id,
                event_type,
                already_read: message.thread_id.is_none()
                    && caught_up.get(&id).copied().unwrap_or(false),
            });
        }
    }
    let room_member_ids = room_rows.into_iter().map(|row| row.0).collect();
    Ok(MessageCandidates {
        recipients,
        room_member_ids,
    })
}
fn match_rows(rows: Vec<(i64, String)>, text: &str) -> Result<Vec<i64>> {
    let mut phrases: Vec<(i64, Vec<String>)> = Vec::new();
    for (id, phrase) in rows {
        if let Some((_, list)) = phrases.iter_mut().find(|(user, _)| *user == id) {
            list.push(phrase);
        } else {
            phrases.push((id, vec![phrase]));
        }
    }
    matching_user_ids(&phrases, text)
}

impl ActivityItem {
    /// Retained mentions keep their inbox state; added mentions refresh activity without a push.
    pub(crate) fn reconcile_message_mentions(
        tx: &mut Tx<'_>,
        message: &Message,
        previous_mentionees: &[i64],
    ) -> Result<()> {
        let mentioned: Vec<i64> = message
            .mentionees(tx.conn(), tx.rich_text())?
            .into_iter()
            .map(|user| user.id)
            .collect();
        let obsolete = query_all(
            tx.conn(),
            "SELECT * FROM activity_items WHERE source_type = 'Message' AND source_id = ? AND event_type = 'mention' AND user_id NOT IN (SELECT value FROM json_each(?))",
            rusqlite::params![message.id, serde_json::json!(mentioned).to_string()],
            Self::from_row,
        )?;
        if mentioned.len() == previous_mentionees.len()
            && mentioned.iter().all(|id| previous_mentionees.contains(id))
        {
            return Ok(());
        }
        let recipients = candidates(tx.conn(), tx.rich_text(), message, tx.now())?.recipients;
        let ignoring = super::super::ignore_policy::blockers_of(tx.conn(), message.creator_id)?;
        let mut removed = Vec::new();
        for item in obsolete {
            if let Some(candidate) = recipients
                .iter()
                .find(|candidate| candidate.user_id == item.user_id)
            {
                // Recompute the remaining reason without reopening activity the recipient handled.
                let updated_at = if ignoring.contains(&item.user_id) {
                    item.updated_at
                } else {
                    tx.now()
                };
                tx.conn().execute(
                    "UPDATE activity_items SET event_type=?,updated_at=? WHERE id=?",
                    rusqlite::params![candidate.event_type, updated_at, item.id],
                )?;
            } else {
                tx.conn()
                    .execute("DELETE FROM activity_items WHERE id=?", [item.id])?;
                removed.push((item.id, item.user_id));
            }
        }
        Self::emit_removed_in_room(tx, removed, message.room_id, None)?;
        let recorded: HashSet<i64> = query_all(
            tx.conn(),
            "SELECT user_id FROM activity_items WHERE source_type='Message' AND source_id=?",
            [message.id],
            |row| row.get(0),
        )?
        .into_iter()
        .collect();
        // A group word can add the whole room at once: those with nothing to refresh are recorded
        // together, as a new message's recipients are.
        let (added, recipients): (Vec<_>, Vec<_>) = recipients.into_iter().partition(|candidate| {
            candidate.event_type == "mention"
                && !previous_mentionees.contains(&candidate.user_id)
                && !recorded.contains(&candidate.user_id)
        });
        let added: Vec<_> = added
            .into_iter()
            .map(|candidate| MessageCandidate {
                already_read: false,
                ..candidate
            })
            .collect();
        Self::record_message_for_recipients(tx, message, &added)?;
        for candidate in recipients {
            let item = if candidate.event_type == "mention"
                && !previous_mentionees.contains(&candidate.user_id)
            {
                if ignoring.contains(&candidate.user_id) {
                    None
                } else {
                    let item = Self::refresh_unread_quietly(
                        tx,
                        candidate.user_id,
                        "Message",
                        message.id,
                        "mention",
                    )?;
                    Some(item)
                }
            } else if previous_mentionees.contains(&candidate.user_id)
                && !mentioned.contains(&candidate.user_id)
            {
                Self::find_by_user_and_source(tx.conn(), candidate.user_id, "Message", message.id)?
            } else {
                continue;
            };
            Self::publish_recording(
                tx,
                &super::ActivityItemRecorded {
                    id: item.as_ref().map_or(0, |item| item.id),
                    user_id: candidate.user_id,
                    room_id: Some(message.room_id),
                    source_type: "Message".into(),
                    source_id: message.id,
                },
            )?;
        }
        Ok(())
    }

    /// Persisted-message seam for WS11 finalize and WS12's recorder. The source caller gates
    /// streaming/importing/system notes; inbox policy deliberately does not apply push quietness.
    pub fn record_message(tx: &mut Tx<'_>, message: &Message) -> Result<Vec<Self>> {
        let now = tx.now();
        Self::record_message_at(tx, message, now)
    }

    /// Like [`Self::record_message`], reusing `now` from `Room::receive` so a clock tick across
    /// `Membership::connection_cutoff` cannot record an unread ping for a caught-up viewer.
    pub(crate) fn record_message_at(
        tx: &mut Tx<'_>,
        message: &Message,
        now: Timestamp,
    ) -> Result<Vec<Self>> {
        if Message::find_by_id(tx.conn(), message.id)?.is_none() {
            return Ok(Vec::new());
        }
        let candidates = candidates(tx.conn(), tx.rich_text(), message, now)?;
        Self::record_message_for_recipients(tx, message, &candidates.recipients)
    }
}
