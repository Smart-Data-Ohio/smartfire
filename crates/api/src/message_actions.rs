//! The S2 message actions: edit, delete, reactions and boosts, pins, saved items and forwards
//! (`campfire_api_types`' `message`, `reaction` and `actions` modules document each one). Each
//! runs the classic action's write and broadcasts, so the classic pages see the same frames.

use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::forwarder::{self, Destination};
use campfire_db::{Boost, ChannelThread, Message, MessagePin, Room, SavedItem};
use campfire_kit::{Ctx, Error, Result, StatusCode};
use campfire_messages::controllers::messages::rendered;
use campfire_messages::controllers::messages::{self as classic, boosts};
use campfire_runtime::concerns;
use campfire_runtime::context::db_error;
use campfire_runtime::messaging::{self, ForwarderCopier};

use crate::dto;
use crate::endpoints::{
    before_actions, body, grouped_signed_ids, now, require_grouped_uploads, set_room,
};
use crate::error::{fail, validation};

endpoint!(
    /// `GET /api/v1/messages/:message_id`
    show => show_message
);
endpoint!(
    /// `PATCH /api/v1/messages/:message_id`
    update => update_message
);
endpoint!(
    /// `DELETE /api/v1/messages/:message_id`
    destroy => destroy_message
);
endpoint!(
    /// `GET /api/v1/messages/:message_id/source`
    source => show_source
);
endpoint!(
    /// `POST /api/v1/messages/:message_id/boosts`
    create_boost => post_boost
);
endpoint!(
    /// `DELETE /api/v1/messages/:message_id/boosts/:boost_id`
    destroy_boost => delete_boost
);
endpoint!(
    /// `POST /api/v1/messages/:message_id/pin`
    pin => create_pin
);
endpoint!(
    /// `DELETE /api/v1/messages/:message_id/pin`
    unpin => delete_pin
);
endpoint!(
    /// `GET /api/v1/rooms/:room_id/pins`
    pins => index_pins
);
endpoint!(
    /// `POST /api/v1/saved`
    save => create_saved
);
endpoint!(
    /// `DELETE /api/v1/saved/:saved_id`
    unsave => delete_saved
);
endpoint!(
    /// `GET /api/v1/saved`
    saved => index_saved
);
endpoint!(
    /// `PATCH /api/v1/saved/:saved_id`
    update_saved => patch_saved
);
endpoint!(
    /// `GET /api/v1/forward_destinations`
    forward_destinations => index_forward_destinations
);
endpoint!(
    /// `POST /api/v1/messages/:message_id/forwards`
    forward => create_forwards
);

/// The `:name` path parameter as an id; anything else is a 404.
fn id_param(c: &Ctx, name: &str) -> Result<i64> {
    c.param_str(name)
        .and_then(concerns::cast_integer)
        .ok_or(Error::NotFound)
}

/// `Current.user.reachable_messages.find(params[:message_id])`, with its room: a message in an
/// alive room the viewer belongs to.
async fn reachable(c: &mut Ctx) -> Result<(Message, Room)> {
    let user_id = concerns::require_current_user(c)?.id;
    let id = id_param(c, "message_id")?;
    c.app()
        .db
        .read(move |conn| {
            let message = Message::find_reachable(conn, user_id, id)?;
            let room = Room::find(conn, message.room_id)?;
            Ok((message, room))
        })
        .await
        .map_err(db_error)
}

/// A reply in a locked thread can't be edited (`ChannelThread::LockedError`).
async fn ensure_unlocked(c: &mut Ctx, message: &Message) -> Result<()> {
    let Some(thread_id) = message.thread_id else {
        return Ok(());
    };
    let locked = c
        .app()
        .db
        .read(move |conn| Ok(ChannelThread::find(conn, thread_id)?.locked_at.is_some()))
        .await
        .map_err(db_error)?;
    if locked {
        return Err(locked_error(c));
    }
    Ok(())
}

fn locked_error(c: &mut Ctx) -> Error {
    fail(
        c,
        api::ApiError::Forbidden {
            message: campfire_db::channel_thread::LOCKED_MESSAGE.into(),
        },
    )
}

