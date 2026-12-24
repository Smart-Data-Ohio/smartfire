//! `Huddle::JoinNotifier` and the grant's call-ended JSON callbacks.
//! Push requests carry a payload to WS17's policy/transport seam, atomically with the notice.
use crate::broadcasts::Broadcast;
use crate::models::huddle_grant::{HuddleGrant, IN_CALL_WINDOW};
use crate::models::notification_policy::NotificationPreferences;
use crate::sql::query_all;
use crate::{
    ActivityItem, CachedStatements, Connection, Event, Involvement, Job, Membership, Result, Room,
    Timestamp, Tx, User,
};
use jiff::SignedDuration;
use rails_compat::unicode;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPayload {
    pub title: String,
    pub body: String,
    pub path: String,
    pub tag: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushKind {
    Huddle,
    HuddleJoin,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushInvitationJob {
    pub activity_item_id: i64,
}
impl Job for PushInvitationJob {
    const CLASS: &'static str = "Huddle::PushInvitationJob";
}

/// The registered WS17 handler deserializes this intent, evaluates current policy,
/// and atomically claims the throttle and enqueues delivery. The legacy `prepare_push`
/// helper remains for isolated subscription/claim checks and is not part of that path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushRequest {
    pub kind: PushKind,
    pub recipient_id: i64,
    pub sender_id: i64,
    pub room_id: i64,
    pub room_membership_id: Option<i64>,
    pub payload: PushPayload,
}
impl Job for PushRequest {
    const CLASS: &'static str = "Notifications::HuddlePushJob";
}

pub fn enqueue_huddle_push(tx: &mut Tx<'_>, request: &PushRequest) {
    tx.emit_after_commit(Event::job(request));
}

pub const JOIN_PUSH_THROTTLE_WINDOW: i64 = 600;

#[derive(Debug, Clone)]
pub struct PushDelivery {
    pub payload: PushPayload,
    pub subscriptions: Vec<crate::PushSubscription>,
}

/// Isolated scope/claim helper. Production uses WS17's `enqueue_huddle_request` instead.
/// It must enqueue delivery in this same transaction so a rejected enqueue rolls the throttle
/// back. Invitation queue calls may carry zero subscriptions; joins never burn an empty window.
pub fn prepare_push(
    tx: &mut Tx<'_>,
    request: &PushRequest,
    policy_allowed: bool,
) -> Result<Option<PushDelivery>> {
    if request.kind == PushKind::HuddleJoin
        && !invitations_enabled(tx.conn(), request.recipient_id)?
    {
        return Ok(None);
    }
    if !policy_allowed {
        return Ok(None);
    }
    if super::ignore_policy::ignored(tx.conn(), request.recipient_id, request.sender_id)? {
        return Ok(None);
    }
    let excluded = if request.kind == PushKind::HuddleJoin {
        "'invisible','nothing','muted'"
    } else {
        "'invisible','nothing'"
    };
    let involvement = super::notification_policy::involvement_sql("m", "u.inbox_preferences");
    // Membership.disconnected is a timestamp scope, independent of its connection counter.
    let ids: Vec<i64> = query_all(
        tx.conn(),
        &format!(
            "SELECT s.id FROM push_subscriptions s JOIN users u ON u.id=s.user_id JOIN memberships m ON m.user_id=u.id WHERE u.id=? AND u.status=0 AND m.room_id=? AND {involvement} NOT IN ({excluded}) AND (m.connected_at IS NULL OR m.connected_at<?) ORDER BY s.id"
        ),
        params![
            request.recipient_id,
            request.room_id,
            tx.now().ago(SignedDuration::from_secs(60))
        ],
        |r| r.get(0),
    )?;
    if request.kind == PushKind::HuddleJoin {
        if ids.is_empty() {
            return Ok(None);
        }
        let Some(id) = request.room_membership_id else {
            return Ok(None);
        };
        if tx.conn().execute_cached("UPDATE memberships SET last_huddle_join_push_at=? WHERE id=? AND (last_huddle_join_push_at IS NULL OR last_huddle_join_push_at<?)", params![tx.now(),id,tx.now().ago(SignedDuration::from_secs(JOIN_PUSH_THROTTLE_WINDOW))])? != 1 { return Ok(None); }
    }
    let subscriptions = ids
        .into_iter()
        .map(|id| crate::PushSubscription::find(tx.conn(), id))
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(PushDelivery {
        payload: request.payload.clone(),
        subscriptions,
    }))
}

