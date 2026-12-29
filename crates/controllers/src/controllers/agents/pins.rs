//! Thin authenticated transport adapter over the shared, atomic MessagePin model.
use super::ruby_i64;
use crate::app::AppCtx;
use crate::controllers::presenters::page::db_error;
use campfire_db::models::agent_service::ServiceResult;
use campfire_db::{Agent, Message, MessagePin};
use campfire_kit::{Ctx, Result};
use serde_json::{Value, json};

pub(super) async fn operation(
    c: &Ctx,
    agent_id: i64,
    pinned: bool,
    args: Value,
) -> Result<ServiceResult> {
    c.app()
        .db
        .write(move |tx| {
            let agent = Agent::find(tx.conn(), agent_id)?
                .ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
            let id = args.get("message_id").map_or(0, ruby_i64);
            let message = match Message::find_reachable(tx.conn(), agent.user_id, id) {
                Ok(message) => message,
                Err(campfire_db::Error::RecordNotFound(_)) => {
                    return Ok(ServiceResult::fail("Message not found", 404));
                }
                Err(error) => return Err(error),
            };
            if !agent.can(tx.conn(), "post_messages", Some(message.room_id))? {
                return Ok(ServiceResult::fail(
                    "Forbidden: agent lacks post_messages capability",
                    403,
                ));
            }
            let status = if pinned {
                match tx.savepoint(|tx| MessagePin::pin(tx, &message, agent.user_id)) {
                    Ok(Ok(_)) => 201,
                    Ok(Err(cap)) => return Ok(ServiceResult::fail(cap.0, 422)),
                    Err(campfire_db::Error::RecordInvalid(_)) => 200,
                    Err(error) => return Err(error),
                }
            } else {
                if let Some(pin) = MessagePin::find_by_message(tx.conn(), message.id)? {
                    pin.unpin(tx)?;
                }
                200
            };
            let count = MessagePin::count_for_viewer(tx.conn(), message.room_id, agent.user_id)?;
            let payload = json!({"pinned":pinned,"message_id":message.id,"pin_count":count});
            Ok(ServiceResult::ok(payload, status))
        })
        .await
        .map_err(db_error)
}