async fn render_message(c: &Ctx, message: Message) -> Result<api::MessageDTO> {
    let app = c.app().clone();
    let viewer = concerns::require_current_user(c)?.id;
    c.app()
        .db
        .read(move |conn| dto::message_for_viewer(conn, &app, &message, viewer))
        .await
        .map_err(db_error)
}

async fn update_message(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (message, room) = reachable(c).await?;
    classic::ensure_can_edit(c, &message)?;
    ensure_unlocked(c, &message).await?;
    let input: api::UpdateMessage = body(c).await?;
    if input.markdown_source.chars().count() > campfire_db::message::SOURCE_LIMIT {
        return Err(fail(
            c,
            validation(
                "markdownSource",
                "is too long (maximum is 50000 characters)",
            ),
        ));
    }
    let remove = crate::drive::require_removed_drive_file_ids(
        c,
        input.remove_drive_file_ids.as_deref().unwrap_or(&[]),
    )?;
    let add =
        crate::drive::checked_drive_file_ids(input.add_drive_file_ids.as_deref().unwrap_or(&[]))
            .map_err(|message| fail(c, validation("addDriveFileIds", message)))?;
    let signed_ids =
        grouped_signed_ids(c, None, input.add_attachment_signed_ids.unwrap_or_default())?;
    require_grouped_uploads(c, &signed_ids).await?;
    let thread_id = message.thread_id;
    let drive_given = !remove.is_empty() || !add.is_empty();
    let updated = match classic::update_markdown_source(
        c,
        &message,
        campfire_db::MessageChanges {
            markdown_source: Some(input.markdown_source),
            attachment_spoilers: input.attachment_spoilers,
            remove_attachment_ids: input.remove_attachment_ids.unwrap_or_default(),
            remove_drive_file_ids: remove,
            add_drive_file_ids: add,
            ..Default::default()
        },
        signed_ids,
    )
    .await
    {
        Ok(message) => message,
        Err(Error::Internal(error))
            if matches!(
                error.downcast_ref::<campfire_db::Error>(),
                Some(campfire_db::Error::Other(text)) if text == campfire_db::channel_thread::LOCKED_MESSAGE
            ) =>
        {
            return Err(locked_error(c));
        }
        Err(error) => return Err(error),
    };
    // `messages#update` / `channel_thread_messages#update`'s edit frames.
    if thread_id.is_some() {
        rendered::broadcast_thread_edit(c, &room, &updated, drive_given).await?;
    } else {
        rendered::broadcast_edit(c, &room, &updated, drive_given).await?;
    }
    let dto = render_message(c, updated).await?;
    c.json(StatusCode::OK, &dto)
}

async fn show_message(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (message, _) = reachable(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let (app, now) = (c.app().clone(), now(c));
    let (read, fetches) = c
        .app()
        .db
        .read(move |conn| {
            let messages = std::slice::from_ref(&message);
            let (mut dtos, fetches) =
                dto::messages_and_fetches_for_viewer(conn, &app, messages, viewer.id)?;
            let dto = dtos.remove(0);
            let repliers = dto
                .thread
                .iter()
                .flat_map(|thread| thread.replier_ids.iter());
            let people: Vec<i64> = std::iter::once(dto.creator_id)
                .chain(repliers.copied())
                .collect();
            let conversation =
                dto::conversation_names(conn, &viewer, [(message.room_id, message.thread_id)])?
                    .pop()
                    .ok_or(campfire_db::Error::RecordNotFound("Message"))?;
            let read = api::MessageRead {
                users: dto::users(conn, &app.secrets, people, now)?,
                saved: dto::saved(conn, viewer.id, messages)?.pop(),
                conversation,
                message: dto,
            };
            Ok((read, fetches))
        })
        .await
        .map_err(db_error)?;
    fetches.request(c.app()).await;
    c.json(StatusCode::OK, &read)
}

async fn show_source(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (message, _) = reachable(c).await?;
    classic::ensure_can_edit(c, &message)?;
    ensure_unlocked(c, &message).await?;
    let message_id = message.id;
    let markdown_source = classic::present(c, move |presenter| {
        presenter.editable_markdown_source(&message)
    })
    .await?;
    c.json(
        StatusCode::OK,
        &api::MessageSource {
            message_id,
            markdown_source,
        },
    )
}

async fn destroy_message(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (message, room) = reachable(c).await?;
    classic::ensure_can_delete(c, &message)?;
    classic::destroy_message(c, &room, &message).await?;
    // `channel_thread_messages#destroy` refreshes the thread's unread rows.
    if let Some(thread_id) = message.thread_id {
        rendered::broadcast_thread_refresh(c.app(), room.id, thread_id).await?;
    }
    Ok(c.head(StatusCode::NO_CONTENT))
}

async fn reactions_reply(c: &mut Ctx, message_id: i64) -> Result {
    let app = c.app().clone();
    let reactions = c
        .app()
        .db
        .read(move |conn| dto::message_reactions(conn, &app, &Message::find(conn, message_id)?))
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &reactions)
}

