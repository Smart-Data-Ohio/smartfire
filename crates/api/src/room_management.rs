//! Facts and writes behind the classic room management forms.
use std::collections::{BTreeMap, BTreeSet};

use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::audit_log::{AuditLog, Context, NewAuditLog};
use campfire_db::{
    Account, CachedStatements, CreateRoomOptions, Membership, OpenRoomGrants, Room, RoomType, User,
};
use campfire_kit::{Ctx, Error, Param, Result, StatusCode};
use campfire_presentation::helpers::IconSource;
use campfire_rooms::controllers::rooms::{
    self, boards, call_channels, closeds, directs, opens, operations,
};
use campfire_runtime::concerns::require_current_user;
use campfire_runtime::context::db_error;
use campfire_runtime::presenters::{Presenter, accounts};
use rusqlite::OptionalExtension;

use crate::{
    dto,
    endpoints::{before_actions, body, now, set_room},
    error::{fail, validation},
};

endpoint!(new => new_form);
endpoint!(edit => edit_form);
endpoint!(create => create_room);
endpoint!(update => update_room);
endpoint!(destroy => destroy_room);
endpoint!(leave => leave_room);

fn room_type(kind: api::RoomKind) -> RoomType {
    match kind {
        api::RoomKind::Open => RoomType::Open,
        api::RoomKind::Closed => RoomType::Closed,
        api::RoomKind::Direct => RoomType::Direct,
        api::RoomKind::Voice => RoomType::Voice,
        api::RoomKind::Stage => RoomType::Stage,
        api::RoomKind::Board => RoomType::Board,
    }
}

fn query_kind(c: &mut Ctx) -> Result<api::RoomKind> {
    match c.param("type").and_then(Param::as_str) {
        Some("open") => Ok(api::RoomKind::Open),
        Some("closed") => Ok(api::RoomKind::Closed),
        Some("direct") => Ok(api::RoomKind::Direct),
        Some("voice") => Ok(api::RoomKind::Voice),
        Some("stage") => Ok(api::RoomKind::Stage),
        Some("board") => Ok(api::RoomKind::Board),
        _ => Err(fail(c, validation("type", "must be a supported room type"))),
    }
}

async fn new_form(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let kind = query_kind(c)?;
    if kind != api::RoomKind::Direct {
        rooms::ensure_permission_to_create_rooms(c).await?;
    }
    let form = form(c, kind, None).await?;
    c.json(StatusCode::OK, &form)
}

async fn edit_form(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    let form = form(c, dto::room_kind(room.room_type), Some(room)).await?;
    c.json(StatusCode::OK, &form)
}

