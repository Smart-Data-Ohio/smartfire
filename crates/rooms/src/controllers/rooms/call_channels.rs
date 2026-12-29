//! `Rooms::VoicesController` / `Rooms::StagesController`. Membership and call
//! callbacks remain in the existing domain; Stage edits use one immediate transaction.
use super::existing_user_ids;
use crate::controllers::presenters::{Presenter, page::db_error};
use crate::{app::AppCtx, concerns::require_current_user};
use campfire_db::models::audit_log::{AuditLog, Context, NewAuditLog};
use campfire_db::{CachedStatements, Membership, Room, RoomType, StageRole, User};
use campfire_kit::{Ctx, Result, StatusCode};
use campfire_presentation::helpers::IconSource;
use serde_json::json;
use std::collections::HashSet;

type CreateOutcome = std::result::Result<Room, (Option<String>, Option<String>)>;
type UpdateOutcome = std::result::Result<Room, (Room, Vec<String>)>;

fn audit_context(c: &Ctx) -> Result<Context> {
    Ok(Context {
        actor: Some(require_current_user(c)?.into()),
        ip_address: Some(c.request.remote_ip()?.to_string()),
        user_agent: c.request.user_agent().map(str::to_string),
    })
}
fn valid_icon(conn: &campfire_db::Connection, app: &crate::app::App, icon: Option<&str>) -> bool {
    icon.is_none_or(|name| {
        Presenter::new(conn, app, None)
            .resolve_avatar_icon(name)
            .is_some()
    })
}

pub async fn create_room(
    c: &Ctx,
    kind: RoomType,
    name: Option<String>,
    icon: Option<String>,
    grantees: Vec<i64>,
) -> Result<CreateOutcome> {
    let creator = require_current_user(c)?.id;
    let app = c.app().clone();
    let audit = audit_context(c)?;
    c.app()
        .db
        .write(move |tx| {
            if !valid_icon(tx.conn(), &app, icon.as_deref()) {
                return Ok(Err((name, icon)));
            }
            let ids = existing_user_ids(tx.conn(), &grantees)?;
            let mut room = Room::create_for(tx, kind, name.as_deref(), creator, &ids)?;
            if icon.is_some() {
                tx.conn().execute_cached(
                    "UPDATE rooms SET icon_name=? WHERE id=?",
                    rusqlite::params![icon, room.id],
                )?;
                room.reload(tx.conn())?;
            }
            AuditLog::record(
                tx,
                NewAuditLog {
                    action: "room.create".into(),
                    target: Some((&room).into()),
                    changes: Some(json!({"name":room.name})),
                    ..Default::default()
                },
                &audit,
            )?;
            Ok(Ok(room))
        })
        .await
        .map_err(db_error)
}

pub async fn update_room(
    c: &Ctx,
    room: Room,
    name: Option<Option<String>>,
    icon: Option<Option<String>>,
    ids: Vec<i64>,
    has_remaining_ids: bool,
    blank_only: bool,
) -> Result<UpdateOutcome> {
    update_room_with_topic(
        c,
        room,
        super::operations::RoomChanges {
            name,
            icon,
            topic: None,
            voice_bitrate: None,
            voice_user_limit: None,
            posting_mode: None,
        },
        Some(ids),
        has_remaining_ids,
        blank_only,
    )
    .await
}

