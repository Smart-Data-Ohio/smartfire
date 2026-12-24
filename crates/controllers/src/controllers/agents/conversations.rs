//! REST/MCP presentation around WS11's context, Posting and DirectMessages services.
use super::{ruby_i64, text};
use crate::app::AppCtx;
use crate::concerns;
use crate::controllers::{messages, presenters::page::db_error};
use campfire_db::models::{
    agent_access, agent_context, agent_direct_messages, agent_posting,
    agent_service::{ServiceResult, invalid},
    agent_streaming, audit_log,
    swarm::{
        SwarmError, boards,
        exposures::{Disclosure, Exposed},
        items::ItemSource,
    },
};
use campfire_db::{Agent, NewMessage, Room};
use campfire_kit::{Ctx, Result};
use serde_json::{Value, json};

enum ContextOutcome {
    Denied(ServiceResult),
    Ready(Exposed<Value>),
}

fn present_id(args: &Value, key: &str) -> Option<i64> {
    args.get(key)
        .filter(|v| !super::mcp::blank(v))
        .map(ruby_i64)
}

pub async fn context(c: &Ctx, agent_id: i64, args: Value) -> Result<ServiceResult> {
    let now = campfire_db::Timestamp::from_jiff(c.now());
    let outcome = messages::present(c, move |presenter| {
        let _snapshot = campfire_db::Snapshot::begin(presenter.conn)?;
        let message_id = args
            .get("message_id")
            .filter(|v| !super::mcp::blank(v))
            .map(|v| {
                campfire_db::models::agent_reading::message_by_ids(
                    presenter.conn,
                    &super::reads::lookup_ids(v),
                )
                .map(|m| m.map_or(0, |m| m.id))
            })
            .transpose()?;
        let thread_id = if message_id.is_some() {
            present_id(&args, "thread_id")
        } else {
            args.get("thread_id")
                .filter(|v| !super::mcp::blank(v))
                .map(|v| {
                    campfire_db::models::agent_reading::thread_by_ids(
                        presenter.conn,
                        &super::reads::lookup_ids(v),
                    )
                    .map(|t| t.map_or(0, |t| t.id))
                })
                .transpose()?
        };
        let invalid_constraint = args
            .get("thread_id")
            .filter(|v| !super::mcp::blank(v))
            .is_some_and(|v| !v.is_string() && !v.is_number());
        let result = match agent_context::build_batched_with_users(
            presenter.conn,
            agent_id,
            message_id,
            thread_id,
            invalid_constraint,
            args.get("limit"),
            now,
            |records| {
                if let Some(first) = records.first()
                    && boards::is_enabled(presenter.conn, first.room_id)?
                {
                    boards::authorize_worker(presenter.conn, first.room_id, agent_id)?;
                }
                presenter.agent_message_payloads_with_users(records)
            },
        ) {
            Ok(result) => result,
            Err(campfire_db::Error::Swarm(error)) => {
                return Ok(ContextOutcome::Denied(ServiceResult::fail(
                    error.code(),
                    error.status(),
                )));
            }
            Err(error) => return Err(error),
        };
        if !result.is_ok() {
            return Ok(ContextOutcome::Denied(result));
        }
        let payload = result.payload.unwrap_or(Value::Null);
        let room_id = payload["room"]["id"]
            .as_i64()
            .ok_or_else(|| campfire_db::Error::Other("Context payload missing room id".into()))?;
        let disclosures = if boards::is_enabled(presenter.conn, room_id)? {
            match boards::authorize_worker(presenter.conn, room_id, agent_id) {
                Ok(_) => {}
                Err(campfire_db::Error::Swarm(error)) => {
                    return Ok(ContextOutcome::Denied(ServiceResult::fail(
                        error.code(),
                        error.status(),
                    )));
                }
                Err(error) => return Err(error),
            }
            context_disclosures(room_id, &payload)?
        } else {
            Vec::new()
        };
        Ok(ContextOutcome::Ready(Exposed::new(payload, disclosures)))
    })
    .await?;
    match outcome {
        ContextOutcome::Denied(result) => Ok(result),
        ContextOutcome::Ready(exposed) => {
            super::commit_read_result(c, agent_id, exposed, 200).await
        }
    }
}