async fn form(c: &Ctx, kind: api::RoomKind, room: Option<Room>) -> Result<api::RoomForm> {
    let viewer = require_current_user(c)?.clone();
    let secrets = c.app().secrets.clone();
    let now = now(c);
    c.app()
        .db
        .read(move |conn| {
            let restricted = Account::first(conn)?
                .is_some_and(|a| a.settings().restrict_room_creation_to_administrators());
            let can_create = viewer.is_administrator() || !restricted;
            let allowed_types = if can_create {
                vec![
                    api::RoomKind::Open,
                    api::RoomKind::Closed,
                    api::RoomKind::Direct,
                    api::RoomKind::Voice,
                    api::RoomKind::Stage,
                    api::RoomKind::Board,
                ]
            } else {
                vec![api::RoomKind::Direct]
            };
            let active = User::active_ordered(conn)?;
            let member_ids = room
                .as_ref()
                .map(|r| r.user_ids(conn))
                .transpose()?
                .unwrap_or_default();
            let group_capable = room
                .as_ref()
                .map(|r| r.direct_group_capable(conn))
                .transpose()?
                .unwrap_or(false);
            let can_administer = room
                .as_ref()
                .is_none_or(|r| viewer.can_administer(Some(r.creator_id), false));
            let can_submit = if kind == api::RoomKind::Direct {
                room.is_none() || group_capable
            } else {
                can_administer
            };
            let can_delete = room.is_some()
                && if kind == api::RoomKind::Direct {
                    !group_capable || viewer.is_administrator()
                } else {
                    can_administer
                };
            let can_leave = room.is_some();
            let conversion_types = if room.is_some()
                && can_administer
                && matches!(kind, api::RoomKind::Open | api::RoomKind::Closed)
            {
                vec![api::RoomKind::Open, api::RoomKind::Closed]
            } else {
                Vec::new()
            };
            let open_eligible: Option<BTreeSet<i64>> = (room.is_none()
                && kind == api::RoomKind::Open)
                .then(|| {
                    let active_ids: Vec<i64> = active.iter().map(|u| u.id).collect();
                    Room::filter_active_open_room_user_ids(conn, &active_ids)
                        .map(|ids| ids.into_iter().collect())
                })
                .transpose()?;
            let mut candidate_ids: Vec<i64> = active
                .iter()
                .filter(|u| match &open_eligible {
                    Some(eligible) => eligible.contains(&u.id),
                    None => {
                        kind != api::RoomKind::Direct
                            || if room.is_some() {
                                !member_ids.contains(&u.id)
                            } else {
                                u.id != viewer.id
                            }
                    }
                })
                .map(|u| u.id)
                .collect();
            if room.is_none() && kind == api::RoomKind::Direct {
                let stars = viewer.starred_ids_among(conn, &candidate_ids)?;
                candidate_ids.sort_by_key(|id| !stars.contains(id));
            }
            let user_ids = if room.is_some() {
                active
                    .iter()
                    .filter(|u| member_ids.contains(&u.id))
                    .map(|u| u.id)
                    .collect()
            } else if kind == api::RoomKind::Direct {
                Vec::new()
            } else {
                vec![viewer.id]
            };
            let display_member_ids = if kind == api::RoomKind::Direct && room.is_some() {
                member_ids
                    .iter()
                    .copied()
                    .filter(|id| member_ids.len() == 1 || *id != viewer.id)
                    .collect()
            } else {
                Vec::new()
            };
            let (name, icon_name, display_name) = match &room {
                Some(room) => (
                    room.name.clone(),
                    room.icon_name.clone(),
                    accounts::room_display_name(conn, room, &viewer)?,
                ),
                None => {
                    let name = match kind {
                        api::RoomKind::Voice => "New voice channel",
                        api::RoomKind::Stage => "New stage channel",
                        api::RoomKind::Board => "New board",
                        api::RoomKind::Direct => "",
                        _ => "New room",
                    };
                    (
                        (kind != api::RoomKind::Direct).then(|| name.to_string()),
                        None,
                        name.to_string(),
                    )
                }
            };
            let stage_roles = if kind == api::RoomKind::Stage {
                if let Some(room) = &room {
                    Membership::for_room(conn, room.id)?
                        .into_iter()
                        .filter_map(|m| {
                            m.stage_role.map(|role| api::RoomFormStageRole {
                                user_id: m.user_id,
                                role: match role {
                                    campfire_db::StageRole::Host => api::StageRole::Host,
                                    campfire_db::StageRole::Speaker => api::StageRole::Speaker,
                                    campfire_db::StageRole::Listener => api::StageRole::Listener,
                                },
                            })
                        })
                        .collect()
                } else {
                    vec![api::RoomFormStageRole {
                        user_id: viewer.id,
                        role: api::StageRole::Host,
                    }]
                }
            } else {
                Vec::new()
            };
            let users = dto::users(
                conn,
                &secrets,
                candidate_ids
                    .iter()
                    .chain(&member_ids)
                    .chain(&user_ids)
                    .copied(),
                now,
            )?;
            Ok(api::RoomForm {
                kind,
                room_id: room.as_ref().map(|r| r.id),
                name,
                icon_name,
                display_name,
                user_ids,
                member_ids,
                candidate_ids,
                display_member_ids,
                users,
                allowed_types,
                conversion_types,
                can_submit,
                can_delete,
                can_leave,
                group_capable,
                default_involvement: if kind == api::RoomKind::Direct {
                    api::Involvement::Everything
                } else {
                    api::Involvement::Mentions
                },
                stage_roles,
                topic: room.as_ref().and_then(|room| room.topic.clone()),
                voice_bitrate: room.as_ref().and_then(|room| room.voice_bitrate),
                voice_user_limit: room.as_ref().and_then(|room| room.voice_user_limit),
            })
        })
        .await
        .map_err(db_error)
}