pub fn notify_join(tx: &mut Tx<'_>, grant_id: i64) -> Result<()> {
    let Some(grant) = HuddleGrant::find_by_id(tx.conn(), grant_id)? else {
        return Ok(());
    };
    if grant.revoked() || !grant.in_call(tx.now()) {
        return Ok(());
    }
    let Some(room) = Room::find_by_id(tx.conn(), grant.room_id)?.filter(|r| r.deleted_at.is_none())
    else {
        return Ok(());
    };
    let memberships = Membership::for_room(tx.conn(), room.id)?;
    let viewer_ids = memberships
        .iter()
        .filter(|m| m.user_id != grant.user_id)
        .map(|m| m.user_id)
        .collect::<Vec<_>>();
    let viewers = if viewer_ids.is_empty() {
        Vec::new()
    } else {
        query_all(
            tx.conn(),
            &format!(
                "SELECT users.* FROM users WHERE users.id IN ({})",
                vec!["?"; viewer_ids.len()].join(",")
            ),
            rusqlite::params_from_iter(viewer_ids),
            |row| {
                let preferences: Option<String> = row.get("inbox_preferences")?;
                Ok((
                    User::from_row(row)?,
                    invitations_enabled_value(preferences.as_deref()),
                    NotificationPreferences::parse(preferences.as_deref()),
                ))
            },
        )?
    };
    let in_call = in_call_user_ids(tx.conn(), room.id, tx.now())?;
    let members = room_users(tx.conn(), room.id)?;
    // Use the shared member list for the joiner too. Preserve imported/orphan
    // grant behavior when its user is no longer a room member.
    let joiner = match members.iter().find(|u| u.id == grant.user_id) {
        Some(user) => Some(user.clone()),
        None => User::find_by_id(tx.conn(), grant.user_id)?,
    };
    let Some(joiner) = joiner.filter(|u| u.is_active() && !u.is_bot()) else {
        return Ok(());
    };
    let rung: BTreeSet<i64> = query_all(tx.conn(), "SELECT DISTINCT a.user_id FROM activity_items a JOIN huddle_grants g ON g.id=a.source_id WHERE a.source_type='HuddleGrant' AND a.event_type='huddle_started' AND a.handled_at IS NULL AND a.created_at>=? AND g.room_id=?", params![tx.now().ago(SignedDuration::from_secs(60)), room.id], |r| r.get(0))?.into_iter().collect();
    let rejoin: bool = tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE id!=? AND room_id=? AND user_id=? AND revoked_at>=? AND last_seen_at>=?)", params![grant.id, room.id, joiner.id, tx.now().ago(SignedDuration::from_secs(5)), tx.now().ago(SignedDuration::from_secs(IN_CALL_WINDOW))], |r| r.get(0))?;
    let blockers = super::ignore_policy::blockers_of(tx.conn(), joiner.id)?
        .into_iter()
        .collect::<BTreeSet<_>>();
    for membership in memberships {
        if membership.user_id == joiner.id {
            continue;
        }
        let Some((viewer, invitations_enabled, preferences)) = viewers
            .iter()
            .find(|(u, _, _)| u.id == membership.user_id && u.is_active() && !u.is_bot())
        else {
            continue;
        };
        if preferences.muted_for_room(&membership, &room, tx.now()) {
            continue;
        }
        let viewer_in_call = in_call.contains(&viewer.id);
        if !viewer_in_call
            && (!room.direct()
                || matches!(
                    preferences.involvement(room.id, membership.involvement),
                    Some(Involvement::Nothing | Involvement::Invisible)
                )
                || rung.contains(&viewer.id))
        {
            continue;
        }
        let mut frame = json!({"eventType":"huddle_joined", "roomId":room.id, "roomName":display_name(&room, viewer.id, viewer.display_name(), &members, true), "roomPath":format!("/rooms/{}",room.id), "joinerId":joiner.id, "joinerName":joiner.display_name(), "inCall":viewer_in_call, "rejoin":rejoin});
        if blockers.contains(&viewer.id) {
            frame["unchanged"] = json!(true);
        }
        notice(tx, viewer.id, frame);
        if !viewer_in_call && *invitations_enabled {
            enqueue_huddle_push(
                tx,
                &PushRequest {
                    kind: PushKind::HuddleJoin,
                    recipient_id: viewer.id,
                    sender_id: joiner.id,
                    room_id: room.id,
                    room_membership_id: Some(membership.id),
                    payload: push_payload(&joiner, room.id, true),
                },
            );
        }
    }
    Ok(())
}

