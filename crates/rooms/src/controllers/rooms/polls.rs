//! `app/controllers/rooms/polls_controller.rb`.
use crate::app::AppCtx;
use crate::concerns::{Before, before_actions, cast_integer, require_current_user};
use crate::controllers::message_features as features;
use crate::controllers::presenters::page::db_error;
use campfire_db::{Message, Poll};
use campfire_kit::{Ctx, Error, Result, StatusCode};

async fn prepare(c: &mut Ctx) -> Result<campfire_db::Room> {
    before_actions(c, Before::default()).await?;
    let room = features::room(c).await?;
    features::active_human(c)?;
    Ok(room)
}

async fn set_poll(c: &Ctx, room_id: i64) -> Result<Poll> {
    let id = c
        .param_str("id")
        .and_then(cast_integer)
        .ok_or(Error::NotFound)?;
    let viewer = crate::concerns::require_current_user(c)?.id;
    c.app()
        .db
        .read(move |conn| {
            let poll = Poll::find_in_room(conn, room_id, id)?;
            let message = Message::find(conn, poll.message_id)?;
            if !campfire_db::message_quote::visible(conn, &message, viewer)? {
                return Err(campfire_db::Error::RecordNotFound("Poll"));
            }
            Ok(poll)
        })
        .await
        .map_err(db_error)
}

pub async fn show(c: &mut Ctx) -> Result {
    let room = prepare(c).await?;
    let poll = set_poll(c, room.id).await?;
    c.start_action();
    payload(c, poll, StatusCode::OK).await
}

async fn payload(c: &mut Ctx, poll: Poll, status: StatusCode) -> Result {
    let app = c.app().clone();
    let viewer = require_current_user(c)?.id;
    let value = c
        .app()
        .db
        .read(move |conn| {
            Poll::find(conn, poll.id)?.results_payload(
                conn,
                &*app.db.env().rich_text,
                app.db.env().now(),
                Some(viewer),
                &*app.storage.verifier,
            )
        })
        .await
        .map_err(db_error)?;
    c.json(status, &value)
}
