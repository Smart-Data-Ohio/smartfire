//! `Messages::BoostsController` (reference/app/controllers/messages/boosts_controller.rb). Its
//! `show`/`edit`/`update` routes have no action or template (`action_not_found`).

pub mod by_bots;

use campfire_db::{Boost, Message};
use campfire_kit::{Ctx, Error, Result};

use crate::app::AppCtx;
use crate::concerns::{cast_integer, require_current_user};
use crate::controllers::presenters::page::db_error;

/// Message#broadcast_reactions_replace, shared by human, bot and agent reactions.
pub async fn broadcast_reactions(c: &Ctx, message: &Message) -> Result<()> {
    c.app().broadcasts.message_reactions_replace(message);
    Ok(())
}

/// `Current.user.reachable_messages.find(params[:message_id])`
pub async fn set_message(c: &mut Ctx) -> Result<Message> {
    let user_id = require_current_user(c)?.id;
    let Some(id) = c.param_str("message_id").and_then(cast_integer) else {
        return Err(Error::NotFound);
    };
    c.app()
        .db
        .read(move |conn| Message::find_reachable(conn, user_id, id))
        .await
        .map_err(db_error)
}

/// `@message.boosts.find_by!(id: params[:id], booster: Current.user)`
pub(crate) async fn set_boost(c: &mut Ctx, message: &Message) -> Result<Boost> {
    let user_id = require_current_user(c)?.id;
    let Some(id) = c.param_str("id").and_then(cast_integer) else {
        return Err(Error::NotFound);
    };
    let message_id = message.id;
    c.app()
        .db
        .read(move |conn| Boost::find_by_message_and_booster(conn, message_id, id, user_id))
        .await
        .map_err(db_error)
}

/// `@boost.destroy!` then `Message#broadcast_reactions_replace`.
pub(crate) async fn destroy_boost(c: &Ctx, message: &Message, boost: Boost) -> Result<()> {
    let room_id = message.room_id;
    let destroyed = boost.clone();
    c.app()
        .db
        .write(move |tx| {
            campfire_db::models::swarm::boards::require_unmanaged(tx.conn(), room_id)?;
            destroyed.destroy(tx)
        })
        .await
        .map_err(db_error)?;
    broadcast_reactions(c, message).await?;
    Ok(())
}