fn context_disclosures(room_id: i64, payload: &Value) -> campfire_db::Result<Vec<Disclosure>> {
    let thread_id = payload
        .get("thread")
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_i64);
    let mut seen_messages = std::collections::HashSet::new();
    let mut disclosures = Vec::new();
    let header = json!({
        "room": payload["room"],
        "thread": payload["thread"],
        "authors": payload["authors"],
    });
    disclosures.push(Disclosure {
        room_id,
        thread_id,
        source_kind: ItemSource::Thread,
        source_id: match thread_id {
            Some(id) => format!("context:thread:{id}"),
            None => format!("context:room:{room_id}"),
        },
        body: header.to_string(),
    });
    let message_values = payload
        .get("message")
        .filter(|v| v.is_object())
        .into_iter()
        .chain(payload.get("root_message").filter(|v| v.is_object()))
        .chain(
            payload
                .get("messages")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|v| v.is_object()),
        );
    for message in message_values {
        let id = message["id"]
            .as_i64()
            .ok_or_else(|| campfire_db::Error::Other("Context message missing id".into()))?;
        if seen_messages.insert(id) {
            disclosures.push(Disclosure {
                room_id,
                thread_id: message
                    .get("thread_id")
                    .and_then(Value::as_i64)
                    .or(thread_id),
                source_kind: ItemSource::Message,
                source_id: format!("context:message:{id}"),
                body: message.to_string(),
            });
        }
    }
    Ok(disclosures)
}

// Strong parameters filter REST attributes; MCP passes its documented slice directly.
fn fields(args: &Value, rest: bool) -> &Value {
    if rest {
        args.get("message")
            .filter(|v| v.is_object())
            .unwrap_or(args)
    } else {
        args
    }
}
fn attribute<'a>(fields: &'a Value, key: &str, rest: bool) -> Option<&'a Value> {
    fields
        .get(key)
        .filter(|v| !rest || (!v.is_array() && !v.is_object()))
}
fn attributes(args: &Value, rest: bool, dm: bool) -> NewMessage {
    let fields = fields(args, rest);
    let replies = !dm || (rest && args.get("message").is_some_and(Value::is_object));
    let reply = attribute(fields, "reply_to_message_id", rest).filter(|v| !super::mcp::blank(v));
    NewMessage {
        room_id: args.get("room_id").map_or(0, ruby_i64),
        thread_id: present_id(args, "thread_id"),
        client_message_id: super::attribute_string(attribute(fields, "client_message_id", rest)),
        body: text(attribute(fields, "body", rest)),
        markdown_source: super::attribute_string(attribute(fields, "markdown_source", rest)),
        reply_to_message_id: if replies { reply.map(ruby_i64) } else { None },
        reply_notify_author: if replies {
            attribute(fields, "reply_notify_author", rest)
                .and_then(|v| text(Some(v)))
                .as_deref()
                .and_then(campfire_db::account::cast_boolean)
        } else {
            None
        },
        ..Default::default()
    }
}
fn drive(args: &Value, rest: bool) -> agent_posting::DriveInput {
    let fields = fields(args, rest);
    match fields.get("drive_file_ids") {
        None => agent_posting::DriveInput::Absent,
        Some(Value::Array(ids)) => {
            // One id past the limit is enough for the model to refuse the message
            let mut result = Vec::new();
            for id in ids {
                let id = text(Some(id)).unwrap_or_default();
                let id = campfire_richtext::ruby::strip(&id).to_owned();
                if !campfire_richtext::ruby::is_blank(&id) && !result.contains(&id) {
                    result.push(id);
                }
                if result.len() > campfire_db::message::DRIVE_ATTACHMENTS_PER_MESSAGE {
                    break;
                }
            }
            agent_posting::DriveInput::Ids(result)
        }
        _ => agent_posting::DriveInput::Invalid,
    }
}
async fn canonical(
    c: &Ctx,
    args: &Value,
    rest: bool,
    dm: bool,
) -> Result<std::result::Result<NewMessage, ServiceResult>> {
    let mut a = attributes(args, rest, dm);
    if a.markdown_source.is_none()
        && let Some(body) = a.body.take()
    {
        match messages::canonicalize_body(c.app(), body, Some(c.request.host())).await {
            Ok(body) => a.body = Some(body),
            Err(error) => return invalid_body(error).map(Err),
        }
    }
    Ok(Ok(a))
}
fn invalid_body(error: campfire_kit::Error) -> Result<ServiceResult> {
    match error {
        campfire_kit::Error::Internal(error) => match error.downcast() {
            Ok(campfire_db::Error::RecordInvalid(errors)) => Ok(invalid(errors)),
            Ok(error) => Err(db_error(error)),
            Err(error) => Err(campfire_kit::Error::Internal(error)),
        },
        error => Err(error),
    }
}

