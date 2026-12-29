//! `/api/v1/rooms/:room_id/doc` and `/api/v1/rooms/:room_id/doc/versions`.
//!
//! Reads allow members of any alive room as well as non-member previews of alive open rooms
//! (without auto-joining). Writes require an active human member of the alive room and are not
//! gated by `posting_mode`.

use std::collections::{BTreeSet, HashMap};

use axum::Router;
use axum::routing::get;
use campfire_api_types as api;
use campfire_app::app::{AppCtx, AppState};
use campfire_db::models::room_doc::{MAX_BODY_BYTES, UpdateOutcome};
use campfire_db::{Connection, Membership, Role, Room, RoomDoc, RoomType, User};
use campfire_kit::{Ctx, Error, Kit, Result, StatusCode, action, unparsed_action};
use campfire_richtext::markdown::IconCatalog;
use campfire_richtext::{MentionUser, markdown};
use campfire_runtime::concerns;
use campfire_runtime::context::db_error;
use campfire_runtime::presenters;
use rails_compat::Secrets;

use crate::dto;
use crate::endpoints::{before_actions, body};
use crate::error::{fail, record_invalid, validation};

const SPA_DEFAULT_VERSIONS_LIMIT: usize = 20;
const SPA_MAX_VERSIONS_LIMIT: usize = 50;

pub fn routes() -> Router<Kit> {
    Router::new()
        .route(
            "/api/v1/rooms/{room_id}/doc",
            get(action(show)).put(unparsed_action(update)),
        )
        .route(
            "/api/v1/rooms/{room_id}/doc/versions",
            get(action(versions)),
        )
}

endpoint!(
    /// `GET /api/v1/rooms/:room_id/doc`
    show => show_doc
);
endpoint!(
    /// `PUT /api/v1/rooms/:room_id/doc`
    update => update_doc
);
endpoint!(
    /// `GET /api/v1/rooms/:room_id/doc/versions`
    versions => index_versions
);

enum Access {
    NotFound,
    OpenPreview,
    Member,
}

fn room_id(c: &Ctx) -> Result<i64> {
    c.param_str("room_id")
        .and_then(concerns::cast_integer)
        .ok_or(Error::NotFound)
}

fn room_access(conn: &Connection, viewer_id: i64, id: i64) -> campfire_db::Result<Access> {
    let Some(room) = Room::find_by_id(conn, id)? else {
        return Ok(Access::NotFound);
    };
    if room.deleted_at.is_some() {
        return Ok(Access::NotFound);
    }
    if Membership::find_by_room_and_user(conn, room.id, viewer_id)?.is_some() {
        return Ok(Access::Member);
    }
    if room.room_type == RoomType::Open {
        return Ok(Access::OpenPreview);
    }
    Ok(Access::NotFound)
}

