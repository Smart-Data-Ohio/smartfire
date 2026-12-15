//! Nested message endpoints (ChannelThreadMessagesController).

use crate::app::AppCtx;
use crate::concerns::{self, Before, before_actions, cast_integer, require_current_user};
use crate::controllers::{messages, presenters::page::db_error};
use campfire_db::{ChannelThread, Message, Room, Timeline};
use campfire_kit::{Ctx, Error, Result, StatusCode, format};
use serde_json::{Value, json};

async fn scope(c: &mut Ctx) -> Result<(Room, ChannelThread)> {
    let (_, room) = concerns::set_room(c).await?;
    if room.deleted_at.is_some() {
        return Err(Error::NotFound);
    }
    let id = c
        .param_str("thread_id")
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

async fn set_message(c: &Ctx, thread: &ChannelThread) -> Result<Message> {
    let id = c
        .param_str("id")
        .and_then(cast_integer)
        .ok_or(Error::NotFound)?;
    let thread_id = thread.id;
    let viewer_id = require_current_user(c)?.id;
    c.app()
        .db
        .read(move |conn| {
            if !ChannelThread::find(conn, thread_id)?.readable_by(conn, viewer_id)? {
                return Err(campfire_db::Error::RecordNotFound("ChannelThread"));
            }
            Message::find_in(conn, Timeline::Thread(thread_id), id)
        })
        .await
        .map_err(db_error)
}

pub async fn index(c: &mut Ctx) -> Result {
    before_actions(c, Before::default()).await?;
    let (_, thread) = scope(c).await?;
    let timeline = Timeline::Thread(thread.id);
    let before = c
        .params
        .get("before")
        .filter(|value| value.is_present())
        .cloned();
    let after = c
        .params
        .get("after")
        .filter(|value| value.is_present())
        .cloned();
    let viewer_id = require_current_user(c)?.id;
    let records = c
        .app()
        .db
        .read(move |conn| {
            if !ChannelThread::find(conn, thread.id)?.readable_by(conn, viewer_id)? {
                return Err(campfire_db::Error::RecordNotFound("ChannelThread"));
            }
            match (before, after) {
                (Some(value), _) => Message::page_before(
                    conn,
                    timeline,
                    &messages::paging_anchor(conn, timeline, &value)?,
                ),
                (None, Some(value)) => Message::page_after(
                    conn,
                    timeline,
                    &messages::paging_anchor(conn, timeline, &value)?,
                ),
                _ => Message::last_page(conn, timeline),
            }
        })
        .await
        .map_err(db_error)?;
    if c.format()? == Some(&format::JSON) {
        c.no_store();
    }
    if *c.respond_to(&[&format::HTML, &format::JSON])? == format::JSON {
        let viewer = require_current_user(c)?.clone();
        let base = c.url_for("");
        let payload = messages::present(c, move |p| {
            let records = records
                .iter()
                .map(|message| messages::payload::thread_message(p, message, &viewer, &base))
                .collect::<campfire_db::Result<Vec<_>>>()?;
            Ok(json!({"messages": records}))
        })
        .await?;
        return render_json(c, &payload);
    }
    campfire_runtime::navigation::redirect(c).await
}

pub async fn show(c: &mut Ctx) -> Result {
    before_actions(c, Before::default()).await?;
    let (room, thread) = scope(c).await?;
    let message = set_message(c, &thread).await?;
    if c.format()? == Some(&format::JSON) {
        c.no_store();
    }
    if *c.respond_to(&[&format::HTML, &format::JSON])? == format::HTML {
        return c.redirect_to(&c.url_for(&format!(
            "/rooms/{}?message_id={}&thread={}",
            room.id, message.id, thread.id
        )));
    }
    let viewer = require_current_user(c)?.clone();
    let base = c.url_for("");
    let payload = messages::present(c, move |p| {
        messages::payload::thread_message(p, &message, &viewer, &base)
    })
    .await?;
    render_json(c, &payload)
}

fn render_json(c: &mut Ctx, payload: &Value) -> Result {
    Ok(c.render(
        StatusCode::OK,
        &format::JSON,
        serde_json::to_string(payload).map_err(Error::internal)?,
    ))
}