async fn post_boost(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (message, _) = reachable(c).await?;
    let input: api::CreateBoost = body(c).await?;
    // The classic form redirects past an invalid boost; the API says why.
    let trimmed = input.content.trim();
    if trimmed.is_empty() {
        return Err(fail(c, validation("content", "can't be blank")));
    }
    // A `:shortcode:` from the icon picker resolves to its icon, so only free text is held to
    // the classic form's 16 characters.
    Boost::check_content(trimmed).map_err(db_error)?;
    // `messages/boosts#create`: a reaction toggles, anything else is a new boost.
    let (message_id, booster_id, app) = (
        message.id,
        concerns::require_current_user(c)?.id,
        c.app().clone(),
    );
    let content = trimmed.to_owned();
    c.app()
        .db
        .write(move |tx| {
            let presenter = campfire_runtime::presenters::Presenter::new(tx.conn(), &app, None);
            let content =
                campfire_presentation::messages::reactions::resolve_content(&content, &presenter);
            let reaction =
                campfire_presentation::messages::reactions::resolve(&content, &presenter).is_some();
            Boost::toggle_reaction(tx, message_id, booster_id, &content, reaction)
        })
        .await
        .map_err(db_error)?;
    boosts::broadcast_reactions(c, &message).await?;
    reactions_reply(c, message_id).await
}

async fn delete_boost(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (message, _) = reachable(c).await?;
    let boost_id = id_param(c, "boost_id")?;
    let (message_id, user_id) = (message.id, concerns::require_current_user(c)?.id);
    // `@message.boosts.find_by!(id: params[:id], booster: Current.user)`
    let boost = c
        .app()
        .db
        .read(move |conn| Boost::find_by_message_and_booster(conn, message_id, boost_id, user_id))
        .await
        .map_err(db_error)?;
    c.app()
        .db
        .write(move |tx| boost.destroy(tx))
        .await
        .map_err(db_error)?;
    boosts::broadcast_reactions(c, &message).await?;
    reactions_reply(c, message_id).await
}

async fn pin_reply(c: &mut Ctx, message: Message, status: StatusCode) -> Result {
    let viewer = concerns::require_current_user(c)?.id;
    let state = c
        .app()
        .db
        .read(move |conn| dto::pin_state(conn, &message, viewer))
        .await
        .map_err(db_error)?;
    c.json(status, &state)
}

async fn create_pin(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (message, _) = reachable(c).await?;
    let pinner = concerns::require_current_user(c)?.id;
    let pinning = message.clone();
    let pinned = c
        .app()
        .db
        .write(move |tx| MessagePin::pin(tx, &pinning, pinner))
        .await
        .map_err(db_error)?;
    if let Err(cap) = pinned {
        return Err(fail(
            c,
            api::ApiError::Validation {
                message: cap.0,
                fields: Default::default(),
            },
        ));
    }
    pin_reply(c, message, StatusCode::CREATED).await
}

async fn delete_pin(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (message, _) = reachable(c).await?;
    let message_id = message.id;
    c.app()
        .db
        .write(move |tx| {
            if let Some(pin) = MessagePin::find_by_message(tx.conn(), message_id)? {
                pin.unpin(tx)?;
            }
            Ok(())
        })
        .await
        .map_err(db_error)?;
    pin_reply(c, message, StatusCode::OK).await
}

