//! `MessagePayloadHelper`: request-specific JSON, never a shared fragment-cache value.
use campfire_db::channel_thread::ThreadVisibility;
use campfire_db::{ChannelThread, Message, MessagePin, SavedItem, Timestamp, User};
use campfire_presentation::helpers::{AvatarIcon, IconSource};
use campfire_presentation::messages::support::json_time;
use serde_json::{Value, json};

use crate::controllers::presenters::{Presenter, Result, avatar_path};

pub fn message(p: &Presenter<'_>, message: &Message, viewer: &User, base: &str) -> Result<Value> {
    if let Some(thread_id) = message.thread_id {
        let thread = payload_thread(p, thread_id)?;
        if thread.room_id != message.room_id || !thread_payload_readable(p, &thread, viewer.id)? {
            return Err(campfire_db::Error::RecordNotFound("Message"));
        }
    }
    let room = payload_room(p, message.room_id)?;
    let mut body = json!({"plain_text": p.plain_text_body(message)?, "html": html(p, message)?});
    if let Some(source) = &message.markdown_source {
        body["markdown_source"] = source.clone().into();
    }
    let mut result = json!({
        "id": message.id, "client_message_id": message.client_message_id,
        "created_at": json_time(message.created_at.jiff()), "updated_at": json_time(message.updated_at.jiff()),
        "body": body, "creator": user(p, &p.user(message.creator_id)?, base)?,
        "room": {"id": message.room_id, "icon_name": room.icon_name}
    });
    if let Some(sticker) = super::stickers::message_sticker(
        p.conn,
        message,
        super::stickers::StickerUrls::Signed {
            storage: p.storage,
            base,
        },
    )? {
        result["sticker"] = json!(sticker);
    }
    // A thread's default name quotes its first message, so the thread facts take read access too.
    if let Some(id) = message.thread_id
        && reads_room(p, viewer.id, message.room_id)?
    {
        let record = payload_thread(p, id)?;
        result["thread_context"] = thread(p, &record, viewer, base)?;
    }
    let summary = match p.search_preloads.as_ref().and_then(|d| d.threads.as_ref()) {
        Some(data) => data
            .by_parent
            .get(&message.id)
            .and_then(|id| data.threads.get(id))
            .cloned(),
        None => ChannelThread::find_by_parent_message(p.conn, message.id)?,
    };
    if let Some(summary) = summary
        && thread_payload_readable(p, &summary, viewer.id)?
        && reads_room(p, viewer.id, message.room_id)?
    {
        result["thread_summary"] = thread(p, &summary, viewer, base)?;
    }
    if message.reply_to_message_id.is_some() || message.reply_target_deleted_at.is_some() {
        let source = match &p.search_preloads {
            Some(data) => message
                .reply_to_message_id
                .and_then(|id| data.records.sources.get(&id))
                .cloned(),
            None => message
                .reply_to_message_id
                .map(|id| Message::find_by_id(p.conn, id))
                .transpose()?
                .flatten(),
        };
        let source = source
            .map(|source| {
                quoted_content_visible(p, &source, viewer.id)
                    .map(|visible| visible.then_some(source))
            })
            .transpose()?
            .flatten();
        let mut reply = match &source {
            Some(source) => {
                json!({"id": source.id, "url": permalink(source, base), "deleted": false, "creator": user(p, &p.user(source.creator_id)?, base)?,
                "body": {"plain_text": p.plain_text_body(source)?, "html": html(p, source)?}})
            }
            None => json!({}),
        };
        reply["deleted"] = source.is_none().into();
        reply["notify_author"] = message.reply_notify_author.into();
        result["reply_to"] = reply;
    }
    if message.forwarded_at.is_some() {
        let mut forwarded = json!({"label": "Forwarded"});
        if let Some(note) = &message.forward_note {
            forwarded["note"] = note.clone().into();
        }
        result["forwarded"] = forwarded;
    }
    let files = match &p.search_preloads {
        Some(data) => data
            .records
            .drive_files
            .get(&message.id)
            .cloned()
            .unwrap_or_default(),
        None => message.drive_file_ids(p.conn)?,
    };
    result["drive_attachments"] = files
        .into_iter()
        .map(|id| json!({"file_id": id, "url": format!("https://drive.google.com/open?id={id}")}))
        .collect::<Vec<_>>()
        .into();
    if message.streaming {
        result["streaming"] = true.into();
    }
    result["url"] = permalink(message, base).into();
    let files = p.message_files(message)?;
    // Rails' body already describes one public file; only newer file metadata needs an array.
    if files.files.len() > 1 || files.files.iter().any(|file| file.spoiler) {
        result["attachments"] = files.files.iter().map(|file| {
            let blob = &file.blob;
            let view = p.attachment_blob(message, blob, file.spoiler)?;
            Ok(json!({"spoiler": file.spoiler, "filename": view.filename, "url": format!("{base}{}", view.blob_path),
                "download_url": format!("{base}{}", view.download_path),
                "content_type": blob.content_type.as_deref().unwrap_or("application/octet-stream"), "byte_size": blob.byte_size}))
        }).collect::<Result<Vec<_>>>()?.into();
    }
    Ok(result)
}

