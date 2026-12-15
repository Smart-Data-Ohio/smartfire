//! `app/controllers/rooms/directs_controller.rb`: active capped selection and group writes.
//! Group notes and directory events come from WS8a; templates consume per-viewer facts.

use campfire_db::Room;
use campfire_kit::{Ctx, Result, StatusCode};

use crate::app::AppCtx;
use crate::concerns::require_current_user;
use crate::controllers::presenters::page::db_error;

// Array(params.fetch(:user_ids, [])).first(MAX_MEMBERS), capped before any user query.

pub async fn ensure_can_delete(c: &Ctx, room: &Room) -> Result<()> {
    let id = room.id;
    let group = c
        .app()
        .db
        .read(move |conn| Room::find(conn, id)?.direct_group_capable(conn))
        .await
        .map_err(db_error)?;
    if group && !require_current_user(c)?.is_administrator() {
        return campfire_kit::halt(crate::concerns::head(StatusCode::FORBIDDEN));
    }
    Ok(())
}

/// `broadcast_create_room`: `users/sidebars/rooms/_direct` for each membership, to its user.
pub async fn broadcast_create_room(c: &Ctx, room: &Room) -> Result<()> {
    c.app().broadcasts.direct_room_create(room);
    Ok(())
}
