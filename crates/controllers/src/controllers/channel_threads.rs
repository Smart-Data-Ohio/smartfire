//! ChannelThreadsController, ported in coherent endpoint slices.

use crate::app::AppCtx;
use crate::concerns::{self, Before, before_actions, cast_integer, require_current_user};
use crate::controllers::{messages, presenters::page::db_error};
use campfire_db::channel_thread::{RoomThreads, ThreadCursor, ThreadPage};
use campfire_db::{ChannelThread, Message, Room, Timeline, Timestamp, User};
use campfire_kit::{Ctx, Error, Result, StatusCode, format};
use campfire_runtime::cursor;
use campfire_runtime::presenters::Presenter;
use serde_json::{Value, json};

pub async fn index(c: &mut Ctx) -> Result {
    before_actions(c, Before::default()).await?;
    let (_, room) = concerns::set_room(c).await?;
    if room.deleted_at.is_some() {
        return Err(Error::NotFound);
    }
    let state = c
        .params
        .get("state")
        .and_then(|value| value.to_s())
        .unwrap_or_default();
    if c.format()? == Some(&format::JSON) {
        c.no_store();
        c.set_header("pragma", "no-cache");
    }
    if *c.respond_to(&[&format::HTML, &format::JSON])? == format::JSON {
        let shown = match state.as_str() {
            "all" => RoomThreads::All,
            "closed" => RoomThreads::Closed,
            "locked" => RoomThreads::Locked,
            "work" | "working" => RoomThreads::Working,
            "done" | "completed" => RoomThreads::Done,
            _ => RoomThreads::Active,
        };
        let (room_id, now) = (room.id, Timestamp::from_jiff(c.now()));
        let viewer = require_current_user(c)?.clone();
        let before = before(c);
        let base = c.url_for("");
        let payload = messages::present(c, move |p| {
            let page =
                ChannelThread::page_for_room(p.conn, room_id, viewer.id, shown, now, before)?;
            page_payload(p, &page, &viewer, &base)
        })
        .await?;
        return render_json(c, StatusCode::OK, &payload);
    }
    campfire_runtime::navigation::redirect(c).await
}

/// The `before` cursor of a thread or work list: the previous page's `next_cursor`. Anything
/// else starts from the top, as an unknown `state` falls back to the default one.
pub(super) fn before(c: &Ctx) -> Option<ThreadCursor> {
    c.param_str("before").and_then(cursor::decode)
}

/// A page of either list. `next_cursor` is there only when another page follows.
pub(super) fn page_payload(
    p: &Presenter<'_>,
    page: &ThreadPage,
    viewer: &User,
    base: &str,
) -> campfire_db::Result<Value> {
    let mut payload =
        json!({"threads": messages::payload::thread_rows(p, &page.threads, viewer, base)?});
    if let Some((at, id)) = page.next {
        payload["next_cursor"] = cursor::encode(at, id).into();
    }
    Ok(payload)
}

pub async fn show(c: &mut Ctx) -> Result {
    before_actions(c, Before::default()).await?;
    let (_room, thread) = scope(c).await?;
    let thread_id = thread.id;
    let viewer_id = require_current_user(c)?.id;
    let records = c
        .app()
        .db
        .read(move |conn| {
            if !ChannelThread::find(conn, thread_id)?.readable_by(conn, viewer_id)? {
                return Err(campfire_db::Error::RecordNotFound("ChannelThread"));
            }
            Message::last_page(conn, Timeline::Thread(thread_id))
        })
        .await
        .map_err(db_error)?;
    if c.format()? == Some(&format::JSON) {
        c.no_store();
        c.set_header("pragma", "no-cache");
    }
    if *c.respond_to(&[&format::HTML, &format::JSON])? == format::JSON {
        let viewer = require_current_user(c)?.clone();
        let base = c.url_for("");
        let payload = messages::present(c, move |p| {
            let parent = thread.parent_message_id.map(|id| Message::find(p.conn, id)).transpose()?;
            Ok(json!({"thread": messages::payload::thread_details(p, &thread, &viewer, &base)?,
                "parent_message": parent.as_ref().map(|message| messages::payload::message(p, message, &viewer, &base)).transpose()?,
                "messages": records.iter().map(|message| messages::payload::thread_message(p, message, &viewer, &base)).collect::<campfire_db::Result<Vec<_>>>()?}))
        }).await?;
        return render_json(c, StatusCode::OK, &payload);
    }
    campfire_runtime::navigation::redirect(c).await
}

/// An alive parent-room membership scopes both the nested reads and membership actions. A
/// thread membership is required only by read; browsing a thread never silently joins it.
pub(super) async fn scope(c: &mut Ctx) -> Result<(Room, ChannelThread)> {
    let (_, room) = concerns::set_room(c).await?;
    if room.deleted_at.is_some() {
        return Err(Error::NotFound);
    }
    let id = c
        .param_str("id")
        .and_then(cast_integer)
        .ok_or(Error::NotFound)?;
    let room_id = room.id;
    let viewer_id = require_current_user(c)?.id;
    let thread = c
        .app()
        .db
        .read(move |conn| {
            let thread = ChannelThread::find(conn, id)?;
            if thread.room_id != room_id || !thread.readable_by(conn, viewer_id)? {
                return Err(campfire_db::Error::RecordNotFound("ChannelThread"));
            }
            Ok(thread)
        })
        .await
        .map_err(db_error)?;
    Ok((room, thread))
}

pub(super) fn render_json(c: &mut Ctx, status: StatusCode, payload: &Value) -> Result {
    Ok(c.render(
        status,
        &format::JSON,
        serde_json::to_string(payload).map_err(Error::internal)?,
    ))
}