/// Nested thread reads suppress only the root's thread-summary field.
pub fn thread_message(
    p: &Presenter<'_>,
    record: &Message,
    viewer: &User,
    base: &str,
) -> Result<Value> {
    let mut payload = message(p, record, viewer, base)?;
    payload
        .as_object_mut()
        .expect("message payload is an object")
        .remove("thread_summary");
    Ok(payload)
}

pub fn actions(p: &Presenter<'_>, message: &Message, viewer: &User, base: &str) -> Result<Value> {
    let saved = SavedItem::find_by_user_and_message(p.conn, viewer.id, message.id)?;
    let summary = ChannelThread::find_by_parent_message(p.conn, message.id)?;
    let locked = message
        .thread_id
        .map(|id| ChannelThread::find(p.conn, id))
        .transpose()?
        .is_some_and(|thread| thread.locked_at.is_some());
    let author = message.creator_id == viewer.id;
    let path = match message.thread_id {
        Some(id) => format!(
            "/rooms/{}/threads/{id}/messages/{}",
            message.room_id, message.id
        ),
        None => format!("/rooms/{}/messages/{}", message.room_id, message.id),
    };
    // A body that can't be rendered has no source to edit, but can still be deleted.
    let edit_source = match p.editable_markdown_source(message) {
        Err(campfire_db::Error::Other(_)) => None,
        source => Some(source?),
    };
    let boosts = campfire_db::Boost::for_message(p.conn, message.id)?;
    let mut reactions = serde_json::Map::new();
    for (character, title) in campfire_presentation::messages::REACTIONS {
        let users = boosts
            .iter()
            .filter(|boost| boost.content == *character)
            .map(|boost| boost.booster_id)
            .collect::<std::collections::HashSet<_>>();
        reactions.insert(
            (*character).into(),
            json!({"title": title, "count": users.len(), "active": users.contains(&viewer.id)}),
        );
    }
    let mut result = json!({
        "can_edit": !message.system_note && author && !locked && edit_source.is_some(),
        "can_delete": !message.system_note && (author || viewer.is_administrator()),
        "can_remove_embeds": !message.system_note && author && !message.embeds_suppressed && !locked && renderable_embeds(p, message)?,
        "suppress_embeds_url": format!("{base}{path}/embed_suppression"),
        "edit_source": edit_source.unwrap_or_default(), "edit_format": if message.markdown() {"markdown"} else {"rich_text"},
        "copy_text": p.plain_text_body(message)?
    });
    if let Some(summary) = summary
        && summary.readable_by(p.conn, viewer.id)?
    {
        result["thread_url"] =
            format!("{base}/rooms/{}/threads/{}", summary.room_id, summary.id).into();
        result["thread_summary"] = thread(p, &summary, viewer, base)?;
    }
    result["forward_url"] = format!("{base}{path}/forwards.json").into();
    result["forward_destinations_url"] = format!("{base}{path}/forwards/destinations.json").into();
    result["reactions"] = reactions.into();
    result["pinned"] = MessagePin::pinned(p.conn, message.id)?.into();
    result["pin_url"] = format!("{base}/messages/{}/pin.json", message.id).into();
    result["saved"] = saved.is_some().into();
    result["save_url"] = format!("{base}/saved.json").into();
    if let Some(saved) = saved {
        result["saved_item_url"] = format!("{base}/saved/{}.json", saved.id).into();
    }
    Ok(result)
}