pub fn notify_leave(tx: &mut Tx<'_>, grant: &HuddleGrant) -> Result<()> {
    let Some(room) = Room::find_by_id(tx.conn(), grant.room_id)?.filter(|r| r.deleted_at.is_none())
    else {
        return Ok(());
    };
    let Some(leaver) = human(tx.conn(), grant.user_id)? else {
        return Ok(());
    };
    let another: bool = tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE id!=? AND room_id=? AND user_id=? AND revoked_at IS NULL AND last_seen_at>?)", params![grant.id, room.id, leaver.id, tx.now().ago(SignedDuration::from_secs(IN_CALL_WINDOW))], |r| r.get(0))?;
    if another {
        return Ok(());
    }
    let mut in_call = in_call_user_ids(tx.conn(), room.id, tx.now())?;
    in_call.remove(&leaver.id);
    let members = room_users(tx.conn(), room.id)?;
    let blockers = super::ignore_policy::blockers_of(tx.conn(), leaver.id)?
        .into_iter()
        .collect::<BTreeSet<_>>();
    if !in_call.is_empty() {
        for id in &in_call {
            if let Some(viewer) = human(tx.conn(), *id)? {
                let scope = crate::RoomMuteScope::load(tx.conn(), room.id, viewer.id)?;
                if !NotificationPreferences::load(tx.conn(), viewer.id)?
                    .muted_in_scope(room.id, scope, tx.now())
                {
                    leave_notice(
                        tx,
                        &room,
                        &leaver,
                        &viewer,
                        &members,
                        blockers.contains(&viewer.id),
                    );
                }
            }
        }
        if room.direct() {
            for membership in Membership::for_room(tx.conn(), room.id)? {
                if membership.user_id == leaver.id || in_call.contains(&membership.user_id) {
                    continue;
                }
                if let Some(viewer) = human(tx.conn(), membership.user_id)? {
                    leave_notice(
                        tx,
                        &room,
                        &leaver,
                        &viewer,
                        &members,
                        blockers.contains(&viewer.id),
                    );
                }
            }
        }
    } else if room.direct() {
        for membership in Membership::for_room(tx.conn(), room.id)? {
            if membership.user_id != leaver.id && human(tx.conn(), membership.user_id)?.is_some() {
                notice(
                    tx,
                    membership.user_id,
                    json!({"eventType":"huddle_ended", "roomId":room.id}),
                );
            }
        }
    }
    Ok(())
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Records one quiet DM timeline note naming who tried to huddle when nobody else joined.
/// Deduplicated by `(starter_grant.id, call_at)` on `client_message_id` so early hangup,
/// overdue resolution, and group DM invitees never post duplicates.
pub(crate) fn record_missed_huddle_note(
    tx: &mut Tx<'_>,
    room: &Room,
    starter_grant: &HuddleGrant,
    call_at: Timestamp,
) -> Result<()> {
    if !room.direct() || room.deleted_at.is_some() {
        return Ok(());
    }
    let Some(caller) = User::find_by_id(tx.conn(), starter_grant.user_id)?
        .filter(|user| user.is_active() && !user.is_bot())
    else {
        return Ok(());
    };
    if Membership::find_by_room_and_user(tx.conn(), room.id, caller.id)?.is_none() {
        return Ok(());
    }
    let answered: bool = tx.conn().query_row_cached(
        "SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE room_id=? AND user_id!=? AND (last_issued_at>=? OR last_seen_at>=?))",
        params![room.id, caller.id, call_at, call_at],
        |r| r.get(0),
    )?;
    if answered {
        return Ok(());
    }
    let key = format!("huddle-missed:{}:{}", starter_grant.id, call_at.as_microsecond());
    if crate::Message::find_duplicate(tx.conn(), room.id, caller.id, &key)?.is_some() {
        return Ok(());
    }
    let body = escape_html(&format!("Missed huddle from {}", caller.display_name()));
    let note = crate::Message::create(
        tx,
        crate::NewMessage {
            room_id: room.id,
            creator_id: caller.id,
            client_message_id: Some(key),
            body: Some(body),
            system_note: true,
            ..Default::default()
        },
    )?;
    tx.emit_after_commit(Event::broadcast(&Broadcast::MessageCreated {
        message_id: note.id,
    }));
    Ok(())
}