pub async fn update_room_with_topic(
    c: &Ctx,
    room: Room,
    changes: super::operations::RoomChanges,
    ids: Option<Vec<i64>>,
    has_remaining_ids: bool,
    blank_only: bool,
) -> Result<UpdateOutcome> {
    let super::operations::RoomChanges {
        name,
        icon,
        topic,
        voice_bitrate,
        voice_user_limit,
        posting_mode,
    } = changes;
    let ids: Option<HashSet<i64>> = ids.map(|ids| ids.into_iter().collect());
    let app = c.app().clone();
    let audit = audit_context(c)?;
    c.app().db.write(move |tx| {
        let mut room=Room::find(tx.conn(),room.id)?;
        // Re-read the hosts under the same immediate transaction as the revision.
        if let Some(ids) = &ids && room.stage() && has_remaining_ids {
            let hosts:Vec<_>=Membership::for_room(tx.conn(),room.id)?.into_iter().filter(|m|m.stage_role==Some(StageRole::Host)).collect();
            if !hosts.iter().any(|m|ids.contains(&m.user_id)) && let Some(removed)=hosts.iter().find(|m|!ids.contains(&m.user_id)) {
                let user=User::find(tx.conn(),removed.user_id)?;
                return Ok(Err((room,vec![format!("Promote another host before removing {}",user.display_name())])));
            }
        }
        let preview_icon=icon.as_ref().unwrap_or(&room.icon_name);
        if preview_icon != &room.icon_name && !valid_icon(tx.conn(),&app,preview_icon.as_deref()) {
            if let Some(name)=name {room.name=name;}
            room.icon_name=preview_icon.clone();
            return Ok(Err((room,vec!["Icon name is not a known icon".into()])));
        }
        room.update(tx,name.as_ref().map(|n|n.as_deref()),None)?;
        if let Some(icon)=icon && icon != room.icon_name {tx.conn().execute_cached("UPDATE rooms SET icon_name=?,updated_at=? WHERE id=?",rusqlite::params![icon,tx.now(),room.id])?;room.reload(tx.conn())?;}
        if let Some(topic)=topic { room.update_topic(tx,topic.as_deref())?; }
        if let Some(bitrate)=voice_bitrate { room.update_voice_bitrate(tx,bitrate)?; }
        if let Some(limit)=voice_user_limit { room.update_voice_user_limit(tx,limit)?; }
        if let Some(mode)=posting_mode { room.update_posting_mode(tx,mode)?; }
        let Some(ids) = ids else { return Ok(Ok(room)); };
        let before=room.user_ids(tx.conn())?;
        let granted=existing_user_ids(tx.conn(),&ids.iter().copied().collect::<Vec<_>>())?;
        let revoked:Vec<_>=before.iter().filter(|id|!blank_only && !ids.contains(*id)).copied().collect();
        room.revise(tx,&granted,&revoked)?;
        if room.stage() {tx.conn().execute_cached("UPDATE memberships SET stage_role='listener' WHERE room_id=? AND stage_role IS NULL",[room.id])?;}
        let after=room.user_ids(tx.conn())?;
        let added:Vec<_>=after.iter().filter(|id|!before.contains(id)).copied().collect();
        let removed:Vec<_>=before.iter().filter(|id|!after.contains(id)).copied().collect();
        if !added.is_empty() || !removed.is_empty() {
            let names=|ids:&[i64]| -> campfire_db::Result<Vec<String>> {Ok(User::where_ids(tx.conn(),ids)?.into_iter().map(|u|u.display_name().to_owned()).collect())};
            AuditLog::record(tx,NewAuditLog{action:"room.membership.change".into(),target:Some((&room).into()),changes:Some(json!({"granted":names(&added)?,"revoked":names(&removed)?})),..Default::default()},&audit)?;
        }
        Ok(Ok(room))
    }).await.map_err(db_error)
}

pub async fn broadcast(c: &Ctx, room: &Room, _update: bool) -> Result<()> {
    let (app, room) = (c.app().clone(), room.clone());
    c.app()
        .db
        .read(move |conn| {
            for membership in room.memberships(conn)? {
                app.broadcasts.sync_membership_row(membership.id);
            }
            Ok(())
        })
        .await
        .map_err(db_error)
}

/// Generic `/rooms/:id` deletion of a voice/stage channel delegates to WS8a's
/// existing room-deletion seam so call grants and streams end synchronously.
pub async fn destroy(c: &mut Ctx, room: Room) -> Result {
    destroy_operation(c, &room).await?;
    let json_response = *c
        .respond_to(&[&campfire_kit::format::HTML, &campfire_kit::format::JSON])?
        == campfire_kit::format::JSON;
    if json_response {
        c.json(StatusCode::OK, &json!({"deleted":true,"room_id":room.id}))
    } else {
        let root = c.url_for(&campfire_routes::root());
        let notice = room
            .name
            .filter(|n| !campfire_richtext::ruby::is_blank(n))
            .map(|n| format!("Deleted #{n}"));
        c.redirect_to_with(
            &root,
            campfire_kit::Redirect {
                notice,
                ..Default::default()
            },
        )
    }
}

pub async fn destroy_operation(c: &Ctx, room: &Room) -> Result<()> {
    let audit = audit_context(c)?;
    let config = campfire_db::models::room_delete::HuddleConfig {
        api_secret: c.app().config.huddle.api_secret.clone(),
        admin_configured: c.app().config.huddle.admin_configured(),
    };
    let deleted = room.clone();
    c.app()
        .db
        .write(move |tx| campfire_db::models::room_delete::begin_destroy(tx, &deleted, &config))
        .await
        .map_err(db_error)?;
    // RoomsController#destroy audits after its marking transaction commits.
    // An unavailable audit sink must not resurrect a deleted call room.
    let deleted = room.clone();
    c.app()
        .db
        .write(move |tx| {
            AuditLog::record(
                tx,
                NewAuditLog {
                    action: "room.destroy".into(),
                    target: Some((&deleted).into()),
                    target_label: deleted.name.clone(),
                    changes: Some(json!({"name":deleted.name})),
                    ..Default::default()
                },
                &audit,
            )?;
            Ok(())
        })
        .await
        .map_err(db_error)?;
    c.app().broadcasts.room_remove(room);
    Ok(())
}