/// `message_quote::content_visible`, asked once for each room or thread quoted from.
fn quoted_content_visible(p: &Presenter<'_>, source: &Message, viewer: i64) -> Result<bool> {
    if source.system_note {
        return Ok(false);
    }
    let place = (viewer, source.room_id, source.thread_id);
    if let Some(&visible) = p.quoted_places.borrow().get(&place) {
        return Ok(visible);
    }
    let visible = campfire_db::message_quote::content_visible(p.conn, source, viewer)?;
    p.quoted_places.borrow_mut().insert(place, visible);
    Ok(visible)
}

/// `agent_access::reads_room`, asked once for each room.
fn reads_room(p: &Presenter<'_>, viewer: i64, room_id: i64) -> Result<bool> {
    if let Some(&reads) = p.read_rooms.borrow().get(&(viewer, room_id)) {
        return Ok(reads);
    }
    let reads = campfire_db::models::agent_access::reads_room(p.conn, viewer, room_id)?;
    p.read_rooms.borrow_mut().insert((viewer, room_id), reads);
    Ok(reads)
}

fn payload_room(p: &Presenter<'_>, id: i64) -> Result<campfire_db::Room> {
    match &p.search_preloads {
        Some(data) => data
            .records
            .rooms
            .get(&id)
            .cloned()
            .ok_or(campfire_db::Error::RecordNotFound("Room")),
        None => campfire_db::Room::find(p.conn, id),
    }
}

fn payload_thread(p: &Presenter<'_>, id: i64) -> Result<ChannelThread> {
    match p
        .search_preloads
        .as_ref()
        .and_then(|data| data.threads.as_ref())
    {
        Some(data) => data
            .threads
            .get(&id)
            .cloned()
            .ok_or(campfire_db::Error::RecordNotFound("ChannelThread")),
        None => ChannelThread::find(p.conn, id),
    }
}

fn thread_payload_readable(p: &Presenter<'_>, thread: &ChannelThread, viewer: i64) -> Result<bool> {
    // Rails still presents public-thread events in soft-deleted rooms.
    if thread.visibility == ThreadVisibility::Public {
        return Ok(true);
    }
    match p
        .search_preloads
        .as_ref()
        .and_then(|data| data.threads.as_ref())
        .filter(|data| data.viewer_id == viewer)
    {
        Some(data) => Ok(data.readable.contains(&thread.id)),
        None => thread.readable_by(p.conn, viewer),
    }
}

fn html(p: &Presenter<'_>, message: &Message) -> Result<String> {
    super::or_unrenderable(message, try_html(p, message))
}

fn try_html(p: &Presenter<'_>, message: &Message) -> Result<String> {
    if message.markdown() {
        let resolver = p.resolver();
        let body = p.stored_body(message)?.unwrap_or_default();
        let context = resolver.render_context(p.request_host.clone());
        match &p.search_preloads {
            Some(data) => campfire_richtext::markdown::presentation(
                &body,
                &context,
                data.icons.as_ref(),
                None,
            )
            .map_err(|error| campfire_db::Error::Other(error.to_string())),
            None => crate::rich_text::markdown_presentation(p.conn, &body, &context)
                .map_err(campfire_db::Error::Other),
        }
    } else {
        p.editable_body(message)
    }
}

fn permalink(message: &Message, base: &str) -> String {
    format!("{base}{}", campfire_db::message_pin::message_path(message))
}

pub fn user(p: &Presenter<'_>, user: &User, base: &str) -> Result<Value> {
    let icon = match &p.search_preloads {
        Some(data) => data
            .users
            .get(&user.id)
            .and_then(|record| record.icon_name.clone()),
        None => p.conn.query_row(
            "SELECT icon_name FROM users WHERE id = ?",
            [user.id],
            |row| row.get::<_, Option<String>>(0),
        )?,
    };
    let icon_url = icon
        .as_deref()
        .and_then(|name| p.resolve_avatar_icon(name))
        .and_then(image_icon_url);
    Ok(user_with_icon(p, user, base, icon.as_deref(), icon_url))
}

/// Icons.image_url_for: Propshaft resolves brand assets; custom image URLs are already paths.
fn image_icon_url(icon: AvatarIcon) -> Option<String> {
    match icon {
        AvatarIcon::Image {
            brand: true, url, ..
        } => Some(campfire_static_assets::asset_path(&url)),
        AvatarIcon::Image { url, .. } => Some(url),
        _ => None,
    }
}

