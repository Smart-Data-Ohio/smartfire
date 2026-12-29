//! Format-independent writes shared by the classic room forms and the JSON API.
use crate::app::AppCtx;
use crate::controllers::presenters::page::db_error;
use campfire_db::{OpenRoomGrants, Room, RoomType, User};
use campfire_kit::{Ctx, Result};
use std::collections::HashSet;

pub struct RoomChanges {
    pub name: Option<Option<String>>,
    pub icon: Option<Option<String>>,
    pub topic: Option<Option<String>>,
    pub voice_bitrate: Option<Option<i64>>,
    pub voice_user_limit: Option<Option<i64>>,
    pub posting_mode: Option<campfire_db::PostingMode>,
}

pub enum RoomTypeUpdate {
    Keep,
    Set(RoomType),
    /// Keep or convert to `Open` without automatically adding non-members.
    SetOpenKeepMembers,
    KeepClosed,
}

pub async fn create(
    c: &Ctx,
    kind: RoomType,
    name: Option<String>,
    icon: Option<String>,
    creator: i64,
    grantee_ids: Vec<i64>,
) -> campfire_db::Result<Room> {
    c.app()
        .db
        .write(move |tx| {
            let grantees = if kind == RoomType::Open {
                vec![creator]
            } else {
                super::existing_user_ids(tx.conn(), &grantee_ids)?
            };
            Room::create_for_with_icon(
                tx,
                kind,
                name.as_deref(),
                icon.as_deref(),
                creator,
                &grantees,
                crate::rich_text::room_icon_resolves,
            )
        })
        .await
}

pub async fn update(
    c: &Ctx,
    room: Room,
    name: Option<Option<String>>,
    icon: Option<Option<String>>,
    kind: Option<RoomType>,
) -> campfire_db::Result<Room> {
    update_with_topic(
        c,
        room,
        RoomChanges {
            name,
            icon,
            topic: None,
            voice_bitrate: None,
            voice_user_limit: None,
            posting_mode: None,
        },
        kind.map_or(RoomTypeUpdate::Keep, RoomTypeUpdate::Set),
    )
    .await
}

pub async fn update_with_topic(
    c: &Ctx,
    room: Room,
    changes: RoomChanges,
    type_update: RoomTypeUpdate,
) -> campfire_db::Result<Room> {
    c.app()
        .db
        .write(move |tx| {
            let mut room = Room::find(tx.conn(), room.id)?;
            let (kind, open_grants) = match type_update {
                RoomTypeUpdate::Keep => (None, OpenRoomGrants::AfterCommit),
                RoomTypeUpdate::Set(kind) => (Some(kind), OpenRoomGrants::AfterCommit),
                RoomTypeUpdate::SetOpenKeepMembers => {
                    (Some(RoomType::Open), OpenRoomGrants::Explicit)
                }
                RoomTypeUpdate::KeepClosed if room.room_type == RoomType::Closed => {
                    (None, OpenRoomGrants::AfterCommit)
                }
                RoomTypeUpdate::KeepClosed => {
                    let mut errors = campfire_db::Errors::default();
                    errors.add("user_ids", "is required");
                    return Err(campfire_db::Error::RecordInvalid(errors));
                }
            };
            room.update_with_icon_and_grants(
                tx,
                changes.name.as_ref().map(|n| n.as_deref()),
                kind,
                changes.icon.as_ref().map(|i| i.as_deref()),
                open_grants,
                crate::rich_text::room_icon_resolves,
            )?;
            if let Some(topic) = changes.topic {
                room.update_topic(tx, topic.as_deref())?;
            }
            if let Some(bitrate) = changes.voice_bitrate {
                room.update_voice_bitrate(tx, bitrate)?;
            }
            if let Some(limit) = changes.voice_user_limit {
                room.update_voice_user_limit(tx, limit)?;
            }
            if let Some(mode) = changes.posting_mode {
                room.update_posting_mode(tx, mode)?;
            }
            Ok(room)
        })
        .await
}

pub async fn revise_members(c: &Ctx, room: &Room, grantee_ids: Vec<i64>) -> Result<()> {
    let revised = room.clone();
    let changes = c
        .app()
        .db
        .write(move |tx| {
            let before = revised.user_ids(tx.conn())?;
            let granted = super::existing_user_ids(tx.conn(), &grantee_ids)?;
            let grantee_ids: HashSet<i64> = grantee_ids.into_iter().collect();
            let revoked: Vec<i64> = before
                .iter()
                .copied()
                .filter(|id| !grantee_ids.contains(id))
                .collect();
            revised.revise(tx, &granted, &revoked)?;
            let after = revised.user_ids(tx.conn())?;
            let granted: Vec<_> = after
                .into_iter()
                .filter(|id| !before.contains(id))
                .collect();
            if granted.is_empty() && revoked.is_empty() {
                return Ok(None);
            }
            let users = User::where_ids(
                tx.conn(),
                &granted.iter().chain(&revoked).copied().collect::<Vec<_>>(),
            )?;
            let names = |ids: &[i64]| {
                ids.iter()
                    .filter_map(|id| {
                        users
                            .iter()
                            .find(|user| user.id == *id)
                            .map(|user| user.display_name().to_owned())
                    })
                    .collect::<Vec<_>>()
            };
            Ok(Some(
                serde_json::json!({"granted":names(&granted),"revoked":names(&revoked)}),
            ))
        })
        .await
        .map_err(db_error)?;
    if let Some(changes) = changes {
        super::audit_room(c, room, "room.membership.change", changes).await?;
    }
    Ok(())
}
