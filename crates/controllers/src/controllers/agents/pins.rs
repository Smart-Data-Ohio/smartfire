//! Thin authenticated transport adapter over the shared, atomic MessagePin model.
use super::{commit_operation, ruby_i64};
use crate::app::AppCtx;
use campfire_db::models::{
    agent_service::ServiceResult,
    swarm::{
        boards,
        exposures::{Disclosure, Exposed},
        items::ItemSource,
    },
};
use campfire_db::{Agent, Message, MessagePin};
use campfire_kit::{Ctx, Result};
use serde_json::{Value, json};

pub(super) async fn operation(
    c: &Ctx,
    agent_id: i64,
    pinned: bool,
    args: Value,
) -> Result<ServiceResult> {
    let result = c
        .app()
        .db
        .write(move |tx| {
            let agent = Agent::find(tx.conn(), agent_id)?
                .ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
            let id = args.get("message_id").map_or(0, ruby_i64);
            let message = match Message::find_reachable(tx.conn(), agent.user_id, id) {
                Ok(message) => message,
                Err(campfire_db::Error::RecordNotFound(_)) => {
                    return Ok(Err(ServiceResult::fail("Message not found", 404)));
                }
                Err(error) => return Err(error),
            };
            let managed = boards::authorize_if_enabled(tx.conn(), message.room_id, agent_id)?;
            if !agent.can(tx.conn(), "post_messages", Some(message.room_id))? {
                return Ok(Err(ServiceResult::fail(
                    "Forbidden: agent lacks post_messages capability",
                    403,
                )));
            }
            let status = if pinned {
                match tx.savepoint(|tx| MessagePin::pin(tx, &message, agent.user_id)) {
                    Ok(Ok(_)) => 201,
                    Ok(Err(cap)) => return Ok(Err(ServiceResult::fail(cap.0, 422))),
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
            let disclosures = managed
                .then(|| {
                    Disclosure::json(
                        message.room_id,
                        message.thread_id,
                        ItemSource::Message,
                        format!("pin:{id}"),
                        &payload,
                    )
                })
                .into_iter()
                .collect();
            Ok(Ok((Exposed::new(payload, disclosures), status)))
        })
        .await;
    commit_operation(c, agent_id, result).await
}