pub fn call_ended(tx: &mut Tx<'_>, grant: &HuddleGrant) -> Result<()> {
    tx.atomic(|tx| call_ended_in_tx(tx, grant, None))
}

/// Scoped resolution for an explicit leave on a grant that never had a gateway sighting:
/// resolves only invitations tied to `grant.id` so a stale grant cannot disturb another
/// member's active dial in the same room.
pub(crate) fn call_ended_for_grant(tx: &mut Tx<'_>, grant: &HuddleGrant) -> Result<()> {
    tx.atomic(|tx| call_ended_in_tx(tx, grant, Some(grant.id)))
}

fn call_ended_in_tx(
    tx: &mut Tx<'_>,
    grant: &HuddleGrant,
    only_source_grant: Option<i64>,
) -> Result<()> {
    let Some(room) = Room::find_by_id(tx.conn(), grant.room_id)? else {
        return Ok(());
    };
    let Some(caller) = User::find_by_id(tx.conn(), grant.user_id)? else {
        return Ok(());
    };
    let others: bool = tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE id!=? AND room_id=? AND revoked_at IS NULL AND last_seen_at>?)", params![grant.id, room.id, tx.now().ago(SignedDuration::from_secs(IN_CALL_WINDOW))], |r| r.get(0))?;
    if others {
        return Ok(());
    }
    // Rails sends rings synchronously, before this ended frame. Cancel Rust's
    // pending started frames, including a claimed job retaining old arguments.
    if let Some(source_id) = only_source_grant {
        tx.conn().execute_cached("UPDATE background_jobs SET arguments=json_set(arguments,'$.cancelled',1) WHERE job_class='Notifications::HuddleRingJob' AND json_extract(arguments,'$.grant_id')=? AND json_extract(arguments,'$.invitation.roomId')=? AND json_extract(arguments,'$.invitation.eventType')='huddle_started' AND json_extract(arguments,'$.invitation.state')='unread'", params![source_id, room.id])?;
    } else {
        tx.conn().execute_cached("UPDATE background_jobs SET arguments=json_set(arguments,'$.cancelled',1) WHERE job_class='Notifications::HuddleRingJob' AND json_extract(arguments,'$.invitation.roomId')=? AND json_extract(arguments,'$.invitation.eventType')='huddle_started' AND json_extract(arguments,'$.invitation.state')='unread'", [room.id])?;
    }
    let members = room_users(tx.conn(), room.id)?;
    let ids: Vec<i64> = if let Some(source_id) = only_source_grant {
        query_all(
            tx.conn(),
            "SELECT a.id FROM activity_items a JOIN huddle_grants g ON g.id=a.source_id WHERE a.source_type='HuddleGrant' AND a.event_type='huddle_started' AND a.handled_at IS NULL AND g.room_id=? AND a.source_id=? ORDER BY a.id",
            params![room.id, source_id],
            |r| r.get(0),
        )?
    } else {
        query_all(
            tx.conn(),
            "SELECT a.id FROM activity_items a JOIN huddle_grants g ON g.id=a.source_id WHERE a.source_type='HuddleGrant' AND a.event_type='huddle_started' AND a.handled_at IS NULL AND g.room_id=? ORDER BY a.id",
            [room.id],
            |r| r.get(0),
        )?
    };
    let mut delivered = BTreeSet::new();
    for id in ids {
        let item = ActivityItem::find(tx.conn(), id)?;
        if item.user_id == caller.id {
            continue;
        }
        let joined: bool = tx.conn().query_row_cached(
            "SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE room_id=? AND user_id=? AND (last_issued_at>=? OR last_seen_at>?))",
            params![
                room.id,
                item.user_id,
                item.created_at,
                tx.now().ago(SignedDuration::from_secs(20))
            ],
            |r| r.get(0),
        )?;
        if !joined {
            tx.conn().execute_cached(
                "UPDATE activity_items SET event_type='huddle_missed',updated_at=? WHERE id=?",
                params![tx.now(), item.id],
            )?;
            if let Some(starter_grant) = HuddleGrant::find_by_id(tx.conn(), item.source_id)? {
                record_missed_huddle_note(tx, &room, &starter_grant, item.created_at)?;
            }
        }
        let viewer_name = User::find_by_id(tx.conn(), item.user_id)?
            .map(|user| user.display_name().to_owned())
            .unwrap_or_default();
        let state = if item.handled_at.is_some() {
            "handled"
        } else if item.read_at.is_some() {
            "read"
        } else {
            "unread"
        };
        activity(
            tx,
            item.user_id,
            id,
            json!({"activityItemId":id, "eventType":"huddle_ended", "state":state, "roomId":room.id, "roomName":display_name(&room,item.user_id,&viewer_name,&members,false), "roomPath":format!("/rooms/{}",room.id), "callerName":caller.display_name(), "readPath":format!("/activity/{id}/read?state=read"), "handledPath":format!("/activity/{id}/handled?state=handled")}),
        );
        delivered.insert(item.user_id);
    }
    let all_room_banners = tx.env().huddle_banner_invitations.snapshot(room.id);
    let pending_banners: Vec<_> = all_room_banners
        .iter()
        .filter(|entry| only_source_grant.is_none_or(|source_id| entry.grant_id == source_id))
        .cloned()
        .collect();
    for entry in &pending_banners {
        if entry.answered || entry.recipient_id == entry.caller_id {
            continue;
        }
        let joined: bool = tx.conn().query_row_cached(
            "SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE room_id=? AND user_id=? AND (last_issued_at>=? OR last_seen_at>?))",
            params![
                room.id,
                entry.recipient_id,
                entry.invited_at,
                tx.now().ago(SignedDuration::from_secs(20))
            ],
            |r| r.get(0),
        )?;
        if !joined
            && let Some(starter_grant) = HuddleGrant::find_by_id(tx.conn(), entry.grant_id)?
        {
            record_missed_huddle_note(tx, &room, &starter_grant, entry.invited_at)?;
        }
    }
    if !pending_banners.is_empty() {
        let banner_invitations = tx.env().huddle_banner_invitations.clone();
        let room_id = room.id;
        tx.on_commit_success(move || {
            banner_invitations.remove_resolved(room_id, &pending_banners);
        });
    }
    if room.direct()
        && grant
            .last_issued_at
            .is_some_and(|issued| issued > tx.now().ago(SignedDuration::from_secs(60)))
    {
        for membership in Membership::for_room(tx.conn(), room.id)? {
            if membership.user_id == caller.id
                || delivered.contains(&membership.user_id)
                || matches!(
                    membership.involvement,
                    Some(Involvement::Invisible | Involvement::Nothing)
                )
            {
                continue;
            }
            let Some(viewer) = human(tx.conn(), membership.user_id)? else {
                continue;
            };
            if invitations_enabled(tx.conn(), viewer.id)? {
                continue;
            }
            // For a grant-scoped leave (never-seen grant), only end a viewer's banner if their
            // latest emitted banner belongs to this departing grant.
            if let Some(source_id) = only_source_grant {
                let latest_grant_id = all_room_banners
                    .iter()
                    .filter(|entry| entry.recipient_id == viewer.id)
                    .max_by_key(|entry| (entry.invited_at, entry.grant_id))
                    .map(|entry| entry.grant_id);
                if latest_grant_id != Some(source_id) {
                    continue;
                }
            }
            activity(
                tx,
                viewer.id,
                0,
                json!({"activityItemId":0, "eventType":"huddle_ended", "state":"unread", "roomId":room.id, "roomName":display_name(&room,viewer.id,viewer.display_name(),&members,false), "roomPath":format!("/rooms/{}",room.id), "callerName":caller.display_name(), "readPath":"", "handledPath":""}),
            );
        }
    }
    Ok(())
}

