//! The S2 composer endpoints (`campfire_api_types`' `composer` and `attachment` modules document
//! each one): direct uploads, autocomplete, slash commands, preview and scheduled messages.
//! Each reuses the classic action's lookup or write, so the classic pages see the same frames.

use std::collections::HashSet;

use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::direct_room_agent;
use campfire_db::models::message_group_mentions::{self, Audience, CONFIRMATION_THRESHOLD};
use campfire_db::{
    ChannelThread, Message, NewScheduledMessage, Room, ScheduledMessage, UserStatusSettings,
    autocomplete_users, command_suggestions, slash_commands,
};
use campfire_kit::{Ctx, Error, Result, StatusCode};
use campfire_messages::controllers::message_features as features;
use campfire_messages::controllers::messages as classic;
use campfire_runtime::concerns;
use campfire_runtime::context::{self as page, db_error};
use campfire_runtime::presenters::icons;
use campfire_runtime::presenters::{
    Presenter,
    attachments::{self, Assignment},
};

use crate::dto;
use crate::endpoints::{before_actions, body, now, set_room};
use crate::error::{fail, validation};

endpoint!(
    /// `POST /api/v1/uploads`
    upload => create_upload
);
endpoint!(
    /// `GET /api/v1/autocomplete/users`
    autocomplete_users => index_user_suggestions
);
endpoint!(
    /// `GET /api/v1/autocomplete/icons`
    autocomplete_icons => index_icon_suggestions
);
endpoint!(
    /// `GET /api/v1/icons`
    icons => index_icons
);
endpoint!(
    /// `GET /api/v1/rooms/:room_id/slash_commands`
    slash_commands => index_slash_commands
);
endpoint!(
    /// `POST /api/v1/rooms/:room_id/slash_commands`
    run_slash_command => create_slash_command
);
endpoint!(
    /// `POST /api/v1/rooms/:room_id/messages/preview`
    preview => create_preview
);
endpoint!(
    /// `GET /api/v1/scheduled_messages`
    scheduled_messages => index_scheduled
);
endpoint!(
    /// `POST /api/v1/rooms/:room_id/scheduled_messages`
    schedule => create_scheduled
);
endpoint!(
    /// `PATCH /api/v1/scheduled_messages/:id`
    update_scheduled => update_scheduled_message
);
endpoint!(
    /// `DELETE /api/v1/scheduled_messages/:id`
    cancel_scheduled => destroy_scheduled
);
endpoint!(
    /// `POST /api/v1/scheduled_messages/:id/send_now`
    send_scheduled_now => send_now
);

/// The most people `GET /autocomplete/users` suggests (`autocompletable/users`' page size).
const USER_SUGGESTIONS: i64 = 20;
/// `send_now`'s 422 message for a message dropped with no reason: the author lost access.
const ACCESS_LOST: &str = "channel access lost";
/// `scheduled_messages_controller`'s refusal while the scheduler holds the row.
const BUSY: &str = "That message is sending right now; try again in a moment.";

fn too_long(c: &mut Ctx) -> Error {
    fail(
        c,
        validation(
            "markdownSource",
            "is too long (maximum is 50000 characters)",
        ),
    )
}

/// An optional integer query parameter; present but not an integer is a 404, as the classic
/// actions' `find` makes it.
fn id_query(c: &Ctx, name: &str) -> Result<Option<i64>> {
    match c.param_str(name).filter(|raw| !raw.is_empty()) {
        None => Ok(None),
        Some(raw) => concerns::cast_integer(raw).map(Some).ok_or(Error::NotFound),
    }
}

// --- Uploads --------------------------------------------------------------------------------------