struct CreateFields {
    kind: api::RoomKind,
    name: Option<String>,
    icon: Option<String>,
    user_ids: Vec<i64>,
    add_everyone: Option<bool>,
}

fn create_fields(input: api::CreateRoom) -> CreateFields {
    match input {
        api::CreateRoom::Open {
            name,
            icon_name,
            user_ids,
            add_everyone,
            ..
        } => CreateFields {
            kind: api::RoomKind::Open,
            name,
            icon: icon_name,
            user_ids,
            add_everyone,
        },
        api::CreateRoom::Closed {
            name,
            icon_name,
            user_ids,
            ..
        } => CreateFields {
            kind: api::RoomKind::Closed,
            name,
            icon: icon_name,
            user_ids,
            add_everyone: None,
        },
        api::CreateRoom::Voice {
            name,
            icon_name,
            user_ids,
            ..
        } => CreateFields {
            kind: api::RoomKind::Voice,
            name,
            icon: icon_name,
            user_ids,
            add_everyone: None,
        },
        api::CreateRoom::Stage {
            name,
            icon_name,
            user_ids,
            ..
        } => CreateFields {
            kind: api::RoomKind::Stage,
            name,
            icon: icon_name,
            user_ids,
            add_everyone: None,
        },
        api::CreateRoom::Board {
            name,
            icon_name,
            user_ids,
            ..
        } => CreateFields {
            kind: api::RoomKind::Board,
            name,
            icon: icon_name,
            user_ids,
            add_everyone: None,
        },
    }
}

fn room_kind_name(kind: api::RoomKind) -> &'static str {
    match kind {
        api::RoomKind::Open => "open",
        api::RoomKind::Closed => "closed",
        api::RoomKind::Direct => "direct",
        api::RoomKind::Voice => "voice",
        api::RoomKind::Stage => "stage",
        api::RoomKind::Board => "board",
    }
}

fn open_explicit_grantees(
    conn: &campfire_db::Connection,
    creator: i64,
    ids: &[i64],
) -> campfire_db::Result<Vec<i64>> {
    let mut grantees = vec![creator];
    for id in Room::filter_active_open_room_user_ids(conn, ids)? {
        if !grantees.contains(&id) {
            grantees.push(id);
        }
    }
    Ok(grantees)
}

fn normalized_open_user_ids(creator: i64, ids: &[i64]) -> BTreeSet<i64> {
    let mut normalized = BTreeSet::from([creator]);
    normalized.extend(ids.iter().copied());
    normalized
}

fn create_audit_details(room: &Room, fields: &CreateFields) -> serde_json::Value {
    let kind = room_kind_name(fields.kind);
    if fields.kind == api::RoomKind::Open {
        if fields.add_everyone == Some(true) {
            serde_json::json!({
                "name": room.name,
                "type": kind,
                "add_everyone": true,
            })
        } else {
            let user_ids: Vec<i64> = normalized_open_user_ids(room.creator_id, &fields.user_ids)
                .into_iter()
                .collect();
            serde_json::json!({
                "name": room.name,
                "type": kind,
                "add_everyone": false,
                "user_ids": user_ids,
            })
        }
    } else {
        serde_json::json!({
            "name": room.name,
            "type": kind,
        })
    }
}

fn recorded_create_audit_details(
    conn: &campfire_db::Connection,
    room_id: i64,
) -> campfire_db::Result<Option<serde_json::Value>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT details FROM audit_logs WHERE action='room.create' AND target_type='Room' AND target_id=? ORDER BY id ASC LIMIT 1",
            [room_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok()))
}

fn recorded_type_matches(details: &serde_json::Value, expected: api::RoomKind) -> bool {
    match details.get("type") {
        Some(serde_json::Value::String(recorded)) => recorded == room_kind_name(expected),
        Some(_) => false,
        None => true,
    }
}