pub fn push_invitation(tx: &mut Tx<'_>, item_id: i64) -> Result<()> {
    let item = match ActivityItem::find(tx.conn(), item_id) {
        Ok(item) => item,
        Err(crate::Error::RecordNotFound(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    if item.source_type != "HuddleGrant" {
        return Ok(());
    }
    let Some(grant) = HuddleGrant::find_by_id(tx.conn(), item.source_id)? else {
        return Ok(());
    };
    let Some(room) = Room::find_by_id(tx.conn(), grant.room_id)? else {
        return Ok(());
    };
    let Some(caller) = User::find_by_id(tx.conn(), grant.user_id)? else {
        return Ok(());
    };
    if User::find_by_id(tx.conn(), item.user_id)?.is_none() {
        return Ok(());
    }
    let membership = Membership::find_by_room_and_user(tx.conn(), room.id, item.user_id)?;
    enqueue_huddle_push(
        tx,
        &PushRequest {
            kind: PushKind::Huddle,
            recipient_id: item.user_id,
            sender_id: caller.id,
            room_id: room.id,
            room_membership_id: membership.map(|m| m.id),
            payload: push_payload(&caller, room.id, false),
        },
    );
    Ok(())
}

fn push_payload(sender: &User, room_id: i64, join: bool) -> PushPayload {
    PushPayload {
        title: format!(
            "{} {}",
            sender.display_name(),
            if join {
                "joined your huddle"
            } else {
                "started a huddle"
            }
        ),
        body: "Join from the conversation".into(),
        path: format!("/rooms/{room_id}"),
        tag: format!("huddle-{room_id}"),
    }
}
fn notice(tx: &mut Tx<'_>, viewer: i64, payload: serde_json::Value) {
    tx.emit_after_commit(Event::broadcast(&Broadcast::Cable {
        stream: format!("user_{viewer}_huddle_notices"),
        payload: json!({"huddleJoinNotice":payload}),
    }));
}
fn activity(tx: &mut Tx<'_>, viewer: i64, id: i64, payload: serde_json::Value) {
    tx.emit_after_commit(Event::broadcast(&Broadcast::Cable {
        stream: format!("user_{viewer}_activity"),
        payload: json!({"activityItemId":id, "huddleInvitation":payload}),
    }));
}
fn leave_notice(
    tx: &mut Tx<'_>,
    room: &Room,
    leaver: &User,
    viewer: &User,
    members: &[User],
    ignored: bool,
) {
    let mut frame = json!({"eventType":"huddle_left", "roomId":room.id, "roomName":display_name(room,viewer.id,viewer.display_name(),members,true), "joinerId":leaver.id, "joinerName":leaver.display_name()});
    if ignored {
        frame["unchanged"] = json!(true);
    }
    notice(tx, viewer.id, frame);
}
fn human(conn: &Connection, id: i64) -> Result<Option<User>> {
    Ok(User::find_by_id(conn, id)?.filter(|u| u.is_active() && !u.is_bot()))
}
fn in_call_user_ids(conn: &Connection, room: i64, now: Timestamp) -> Result<BTreeSet<i64>> {
    Ok(query_all(conn,"SELECT DISTINCT user_id FROM huddle_grants WHERE room_id=? AND revoked_at IS NULL AND last_seen_at>?",params![room,now.ago(SignedDuration::from_secs(IN_CALL_WINDOW))],|r|r.get(0))?.into_iter().collect())
}
fn room_users(conn: &Connection, room: i64) -> Result<Vec<User>> {
    query_all(
        conn,
        "SELECT u.* FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.room_id=? ORDER BY LOWER(u.name)",
        [room],
        User::from_row,
    )
}
fn display_name(
    room: &Room,
    viewer: i64,
    viewer_name: &str,
    members: &[User],
    ruby_sort: bool,
) -> String {
    if !room.direct()
        || room
            .name
            .as_deref()
            .is_some_and(|name| !campfire_richtext::ruby::is_blank(name))
    {
        return room.name.clone().unwrap_or_default();
    }
    let mut members = members.iter().collect::<Vec<_>>();
    if ruby_sort {
        members.sort_by_key(|u| unicode::downcase(u.display_name()));
    }
    let others = members
        .iter()
        .filter(|u| u.id != viewer)
        .collect::<Vec<_>>();
    match others.len() {
        0 => viewer_name.to_string(),
        1 => others[0].display_name().to_owned(),
        count => {
            let firsts = others
                .iter()
                .take(3)
                .map(|u| {
                    // Ruby String#split without an argument recognizes ASCII whitespace.
                    u.display_name()
                        .split([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
                        .find(|part| !part.is_empty())
                        .unwrap_or("")
                })
                .collect::<Vec<_>>()
                .join(", ");
            if count > 3 {
                format!("{firsts} +{}", count - 3)
            } else {
                firsts
            }
        }
    }
}
pub(crate) fn invitations_enabled(conn: &Connection, user: i64) -> Result<bool> {
    let raw: Option<String> = conn
        .query_row_cached(
            "SELECT inbox_preferences FROM users WHERE id=?",
            [user],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(invitations_enabled_value(raw.as_deref()))
}
fn invitations_enabled_value(raw: Option<&str>) -> bool {
    let value: serde_json::Value = raw
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    match value.get("huddle_invitations") {
        Some(serde_json::Value::Bool(false)) => false,
        Some(serde_json::Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(serde_json::Value::String(value)) => !matches!(value.as_str(), "0" | "false"),
        _ => true,
    }
}

#[cfg(test)]
mod unicode_tests {
    #[test]
    fn unicode_parity_huddle_notice_direct_name_uses_ruby_sort_order() {
        let t = crate::tests::TestDb::new();
        let mut users = t.read(|c| {
            Ok(vec![
                crate::User::find(c, crate::fixtures::identify("david"))?,
                crate::User::find(c, crate::fixtures::identify("jason"))?,
            ])
        });
        users[0].name = "ΟΣ".into();
        users[1].name = "οςa".into();
        let oracle: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../vectors/unicode_casing_parity.json"
        ))
        .unwrap();
        let expected = oracle["sigma_names"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>()
            .join(", ");
        let room = t.read(|c| crate::Room::find(c, crate::fixtures::identify("designers")));
        let mut room = room;
        room.room_type = crate::RoomType::Direct;
        room.name = None;
        assert_eq!(
            super::display_name(
                &room,
                crate::fixtures::identify("kevin"),
                "Viewer",
                &users,
                true
            ),
            expected
        );
    }
}