async fn create_upload(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let input: api::CreateUpload = body(c).await?;
    for (field, value) in [
        ("filename", &input.filename),
        ("checksum", &input.checksum),
        ("contentType", &input.content_type),
    ] {
        if value.trim().is_empty() {
            return Err(fail(c, validation(field, "can't be blank")));
        }
    }
    if input.byte_size < 0 {
        return Err(fail(
            c,
            validation("byteSize", "must be greater than or equal to 0"),
        ));
    }
    let content_type = Some(input.content_type);
    let upload = campfire_runtime::active_storage::create_direct_upload(
        c,
        input.filename,
        input.byte_size,
        input.checksum,
        content_type,
        campfire_storage::Json::object(),
    )
    .await?;
    c.json(
        StatusCode::CREATED,
        &api::DirectUpload {
            signed_id: upload.signed_id,
            upload_url: upload.path,
        },
    )
}

// --- Autocomplete ---------------------------------------------------------------------------------

async fn index_user_suggestions(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.id;
    let room_id = id_query(c, "roomId")?;
    let query = c
        .param_str("query")
        .map(str::to_string)
        .filter(|query| !query.is_empty());
    let (secrets, now) = (c.app().secrets.clone(), now(c));
    let suggestions = c
        .app()
        .db
        .read(move |conn| {
            let room = room_id
                .map(|id| Room::find_for_user(conn, viewer, id))
                .transpose()?;
            if room_id.is_some() && room.as_ref().is_some_and(Option::is_none) {
                return Ok(None);
            }
            let room = room.flatten().map(|room| room.id);
            let (mut users, _) =
                autocomplete_users::page(conn, room, query.as_deref(), 0, USER_SUGGESTIONS)?;
            let mut joining = HashSet::new();
            if let Some(room) = room {
                for (agent, joins) in
                    direct_room_agent::suggestions(conn, room, viewer, query.as_deref())?
                {
                    if joins {
                        joining.insert(agent.id);
                    }
                    users.push(agent);
                }
            }
            let ids = users.iter().map(|user| user.id).collect::<Vec<_>>();
            let settings = UserStatusSettings::for_ids(conn, &ids)?;
            let extras = dto::UserExtras::load(conn, users.iter())?;
            Ok(Some(
                users
                    .iter()
                    .filter_map(|user| {
                        let settings = settings.get(&user.id)?;
                        Some(api::UserSuggestion {
                            user: dto::user(settings, &secrets, now, &extras),
                            mention_token: Some(campfire_richtext::markdown::user_mention_token(
                                user.id,
                            )),
                            joins_on_mention: joining.contains(&user.id),
                        })
                    })
                    .collect::<Vec<_>>(),
            ))
        })
        .await
        .map_err(db_error)?
        .ok_or(Error::NotFound)?;
    c.json(StatusCode::OK, &api::UserSuggestionList { suggestions })
}

fn icon(
    conn: &campfire_db::Connection,
    suggestion: icons::Suggestion,
) -> campfire_db::Result<api::Icon> {
    let animated = suggestion.kind == "custom"
        && campfire_db::models::workspace_icon::WorkspaceIcon::animated_by_name(
            conn,
            &suggestion.name,
        )?;
    let still_url = suggestion.image.as_ref().map(|url| {
        if animated {
            format!("{url}?still=1")
        } else {
            url.clone()
        }
    });
    Ok(api::Icon {
        name: suggestion.name,
        title: suggestion.title,
        kind: match suggestion.kind {
            "brand" => api::IconKind::Brand,
            "custom" => api::IconKind::Custom,
            _ => api::IconKind::Emoji,
        },
        character: suggestion.character,
        image_url: suggestion.image,
        animated,
        still_url,
    })
}