fn open_replay_matches_recorded_request(
    details: Option<&serde_json::Value>,
    room: &Room,
    add_everyone: Option<bool>,
    user_ids: &[i64],
) -> bool {
    let Some(details) = details else {
        return false;
    };
    if !recorded_type_matches(details, api::RoomKind::Open) {
        return false;
    }
    match details.get("add_everyone") {
        Some(serde_json::Value::Bool(true)) => add_everyone == Some(true),
        Some(serde_json::Value::Bool(false)) => {
            if add_everyone == Some(true) {
                return false;
            }
            let Some(recorded) = details
                .get("user_ids")
                .and_then(serde_json::Value::as_array)
                .and_then(|ids| {
                    ids.iter()
                        .map(serde_json::Value::as_i64)
                        .collect::<Option<BTreeSet<i64>>>()
                })
            else {
                return false;
            };
            recorded == normalized_open_user_ids(room.creator_id, user_ids)
        }
        Some(_) => false,
        // Pre-deploy open rooms wrote `{"name": ...}` without `add_everyone` and granted
        // everyone. Accept a pre-deploy field-less retry or explicit `addEveryone: true`, while
        // rejecting explicit `addEveryone: false` or non-empty `userIds`.
        None => match add_everyone {
            Some(true) | None => user_ids.is_empty(),
            Some(false) => false,
        },
    }
}

type UpdateFields = (
    api::RoomKind,
    Option<Option<String>>,
    Option<Option<String>>,
    Option<Vec<i64>>,
    Option<Option<String>>,
    Option<Option<i64>>,
    Option<Option<i64>>,
);

fn update_fields(input: api::UpdateRoom) -> UpdateFields {
    match input {
        api::UpdateRoom::Open {
            name,
            icon_name,
            topic,
            voice_bitrate,
            voice_user_limit,
        } => (
            api::RoomKind::Open,
            name,
            icon_name,
            None,
            topic,
            voice_bitrate,
            voice_user_limit,
        ),
        api::UpdateRoom::Closed {
            name,
            icon_name,
            user_ids,
            topic,
            voice_bitrate,
            voice_user_limit,
        } => (
            api::RoomKind::Closed,
            name,
            icon_name,
            user_ids,
            topic,
            voice_bitrate,
            voice_user_limit,
        ),
        api::UpdateRoom::Voice {
            name,
            icon_name,
            user_ids,
            topic,
            voice_bitrate,
            voice_user_limit,
        } => (
            api::RoomKind::Voice,
            name,
            icon_name,
            user_ids,
            topic,
            voice_bitrate,
            voice_user_limit,
        ),
        api::UpdateRoom::Stage {
            name,
            icon_name,
            user_ids,
            topic,
            voice_bitrate,
            voice_user_limit,
        } => (
            api::RoomKind::Stage,
            name,
            icon_name,
            user_ids,
            topic,
            voice_bitrate,
            voice_user_limit,
        ),
        api::UpdateRoom::Board {
            name,
            icon_name,
            user_ids,
            topic,
            voice_bitrate,
            voice_user_limit,
        } => (
            api::RoomKind::Board,
            name,
            icon_name,
            user_ids,
            topic,
            voice_bitrate,
            voice_user_limit,
        ),
    }
}

// Call forms use String#empty? after normalization rather than Active Support presence.
fn call_icon(icon: Option<String>) -> Option<String> {
    let value = icon.unwrap_or_default();
    let value = campfire_richtext::ruby::strip(&value).trim_matches(':');
    let value = campfire_richtext::ruby::strip(value).to_lowercase();
    (!value.is_empty()).then_some(value)
}

fn call_invalid(c: &mut Ctx, messages: Vec<String>) -> Error {
    let field = if messages
        .iter()
        .all(|m| m == "Icon name is not a known icon")
    {
        "iconName"
    } else {
        "userIds"
    };
    let fields = BTreeMap::from([(
        field.into(),
        messages
            .iter()
            .map(|m| m.strip_prefix("Icon name ").unwrap_or(m).to_string())
            .collect(),
    )]);
    fail(
        c,
        api::ApiError::Validation {
            message: messages.join(", "),
            fields,
        },
    )
}

