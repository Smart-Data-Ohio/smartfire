//! The S2 directory endpoints (`campfire_api_types`' `direct`, `panes` and `switcher` modules
//! document each one): direct messages, a room's members and files, stars and the quick
//! switcher. Each reuses the classic action's read or write and its broadcasts.

use std::collections::BTreeSet;

use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::direct_room::MAX_MEMBERS;
use campfire_db::models::direct_room_agent;
use campfire_db::models::room_members;
use campfire_db::models::workspace_presence_lease::Presence as LeasePresence;
use campfire_db::{Involvement, Membership, Room, User, UserStar};
use campfire_kit::{Ctx, Error, Result, StatusCode};
use campfire_rooms::controllers::rooms::{audit_room, directs};
use campfire_runtime::concerns::{self, cast_integer};
use campfire_runtime::context::db_error;

use crate::dto;
use crate::endpoints::{before_actions, body, now, set_room};
use crate::error::{fail, validation};

endpoint!(
    /// `GET /api/v1/directs/candidates`
    direct_candidates => index_direct_candidates
);
endpoint!(
    /// `POST /api/v1/directs`
    create_direct => post_direct
);
endpoint!(
    /// `POST /api/v1/directs/:room_id/members`
    add_direct_members => post_direct_members
);
endpoint!(
    /// `PATCH /api/v1/directs/:room_id`
    rename_direct => patch_direct
);
endpoint!(
    /// `POST /api/v1/directs/:room_id/close`
    close_direct => post_close_direct
);
endpoint!(
    /// `DELETE /api/v1/directs/:room_id/close`
    reopen_direct => delete_close_direct
);
endpoint!(
    /// `GET /api/v1/rooms/:room_id/members`
    members => index_members
);
endpoint!(
    /// `POST /api/v1/rooms/:room_id/dm_agents`
    add_dm_agent => post_dm_agent
);
endpoint!(
    /// `DELETE /api/v1/rooms/:room_id/dm_agents/:agent_id`
    remove_dm_agent => delete_dm_agent
);
endpoint!(
    /// `PUT /api/v1/users/:user_id/star`
    star => put_star
);
endpoint!(
    /// `DELETE /api/v1/users/:user_id/star`
    unstar => delete_star
);
endpoint!(
    /// `GET /api/v1/rooms/:room_id/files`
    files => index_files
);
endpoint!(
    /// `GET /api/v1/switcher`
    switcher => show_switcher
);

// --- Direct messages ------------------------------------------------------------------------------