fn user_with_icon(
    p: &Presenter<'_>,
    user: &User,
    base: &str,
    icon: Option<&str>,
    icon_url: Option<String>,
) -> Value {
    json!({"id": user.id, "name": user.display_name(), "role": user.role.name(),
        "avatar_url": format!("{base}{}", avatar_path(p.secrets, user)), "icon_name": icon, "icon_avatar_url": icon_url})
}

pub fn thread_rows(
    p: &Presenter<'_>,
    threads: &[ChannelThread],
    viewer: &User,
    base: &str,
) -> Result<Vec<Value>> {
    let p = p.preload_threads(threads, viewer.id)?;
    threads
        .iter()
        .map(|t| thread(&p, t, viewer, base))
        .collect()
}
pub fn thread(
    p: &Presenter<'_>,
    thread: &ChannelThread,
    viewer: &User,
    base: &str,
) -> Result<Value> {
    let facts = p.search_preloads.as_ref().and_then(|d| d.threads.as_ref());
    let member = match facts {
        Some(d) => d.members.get(&thread.id).cloned(),
        None => thread.membership_for(p.conn, viewer.id)?,
    };
    let room = payload_room(p, thread.room_id)?;
    let settings = thread.settings_manageable_in_room(&room, viewer);
    let lifecycle = thread.manageable_in_room(&room, viewer);
    let member_count = match facts {
        Some(data) => data.member_counts.get(&thread.id).copied().unwrap_or(0),
        None => p.conn.query_row(
            "SELECT count(*) FROM thread_memberships WHERE thread_id = ?",
            [thread.id],
            |row| row.get::<_, i64>(0),
        )?,
    };
    let message_count = match facts {
        Some(data) => data.message_counts.get(&thread.id).copied().unwrap_or(0),
        None => thread.message_count(p.conn)?,
    };
    let creator = user(p, &p.user(thread.creator_id)?, base)?;
    let now = Timestamp::from_jiff(p.now);
    Ok(json!({
            "id": thread.id, "name": thread.name, "status": thread.status(now).name(),
            "room_id": thread.room_id, "parent_message_id": thread.parent_message_id,
            "last_activity_at": json_time(thread.last_activity_at.jiff()),
            "closed_at": thread.closed_at.map(|time| json_time(time.jiff())), "locked_at": thread.locked_at.map(|time| json_time(time.jiff())),
    "auto_archive_after_minutes":thread.auto_archive_after_minutes,
            "joined": member.is_some(), "unread": member.as_ref().map(|member| member.unread()),
            "involvement": member.as_ref().map(|member| member.involvement.name()),
            "message_count": message_count, "member_count": member_count,
            "creator": creator, "url": format!("{base}/rooms/{}/threads/{}", thread.room_id, thread.id),
            "permalink_url": format!("{base}/rooms/{}?thread={}", thread.room_id, thread.id),
            "permissions": {"can_rename": settings, "can_close": settings, "can_reopen": if thread.locked_at.is_some() {lifecycle} else {member.is_some()},
    "can_lock":lifecycle,"can_unlock":lifecycle,"can_delete":lifecycle}
    }))
}

pub fn renderable_embeds(p: &Presenter<'_>, message: &Message) -> Result<bool> {
    // LinkEmbed#usable? / #linkedin?: use the stored reference rows, never fetch on a metadata read.
    let mut query = p.conn.prepare("SELECT title, description, normalized_url FROM link_embeds JOIN link_embed_references ON link_embed_references.link_embed_id = link_embeds.id WHERE link_embed_references.message_id = ?")?;
    for row in query.query_map([message.id], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (title, description, url) = row?;
        if title
            .iter()
            .chain(description.iter())
            .any(|text| !text.chars().all(char::is_whitespace))
            || linkedin_url(&url)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn linkedin_url(url: &str) -> bool {
    use std::sync::LazyLock;
    static PATTERN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"https?://(?:www\.)?linkedin\.com/(?:posts/[^/?#\s<>"'()\]]+|feed/update/urn:li:(?:activity|share|ugcPost):[0-9]+(?:$|[/?#\s<>"'()\].,;:!?}]))"#).unwrap()
    });
    PATTERN.is_match(url)
}
