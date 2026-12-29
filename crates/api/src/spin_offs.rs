//! Spin-off threads API:
//! - `POST /api/v1/rooms/:room_id/spin_offs`
//! - `GET /api/v1/threads/:thread_id/spin_offs`
//! - `GET /api/v1/messages/:message_id/spin_offs`
//! - `PATCH /api/v1/messages/:message_id/spin_off`
//! - `POST /api/v1/spin_offs/:id/share_to_parent`

use std::collections::{BTreeSet, HashMap};

use axum::Router;
use axum::routing::{get, patch, post};
use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::spin_off::{
    CreateSpinOffInput, CreateSpinOffOutcome, RenameSpinOffOutcome, ShareToParentOutcome,
    ThreadSpinOff,
};
use campfire_db::{ChannelThread, Connection, Membership, Message, Role, Room, User};
use campfire_kit::{Ctx, Error, Kit, Result, StatusCode, action, unparsed_action};
use campfire_runtime::concerns;
use campfire_runtime::context::db_error;
use campfire_runtime::presenters;
use rails_compat::Secrets;

use crate::dto;
use crate::endpoints::{before_actions, body};
use crate::error::{fail, not_found};
use crate::threads;

pub fn routes() -> Router<Kit> {
    Router::new()
        .route(
            "/api/v1/rooms/{room_id}/spin_offs",
            post(unparsed_action(create)),
        )
        .route(
            "/api/v1/threads/{thread_id}/spin_offs",
            get(action(list_for_thread)),
        )
        .route(
            "/api/v1/messages/{message_id}/spin_offs",
            get(action(list_for_message)),
        )
        .route(
            "/api/v1/messages/{message_id}/spin_off",
            patch(unparsed_action(rename)),
        )
        .route(
            "/api/v1/spin_offs/{id}/share_to_parent",
            post(unparsed_action(share_to_parent)),
        )
}

endpoint!(
    /// `POST /api/v1/rooms/:room_id/spin_offs`
    create => create_spin_off
);
endpoint!(
    /// `GET /api/v1/threads/:thread_id/spin_offs`
    list_for_thread => thread_spin_offs
);
endpoint!(
    /// `GET /api/v1/messages/:message_id/spin_offs`
    list_for_message => message_spin_offs
);
endpoint!(
    /// `PATCH /api/v1/messages/:message_id/spin_off`
    rename => rename_spin_off
);
endpoint!(
    /// `POST /api/v1/spin_offs/:id/share_to_parent`
    share_to_parent => share_spin_off
);

fn id_param(c: &Ctx, name: &str) -> Result<i64> {
    c.param_str(name)
        .and_then(concerns::cast_integer)
        .ok_or(Error::NotFound)
}

fn author_dto(user: &User, secrets: &Secrets) -> api::RoomDocAuthor {
    api::RoomDocAuthor {
        id: user.id,
        name: user.display_name().to_owned(),
        avatar_url: presenters::avatar_path(secrets, user),
        role: match user.role {
            Role::Member => api::UserRole::Member,
            Role::Administrator => api::UserRole::Administrator,
            Role::Bot | Role::WebhookAuthor => api::UserRole::Bot,
        },
        bot: user.is_bot(),
    }
}

fn filter_and_format_list(
    conn: &Connection,
    secrets: &Secrets,
    viewer_id: i64,
    rows: Vec<ThreadSpinOff>,
) -> campfire_db::Result<api::SpinOffList> {
    let mut readable = Vec::new();
    for row in rows {
        let Some(child_room) = Room::find_by_id(conn, row.child_room_id)? else {
            continue;
        };
        if child_room.deleted_at.is_some()
            || Membership::find_by_room_and_user(conn, child_room.id, viewer_id)?.is_none()
        {
            continue;
        }
        let thread = ChannelThread::find_by_parent_message(conn, row.child_message_id)?;
        if let Some(ref t) = thread
            && !t.readable_by(conn, viewer_id)?
        {
            continue;
        }
        readable.push((row, thread));
    }

    let user_ids: Vec<i64> = readable
        .iter()
        .map(|(row, _)| row.creator_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let authors: HashMap<i64, api::RoomDocAuthor> = if user_ids.is_empty() {
        HashMap::new()
    } else {
        User::where_ids(conn, &user_ids)?
            .into_iter()
            .map(|u| (u.id, author_dto(&u, secrets)))
            .collect()
    };

    let spin_offs = readable
        .into_iter()
        .map(|(row, thread)| {
            let creator = authors
                .get(&row.creator_id)
                .cloned()
                .unwrap_or(api::RoomDocAuthor {
                    id: row.creator_id,
                    name: "Unknown".into(),
                    avatar_url: String::new(),
                    role: api::UserRole::Member,
                    bot: false,
                });
            api::SpinOffItem {
                id: row.id,
                parent_message_id: row.source_message_id,
                child_room_id: row.child_room_id,
                child_message_id: row.child_message_id,
                child_thread_id: thread.as_ref().map(|t| t.id).or(row.child_thread_id),
                title: row.title,
                creator,
                created_at: dto::time(row.created_at),
                reply_count: thread.as_ref().map_or(0, |t| t.messages_count),
                last_reply_at: thread.as_ref().map(|t| dto::time(t.last_activity_at)),
            }
        })
        .collect();

    Ok(api::SpinOffList { spin_offs })
}

fn created_status(replayed: bool) -> StatusCode {
    if replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    }
}