async fn index_direct_candidates(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let (secrets, now) = (c.app().secrets.clone(), now(c));
    let list = c
        .app()
        .db
        .read(move |conn| {
            let people: Vec<User> = User::active_ordered(conn)?;
            let ids: Vec<i64> = people.iter().map(|user| user.id).collect();
            let starred = viewer.starred_ids_among(conn, &ids)?;
            let agents: BTreeSet<i64> = campfire_db::Agent::for_users(conn, &ids)?
                .into_iter()
                .map(|agent| agent.user_id)
                .collect();
            let mut candidates: Vec<api::DirectCandidate> = people
                .iter()
                .map(|user| api::DirectCandidate {
                    user_id: user.id,
                    agent: agents.contains(&user.id),
                    starred: starred.contains(&user.id),
                })
                .collect();
            // `rooms/directs#new`: a stable partition keeps `User.ordered` within each half. The
            // viewer (their note-to-self) leads, as Slack lists you first.
            candidates
                .sort_by_key(|candidate| (candidate.user_id != viewer.id, !candidate.starred));
            Ok(api::DirectCandidateList {
                candidates,
                users: dto::users(conn, &secrets, ids, now)?,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

fn capacity(c: &mut Ctx) -> Error {
    fail(
        c,
        validation(
            "userIds",
            &format!(
                "would make more than {MAX_MEMBERS} people (a group holds at most {MAX_MEMBERS})"
            ),
        ),
    )
}

fn contact_user_ids(conn: &campfire_db::Connection, ids: &[i64]) -> campfire_db::Result<Vec<i64>> {
    let users = User::where_ids(conn, ids)?;
    if ids
        .iter()
        .any(|id| !users.iter().any(|user| user.id == *id))
    {
        return Err(campfire_db::Error::RecordNotFound("User"));
    }
    Ok(users
        .into_iter()
        .filter(User::is_active)
        .map(|user| user.id)
        .collect())
}

/// `rooms/directs#create`: the first [`MAX_MEMBERS`] ids and the viewer, active people only.
/// Naming the viewer adds nothing, so naming only them is the note-to-self.
async fn post_direct(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.id;
    let input: api::CreateDirect = body(c).await?;
    let mut ids: Vec<i64> = input
        .user_ids
        .into_iter()
        .filter(|id| *id != viewer)
        .take(MAX_MEMBERS)
        .collect();
    ids.push(viewer);
    let result = c
        .app()
        .db
        .write(move |tx| {
            let users = contact_user_ids(tx.conn(), &ids)?;
            if ids.iter().any(|id| *id != viewer) && !users.iter().any(|id| *id != viewer) {
                return Err(campfire_db::Error::RecordNotFound("User"));
            }
            if Room::find_direct_for(tx.conn(), &users)?.is_none() {
                campfire_db::models::ignore_policy::require_contact(tx.conn(), viewer, &users)?;
            }
            if users.len() > MAX_MEMBERS {
                return Ok(None);
            }
            let created = Room::find_direct_for(tx.conn(), &users)?.is_none();
            let room = Room::find_or_create_direct_for(tx, &users, viewer)?;
            Ok(Some((room, created)))
        })
        .await
        .map_err(|error| match error {
            campfire_db::Error::Other(kind) if kind == "PersonalAgentDirect" => fail(
                c,
                validation(
                    "userIds",
                    "must contain only a personal agent and its owner",
                ),
            ),
            error => db_error(error),
        })?;
    let Some((room, created)) = result else {
        return Err(capacity(c));
    };
    if created {
        audit_room(
            c,
            &room,
            "room.create",
            serde_json::json!({"name": room.name}),
        )
        .await?;
        directs::broadcast_create_room(c, &room).await?;
    } else {
        reveal(c, &room, viewer).await?;
    }
    let row = direct_sidebar_row(c, room.id, viewer).await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    c.json(status, &row)
}

async fn direct_sidebar_row(c: &Ctx, room_id: i64, viewer: i64) -> Result<api::SidebarRow> {
    let now = now(c);
    c.app()
        .db
        .read_snapshot(move |conn| {
            let room = Room::find(conn, room_id)?;
            let membership = Membership::find_by_room_and_user(conn, room.id, viewer)?
                .ok_or(campfire_db::Error::RecordNotFound("Membership"))?;
            dto::sidebar_row(conn, &room, &membership, now)
        })
        .await
        .map_err(db_error)?
        .ok_or(Error::NotFound)
}

/// Opening a direct restores its row. Only a legacy invisible membership needs a new involvement.
async fn reveal(c: &Ctx, room: &Room, viewer: i64) -> Result<()> {
    let room_id = room.id;
    let changed = c
        .app()
        .db
        .write(move |tx| {
            let mut membership = Membership::find_by_room_and_user(tx.conn(), room_id, viewer)?
                .ok_or(campfire_db::Error::RecordNotFound("Membership"))?;
            let was_closed = membership.closed();
            let was_hidden = membership.involved_in(Involvement::Invisible);
            if was_closed {
                membership.reopen_direct(tx)?;
            }
            if was_hidden {
                membership.restore_legacy_invisible_direct(tx)?;
            }
            Ok((was_closed || was_hidden).then_some(membership))
        })
        .await
        .map_err(db_error)?;
    if let Some(membership) = changed {
        c.app().broadcasts.involvement_change(room, &membership);
    }
    Ok(())
}

/// The direct room `:room_id` names, among the viewer's (`Current.user.rooms.directs`).
async fn direct_room(c: &mut Ctx) -> Result<Room> {
    let (_, room) = set_room(c).await?;
    if !room.direct() {
        return Err(Error::NotFound);
    }
    Ok(room)
}

async fn post_close_direct(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let room = direct_room(c).await?;
    let viewer = concerns::require_current_user(c)?.id;
    let room_id = room.id;
    let closed = c
        .app()
        .db
        .write(move |tx| {
            let mut membership = Membership::find_by_room_and_user(tx.conn(), room_id, viewer)?
                .ok_or(campfire_db::Error::RecordNotFound("Membership"))?;
            if Room::is_note_to_self_of(tx.conn(), room_id, viewer)? {
                return Ok(None);
            }
            let threads = membership.close_direct(tx)?;
            Ok(Some((membership, threads)))
        })
        .await
        .map_err(db_error)?;
    let Some((membership, threads)) = closed else {
        return Err(fail(
            c,
            validation("roomId", "can't close your note to self"),
        ));
    };
    campfire_app::cable::sync::room_read(&c.app().cable, membership.user_id, room.id);
    for thread_id in threads {
        campfire_app::cable::sync::thread_read(
            &c.app().cable,
            membership.user_id,
            thread_id,
            room.id,
        );
    }
    c.app().broadcasts.involvement_change(&room, &membership);
    Ok(c.head(StatusCode::NO_CONTENT))
}

async fn delete_close_direct(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let room = direct_room(c).await?;
    let viewer = concerns::require_current_user(c)?.id;
    reveal(c, &room, viewer).await?;
    let row = direct_sidebar_row(c, room.id, viewer).await?;
    c.json(StatusCode::OK, &row)
}

/// A refused direct room change, as `rooms/directs`' alerts word it.
fn not_a_group(c: &mut Ctx, field: &str, action: &str) -> Error {
    fail(
        c,
        validation(
            field,
            &format!("can't be changed: only group direct messages can {action}"),
        ),
    )
}

async fn room_detail(c: &Ctx, room_id: i64) -> Result<api::RoomDetail> {
    let viewer = concerns::require_current_user(c)?.clone();
    let (secrets, now) = (c.app().secrets.clone(), now(c));
    c.app()
        .db
        .read(move |conn| {
            let room = Room::find(conn, room_id)?;
            let membership = Membership::find_by_room_and_user(conn, room_id, viewer.id)?
                .ok_or(campfire_db::Error::RecordNotFound("Membership"))?;
            dto::room_detail(conn, &secrets, &viewer, &room, &membership, now)
        })
        .await
        .map_err(db_error)
}

/// `rooms/directs#add_members`.
async fn post_direct_members(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let room = direct_room(c).await?;
    let input: api::AddDirectMembers = body(c).await?;
    let ids: Vec<i64> = input.user_ids.into_iter().take(MAX_MEMBERS).collect();
    let actor = concerns::require_current_user(c)?.id;
    let updated = room.clone();
    let result = c
        .app()
        .db
        .write(move |tx| {
            let users = contact_user_ids(tx.conn(), &ids)?;
            let added = updated.add_direct_members(tx, &users, actor)?;
            added
                .iter()
                .map(|id| User::find(tx.conn(), *id).map(|user| user.display_name().to_owned()))
                .collect::<campfire_db::Result<Vec<_>>>()
        })
        .await;
    match result {
        // Backend note 6: nobody new is the model's no-op, answered with the room as it is (no
        // audit, no event).
        Ok(names) if names.is_empty() => {
            let detail = room_detail(c, room.id).await?;
            c.json(StatusCode::OK, &detail)
        }
        Ok(names) => {
            audit_room(
                c,
                &room,
                "room.membership.change",
                serde_json::json!({"granted": names}),
            )
            .await?;
            let detail = room_detail(c, room.id).await?;
            c.json(StatusCode::OK, &detail)
        }
        Err(campfire_db::Error::Other(kind)) if kind == "PersonalAgentDirect" => Err(fail(
            c,
            validation(
                "userIds",
                "must contain only a personal agent and its owner",
            ),
        )),
        Err(campfire_db::Error::Other(kind)) if kind == "NotAGroup" => {
            Err(not_a_group(c, "userIds", "add members"))
        }
        Err(campfire_db::Error::Other(kind)) if kind == "OverCapacity" => Err(capacity(c)),
        Err(error) => Err(db_error(error)),
    }
}

/// `rooms/directs#update`.
async fn patch_direct(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let room = direct_room(c).await?;
    let input: api::RenameDirect = body(c).await?;
    let name = input.name.unwrap_or_default();
    let actor = concerns::require_current_user(c)?.id;
    let mut updated = room.clone();
    match c
        .app()
        .db
        .write(move |tx| updated.rename_direct(tx, &name, actor))
        .await
    {
        Ok(()) => {
            let detail = room_detail(c, room.id).await?;
            c.json(StatusCode::OK, &detail)
        }
        Err(campfire_db::Error::Other(kind)) if kind == "NotAGroup" => {
            Err(not_a_group(c, "name", "be renamed"))
        }
        Err(error) => Err(db_error(error)),
    }
}

// --- Agents in 1:1 direct messages ----------------------------------------------------------------

async fn post_dm_agent(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let room = direct_room(c).await?;
    let input: api::AddDirectAgent = body(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let updated = room.clone();
    let result = c
        .app()
        .db
        .write(move |tx| direct_room_agent::add(tx, &updated, input.agent_id, &viewer))
        .await
        .map_err(db_error)?;
    if let Err(refusal) = result {
        return Err(refused_agent(c, refusal));
    }
    let detail = room_detail(c, room.id).await?;
    c.json(StatusCode::OK, &detail)
}

/// Either person, the agent's owner or an administrator: the last two needn't be in the room,
/// so the model decides who may, and a non-member gets no room back.
async fn delete_dm_agent(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let id = |key: &str| c.param_str(key).and_then(cast_integer);
    let (Some(room_id), Some(agent_id)) = (id("room_id"), id("agent_id")) else {
        return Err(Error::NotFound);
    };
    let viewer = concerns::require_current_user(c)?.clone();
    let viewer_id = viewer.id;
    let (member, result) = c
        .app()
        .db
        .write(move |tx| {
            let room = Room::find(tx.conn(), room_id)?;
            if !room.direct() || room.deleted() {
                return Err(campfire_db::Error::RecordNotFound("Room"));
            }
            let member =
                Membership::find_by_room_and_user(tx.conn(), room_id, viewer_id)?.is_some();
            let result = direct_room_agent::remove(tx, &room, agent_id, &viewer)?;
            Ok((member, result))
        })
        .await
        .map_err(db_error)?;
    if let Err(refusal) = result {
        return Err(refused_agent(c, refusal));
    }
    if !member {
        return Ok(c.head(StatusCode::NO_CONTENT));
    }
    let detail = room_detail(c, room_id).await?;
    c.json(StatusCode::OK, &detail)
}

fn refused_agent(c: &mut Ctx, refusal: direct_room_agent::Refusal) -> Error {
    use direct_room_agent::Refusal;
    match refusal {
        Refusal::NotAPair => fail(
            c,
            validation(
                "agentId",
                "can only join a direct message between two people",
            ),
        ),
        Refusal::NotAllowed => fail(
            c,
            api::ApiError::Forbidden {
                message: "You can only add your own agents".into(),
            },
        ),
        Refusal::NotFound => Error::NotFound,
        Refusal::Unavailable => fail(c, validation("agentId", "isn't available")),
    }
}

// --- Members and stars ----------------------------------------------------------------------------

/// `rooms/members#index`, as the contract types it.
async fn index_members(c: &mut Ctx) -> Result {
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    let viewer = concerns::require_current_user(c)?.id;
    let (secrets, now) = (c.app().secrets.clone(), now(c));
    let list = c
        .app()
        .db
        .read(move |conn| {
            let found = room_members::for_room(conn, room.id, viewer, now)?;
            let extras = dto::UserExtras::load(conn, found.iter().map(|member| &member.user))?;
            let mut members = Vec::with_capacity(found.len());
            let mut users = Vec::with_capacity(found.len());
            for member in found {
                let (presence, status_text) = match &member.agent {
                    Some(agent) => {
                        let live = agent.suspended_at.is_none() && agent.last_seen_at.is_some();
                        let status = agent
                            .working_presence_text(now)
                            .or_else(|| {
                                agent
                                    .status_note
                                    .as_deref()
                                    .filter(|note| !campfire_richtext::ruby::is_blank(note))
                            })
                            .map(str::to_owned)
                            .unwrap_or_else(|| {
                                let mut letters = agent.status.chars();
                                letters
                                    .next()
                                    .map(|first| {
                                        first.to_uppercase().to_string() + letters.as_str()
                                    })
                                    .unwrap_or_default()
                            });
                        (
                            if live {
                                api::Presence::Online
                            } else {
                                api::Presence::Offline
                            },
                            Some(status),
                        )
                    }
                    None => (
                        match member.settings.effective_presence(member.lease) {
                            LeasePresence::Online => api::Presence::Online,
                            LeasePresence::Idle => api::Presence::Idle,
                            LeasePresence::Dnd => api::Presence::Dnd,
                            LeasePresence::Offline => api::Presence::Offline,
                        },
                        member.settings.status_text_display(now),
                    ),
                };
                members.push(api::Member {
                    user_id: member.user.id,
                    presence,
                    status_text,
                    starred: member.starred,
                });
                users.push(dto::user(&member.settings, &secrets, now, &extras));
            }
            Ok(api::MemberList { members, users })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

async fn put_star(c: &mut Ctx) -> Result {
    change_star(c, true).await
}

async fn delete_star(c: &mut Ctx) -> Result {
    change_star(c, false).await
}

/// `users/stars#create` and `#destroy`: the viewer's own private preference.
async fn change_star(c: &mut Ctx, starred: bool) -> Result {
    before_actions(c).await?;
    let Some(target_id) = c.param_str("user_id").and_then(concerns::cast_integer) else {
        return Err(Error::NotFound);
    };
    let exists = c
        .app()
        .db
        .read(move |conn| Ok(User::find_by_id(conn, target_id)?.is_some()))
        .await
        .map_err(db_error)?;
    if !exists {
        return Err(Error::NotFound);
    }
    let viewer = concerns::require_current_user(c)?.clone();
    if viewer.id == target_id {
        return Err(fail(c, validation("userId", "can't be yourself")));
    }
    if !viewer.is_active() || viewer.is_bot() {
        return Err(fail(
            c,
            api::ApiError::Forbidden {
                message: "Only people can star someone".into(),
            },
        ));
    }
    let viewer_id = viewer.id;
    let result = c
        .app()
        .db
        .write(move |tx| {
            if starred {
                UserStar::find_or_create(tx, viewer_id, target_id)?;
            } else {
                UserStar::remove(tx, viewer_id, target_id)?;
            }
            Ok(())
        })
        .await;
    // A star racing another for the same person is already there.
    if let Err(error) = result
        && !(starred
            && (error.is_record_not_unique()
                || matches!(error, campfire_db::Error::RecordInvalid(_))))
    {
        return Err(db_error(error));
    }
    c.json(
        StatusCode::OK,
        &api::StarState {
            user_id: target_id,
            starred,
        },
    )
}

// --- Files ----------------------------------------------------------------------------------------

/// `rooms/files#index`'s uploads, a page at a time.
async fn index_files(c: &mut Ctx) -> Result {
    use campfire_db::models::room_files;
    before_actions(c).await?;
    let (_, room) = set_room(c).await?;
    let viewer_id = concerns::require_current_user(c)?.id;
    let file_type = room_files::file_type(c.param_str("type").unwrap_or_default()).to_string();
    let filename =
        campfire_richtext::ruby::strip(c.param_str("filename").unwrap_or_default()).to_string();
    let page = room_files::page(c.param_str("page").unwrap_or_default());
    let app = c.app().clone();
    let list = c
        .app()
        .db
        .read(move |conn| {
            dto::room_files(conn, &app, room.id, viewer_id, &file_type, &filename, page)
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

// --- Switcher -------------------------------------------------------------------------------------

/// `switchers#show`'s read model, as the contract types it.
async fn show_switcher(c: &mut Ctx) -> Result {
    use campfire_runtime::presenters::switcher;
    before_actions(c).await?;
    let viewer = concerns::require_current_user(c)?.clone();
    let base_url = c.url_for("");
    let (secrets, now) = (c.app().secrets.clone(), now(c));
    let payload = c
        .app()
        .db
        .read(move |conn| {
            let loaded = switcher::load(
                conn,
                &secrets,
                &viewer,
                &base_url,
                switcher::DirectLabels::RoomName,
            )?;
            let people: Vec<api::SwitcherPerson> = loaded
                .people
                .iter()
                .map(|person| api::SwitcherPerson {
                    user_id: person.id,
                    direct_room_id: person.dm_room_id,
                })
                .collect();
            let users = dto::users(conn, &secrets, people.iter().map(|p| p.user_id), now)?;
            Ok(api::Switcher {
                rooms: loaded
                    .rooms
                    .into_iter()
                    .map(|room| api::SwitcherRoom {
                        room_id: room.id,
                        name: room.name.unwrap_or_default(),
                        kind: match room.kind {
                            "dm" => api::SwitcherRoomKind::Dm,
                            "group" => api::SwitcherRoomKind::Group,
                            "voice" => api::SwitcherRoomKind::Voice,
                            "stage" => api::SwitcherRoomKind::Stage,
                            _ => api::SwitcherRoomKind::Channel,
                        },
                        icon_name: room.icon_name,
                        unread: room.unread,
                        muted: room.muted,
                        favorite: room.favorite,
                    })
                    .collect(),
                people,
                threads: loaded
                    .threads
                    .into_iter()
                    .map(|thread| api::SwitcherThread {
                        thread_id: thread.id,
                        name: thread.name,
                        room_id: thread.room_id,
                        room_kind: dto::room_kind(thread.room_type),
                        room_name: thread.room_name,
                    })
                    .collect(),
                users,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &payload)
}
