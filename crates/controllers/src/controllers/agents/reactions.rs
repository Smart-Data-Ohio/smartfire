//! Agents::Reactions transport adapter over the shared Boost and icon APIs.
use super::{commit_operation, reads::lookup_ids, text};
use crate::app::AppCtx;
use campfire_db::models::{
    agent_access,
    agent_service::ServiceResult,
    agent_work,
    swarm::{
        boards,
        exposures::{Disclosure, Exposed},
        items::ItemSource,
    },
};
use campfire_db::{Agent, Boost};
use campfire_kit::{Ctx, Result};
use serde_json::{Value, json};

pub(super) async fn operation(c: &Ctx, agent_id: i64, args: Value) -> Result<ServiceResult> {
    let content = text(args.get("content")).unwrap_or_default();
    if let Err(campfire_db::Error::RecordInvalid(errors)) = Boost::check_content(&content) {
        return Ok(agent_work::refusal(&errors));
    }
    let result = c.app().db.write(move |tx| {
        let agent = Agent::find(tx.conn(), agent_id)?.ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
        let ids = lookup_ids(&args["message_id"]);
        let message = campfire_db::models::agent_reading::message_by_ids(tx.conn(), &ids)?;
        let Some(message) = message else {return Ok(Err(ServiceResult::fail("Message not found", 404)));};
        if agent_access::find_room(tx.conn(), &agent, message.room_id)?.is_none()
            || (message.thread_id.map(|id| campfire_db::ChannelThread::find(tx.conn(), id).and_then(|thread| agent_access::thread_readable(tx.conn(), &agent, &thread))).transpose()? == Some(false))
        {
            return Ok(Err(ServiceResult::fail("Message not found", 404)));
        }
        let managed = boards::authorize_if_enabled(tx.conn(), message.room_id, agent_id)?;
        if !agent_access::capability_for_agent(tx.conn(), agent_id, "react", Some(message.room_id))? {
            return Ok(Err(ServiceResult::fail("Forbidden: agent lacks react capability", 403)));
        }
        let content = tx.rich_text().resolve_boost_content(tx.conn(), &content).map_err(campfire_db::Error::Other)?;
        if campfire_richtext::ruby::is_blank(&content) {return Ok(Err(ServiceResult::fail("Reaction content can't be blank", 422)));}
        let existing = Boost::for_message(tx.conn(), message.id)?.into_iter().find(|boost| boost.booster_id == agent.user_id && boost.content == content);
        let (boost, created) = match existing {
            Some(boost) => (boost, false),
            None => (Boost::create(tx, message.id, agent.user_id, &content)?, true),
        };
        let payload = json!({"id":boost.id,"message_id":message.id,"content":boost.content,"created":created});
        let disclosures = managed.then(|| Disclosure::json(
            message.room_id, message.thread_id, ItemSource::Message, format!("reaction:{}", boost.id), &payload,
        )).into_iter().collect();
        Ok(Ok((Exposed::new(payload, disclosures), created.then_some(message))))
    }).await;
    let result = match result {
        Ok(Ok((exposed, created))) => {
            if let Some(message) = created {
                crate::controllers::messages::boosts::broadcast_reactions(c, &message).await?;
            }
            Ok(Ok((exposed, 200)))
        }
        Ok(Err(denial)) => Ok(Err(denial)),
        Err(error) => Err(error),
    };
    commit_operation(c, agent_id, result).await
}
