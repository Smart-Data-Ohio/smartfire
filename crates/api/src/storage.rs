//! Agents' storage folders in the app: `/api/v1/storage/:agent_id`,
//! `/api/v1/storage/:agent_id/*path` and `/api/v1/storage_preview/:agent_id/*path`.
//!
//! Anyone signed in reads a working agent's folder; its owner and administrators also change it
//! (`campfire_db::models::agent_storage`).

use axum::Router;
use axum::routing::get;
use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::agent_storage::{StorageActor, StorageOutcome, StorageRefusal};
use campfire_db::{Agent, AgentStorageFile, User};
use campfire_kit::{Ctx, Error, Kit, Result, StatusCode, action, streamed_action};
use campfire_runtime::agent_storage;
use campfire_runtime::concerns;
use campfire_runtime::context::db_error;
use campfire_runtime::presenters;

use crate::dto;
use crate::endpoints::before_actions;
use crate::error::{fail, not_found, validation};
use crate::storage_preview;

pub fn routes() -> Router<Kit> {
    Router::new()
        .route("/api/v1/storage/{agent_id}", get(action(index)))
        .route(
            "/api/v1/storage/{agent_id}/{*path}",
            get(action(show))
                .put(streamed_action(update))
                .delete(action(destroy)),
        )
        .route(
            "/api/v1/storage_preview/{agent_id}/{*path}",
            get(action(preview)),
        )
}

endpoint!(
    /// `GET /api/v1/storage/:agent_id`
    index => list_files
);
endpoint!(
    /// `GET /api/v1/storage/:agent_id/*path`
    show => serve_file
);
endpoint!(
    /// `PUT /api/v1/storage/:agent_id/*path`
    update => save_file
);
endpoint!(
    /// `DELETE /api/v1/storage/:agent_id/*path`
    destroy => delete_files
);
endpoint!(
    /// `GET /api/v1/storage_preview/:agent_id/*path`
    preview => preview_file
);

/// The signed-in person and the agent the path names.
async fn before(c: &mut Ctx) -> Result<(StorageActor, i64)> {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.id;
    let agent_id = c
        .param_str("agent_id")
        .and_then(concerns::cast_integer)
        .ok_or(Error::NotFound)?;
    Ok((StorageActor::Person(viewer), agent_id))
}

fn path(c: &Ctx) -> String {
    c.param_str("path").unwrap_or("").to_owned()
}

fn allowed<T>(c: &mut Ctx, outcome: StorageOutcome<T>) -> Result<T> {
    outcome.map_err(|refusal| {
        let message = refusal.message();
        let error = match refusal {
            StorageRefusal::NotFound => not_found(),
            StorageRefusal::Forbidden => api::ApiError::Forbidden { message },
            StorageRefusal::InvalidPath(problem) => validation("path", problem),
            StorageRefusal::Collision { .. } => api::ApiError::Conflict { message },
            StorageRefusal::TooLarge { .. } => api::ApiError::PayloadTooLarge { message },
            StorageRefusal::Disabled
            | StorageRefusal::OverQuota { .. }
            | StorageRefusal::TooManyFiles => api::ApiError::Validation {
                fields: [("file".to_owned(), vec![message.clone()])].into(),
                message,
            },
        };
        fail(c, error)
    })
}

async fn agent_dto(c: &Ctx, agent: &Agent) -> Result<api::StorageAgent> {
    let (id, user_id) = (agent.id, agent.user_id);
    let user = c
        .app()
        .db
        .read(move |conn| User::find(conn, user_id))
        .await
        .map_err(db_error)?;
    Ok(api::StorageAgent {
        id,
        name: user.display_name().to_owned(),
        avatar_url: presenters::avatar_path(&c.app().secrets, &user),
    })
}

fn file_dto(file: AgentStorageFile) -> api::StorageFile {
    api::StorageFile {
        url: file.url(),
        path: file.path,
        size_bytes: file.byte_size,
        content_type: file.content_type,
        sha256: file.sha256,
        updated_at: dto::time(file.updated_at),
    }
}

async fn list_files(c: &mut Ctx) -> Result {
    let (viewer, agent_id) = before(c).await?;
    let prefix = c.param_str("prefix").unwrap_or("").to_owned();
    let listed = agent_storage::list(c, viewer, agent_id, prefix.clone()).await?;
    let (folder, files) = allowed(c, listed)?;
    let agent = agent_dto(c, &folder.agent).await?;
    c.json(
        StatusCode::OK,
        &api::StorageFolder {
            agent,
            prefix,
            used_bytes: folder.used_bytes,
            quota_bytes: folder.quota_bytes,
            max_file_bytes: folder.max_file_bytes,
            can_write: folder.can_write,
            files: files.into_iter().map(file_dto).collect(),
        },
    )
}

async fn serve_file(c: &mut Ctx) -> Result {
    let (viewer, agent_id) = before(c).await?;
    let opened = agent_storage::open(c, viewer, agent_id, path(c)).await?;
    let file = allowed(c, opened)?;
    Ok(agent_storage::serve(c, file))
}

async fn save_file(c: &mut Ctx) -> Result {
    let (viewer, agent_id) = before(c).await?;
    let path = path(c);
    let saved = agent_storage::receive(c, viewer, agent_id, path).await?;
    let saved = allowed(c, saved)?;
    let status = if saved.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    c.json(
        status,
        &api::StorageSaved {
            file: file_dto(saved.file),
            used_bytes: saved.used_bytes,
            quota_bytes: saved.quota_bytes,
        },
    )
}

async fn delete_files(c: &mut Ctx) -> Result {
    let (viewer, agent_id) = before(c).await?;
    let deleted = agent_storage::delete(c, viewer, agent_id, path(c)).await?;
    let deleted = allowed(c, deleted)?;
    c.json(
        StatusCode::OK,
        &api::StorageDeleted {
            deleted_count: deleted.count,
            freed_bytes: deleted.freed_bytes,
            used_bytes: deleted.used_bytes,
        },
    )
}

async fn preview_file(c: &mut Ctx) -> Result {
    let (viewer, agent_id) = before(c).await?;
    let opened = agent_storage::open(c, viewer, agent_id, path(c)).await?;
    let opened = allowed(c, opened)?;
    let icons = if storage_preview::needs_icons(&opened.file) {
        Some(
            c.app()
                .db
                .read(|conn| {
                    campfire_app::icons::shared_icons(conn).map_err(campfire_db::Error::Other)
                })
                .await
                .map_err(db_error)?,
        )
    } else {
        None
    };
    let (file, reader) = (opened.file.clone(), opened.reader);
    let preview = tokio::task::spawn_blocking(move || {
        storage_preview::build(&file, reader, icons.as_deref())
    })
    .await
    .map_err(Error::internal)?
    .map_err(Error::internal)?;
    let agent = agent_dto(c, &opened.folder.agent).await?;
    c.json(
        StatusCode::OK,
        &api::StoragePreviewResponse {
            agent,
            file: file_dto(opened.file),
            can_write: opened.folder.can_write,
            preview,
        },
    )
}