pub async fn post(c: &Ctx, agent_id: i64, args: Value, rest: bool) -> Result<ServiceResult> {
    start(c, agent_id, args, false, rest).await
}
async fn start(
    c: &Ctx,
    agent_id: i64,
    args: Value,
    streaming: bool,
    rest: bool,
) -> Result<ServiceResult> {
    if rest && args.get("message").is_some_and(|v| !v.is_object()) {
        // Rails params.require(:message).permit raises for non-Parameters values.
        return Err(campfire_kit::Error::internal(anyhow::anyhow!(
            "message does not support permit"
        )));
    }
    let mut a = if streaming {
        let mut a = attributes(&args, rest, false);
        a.body = None;
        a
    } else {
        match canonical(c, &args, rest, false).await? {
            Ok(a) => a,
            Err(result) => return Ok(result),
        }
    };
    if !rest && !streaming {
        a.sticker_id = args.get("sticker_id").and_then(Value::as_i64);
    }
    let drive = drive(&args, rest);
    let assignment = if rest && !streaming {
        let params = c
            .params
            .get("message")
            .and_then(campfire_kit::Param::as_hash)
            .unwrap_or(&c.params);
        messages::attachment_assignment(
            &params.permit(&campfire_kit::permit_keys(&["attachment"])),
        )?
    } else {
        None
    };
    // Rails checks replay/budget/Drive before assigning an attachment. Repeat the same
    // permission and service checks in the writer after staging, so a revoked grant wins.
    if assignment.is_some() {
        // Root message construction assigns the attachment before Drive validation;
        // thread posting validates Drive ids before constructing its message.
        let early_drive = if a.thread_id.is_none() {
            agent_posting::DriveInput::Absent
        } else {
            drive.clone()
        };
        let (attributes, drive) = (a.clone(), early_drive);
        let early = c
            .app()
            .db
            .write(move |tx| {
                if let Some(result) = post_permission(tx, agent_id, attributes.room_id)? {
                    return Ok(Some(result));
                }
                match agent_posting::preflight_service(tx, agent_id, &attributes, &drive) {
                    Err(campfire_db::Error::RecordNotFound(_)) => Ok(Some(reply_not_found())),
                    result => result,
                }
            })
            .await
            .map_err(db_error)?;
        if let Some(result) = early {
            return present_post(c, agent_id, result, 201, false).await;
        }
    }
    let attachment = match assignment {
        Some(assignment) => Some(messages::stage_attachment(c, assignment).await?),
        None => None,
    };
    if matches!(
        attachment,
        Some(crate::controllers::presenters::attachments::Assignment::Invalid)
    ) {
        return Err(campfire_kit::Error::internal(anyhow::anyhow!(
            "Could not find or build blob: expected attachable"
        )));
    }
    let in_thread = a.thread_id.is_some();
    let deferred_delivery = !streaming && !in_thread && attachment.is_some();
    let (mut outcome, blob) = c
        .app()
        .db
        .write(move |tx| {
            if let Some(result) = post_permission(tx, agent_id, a.room_id)? {
                return Ok((result, None));
            }
            let mut blob = None;
            let result = if streaming {
                agent_streaming::start(tx, agent_id, a)
            } else {
                let prepare = |tx: &mut campfire_db::Tx<'_>, a: &mut campfire_db::NewMessage| {
                    if let Some(attachment) = attachment {
                        blob = messages::attachment_blob(
                            tx,
                            attachment,
                            messages::AttachmentPolicy::SignedBlob {
                                actor_id: Some(
                                    campfire_db::Agent::find(tx.conn(), agent_id)?
                                        .ok_or(campfire_db::Error::RecordNotFound("Agent"))?
                                        .user_id,
                                ),
                            },
                            "attachment",
                        )?;
                        a.attachment_blob_id = blob.as_ref().map(|blob| blob.id);
                        if !in_thread && let Some(blob) = &blob {
                            crate::controllers::presenters::attachments::enqueue_analysis(tx, blob);
                        }
                    }
                    Ok(())
                };
                if deferred_delivery {
                    agent_posting::save_service_with_preparation(tx, agent_id, a, drive, prepare)
                } else {
                    agent_posting::post_service_with_preparation(tx, agent_id, a, drive, prepare)
                }
            };
            let mut result = match result {
                Err(campfire_db::Error::RecordNotFound(_)) => reply_not_found(),
                Err(campfire_db::Error::Swarm(error @ SwarmError::BureaucracyHold)) => {
                    agent_posting::PostResult::Denied(ServiceResult::fail(
                        error.code(),
                        error.status(),
                    ))
                }
                result => result?,
            };
            if matches!(result, agent_posting::PostResult::Denied(_)) {
                blob = None;
            }
            if in_thread && let Some(blob) = blob.take() {
                crate::controllers::presenters::attachments::enqueue_analysis(tx, &blob);
                if let agent_posting::PostResult::Posted(message) = &result {
                    campfire_db::models::message_attachment_processing::schedule(
                        tx, message.id, blob.id,
                    );
                }
                if let agent_posting::PostResult::Posted(message) = &mut result {
                    **message = campfire_db::Message::find(tx.conn(), message.id)?;
                }
            }
            Ok((result, blob))
        })
        .await
        .map_err(db_error)?;
    if let Some(blob) = blob {
        messages::process_attachment(c.app(), blob).await?;
        if let agent_posting::PostResult::Posted(message) = &mut outcome {
            let id = message.id;
            **message = c
                .app()
                .db
                .read(move |conn| campfire_db::Message::find(conn, id))
                .await
                .map_err(db_error)?;
        }
    }
    if deferred_delivery && let agent_posting::PostResult::Posted(message) = &outcome {
        let message = message.clone();
        c.app()
            .db
            .write(move |tx| {
                agent_posting::broadcast_create(tx, &message)?;
                campfire_db::models::bot_webhook_fanout::deliver(tx, &message)
            })
            .await
            .map_err(db_error)?;
    }
    present_post(c, agent_id, outcome, 201, streaming).await
}
fn reply_not_found() -> agent_posting::PostResult {
    agent_posting::PostResult::Denied(ServiceResult::fail("Reply target not found", 404))
}
fn post_permission(
    tx: &campfire_db::Tx<'_>,
    agent_id: i64,
    room_id: i64,
) -> campfire_db::Result<Option<agent_posting::PostResult>> {
    let agent =
        Agent::find(tx.conn(), agent_id)?.ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
    let managed_denial = match boards::authorize_if_enabled(tx.conn(), room_id, agent_id) {
        Ok(_) => None,
        Err(campfire_db::Error::Swarm(error)) => {
            Some(ServiceResult::fail(error.code(), error.status()))
        }
        Err(error) => return Err(error),
    };
    let denial = if agent_access::find_room(tx.conn(), &agent, room_id)?.is_none() {
        Some(ServiceResult::fail("Room not found", 404))
    } else if managed_denial.is_some() {
        managed_denial
    } else if !agent_access::capability_for_agent(
        tx.conn(),
        agent_id,
        "post_messages",
        Some(room_id),
    )? {
        Some(ServiceResult::fail(
            "Forbidden: agent lacks post_messages capability",
            403,
        ))
    } else {
        None
    };
    Ok(denial.map(agent_posting::PostResult::Denied))
}
async fn present_post(
    c: &Ctx,
    agent_id: i64,
    outcome: agent_posting::PostResult,
    status: u16,
    streaming: bool,
) -> Result<ServiceResult> {
    match outcome {
        agent_posting::PostResult::Denied(result) => Ok(result),
        agent_posting::PostResult::Posted(message) => {
            let outcome = messages::present(c, move |p| {
                let _snapshot = campfire_db::Snapshot::begin(p.conn)?;
                let managed = match boards::authorize_if_enabled(p.conn, message.room_id, agent_id)
                {
                    Ok(managed) => managed,
                    Err(campfire_db::Error::Swarm(error)) => {
                        return Ok(Err(ServiceResult::fail(error.code(), error.status())));
                    }
                    Err(error) => return Err(error),
                };
                let mut payload = p.agent_message_payload(&message)?;
                payload["thread_id"] = json!(message.thread_id);
                // A thread's default name quotes its first message, which takes read access. The
                // owner may have left the DM since the post, so this asks only what kind of room it is.
                if Room::find_by_id(p.conn, message.room_id)?.is_none_or(|room| room.direct())
                    && !agent_access::capability_for_agent(
                        p.conn,
                        agent_id,
                        "read_messages",
                        Some(message.room_id),
                    )?
                    && let Some(payload) = payload.as_object_mut()
                {
                    payload.remove("thread_context");
                    payload.remove("thread_summary");
                }
                if streaming {
                    payload["streaming"] = json!(message.streaming);
                }
                let disclosures = managed
                    .then(|| {
                        Disclosure::json(
                            message.room_id,
                            message.thread_id,
                            ItemSource::Message,
                            format!("post:message:{}", message.id),
                            &payload,
                        )
                    })
                    .into_iter()
                    .collect();
                Ok(Ok((Exposed::new(payload, disclosures), status)))
            })
            .await?;
            super::commit_operation(c, agent_id, Ok(outcome)).await
        }
    }
}

