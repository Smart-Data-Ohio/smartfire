//! Render one room across viewers in the same snapshot as its memberships.
use std::collections::HashMap;

use campfire_api_types as api;
use campfire_db::{Involvement, Membership, Result, Room, Snapshot, Timestamp, User};
use campfire_runtime::presenters::accounts;
use rusqlite::OptionalExtension;

use crate::dto;

pub(super) fn rows(
    conn: &Snapshot<'_>,
    room: &Room,
    memberships: &[&Membership],
    now: Timestamp,
) -> Result<Vec<Option<api::SidebarRow>>> {
    let visible =
        |m: &Membership| !m.closed() && m.involvement.is_some_and(|i| i != Involvement::Invisible);
    let ids: Vec<_> = memberships
        .iter()
        .filter(|m| visible(m))
        .map(|m| m.user_id)
        .collect();
    if ids.is_empty() {
        return Ok(vec![None; memberships.len()]);
    }
    // for_room returns stored unread_at. Apply the same visibility rule as Membership::find.
    // The settings revision is the only NotificationPreferences field needed outside SQL.
    let unread = campfire_db::models::ignore_policy::room_unread_sql();
    let (columns, viewers) = if room.direct() {
        ("users.*", "ORDER BY memberships.id")
    } else {
        (
            "users.id, users.activity_revision",
            "AND memberships.user_id IN (SELECT value FROM json_each(?2))",
        )
    };
    let mut statement = conn.prepare_cached(&format!(
        "SELECT {columns}, ({unread}) AS visible_unread
         FROM memberships JOIN users ON users.id=memberships.user_id
         WHERE memberships.room_id=?1 {viewers}"
    ))?;
    let mut users = HashMap::new();
    let mut names = Vec::new();
    let mut records = if room.direct() {
        statement.query([room.id])?
    } else {
        statement.query(rusqlite::params![
            room.id,
            serde_json::json!(ids).to_string()
        ])?
    };
    while let Some(record) = records.next()? {
        let id = record.get::<_, i64>("id")?;
        users.insert(
            id,
            (
                record.get::<_, i64>("activity_revision")?,
                record.get::<_, bool>("visible_unread")?,
            ),
        );
        if room.direct() {
            names.push((id, User::from_row(record)?.display_name().to_owned()));
        }
    }
    let counts = campfire_db::models::room_counts::counts_for_members(conn, &ids, room.id, now)?;
    let last_message = if room.direct() {
        last_message(conn, room.id)?
    } else {
        None
    };
    let ignoring = match &last_message {
        Some(last) => campfire_db::models::ignore_policy::blockers_of(conn, last.creator_id)?,
        None => Vec::new(),
    };
    memberships
        .iter()
        .map(|member| {
            if !visible(member) {
                return Ok(None);
            }
            let &(revision, unread) = users
                .get(&member.user_id)
                .ok_or(campfire_db::Error::RecordNotFound("User"))?;
            let mut membership = dto::membership(member);
            if !unread {
                membership.unread_at = None;
            }
            let counts = counts.get(&member.user_id).copied().unwrap_or_default();
            let mut display_name = room.name.clone().unwrap_or_default();
            let mut sidebar_display_name = display_name.clone();
            let mut direct_member_ids = Vec::new();
            let mut note_to_self = None;
            let mut group_capable = None;
            if room.direct() {
                let mut labels = Vec::new();
                for (id, name) in &names {
                    if *id != member.user_id || names.len() == 1 {
                        direct_member_ids.push(*id);
                        labels.push(name.as_str());
                    }
                }
                display_name = accounts::direct_room_label_for_names(room.name.as_deref(), &labels);
                sidebar_display_name =
                    accounts::sidebar_direct_label_for_names(room.name.as_deref(), &labels);
                group_capable = (direct_member_ids.len() > 1
                    || room
                        .name
                        .as_deref()
                        .is_some_and(|name| !campfire_richtext::ruby::is_blank(name))
                    || room
                        .direct_member_key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("group:")))
                .then_some(true);
                note_to_self = match &room.direct_member_key {
                    Some(key) => *key == Room::direct_member_key_for(&[member.user_id]),
                    None => {
                        names.len() == 1 && Room::is_note_to_self_of(conn, room.id, member.user_id)?
                    }
                }
                .then_some(true);
            }
            Ok(Some(api::SidebarRow {
                revision,
                evaluated_at: now.to_evaluation_time(),
                room: dto::room(room),
                membership,
                display_name,
                sidebar_display_name,
                direct_member_ids,
                group_capable,
                unread_count: counts.unread,
                mention_count: counts.mentions,
                notification_count: counts.notifications,
                thread_notification_count: counts.thread_notifications,
                last_message: last_message.clone().map(|last| api::SidebarLastMessage {
                    ignored: ignoring.contains(&member.user_id).then_some(true),
                    ..last
                }),
                refresh_room: None,
                note_to_self,
            }))
        })
        .collect()
}

fn last_message(conn: &Snapshot<'_>, room_id: i64) -> Result<Option<api::SidebarLastMessage>> {
    Ok(conn
        .prepare_cached(
            "SELECT m.creator_id, COALESCE(i.body,''), m.created_at FROM messages m
         LEFT JOIN message_search_index i ON i.rowid=m.id
         WHERE m.room_id=? AND m.thread_id IS NULL AND NOT m.system_note
         ORDER BY m.created_at DESC,m.id DESC LIMIT 1",
        )?
        .query_row([room_id], |row| {
            let body: String = row.get(1)?;
            let text = body.split_whitespace().collect::<Vec<_>>().join(" ");
            Ok(api::SidebarLastMessage {
                creator_id: row.get(0)?,
                excerpt: campfire_presentation::helpers::truncate(&text, 140, "…"),
                created_at: dto::time(row.get(2)?),
                ignored: None,
            })
        })
        .optional()?)
}