async fn replay_creation(c: &mut Ctx, room: Room, input: api::CreateRoom) -> Result {
    let fields = create_fields(input);
    let icon = if matches!(fields.kind, api::RoomKind::Voice | api::RoomKind::Stage) {
        call_icon(fields.icon)
    } else {
        Room::normalize_icon_name(fields.icon.as_deref())
    };
    // The key stores no original parameters, so edits can make a retry conflict with the
    // current room. Creation preserves names verbatim, including null and whitespace.
    if room.room_type != room_type(fields.kind)
        || room.name != fields.name
        || room.icon_name != icon
    {
        return Err(creation_conflict(c));
    }
    let existing = room.clone();
    let matches = c
        .app()
        .db
        .read(move |conn| {
            let details = recorded_create_audit_details(conn, existing.id)?;
            if fields.kind == api::RoomKind::Open {
                return Ok(open_replay_matches_recorded_request(
                    details.as_ref(),
                    &existing,
                    fields.add_everyone,
                    &fields.user_ids,
                ));
            }
            if let Some(details) = details.as_ref()
                && !recorded_type_matches(details, fields.kind)
            {
                return Ok(false);
            }
            let mut requested: BTreeSet<_> = User::where_ids(conn, &fields.user_ids)?
                .into_iter()
                .map(|user| user.id)
                .collect();
            if fields.kind == api::RoomKind::Stage {
                requested.insert(existing.creator_id);
            }
            Ok(requested == existing.user_ids(conn)?.into_iter().collect())
        })
        .await
        .map_err(db_error)?;
    if !matches {
        return Err(creation_conflict(c));
    }
    c.json(StatusCode::OK, &mutation(c, room).await?)
}

fn creation_conflict(c: &mut Ctx) -> Error {
    fail(
        c,
        api::ApiError::Conflict {
            message: "clientRoomId was already used with different room parameters".into(),
        },
    )
}

async fn create_room(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    rooms::ensure_permission_to_create_rooms(c).await?;
    let input: api::CreateRoom = body(c).await?;
    let key = input.client_room_id().trim().to_string();
    if key.is_empty() {
        return Err(fail(c, validation("clientRoomId", "can't be blank")));
    }
    if key.chars().count() > crate::boards::CLIENT_POST_ID_LIMIT {
        return Err(fail(
            c,
            validation("clientRoomId", "is too long (maximum is 255 characters)"),
        ));
    }
    let creator = require_current_user(c)?.id;
    let lookup = key.clone();
    let duplicate = c
        .app()
        .db
        .read(move |conn| Room::find_by_creation_key(conn, creator, &lookup))
        .await
        .map_err(db_error)?;
    if let Some(room) = duplicate {
        return replay_creation(c, room, input).await;
    }
    #[cfg(feature = "test-support")]
    crate::test_hooks::after_duplicate_check(&key).await;
    let fields = create_fields(input.clone());
    Room::validate_name(fields.name.as_deref(), None).map_err(db_error)?;
    let app = c.app().clone();
    let audit = Context {
        actor: Some(require_current_user(c)?.into()),
        ip_address: Some(c.request.remote_ip()?.to_string()),
        user_agent: c.request.user_agent().map(str::to_string),
    };
    let lookup = key.clone();
    let created = c
        .app()
        .db
        .write(move |tx| {
            // The immediate write transaction repeats the lookup before any grants or callbacks.
            if let Some(room) = Room::find_by_creation_key(tx.conn(), creator, &key)? {
                return Ok((room, false));
            }
            let (grantees, open_grants) = if fields.kind == api::RoomKind::Open {
                if fields.add_everyone == Some(true) {
                    (vec![creator], OpenRoomGrants::InTransaction)
                } else {
                    (
                        open_explicit_grantees(tx.conn(), creator, &fields.user_ids)?,
                        OpenRoomGrants::Explicit,
                    )
                }
            } else {
                (
                    User::where_ids(tx.conn(), &fields.user_ids)?
                        .into_iter()
                        .map(|user| user.id)
                        .collect(),
                    OpenRoomGrants::AfterCommit,
                )
            };
            let room = create_in_transaction_with_grants(
                tx,
                &app,
                room_type(fields.kind),
                fields.name.as_deref(),
                fields.icon.as_deref(),
                creator,
                &grantees,
                open_grants,
            )?;
            tx.conn().execute_cached(
                "UPDATE rooms SET client_room_id=? WHERE id=?",
                rusqlite::params![key, room.id],
            )?;
            AuditLog::record(
                tx,
                NewAuditLog {
                    action: "room.create".into(),
                    target: Some((&room).into()),
                    changes: Some(create_audit_details(&room, &fields)),
                    ..Default::default()
                },
                &audit,
            )?;
            Ok((room, true))
        })
        .await;
    let (room, created) = match created {
        // A unique-index conflict rolls back the whole write, including grants and callbacks.
        Err(error) if error.is_record_not_unique() => {
            let duplicate = c
                .app()
                .db
                .read(move |conn| Room::find_by_creation_key(conn, creator, &lookup))
                .await
                .map_err(db_error)?;
            match duplicate {
                Some(room) => (room, false),
                None => return Err(db_error(error)),
            }
        }
        result => result.map_err(db_error)?,
    };
    if !created {
        return replay_creation(c, room, input).await;
    }
    broadcast(c, &room, false).await?;
    let result = mutation(c, room).await?;
    c.json(StatusCode::CREATED, &result)
}

