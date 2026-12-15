//! `Rooms::OpensController` (reference/app/controllers/rooms/opens_controller.rb). `index` is
//! RoomsController's; `destroy` is RoomsController's without `set_room`
//! (`super::destroy_without_room`).

use campfire_db::Room;
use campfire_kit::{Ctx, Result};

use crate::app::AppCtx;

pub async fn broadcast(c: &Ctx, room: &Room, update: bool) -> Result<()> {
    if update {
        c.app().broadcasts.open_room_update(room);
    } else {
        c.app().broadcasts.open_room_create(room);
    }
    Ok(())
}