async fn index_pins(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (membership, room) = set_room(c).await?;
    let (app, now) = (c.app().clone(), now(c));
    let list = c
        .app()
        .db
        .read(move |conn| dto::pin_list(conn, &app, room.id, membership.user_id, now))
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

async fn create_saved(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let input: api::SaveMessage = body(c).await?;
    let user_id = concerns::require_current_user(c)?.id;
    let remind_at = match input.remind_at.as_deref() {
        None => None,
        Some(raw) => match raw.parse::<jiff::Timestamp>() {
            Ok(time) => Some(campfire_db::Timestamp::from_jiff(time)),
            Err(_) => return Err(fail(c, validation("remindAt", "is invalid"))),
        },
    };
    let message_id = input.message_id;
    let item = c
        .app()
        .db
        .write(move |tx| {
            // Any message in an alive room the viewer belongs to (`reachable_messages`).
            Message::find_reachable(tx.conn(), user_id, message_id)?;
            SavedItem::save_for(tx, user_id, message_id, remind_at)
        })
        .await
        .map_err(db_error)?;
    let item = dto::saved_item(&item);
    campfire_app::cable::sync::saved_changed(
        &c.app().cable,
        user_id,
        message_id,
        Some(item.clone()),
    );
    c.json(StatusCode::CREATED, &item)
}

async fn delete_saved(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let user_id = concerns::require_current_user(c)?.id;
    let id = id_param(c, "saved_id")?;
    let message_id = c
        .app()
        .db
        .write(move |tx| {
            let item = SavedItem::accessible_to(tx.conn(), user_id)?
                .into_iter()
                .find(|item| item.id == id)
                .ok_or(campfire_db::Error::RecordNotFound("SavedItem"))?;
            item.destroy(tx)?;
            Ok(item.message_id)
        })
        .await
        .map_err(db_error)?;
    campfire_app::cable::sync::saved_changed(&c.app().cable, user_id, message_id, None);
    Ok(c.head(StatusCode::NO_CONTENT))
}

/// `saved_items#index`' S3 page size.
const SAVED_PAGE: usize = 50;

async fn index_saved(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    c.no_store();
    c.set_header("pragma", "no-cache");
    let viewer = concerns::require_current_user(c)?.clone();
    // `saved_items#filter`: an unknown status reads as all.
    let status = c
        .param_str("status")
        .filter(|status| campfire_db::models::saved_item::STATUSES.contains(status))
        .map(str::to_owned);
    let after = match c.param_str("before").filter(|raw| !raw.is_empty()) {
        None => None,
        Some(raw) => match crate::cursor::decode(raw) {
            Some(key) => Some(key),
            None => return Err(fail(c, validation("before", "is invalid"))),
        },
    };
    let (app, now) = (c.app().clone(), now(c));
    let list = c
        .app()
        .db
        .read(move |conn| {
            let mut rows = SavedItem::accessible_page(
                conn,
                viewer.id,
                status.as_deref(),
                after,
                SAVED_PAGE + 1,
            )?;
            let more = rows.len() > SAVED_PAGE;
            rows.truncate(SAVED_PAGE);
            let next_cursor = rows
                .last()
                .filter(|_| more)
                .map(|row| crate::cursor::encode(row.created_at, row.id));
            let message_rows = Message::for_ids(
                conn,
                &rows.iter().map(|row| row.message_id).collect::<Vec<_>>(),
            )?;
            let conversations = dto::conversation_names(
                conn,
                &viewer,
                message_rows
                    .iter()
                    .map(|message| (message.room_id, message.thread_id)),
            )?;
            let users = dto::users(
                conn,
                &app.secrets,
                message_rows.iter().map(|message| message.creator_id),
                now,
            )?;
            Ok(api::SavedItemList {
                items: rows.iter().map(dto::saved_item).collect(),
                messages: dto::messages_for_viewer(conn, &app, &message_rows, viewer.id)?,
                users,
                conversations,
                next_cursor,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

/// `saved_items#update`: only the status.
async fn patch_saved(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let user_id = concerns::require_current_user(c)?.id;
    let id = id_param(c, "saved_id")?;
    let input: api::UpdateSavedItem = body(c).await?;
    let status = match input.status {
        api::SavedStatus::Done => "done",
        api::SavedStatus::InProgress => "in_progress",
    };
    let item = c
        .app()
        .db
        .write(move |tx| {
            let mut item = SavedItem::accessible_to(tx.conn(), user_id)?
                .into_iter()
                .find(|item| item.id == id)
                .ok_or(campfire_db::Error::RecordNotFound("SavedItem"))?;
            let changed = item.status != status;
            if changed {
                item.update(
                    tx,
                    campfire_db::SavedItemChanges {
                        status: Some(status.to_owned()),
                        ..Default::default()
                    },
                )?;
            }
            Ok((item, changed))
        })
        .await
        .map_err(db_error)?;
    let (item, changed) = item;
    let message_id = item.message_id;
    let item = dto::saved_item(&item);
    // Other tabs already hold this state when nothing changed.
    if changed {
        campfire_app::cable::sync::saved_changed(
            &c.app().cable,
            user_id,
            message_id,
            Some(item.clone()),
        );
    }
    c.json(StatusCode::OK, &item)
}

async fn index_forward_destinations(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let search = dto::ForwardSearch {
        query: c.param_str("query").unwrap_or_default().to_owned(),
        room_id: c.param_str("roomId").and_then(concerns::cast_integer),
        before: crate::cursor::before(c)?,
    };
    let now = now(c);
    let list = c
        .app()
        .db
        .read(move |conn| dto::forward_destinations(conn, &viewer, &search, now))
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

async fn create_forwards(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (original, _) = reachable(c).await?;
    let input: api::CreateForwards = body(c).await?;
    let destinations: Vec<Destination> = input
        .destinations
        .iter()
        .map(|target| Destination {
            room_id: Some(target.room_id),
            thread_id: target.thread_id,
        })
        .collect();
    let note = input
        .note
        .filter(|note| !campfire_presentation::helpers::is_blank(note));
    let creator = concerns::require_current_user(c)?.id;
    let refused = |message: String| api::ApiError::Validation {
        message,
        fields: Default::default(),
    };
    let (source, targets) = (original.clone(), destinations.clone());
    let checked = c
        .app()
        .db
        .read(move |conn| forwarder::check(conn, &source, &targets, creator))
        .await
        .map_err(db_error)?;
    if let Err(refusal) = checked {
        return Err(fail(c, refused(refusal.to_string())));
    }
    // Files are copied before the write, which every other write waits for.
    let copier = ForwarderCopier::stage(c.app(), &original, destinations.len()).await?;
    let results = c
        .app()
        .db
        .write(move |tx| {
            // The source and destinations are checked again alongside the destination writes.
            Message::find_reachable(tx.conn(), creator, original.id)?;
            forwarder::forward(
                tx,
                &original,
                &destinations,
                note.as_deref(),
                creator,
                &copier,
            )
        })
        .await;
    let results = match results {
        Ok(Ok(results)) => results,
        Ok(Err(refusal)) => return Err(fail(c, refused(refusal.to_string()))),
        Err(campfire_db::Error::Other(message))
            if [
                "You cannot forward to that room",
                "That thread is locked",
                messaging::FILES_CHANGED,
            ]
            .contains(&message.as_str()) =>
        {
            return Err(fail(c, refused(message)));
        }
        Err(error) => return Err(db_error(error)),
    };
    let mut forwards = Vec::with_capacity(results.len());
    for result in results {
        let id = result.message.id;
        let record = c
            .app()
            .db
            .read(move |conn| Message::find(conn, id))
            .await
            .map_err(db_error)?;
        classic::broadcast_create(c, &result.room, &record).await?;
        forwards.push(record);
    }
    let app = c.app().clone();
    let (forwards, fetches) = c
        .app()
        .db
        .read(move |conn| dto::messages_and_fetches(conn, &app, &forwards))
        .await
        .map_err(db_error)?;
    fetches.request(c.app()).await;
    c.json(StatusCode::CREATED, &api::ForwardResult { forwards })
}