async fn update_room(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    if room.direct() {
        return Err(Error::NotFound);
    }
    rooms::ensure_can_administer(c, &room)?;
    let input = body(c).await?;
    let (kind, name, icon, ids, topic, voice_bitrate, voice_user_limit) = update_fields(input);
    if let Some(name) = &name {
        Room::validate_name(name.as_deref(), room.name.as_deref()).map_err(db_error)?;
    }
    if let Some(bitrate) = voice_bitrate {
        Room::validate_voice_bitrate(bitrate).map_err(db_error)?;
    }
    if let Some(limit) = voice_user_limit {
        Room::validate_voice_user_limit(limit).map_err(db_error)?;
    }
    let topic = topic
        .map(|value| Room::normalize_topic(value.as_deref()))
        .transpose()
        .map_err(db_error)?;
    let target = room_type(kind);
    if room.room_type != target
        && !(matches!(room.room_type, RoomType::Open | RoomType::Closed)
            && matches!(target, RoomType::Open | RoomType::Closed))
    {
        return Err(fail(
            c,
            validation("type", "cannot convert this room to that type"),
        ));
    }
    let room = if matches!(kind, api::RoomKind::Voice | api::RoomKind::Stage) {
        let has_remaining_ids = ids.as_ref().is_some_and(|ids| !ids.is_empty());
        match call_channels::update_room_with_topic(
            c,
            room,
            operations::RoomChanges {
                name,
                icon: icon.map(call_icon),
                topic,
                voice_bitrate,
                voice_user_limit,
            },
            ids,
            has_remaining_ids,
            false,
        )
        .await?
        {
            Ok(room) => room,
            Err((_, messages)) => return Err(call_invalid(c, messages)),
        }
    } else {
        let type_update = match kind {
            api::RoomKind::Board => operations::RoomTypeUpdate::Keep,
            api::RoomKind::Open => operations::RoomTypeUpdate::SetOpenKeepMembers,
            api::RoomKind::Closed if ids.is_none() => operations::RoomTypeUpdate::KeepClosed,
            _ => operations::RoomTypeUpdate::Set(target),
        };
        let room = operations::update_with_topic(
            c,
            room,
            operations::RoomChanges {
                name,
                icon,
                topic,
                voice_bitrate,
                voice_user_limit,
            },
            type_update,
        )
        .await
        .map_err(db_error)?;
        if let Some(ids) = ids {
            operations::revise_members(c, &room, ids).await?;
        }
        room
    };
    broadcast(c, &room, true).await?;
    let result = mutation(c, room).await?;
    c.json(StatusCode::OK, &result)
}