async fn index_icon_suggestions(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let query = c.param_str("query").unwrap_or_default().to_string();
    let found = c
        .app()
        .db
        .read(move |conn| {
            icons::suggestions(conn, &query, false)?
                .into_iter()
                .map(|suggestion| icon(conn, suggestion))
                .collect::<campfire_db::Result<Vec<_>>>()
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &api::IconList { icons: found })
}

async fn index_icons(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let found = c
        .app()
        .db
        .read(|conn| {
            icons::catalog(conn)?
                .into_iter()
                .map(|suggestion| icon(conn, suggestion))
                .collect::<campfire_db::Result<Vec<_>>>()
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &api::IconList { icons: found })
}

// --- Slash commands -------------------------------------------------------------------------------

/// A thread of the room the person can read, or a 404.
fn readable_thread(
    conn: &campfire_db::Connection,
    room_id: i64,
    viewer_id: i64,
    id: i64,
) -> campfire_db::Result<ChannelThread> {
    match ChannelThread::find_by_id(conn, id)? {
        Some(thread) if thread.room_id == room_id && thread.readable_by(conn, viewer_id)? => {
            Ok(thread)
        }
        _ => Err(campfire_db::Error::RecordNotFound("ChannelThread")),
    }
}

/// `rooms/slash_commands#thread_id`: a thread of `room`, or a 404.
async fn room_thread(c: &Ctx, room: &Room, thread_id: Option<i64>) -> Result<Option<i64>> {
    let Some(id) = thread_id else {
        return Ok(None);
    };
    let room_id = room.id;
    let viewer_id = concerns::require_current_user(c)?.id;
    c.app()
        .db
        .read(move |conn| Ok(Some(readable_thread(conn, room_id, viewer_id, id)?.id)))
        .await
        .map_err(db_error)
}

async fn index_slash_commands(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    let thread_id = id_query(c, "threadId")?;
    let in_thread = room_thread(c, &room, thread_id).await?.is_some();
    let room_id = room.id;
    let found = c
        .app()
        .db
        .read(move |conn| command_suggestions::for_room(conn, room_id, in_thread))
        .await
        .map_err(db_error)?;
    let commands = found
        .into_iter()
        .map(|command| api::SlashCommand {
            name: command.name,
            description: command.description,
            arg_hint: command.arg_hint,
            takes_arguments: command.takes_arguments,
            agent_name: command.agent,
            option_schema: command.option_schema,
        })
        .collect();
    c.json(StatusCode::OK, &api::SlashCommandList { commands })
}

/// Runs a command, and stores the files of the message it posts, in one write.
pub fn dispatch(
    tx: &mut campfire_db::Tx<'_>,
    context: &slash_commands::Context,
    text: &str,
    options: Option<&api::CommandValues>,
    storage: std::sync::Arc<campfire_storage::Storage>,
) -> campfire_db::Result<slash_commands::CommandResult> {
    if let Some(id) = context.thread_id {
        // The person may have lost the thread since the request looked it up.
        readable_thread(tx.conn(), context.room_id, context.user_id, id)?;
    }
    let result = slash_commands::dispatch_with_options(tx, context, text, options)?;
    if let Some(id) = result.message_id {
        let message = Message::find(tx.conn(), id)?;
        campfire_runtime::messaging::process_message_attachment(tx, storage, &message)?;
    }
    Ok(result)
}

/// `rooms/slash_commands#create`, with the posted message's webhooks released after the write.
async fn create_slash_command(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    features::active_human(c)?;
    let input: api::RunSlashCommand = body(c).await?;
    let thread_id = room_thread(c, &room, input.thread_id).await?;
    let context = slash_commands::Context {
        user_id: concerns::require_current_user(c)?.id,
        room_id: room.id,
        thread_id,
        huddles_configured: c.app().config.huddles_configured,
    };
    let zone = features::user_zone(c).await?;
    let storage = c.app().storage.clone();
    let text = input.text;
    let result = c
        .app()
        .db
        .write_scoped(
            move || page::enter_time_zone(zone),
            move |tx| dispatch(tx, &context, &text, input.options.as_ref(), storage),
        )
        .await
        .map_err(db_error)?;
    if let Some(id) = result.message_id {
        let message = c
            .app()
            .db
            .read(move |conn| Message::find(conn, id))
            .await
            .map_err(db_error)?;
        classic::release_webhooks(c, &message).await;
    }
    let outcome = match result.kind.as_str() {
        "posted" => match result.message_id {
            Some(message_id) => api::SlashCommandResult::Posted {
                message_id,
                notice: result.notice,
            },
            None => api::SlashCommandResult::Error {
                message: result.message.unwrap_or_default(),
            },
        },
        "open_url" => api::SlashCommandResult::OpenUrl {
            url: result.url.unwrap_or_default(),
        },
        "open_poll" => api::SlashCommandResult::OpenPoll,
        "start_huddle" => {
            let room_id = result.room_id.unwrap_or(room.id);
            let room_name =
                classic::present(c, move |presenter| presenter.room_display_name(&room, None))
                    .await?;
            api::SlashCommandResult::StartHuddle { room_id, room_name }
        }
        "ephemeral" => api::SlashCommandResult::Ephemeral {
            message: result.message.unwrap_or_default(),
        },
        _ => api::SlashCommandResult::Error {
            message: result.message.unwrap_or_default(),
        },
    };
    c.json(StatusCode::OK, &outcome)
}

// --- Preview --------------------------------------------------------------------------------------

async fn create_preview(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    let input: api::PreviewMessage = body(c).await?;
    if input.markdown_source.chars().count() > campfire_db::message::SOURCE_LIMIT {
        return Err(too_long(c));
    }
    let html = classic::render_preview(c, room.id, input.markdown_source).await?;
    c.json(
        StatusCode::OK,
        &api::MessagePreview {
            body_html: dto::inline_mentions(&html),
        },
    )
}

// --- Scheduled messages ---------------------------------------------------------------------------

/// The page size of `GET /scheduled_messages`.
const SCHEDULED_PAGE: i64 = 50;

/// A row as the wire carries it. `sendable` is [`ScheduledMessage::sendable_ids`]'s answer for
/// a pending row; `sent_message_id` names the message only while it still exists.
fn scheduled(
    row: &ScheduledMessage,
    sendable: bool,
    sent_message_exists: bool,
    reply_target: Option<api::QuotePreview>,
    now: campfire_db::Timestamp,
    attachments: Vec<api::ScheduledAttachment>,
) -> api::ScheduledMessage {
    let state = if row.sent() {
        api::ScheduledMessageState::Sent
    } else if row.dropped() {
        api::ScheduledMessageState::Dropped
    } else if row.claimed(now) {
        api::ScheduledMessageState::Sending
    } else {
        api::ScheduledMessageState::Pending
    };
    api::ScheduledMessage {
        id: row.id,
        room_id: row.room_id,
        thread_id: row.thread_id,
        reply_to_message_id: row.reply_to_message_id,
        reply_target,
        markdown_source: row.markdown_source.clone(),
        excerpt: campfire_richtext::markdown::redacted_excerpt(&row.markdown_source),
        send_at: dto::time(row.send_at),
        state,
        sendable: row.pending() && sendable,
        sent_at: row.sent_at.map(dto::time),
        sent_message_id: row.sent_message_id.filter(|_| sent_message_exists),
        dropped_at: row.dropped_at.map(dto::time),
        drop_reason: row
            .drop_reason
            .clone()
            .filter(|reason| row.dropped() && !reason.trim().is_empty()),
        created_at: dto::time(row.created_at),
        attachments,
    }
}

/// Rows as the wire carries them, with their sendability and sent messages read in one go.
pub(crate) fn scheduled_rows(
    conn: &campfire_db::Connection,
    rows: &[ScheduledMessage],
    now: campfire_db::Timestamp,
    app: &campfire_app::app::AppState,
) -> campfire_db::Result<Vec<api::ScheduledMessage>> {
    let pending = rows
        .iter()
        .filter(|row| row.pending())
        .cloned()
        .collect::<Vec<_>>();
    let sendable = ScheduledMessage::sendable_ids(conn, &pending)?;
    rows.iter()
        .map(|row| {
            let exists = match row.sent_message_id {
                Some(id) => match Message::find_reachable(conn, row.user_id, id) {
                    Ok(_) => true,
                    Err(campfire_db::Error::RecordNotFound(_)) => false,
                    Err(error) => return Err(error),
                },
                None => false,
            };
            let reply_target = row
                .reply_target(conn)?
                .map(|source| -> campfire_db::Result<_> {
                    let room = Room::find(conn, source.room_id)?;
                    let author = campfire_db::User::find(conn, source.creator_id)?;
                    Ok(api::QuotePreview {
                        message_id: source.id,
                        room_id: source.room_id,
                        thread_id: source.thread_id,
                        creator_id: source.creator_id,
                        author_name: author.display_name().to_owned(),
                        room_label: if room.direct() {
                            "a direct message".into()
                        } else {
                            room.name.unwrap_or_default()
                        },
                        excerpt: campfire_presentation::helpers::truncate(
                            &source.plain_text_body(conn, app.db.env().rich_text.as_ref())?,
                            200,
                            "...",
                        ),
                        created_at: dto::time(source.created_at),
                    })
                })
                .transpose()?;
            let files = if let Some(id) = row.sent_message_id.filter(|_| exists) {
                Message::find(conn, id)?.attachments(conn)?
            } else {
                row.attachments(conn)?
            };
            let presenter = Presenter::new(conn, app, None);
            let attachments = files
                .into_iter()
                .map(|(file, blob)| {
                    let blob = campfire_storage::Blob::find(conn, blob.id)
                        .map_err(attachments::storage_error)?
                        .ok_or(campfire_db::Error::RecordNotFound("ActiveStorage::Blob"))?;
                    let mut view = presenter.attachment_file(&blob)?;
                    view.spoiler = file.spoiler;
                    Ok(api::ScheduledAttachment {
                        attachment: dto::attachment(
                            file.id,
                            view,
                            blob.content_type.as_deref(),
                            blob.byte_size,
                        ),
                        signed_id: campfire_storage::paths::signed_blob_id(
                            &*app.storage.verifier,
                            blob.id,
                            None,
                        ),
                    })
                })
                .collect::<campfire_db::Result<Vec<_>>>()?;
            Ok(scheduled(
                row,
                sendable.contains(&row.id),
                exists,
                reply_target,
                now,
                attachments,
            ))
        })
        .collect()
}

/// One row as the wire carries it, read afresh.
async fn scheduled_reply(c: &Ctx, row: ScheduledMessage) -> Result<api::ScheduledMessage> {
    let now = now(c);
    let app = c.app().clone();
    c.app()
        .db
        .read(move |conn| {
            scheduled_rows(conn, std::slice::from_ref(&row), now, &app)
                .map(|mut rows| rows.remove(0))
        })
        .await
        .map_err(db_error)
}

/// `GET /scheduled_messages`' `before`: the previous page's last row's `(send_at, id)`.
fn encode_cursor(row: &ScheduledMessage) -> String {
    crate::cursor::encode(row.send_at, row.id)
}

/// `sendAt` as a timestamp; anything else is a 422.
fn send_at(c: &mut Ctx, raw: &str) -> Result<campfire_db::Timestamp> {
    raw.parse::<jiff::Timestamp>()
        .map(campfire_db::Timestamp::from_jiff)
        .map_err(|_| fail(c, validation("sendAt", "is invalid")))
}

/// `scheduled_messages_controller`'s `prepare`: active humans only.
async fn prepare_scheduled(c: &mut Ctx) -> Result<i64> {
    before_actions(c).await?;
    features::active_human(c)?;
    Ok(concerns::require_current_user(c)?.id)
}

/// `scheduled_messages_controller#pending`: the viewer's own pending row `:id`, or a 404.
async fn pending(c: &mut Ctx, user_id: i64) -> Result<ScheduledMessage> {
    let id = c
        .param_str("id")
        .and_then(concerns::cast_integer)
        .ok_or(Error::NotFound)?;
    c.app()
        .db
        .read(move |conn| match ScheduledMessage::find_by_id(conn, id)? {
            Some(row) if row.user_id == user_id && row.pending() => Ok(row),
            _ => Err(campfire_db::Error::RecordNotFound("ScheduledMessage")),
        })
        .await
        .map_err(db_error)
}

async fn index_scheduled(c: &mut Ctx) -> Result {
    let user_id = prepare_scheduled(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let room_id = id_query(c, "roomId")?;
    let past = c.param_str("status") == Some("past");
    let after = match c.param_str("before").filter(|raw| !raw.is_empty()) {
        None => None,
        Some(raw) => match crate::cursor::decode(raw) {
            Some(key) => Some(key),
            None => return Err(fail(c, validation("before", "is invalid"))),
        },
    };
    let now = now(c);
    let app = c.app().clone();
    let list = c
        .app()
        .db
        .read(move |conn| {
            let mut rows = ScheduledMessage::owned_page(
                conn,
                user_id,
                past,
                room_id,
                after,
                SCHEDULED_PAGE + 1,
            )?;
            let more = rows.len() as i64 > SCHEDULED_PAGE;
            rows.truncate(SCHEDULED_PAGE as usize);
            let next_cursor = rows.last().filter(|_| more).map(encode_cursor);
            let conversations = dto::conversation_names(
                conn,
                &viewer,
                rows.iter().map(|row| (row.room_id, row.thread_id)),
            )?;
            Ok(api::ScheduledMessageList {
                scheduled_messages: scheduled_rows(conn, &rows, now, &app)?,
                conversations,
                next_cursor,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

async fn create_scheduled(c: &mut Ctx) -> Result {
    let user_id = prepare_scheduled(c).await?;
    let (_, room) = set_room(c).await?;
    let input: api::CreateScheduledMessage = body(c).await?;
    if input.markdown_source.chars().count() > campfire_db::message::SOURCE_LIMIT {
        return Err(too_long(c));
    }
    let send_at = send_at(c, &input.send_at)?;
    let (room_id, reply_id) = (room.id, input.reply_to_message_id);
    // A thread that isn't this room's is a 404, as `rooms/slash_commands#thread_id` makes it.
    let thread_id = room_thread(c, &room, input.thread_id).await?;
    let files = scheduled_uploads(
        c,
        input.attachment_signed_id,
        input.attachment_signed_ids.unwrap_or_default(),
    )
    .await?;
    let flags = crate::endpoints::file_spoilers(c, input.attachment_spoilers, files.len())?;
    let markdown_source = input.markdown_source;
    let row = c
        .app()
        .db
        .write(move |tx| {
            let blob_ids = scheduled_blob_ids(
                tx,
                files,
                classic::AttachmentPolicy::OwnedUpload {
                    uploader_id: user_id,
                },
            )?;
            let mut row = ScheduledMessage::create_with_attachments(
                tx,
                NewScheduledMessage {
                    user_id,
                    room_id,
                    thread_id,
                    reply_to_message_id: reply_id,
                    markdown_source,
                    send_at,
                },
                &blob_ids,
            )?;
            row.set_attachment_spoilers(tx, &flags)?;
            Ok(row)
        })
        .await
        .map_err(db_error)?;
    let row = scheduled_reply(c, row).await?;
    c.json(StatusCode::CREATED, &row)
}

enum Change {
    Busy,
    Saved(Box<ScheduledMessage>),
}

async fn update_scheduled_message(c: &mut Ctx) -> Result {
    let user_id = prepare_scheduled(c).await?;
    let initial = pending(c, user_id).await?;
    let input: api::UpdateScheduledMessage = body(c).await?;
    // A field left out keeps its value.
    if input
        .markdown_source
        .as_ref()
        .is_some_and(|source| source.chars().count() > campfire_db::message::SOURCE_LIMIT)
    {
        return Err(too_long(c));
    }
    let send_at = match input.send_at.as_deref() {
        Some(raw) => Some(send_at(c, raw)?),
        None => None,
    };
    let source = input.markdown_source;
    let reply_to = input.reply_to_message_id;
    let files = if input.attachment_signed_ids.is_some() || input.attachment_signed_id.is_some() {
        Some(
            scheduled_uploads(
                c,
                input.attachment_signed_id,
                input.attachment_signed_ids.unwrap_or_default(),
            )
            .await?,
        )
    } else {
        None
    };
    let flags = if let Some(flags) = input.attachment_spoilers {
        let count = if let Some(files) = &files {
            files.len()
        } else {
            let id = initial.id;
            c.app()
                .db
                .read(move |conn| Ok(ScheduledMessage::find(conn, id)?.attachments(conn)?.len()))
                .await
                .map_err(db_error)?
        };
        Some(crate::endpoints::file_spoilers(c, Some(flags), count)?)
    } else {
        None
    };
    let change = c
        .app()
        .db
        .write(move |tx| {
            let mut row = ScheduledMessage::find(tx.conn(), initial.id)?;
            if !row.pending() || row.claimed(tx.now()) {
                return Ok(Change::Busy);
            }
            let source = source.unwrap_or_else(|| row.markdown_source.clone());
            let send_at = send_at.unwrap_or(row.send_at);
            let reply_to = reply_to.unwrap_or(row.reply_to_message_id);
            let blob_ids = files
                .map(|files| {
                    scheduled_blob_ids(
                        tx,
                        files,
                        classic::AttachmentPolicy::ScheduledUpload {
                            uploader_id: user_id,
                            scheduled_id: row.id,
                        },
                    )
                })
                .transpose()?;
            row.update_with_attachments(tx, &source, send_at, reply_to, blob_ids.as_deref())?;
            if let Some(flags) = flags {
                row.set_attachment_spoilers(tx, &flags)?;
            }
            Ok(Change::Saved(Box::new(row)))
        })
        .await
        .map_err(db_error)?;
    match change {
        Change::Busy => Err(busy(c)),
        Change::Saved(row) => {
            let row = scheduled_reply(c, *row).await?;
            c.json(StatusCode::OK, &row)
        }
    }
}

async fn scheduled_uploads(
    c: &mut Ctx,
    single: Option<String>,
    ids: Vec<String>,
) -> Result<Vec<Assignment<campfire_storage::Staged>>> {
    let single = single.filter(|id| !id.is_empty());
    let mut ids = crate::endpoints::grouped_signed_ids(c, single.as_deref(), ids)?;
    ids.extend(single);
    crate::endpoints::require_grouped_uploads(c, &ids).await?;
    attachments::stage_many(
        c.app(),
        ids.into_iter().map(Assignment::Signed).collect(),
        concerns::require_current_user(c)?.id,
    )
    .await
}

fn scheduled_blob_ids(
    tx: &mut campfire_db::Tx<'_>,
    files: Vec<Assignment<campfire_storage::Staged>>,
    policy: classic::AttachmentPolicy,
) -> campfire_db::Result<Vec<i64>> {
    files
        .into_iter()
        .map(|file| {
            let blob = classic::attachment_blob(tx, file, policy, "attachment_signed_ids")?
                .ok_or(campfire_db::Error::RecordNotFound("ActiveStorage::Blob"))?;
            attachments::enqueue_analysis(tx, &blob);
            Ok(blob.id)
        })
        .collect()
}

fn busy(c: &mut Ctx) -> Error {
    fail(
        c,
        api::ApiError::Conflict {
            message: BUSY.into(),
        },
    )
}

async fn destroy_scheduled(c: &mut Ctx) -> Result {
    let user_id = prepare_scheduled(c).await?;
    let initial = pending(c, user_id).await?;
    let cancelled = c
        .app()
        .db
        .write(move |tx| {
            let row = ScheduledMessage::find(tx.conn(), initial.id)?;
            if !row.pending() || row.claimed(tx.now()) {
                return Ok(false);
            }
            row.destroy(tx)?;
            Ok(true)
        })
        .await
        .map_err(db_error)?;
    if !cancelled {
        return Err(busy(c));
    }
    Ok(c.head(StatusCode::NO_CONTENT))
}

/// `scheduled_messages#send_now`: the scheduler's dispatch, at once, in the same writer.
async fn send_now(c: &mut Ctx) -> Result {
    let user_id = prepare_scheduled(c).await?;
    let initial = pending(c, user_id).await?;
    let zone = features::user_zone(c).await?;
    let read = ScheduledMessage::stored_checksums(&c.app().db, initial.id)
        .await
        .map_err(db_error)?;
    let (sent, row) = c
        .app()
        .db
        .write_scoped(
            move || page::enter_time_zone(zone),
            move |tx| {
                let sent = ScheduledMessage::dispatch(tx, initial.id, tx.now(), true, &read)?;
                Ok((sent, ScheduledMessage::find(tx.conn(), initial.id)?))
            },
        )
        .await
        .map_err(db_error)?;
    if !sent && row.dropped() {
        // The drop reason itself, unwrapped (the classic flash wraps it in a sentence), or the
        // classic page's "Not sent (channel access lost)" wording when there's none.
        let message = row
            .drop_reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .unwrap_or(ACCESS_LOST)
            .to_owned();
        return Err(fail(
            c,
            api::ApiError::Validation {
                message,
                fields: Default::default(),
            },
        ));
    }
    let status = if sent {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    let row = scheduled_reply(c, row).await?;
    c.json(status, &row)
}

endpoint!(
    /// `POST /api/v1/rooms/:room_id/messages/group_mentions`: estimate without writes.
    group_mentions => check_group_mentions
);

async fn check_group_mentions(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    features::active_human(c)?;
    let input: api::CheckGroupMentions = body(c).await?;
    if [
        Some(&input.markdown_source),
        input.previous_markdown_source.as_ref(),
    ]
    .into_iter()
    .flatten()
    .any(|source| source.chars().count() > campfire_db::message::SOURCE_LIMIT)
    {
        return Err(too_long(c));
    }
    let author = concerns::require_current_user(c)?.id;
    let thread_id = room_thread(c, &room, input.thread_id).await?;
    let now = now(c);
    let audience = c
        .app()
        .db
        .read(move |conn| {
            let markdown_source = match &input.command {
                Some(name) => {
                    slash_commands::posted_text(conn, author, name, &input.markdown_source, now)?
                        .unwrap_or_default()
                }
                None => input.markdown_source,
            };
            let mut thread_id = thread_id;
            let mut new_public_thread = false;
            if let Some(new_thread) = &input.new_thread {
                let existing = match new_thread.parent_message_id {
                    Some(id) => {
                        let parent = Message::find_reachable(conn, author, id)?;
                        if parent.room_id != room.id {
                            return Err(campfire_db::Error::RecordNotFound("Message"));
                        }
                        ChannelThread::find_by_parent_message(conn, id)?
                    }
                    None => None,
                };
                match existing {
                    Some(thread) if thread.readable_by(conn, author)? => {
                        thread_id = Some(thread.id);
                    }
                    Some(_) => return Ok(Audience::default()),
                    None if new_thread.visibility == api::ThreadVisibility::Private => {
                        return Ok(Audience::default());
                    }
                    // A public DM thread enrolls everyone.
                    None => new_public_thread = !room.direct(),
                }
            }
            if let Some(previous) = &input.previous_markdown_source
                && !message_group_mentions::adds_kind(previous, &markdown_source)?
            {
                return Ok(Audience::default());
            }
            if new_public_thread {
                return message_group_mentions::new_public_thread(
                    conn,
                    room.id,
                    author,
                    &markdown_source,
                );
            }
            message_group_mentions::resolve(conn, room.id, thread_id, author, &markdown_source, now)
        })
        .await
        .map_err(db_error)?;
    let count = audience.count();
    let confirm = count >= CONFIRMATION_THRESHOLD;
    c.json(
        StatusCode::OK,
        &api::GroupMentionCheck {
            kinds: audience
                .kinds
                .iter()
                .map(|kind| kind.name().to_owned())
                .collect(),
            count: confirm.then_some(count),
            confirm,
        },
    )
}
