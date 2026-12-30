//! `/agents/storage/:agent_id` and `/agents/storage/:agent_id/*path`, plus the matching MCP
//! tools (`storage_list`, `storage_read`, `storage_write`, `storage_delete`).
//!
//! An agent reads any working agent's folder and changes only its own.

use base64::{Engine, engine::general_purpose::STANDARD};
use campfire_db::AgentStorageFile;
use campfire_db::models::agent_service::ServiceResult;
use campfire_db::models::agent_storage::{SavedFile, StorageActor, StorageOutcome, StorageRefusal};
use campfire_kit::{Ctx, Result};
use campfire_runtime::agent_storage;
use serde_json::{Value, json};

use super::render_result;
use crate::concerns::{CurrentAgent, agent_api};

/// The largest file `storage_read` returns: a tool result goes into the model's context.
pub(super) const MCP_READ_LIMIT: i64 = 512 * 1024;

async fn before_read(c: &mut Ctx, action: &str) -> Result<CurrentAgent> {
    let identity = agent_api::require_token(c, false).await?;
    agent_api::throttle(c, 120, "agents/storage", action)?;
    agent_api::no_store(c);
    Ok(identity)
}

async fn before_write(c: &mut Ctx, action: &str) -> Result<CurrentAgent> {
    let identity = agent_api::require_token(c, true).await?;
    agent_api::throttle(c, 60, "agents/storage", action)?;
    agent_api::no_store(c);
    Ok(identity)
}

/// `GET /agents/storage/:agent_id`
pub async fn index(c: &mut Ctx) -> Result {
    let identity = before_read(c, "index").await?;
    let folder = folder_id(c, identity);
    let prefix = c.param_str("prefix").unwrap_or("").to_owned();
    let result = list_operation(c, identity.agent_id, folder, prefix).await?;
    render_result(c, result)
}

/// `GET /agents/storage/:agent_id/*path`
pub async fn show(c: &mut Ctx) -> Result {
    let identity = before_read(c, "show").await?;
    let actor = StorageActor::Agent(identity.agent_id);
    match agent_storage::open(c, actor, folder_id(c, identity), path(c)).await? {
        Ok(file) => Ok(agent_storage::serve(c, file)),
        Err(refusal) => render_result(c, refused(&refusal)),
    }
}

/// `PUT /agents/storage/:agent_id/*path`: the body is the file.
pub async fn update(c: &mut Ctx) -> Result {
    let identity = before_write(c, "update").await?;
    let (folder, path) = (folder_id(c, identity), path(c));
    let actor = StorageActor::Agent(identity.agent_id);
    let saved = agent_storage::receive(c, actor, folder, path).await?;
    render_result(c, saved_result(saved))
}

/// `DELETE /agents/storage/:agent_id/*path`
pub async fn destroy(c: &mut Ctx) -> Result {
    let identity = before_write(c, "destroy").await?;
    let result = delete_operation(c, identity.agent_id, folder_id(c, identity), path(c)).await?;
    render_result(c, result)
}

/// The folder a request names: `self` is the caller's, and no agent has id 0.
fn folder_id(c: &Ctx, identity: CurrentAgent) -> i64 {
    match c.param_str("agent_id").unwrap_or("") {
        "self" => identity.agent_id,
        id => id.parse().unwrap_or(0),
    }
}

fn path(c: &Ctx) -> String {
    c.param_str("path").unwrap_or("").to_owned()
}

fn refused(refusal: &StorageRefusal) -> ServiceResult {
    let status = match refusal {
        StorageRefusal::NotFound => 404,
        StorageRefusal::Forbidden => 403,
        StorageRefusal::Collision { .. } => 409,
        StorageRefusal::TooLarge { .. } => 413,
        StorageRefusal::InvalidPath(_)
        | StorageRefusal::Disabled
        | StorageRefusal::OverQuota { .. }
        | StorageRefusal::TooManyFiles => 422,
    };
    ServiceResult::fail(refusal.message(), status)
}