fn can_edit_for(viewer: &User, access: &Access) -> bool {
    matches!(access, Access::Member) && viewer.is_active() && !viewer.is_bot()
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

fn load_authors(
    conn: &Connection,
    secrets: &Secrets,
    ids: impl IntoIterator<Item = i64>,
) -> campfire_db::Result<HashMap<i64, api::RoomDocAuthor>> {
    let unique: Vec<i64> = ids
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unique.is_empty() {
        return Ok(HashMap::new());
    }
    let users = User::where_ids(conn, &unique)?;
    Ok(users
        .into_iter()
        .map(|user| (user.id, author_dto(&user, secrets)))
        .collect())
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Renders channel doc Markdown safely without resolving mentions, activating group-mention
/// chips, leaking room membership, or joining users.
pub(crate) fn render_markdown_with_icons(source: &str, icons: &IconCatalog) -> String {
    if source.trim().is_empty() {
        return String::new();
    }
    let no_mentions = |_: &str| -> Option<MentionUser> { None };
    let html = match markdown::render_with_limit(source, MAX_BODY_BYTES, &no_mentions, icons)
        .map(|html| markdown::literal_group_mentions(&html))
        .and_then(|html| markdown::sanitize_presentation(&html, icons, None))
    {
        Ok(html) => html,
        Err(_) => format!("<pre><code>{}</code></pre>", escape_html(source)),
    };
    format!("<div class=\"markdown-body\">{html}</div>")
}

pub(crate) fn render_markdown(conn: &Connection, source: &str) -> campfire_db::Result<String> {
    if source.trim().is_empty() {
        return Ok(String::new());
    }
    let icons = campfire_app::icons::shared_icons(conn).map_err(campfire_db::Error::Other)?;
    Ok(render_markdown_with_icons(source, &icons))
}

fn doc_dto(
    conn: &Connection,
    secrets: &Secrets,
    doc: RoomDoc,
    can_edit: bool,
) -> campfire_db::Result<api::RoomDoc> {
    let body_html = render_markdown(conn, &doc.body)?;
    let updated_by = match doc.updated_by_id {
        Some(id) => User::find_by_id(conn, id)?.map(|user| author_dto(&user, secrets)),
        None => None,
    };
    Ok(api::RoomDoc {
        room_id: doc.room_id,
        body: doc.body,
        body_html,
        version: doc.version,
        updated_by,
        updated_at: doc.updated_at.map(dto::time),
        can_edit,
        max_bytes: MAX_BODY_BYTES as u32,
    })
}

/// Builds the viewer-neutral `room_doc.updated` sync event payload for an alive room.
pub(crate) fn sync_payload(
    conn: &Connection,
    app: &AppState,
    room_id: i64,
) -> campfire_db::Result<Option<api::RoomDocUpdated>> {
    let Some(doc) = RoomDoc::find_alive(conn, room_id)? else {
        return Ok(None);
    };
    let body_html = render_markdown(conn, &doc.body)?;
    let updated_by = match doc.updated_by_id {
        Some(id) => User::find_by_id(conn, id)?.map(|user| author_dto(&user, &app.secrets)),
        None => None,
    };
    Ok(Some(api::RoomDocUpdated {
        room_id: doc.room_id,
        version: doc.version,
        body: doc.body,
        body_html,
        updated_by,
        updated_at: doc.updated_at.map(dto::time),
    }))
}

async fn show_doc(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let id = room_id(c)?;
    let viewer = concerns::require_current_user(c)?.clone();
    let secrets = c.app().secrets.clone();
    let doc = c
        .app()
        .db
        .read(move |conn| {
            let access = room_access(conn, viewer.id, id)?;
            if matches!(access, Access::NotFound) {
                return Ok(None);
            }
            let can_edit = can_edit_for(&viewer, &access);
            let doc = RoomDoc::find(conn, id)?;
            doc_dto(conn, &secrets, doc, can_edit).map(Some)
        })
        .await
        .map_err(db_error)?
        .ok_or(Error::NotFound)?;
    c.json(StatusCode::OK, &doc)
}

enum SaveResponse {
    NotFound,
    Forbidden,
    Saved(RoomDoc),
    Conflict(RoomDoc),
    Invalid(campfire_db::Errors),
}

async fn update_doc(c: &mut Ctx) -> Result {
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
    let id = room_id(c)?;
    let input: api::UpdateRoomDoc = body(c).await?;
    let secrets = c.app().secrets.clone();
    let response = c
        .app()
        .db
        .write(move |tx| {
            let access = room_access(tx.conn(), viewer.id, id)?;
            match access {
                Access::NotFound => return Ok(SaveResponse::NotFound),
                Access::OpenPreview => return Ok(SaveResponse::Forbidden),
                Access::Member => {}
            }
            match RoomDoc::update(tx, id, Some(viewer.id), &input.body, input.base_version)? {
                UpdateOutcome::Saved { doc, .. } => Ok(SaveResponse::Saved(doc)),
                UpdateOutcome::Conflict { current } => Ok(SaveResponse::Conflict(current)),
                UpdateOutcome::Invalid(errors) => Ok(SaveResponse::Invalid(errors)),
            }
        })
        .await
        .map_err(db_error)?;
    match response {
        SaveResponse::NotFound => Err(Error::NotFound),
        SaveResponse::Forbidden => Err(fail(
            c,
            api::ApiError::Forbidden {
                message: "Join this channel to edit its doc".into(),
            },
        )),
        SaveResponse::Saved(doc) => {
            let dto = c
                .app()
                .db
                .read(move |conn| doc_dto(conn, &secrets, doc, true))
                .await
                .map_err(db_error)?;
            c.json(StatusCode::OK, &dto)
        }
        SaveResponse::Conflict(current) => {
            let dto = c
                .app()
                .db
                .read(move |conn| doc_dto(conn, &secrets, current, true))
                .await
                .map_err(db_error)?;
            Err(fail(
                c,
                api::ApiError::DocConflict {
                    message: format!("The doc was updated to version {}.", dto.version),
                    doc: Box::new(dto),
                },
            ))
        }
        SaveResponse::Invalid(errors) => Err(fail(
            c,
            record_invalid(&errors, &[("base_version", "baseVersion")]),
        )),
    }
}

fn parse_positive_i64(c: &mut Ctx, key: &str, wire_field: &str) -> Result<Option<i64>> {
    match c.param_str(key).filter(|raw| !raw.is_empty()) {
        None => Ok(None),
        Some(raw) => match raw.parse::<i64>() {
            Ok(value) if value > 0 => Ok(Some(value)),
            _ => Err(fail(
                c,
                validation(wire_field, "must be a positive integer"),
            )),
        },
    }
}

async fn index_versions(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let id = room_id(c)?;
    let before_version = match parse_positive_i64(c, "beforeVersion", "beforeVersion")? {
        Some(version) => Some(version),
        None => parse_positive_i64(c, "before_version", "beforeVersion")?,
    };
    let limit = match parse_positive_i64(c, "limit", "limit")? {
        None => SPA_DEFAULT_VERSIONS_LIMIT,
        Some(raw) => (raw as usize).clamp(1, SPA_MAX_VERSIONS_LIMIT),
    };
    let viewer = concerns::require_current_user(c)?.clone();
    let secrets = c.app().secrets.clone();
    let list = c
        .app()
        .db
        .read(move |conn| {
            if matches!(room_access(conn, viewer.id, id)?, Access::NotFound) {
                return Ok(None);
            }
            let page = RoomDoc::versions(conn, id, before_version, limit)?;
            let authors = load_authors(
                conn,
                &secrets,
                page.versions.iter().filter_map(|version| version.author_id),
            )?;
            let icons =
                campfire_app::icons::shared_icons(conn).map_err(campfire_db::Error::Other)?;
            let mut versions = Vec::with_capacity(page.versions.len());
            for row in page.versions {
                let body_html = render_markdown_with_icons(&row.body, &icons);
                let author = row.author_id.and_then(|uid| authors.get(&uid).cloned());
                versions.push(api::RoomDocVersion {
                    version: row.version,
                    body: row.body,
                    body_html,
                    author,
                    created_at: dto::time(row.created_at),
                });
            }
            Ok(Some(api::RoomDocVersionList {
                room_id: id,
                versions,
                has_more: page.has_more,
                next_before_version: page.next_before_version,
            }))
        })
        .await
        .map_err(db_error)?
        .ok_or(Error::NotFound)?;
    c.json(StatusCode::OK, &list)
}
