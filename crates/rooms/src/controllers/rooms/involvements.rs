//! `Rooms::InvolvementsController` (reference/app/controllers/rooms/involvements_controller.rb).

use campfire_db::{Involvement, Membership, Room};
use campfire_kit::{Ctx, Result};

use crate::app::AppCtx;
use crate::controllers::presenters::page::db_error;

/// The body of `update`, shared with `PUT /api/v1/rooms/:id/involvement`: sets the viewer's
/// involvement (marking the room read when it's now muted) and makes
/// `broadcast_visibility_changes`. The membership is read inside the write, so a message or a
/// read landing after the controller looked it up is seen. Answers the membership as it is now.
pub async fn change(
    c: &Ctx,
    room: &Room,
    membership_id: i64,
    involvement: Option<Involvement>,
) -> Result<Membership> {
    let membership = c
        .app()
        .db
        .write(move |tx| {
            let mut membership = Membership::find_stored(tx.conn(), membership_id)?;
            change_in(tx, &mut membership, involvement)?;
            Membership::find(tx.conn(), membership_id)
        })
        .await
        .map_err(db_error)?;

    c.app().broadcasts.involvement_change(room, &membership);
    Ok(membership)
}

pub fn change_in(
    tx: &mut campfire_db::Tx<'_>,
    membership: &mut Membership,
    involvement: Option<Involvement>,
) -> campfire_db::Result<()> {
    membership.update_involvement(tx, involvement)?;
    if membership.involved_in(Involvement::Muted) {
        membership.read_without_activity(tx)?;
    }
    Ok(())
}