pub(crate) async fn broadcast(c: &Ctx, room: &Room, update: bool) -> Result<()> {
    match room.room_type {
        RoomType::Open => opens::broadcast(c, room, update).await,
        RoomType::Closed => closeds::broadcast(c, room, update).await,
        RoomType::Board => boards::broadcast(c, room, update).await,
        RoomType::Voice | RoomType::Stage => call_channels::broadcast(c, room, update).await,
        RoomType::Direct => unreachable!("direct management uses its existing API"),
    }
}

async fn mutation(c: &Ctx, room: Room) -> Result<api::RoomMutation> {
    let viewer = require_current_user(c)?.clone();
    let secrets = c.app().secrets.clone();
    let now = now(c);
    c.app()
        .db
        .read_snapshot(move |conn| {
            // The room and the membership both read in the snapshot that renders them. A room
            // gone altogether took its memberships with it, so the one passed in still names it.
            let room = Room::find_by_id(conn, room.id)?.unwrap_or(room);
            let membership = Membership::find_by_room_and_user(conn, room.id, viewer.id)?;
            let (detail, row) = match membership {
                Some(membership) if !room.deleted() => (
                    Some(dto::room_detail(
                        conn,
                        &secrets,
                        &viewer,
                        &room,
                        &membership,
                        now,
                    )?),
                    dto::sidebar_row(conn, &room, &membership, now)?,
                ),
                _ => (None, None),
            };
            Ok(api::RoomMutation {
                room: dto::room(&room),
                detail,
                row,
            })
        })
        .await
        .map_err(db_error)
}

async fn destroy_room(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    if room.direct() {
        directs::ensure_can_delete(c, &room).await?;
    } else {
        rooms::ensure_can_administer(c, &room)?;
    }
    rooms::destroy_operation(c, &room).await?;
    c.json(
        StatusCode::OK,
        &api::RoomRemoved {
            room_id: room.id,
            deleted: true,
        },
    )
}

async fn leave_room(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    let deleted = rooms::leave_operation(c, &room).await?;
    c.json(
        StatusCode::OK,
        &api::RoomLeft {
            room_id: room.id,
            deleted,
        },
    )
}

/// The same insert, icon validation, membership defaults and callbacks as manual room creation.
pub(crate) fn create_in_transaction(
    tx: &mut campfire_db::Tx<'_>,
    app: &campfire_app::app::AppState,
    kind: RoomType,
    name: Option<&str>,
    icon: Option<&str>,
    creator: i64,
    grantees: &[i64],
) -> campfire_db::Result<Room> {
    create_in_transaction_with_grants(
        tx,
        app,
        kind,
        name,
        icon,
        creator,
        grantees,
        OpenRoomGrants::AfterCommit,
    )
}

#[allow(clippy::too_many_arguments)]
fn create_in_transaction_with_grants(
    tx: &mut campfire_db::Tx<'_>,
    app: &campfire_app::app::AppState,
    kind: RoomType,
    name: Option<&str>,
    icon: Option<&str>,
    creator: i64,
    grantees: &[i64],
    open_grants: OpenRoomGrants,
) -> campfire_db::Result<Room> {
    let room = if matches!(kind, RoomType::Voice | RoomType::Stage) {
        let icon = call_icon(icon.map(str::to_string));
        if icon.as_deref().is_some_and(|name| {
            Presenter::new(tx.conn(), app, None)
                .resolve_avatar_icon(name)
                .is_none()
        }) {
            let mut errors = campfire_db::Errors::default();
            errors.add("icon_name", "is not a known icon");
            return Err(campfire_db::Error::RecordInvalid(errors));
        }
        let mut room = Room::create_for(tx, kind, name, creator, grantees)?;
        if icon.is_some() {
            tx.conn().execute_cached(
                "UPDATE rooms SET icon_name=? WHERE id=?",
                rusqlite::params![icon, room.id],
            )?;
            room.reload(tx.conn())?;
        }
        room
    } else {
        Room::create_with_icon(
            tx,
            CreateRoomOptions {
                room_type: kind,
                name,
                icon_name: icon,
                creator_id: creator,
                user_ids: grantees,
                open_grants,
            },
            campfire_runtime::rich_text::room_icon_resolves,
        )?
    };
    Ok(room)
}