pub async fn dm(c: &Ctx, agent_id: i64, args: Value, rest: bool) -> Result<ServiceResult> {
    let a = match canonical(c, &args, rest, true).await? {
        Ok(a) => a,
        Err(result) => return Ok(result),
    };
    let drive = drive(&args, rest);
    let target = args.get("user_id").map_or(0, ruby_i64);
    let audit = audit_log::Context {
        actor: concerns::current_user(c).map(Into::into),
        ip_address: Some(c.request.remote_ip()?.to_string()),
        user_agent: c.request.user_agent().map(str::to_owned),
    };
    let outcome = c
        .app()
        .db
        .write(move |tx| {
            agent_direct_messages::open_and_post(tx, agent_id, target, a, drive, &audit)
        })
        .await
        .map_err(db_error)?;
    match outcome {
        agent_direct_messages::DirectMessageResult::Denied(result) => Ok(result),
        agent_direct_messages::DirectMessageResult::Posted {room,message} => messages::present(c,move |p| {
        let _snapshot = campfire_db::Snapshot::begin(p.conn)?;
            Ok(ServiceResult::ok(json!({"room":{"id":room.id,"name":room.name,"direct":true},"message":p.agent_message_payload(&message)?,"thread_id":message.thread_id}),201))
        }).await,
    }
}