async fn create_spin_off(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    if !viewer.is_active() || viewer.is_bot() {
        return Err(fail(
            c,
            api::ApiError::Forbidden {
                message: "Not allowed".into(),
            },
        ));
    }
    let destination_room_id = id_param(c, "room_id")?;
    let input: api::CreateSpinOff = body(c).await?;
    let app = c.app().clone();
    let outcome = c
        .app()
        .db
        .write(move |tx| {
            ThreadSpinOff::create(
                tx,
                CreateSpinOffInput {
                    source_message_id: input.source_message_id,
                    destination_room_id,
                    creator_id: viewer.id,
                    creator_is_bot: false,
                    title: input.title,
                    body: input.body,
                    client_message_id: input.client_message_id,
                },
            )
        })
        .await
        .map_err(db_error)?;
    match outcome {
        CreateSpinOffOutcome::Created {
            spin_off,
            child_message,
            copied_source,
            draft_request,
            replayed,
        } => {
            let viewer_id = viewer.id;
            let message = c
                .app()
                .db
                .read(move |conn| dto::message_for_viewer(conn, &app, &child_message, viewer_id))
                .await
                .map_err(db_error)?;
            c.json(
                created_status(replayed),
                &api::SpinOffCreated {
                    id: spin_off.id,
                    source_room_id: spin_off.source_room_id,
                    source_thread_id: spin_off.source_thread_id,
                    source_message_id: spin_off.source_message_id,
                    child_room_id: spin_off.child_room_id,
                    child_message_id: spin_off.child_message_id,
                    child_thread_id: spin_off.child_thread_id,
                    title: spin_off.title,
                    copied_source,
                    draft_request_id: draft_request.map(|r| r.id),
                    message,
                },
            )
        }
        CreateSpinOffOutcome::NotFound => Err(fail(c, not_found())),
        CreateSpinOffOutcome::Forbidden(message) => {
            Err(fail(c, api::ApiError::Forbidden { message }))
        }
        CreateSpinOffOutcome::Invalid(message) => Err(fail(
            c,
            api::ApiError::Validation {
                message,
                fields: Default::default(),
            },
        )),
    }
}

async fn thread_spin_offs(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (thread, _, viewer) = threads::scope(c).await?;
    let secrets = c.app().secrets.clone();
    let list = c
        .app()
        .db
        .read(move |conn| {
            let mut rows = ThreadSpinOff::for_source_thread(conn, thread.id)?;
            if let Some(parent_id) = thread.parent_message_id {
                let mut parent_rows = ThreadSpinOff::for_source_message(conn, parent_id)?;
                for row in parent_rows.drain(..) {
                    if !rows.iter().any(|existing| existing.id == row.id) {
                        rows.push(row);
                    }
                }
                rows.sort_by_key(|row| row.id);
            }
            filter_and_format_list(conn, &secrets, viewer.id, rows)
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

async fn message_spin_offs(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let message_id = id_param(c, "message_id")?;
    let secrets = c.app().secrets.clone();
    let list = c
        .app()
        .db
        .read(move |conn| {
            let message = Message::find_reachable(conn, viewer.id, message_id)?;
            if let Some(thread_id) = message.thread_id
                && !ChannelThread::find(conn, thread_id)?.readable_by(conn, viewer.id)?
            {
                return Err(campfire_db::Error::RecordNotFound("Message"));
            }
            let rows = ThreadSpinOff::for_source_message(conn, message.id)?;
            filter_and_format_list(conn, &secrets, viewer.id, rows)
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

async fn rename_spin_off(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let child_message_id = id_param(c, "message_id")?;
    let input: api::RenameSpinOff = body(c).await?;
    let secrets = c.app().secrets.clone();
    let viewer_id = viewer.id;
    let outcome = c
        .app()
        .db
        .write(move |tx| ThreadSpinOff::rename(tx, child_message_id, &viewer, &input.title))
        .await
        .map_err(db_error)?;
    match outcome {
        RenameSpinOffOutcome::Renamed(row) => {
            let item = c
                .app()
                .db
                .read(move |conn| {
                    let list = filter_and_format_list(conn, &secrets, viewer_id, vec![*row])?;
                    Ok(list.spin_offs.into_iter().next())
                })
                .await
                .map_err(db_error)?;
            match item {
                Some(item) => c.json(StatusCode::OK, &item),
                None => Err(fail(c, not_found())),
            }
        }
        RenameSpinOffOutcome::NotFound => Err(fail(c, not_found())),
        RenameSpinOffOutcome::Forbidden(message) => {
            Err(fail(c, api::ApiError::Forbidden { message }))
        }
        RenameSpinOffOutcome::Invalid(message) => Err(fail(
            c,
            api::ApiError::Validation {
                message,
                fields: Default::default(),
            },
        )),
    }
}

async fn share_spin_off(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let spin_off_id = id_param(c, "id")?;
    let input: api::ShareSpinOffToParent = body(c).await?;
    let outcome = c
        .app()
        .db
        .write(move |tx| ThreadSpinOff::share_to_parent(tx, spin_off_id, input.message_id, &viewer))
        .await
        .map_err(db_error)?;
    match outcome {
        ShareToParentOutcome::Shared {
            message,
            thread,
            replayed,
        } => c.json(
            created_status(replayed),
            &api::SpinOffShared {
                source_room_id: thread.room_id,
                source_thread_id: thread.id,
                message_id: message.id,
            },
        ),
        ShareToParentOutcome::NotFound => Err(fail(c, not_found())),
        ShareToParentOutcome::Forbidden(message) => {
            Err(fail(c, api::ApiError::Forbidden { message }))
        }
        ShareToParentOutcome::Invalid(message) => Err(fail(
            c,
            api::ApiError::Validation {
                message,
                fields: Default::default(),
            },
        )),
    }
}
