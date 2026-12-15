//! Rails Rooms::BoardsController: board-only scope, explicit memberships, and room audits.

use campfire_db::Room;
use campfire_kit::{Ctx, Result};

use crate::app::AppCtx;
use crate::controllers::presenters::page::db_error;

pub async fn broadcast(c: &Ctx, room: &Room, update: bool) -> Result<()> {
    let (broadcasts, room) = (c.app().broadcasts.clone(), room.clone());
    c.app()
        .db
        .read(move |conn| {
            if update {
                broadcasts.closed_room_update(conn, &room)
            } else {
                broadcasts.closed_room_create(conn, &room)
            }
        })
        .await
        .map_err(db_error)
}