fn file_json(file: &AgentStorageFile) -> Value {
    json!({
        "path": file.path,
        "size_bytes": file.byte_size,
        "content_type": file.content_type,
        "sha256": file.sha256,
        "updated_at": file.updated_at.to_wire(),
        "url": file.url(),
    })
}

fn saved_result(saved: StorageOutcome<SavedFile>) -> ServiceResult {
    match saved {
        Ok(saved) => ServiceResult::ok(
            json!({
                "file": file_json(&saved.file),
                "used_bytes": saved.used_bytes,
                "quota_bytes": saved.quota_bytes,
            }),
            if saved.created { 201 } else { 200 },
        ),
        Err(refusal) => refused(&refusal),
    }
}

pub(super) async fn list_operation(
    c: &Ctx,
    caller: i64,
    agent_id: i64,
    prefix: String,
) -> Result<ServiceResult> {
    let actor = StorageActor::Agent(caller);
    let listed = agent_storage::list(c, actor, agent_id, prefix.clone()).await?;
    Ok(match listed {
        Ok((folder, files)) => ServiceResult::ok(
            json!({
                "agent_id": agent_id,
                "prefix": prefix,
                "used_bytes": folder.used_bytes,
                "quota_bytes": folder.quota_bytes,
                "max_file_bytes": folder.max_file_bytes,
                "files": files.iter().map(file_json).collect::<Vec<_>>(),
            }),
            200,
        ),
        Err(refusal) => refused(&refusal),
    })
}

pub(super) async fn read_operation(
    c: &Ctx,
    caller: i64,
    agent_id: i64,
    path: String,
) -> Result<ServiceResult> {
    let actor = StorageActor::Agent(caller);
    let opened = match agent_storage::open(c, actor, agent_id, path).await? {
        Ok(opened) => opened,
        Err(refusal) => return Ok(refused(&refusal)),
    };
    let file = opened.file;
    if file.byte_size > MCP_READ_LIMIT {
        return Ok(ServiceResult::fail(
            format!(
                "File is {} bytes; storage_read returns up to {MCP_READ_LIMIT}. Download it with GET /agents/storage/{agent_id}/<path>",
                file.byte_size
            ),
            413,
        ));
    }
    let bytes = agent_storage::read_start(opened.reader, MCP_READ_LIMIT as usize).await?;
    let (encoding, content) = match String::from_utf8(bytes) {
        Ok(text) => ("utf8", text),
        Err(error) => ("base64", STANDARD.encode(error.as_bytes())),
    };
    Ok(ServiceResult::ok(
        json!({
            "path": file.path,
            "content_type": file.content_type,
            "size_bytes": file.byte_size,
            "sha256": file.sha256,
            "encoding": encoding,
            "content": content,
            "url": file.url(),
        }),
        200,
    ))
}

pub(super) async fn write_operation(
    c: &Ctx,
    caller: i64,
    path: String,
    content: String,
    encoding: Option<&str>,
    content_type: Option<String>,
) -> Result<ServiceResult> {
    let bytes = match encoding.unwrap_or("utf8") {
        "utf8" => content.into_bytes(),
        "base64" => match STANDARD.decode(content.trim()) {
            Ok(bytes) => bytes,
            Err(_) => return Ok(ServiceResult::fail("content is not valid base64", 422)),
        },
        _ => return Ok(ServiceResult::fail("encoding must be utf8 or base64", 422)),
    };
    let actor = StorageActor::Agent(caller);
    let body = std::io::Cursor::new(bytes);
    let saved = agent_storage::store(c, actor, caller, path, content_type, body).await?;
    Ok(saved_result(saved))
}

pub(super) async fn delete_operation(
    c: &Ctx,
    caller: i64,
    agent_id: i64,
    path: String,
) -> Result<ServiceResult> {
    let actor = StorageActor::Agent(caller);
    let deleted = agent_storage::delete(c, actor, agent_id, path).await?;
    Ok(match deleted {
        Ok(deleted) => ServiceResult::ok(
            json!({
                "deleted_count": deleted.count,
                "freed_bytes": deleted.freed_bytes,
                "used_bytes": deleted.used_bytes,
            }),
            200,
        ),
        Err(refusal) => refused(&refusal),
    })
}