pub async fn stream(
    c: &Ctx,
    agent_id: i64,
    operation: &str,
    args: Value,
    rest: bool,
) -> Result<ServiceResult> {
    if operation == "start_stream" {
        return start(c, agent_id, args, true, rest).await;
    }
    let id = present_id(&args, "message_id").unwrap_or(0);
    let append = text(args.get("append"));
    let markdown = text(args.get("markdown_source"));
    let finalize = operation == "finalize_stream";
    let outcome = c
        .app()
        .db
        .write(move |tx| {
            if finalize {
                agent_streaming::finalize(tx, agent_id, id)
            } else {
                agent_streaming::update(tx, agent_id, id, append.as_deref(), markdown.as_deref())
            }
        })
        .await
        .map_err(db_error)?;
    present_post(c, agent_id, outcome, 200, true).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_file_ids_past_the_limit_are_not_read() {
        let limit = campfire_db::message::DRIVE_ATTACHMENTS_PER_MESSAGE;
        let read = |count: usize| {
            let ids: Vec<String> = (0..count).map(|n| format!("file-{n}")).collect();
            match drive(&json!({"drive_file_ids": ids}), false) {
                agent_posting::DriveInput::Ids(ids) => ids.len(),
                _ => panic!("expected ids"),
            }
        };
        assert_eq!(read(limit), limit);
        assert_eq!(read(1_000), limit + 1);
    }
}
