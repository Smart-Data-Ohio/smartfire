//! rooms/events_controller.rb and rooms/events/attendances_controller.rb.
pub mod input;
use crate::app::AppCtx;
use crate::concerns::{self, Before, before_actions, cast_integer, require_current_user};
use crate::controllers::presenters::page::db_error as default_db_error;
use campfire_db::{CalendarEvent, Error as DbError};
use campfire_kit::{Ctx, Error, Result, StatusCode, halt};

// Both Rails controllers rescue RecordNotFound with head :not_found, even for
// JSON requests; this is a callback response, before format selection.
fn db_error(error: DbError) -> Error {
    match error {
        DbError::RecordNotFound(_) => Error::Halt(Box::new(concerns::head(StatusCode::NOT_FOUND))),
        other => default_db_error(other),
    }
}

pub async fn set_event(c: &mut Ctx) -> Result<CalendarEvent> {
    let room = scheduled_room(c).await?;
    let user_id = require_current_user(c)?.id;
    let Some(id) = c
        .param_str("event_id")
        .or_else(|| c.param_str("id"))
        .and_then(cast_integer)
    else {
        return halt(concerns::head(StatusCode::NOT_FOUND));
    };
    c.app()
        .db
        .read(move |conn| CalendarEvent::find_visible(conn, room.id, id, user_id))
        .await
        .map_err(db_error)
}

pub async fn scheduled_room(c: &mut Ctx) -> Result<campfire_db::Room> {
    before_actions(c, Before::default()).await?;
    let (_, room) = match concerns::set_room(c).await {
        Err(Error::NotFound) => return halt(concerns::head(StatusCode::NOT_FOUND)),
        result => result?,
    };
    // The shared RoomScoped adapter on this base predates soft deletion.
    if room.deleted_at.is_some() {
        return halt(concerns::head(StatusCode::NOT_FOUND));
    }
    let user = require_current_user(c)?;
    if !user.is_active() || user.is_bot() {
        return halt(concerns::head(StatusCode::FORBIDDEN));
    }
    Ok(room)
}

pub fn ensure_manager(c: &Ctx, e: &CalendarEvent, cancel: bool) -> Result<()> {
    let u = Some(require_current_user(c)?);
    if if cancel {
        e.cancellable_by(u)
    } else {
        e.manageable_by(u)
    } {
        Ok(())
    } else {
        halt(concerns::head(StatusCode::FORBIDDEN))
    }
}
