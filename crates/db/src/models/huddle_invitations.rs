//! `HuddleGrant#after_issued!` and `Huddle::InvitationResolver`.
//! Rings broadcast after commit; the durable envelope acknowledges that emission.
use crate::broadcasts::Broadcast;
use crate::models::{
    huddle_grant::HuddleGrant,
    huddle_notices::{self, PushInvitationJob},
};
use crate::sql::query_all;
use crate::{
    ActivityItem, CachedStatements, Connection, Event, Job, NotificationKind, NotificationPolicy,
    Result, Room, Timestamp, Tx, User, UserStatusSettings,
};
use jiff::SignedDuration;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RingRequest {
    pub recipient_id: i64,
    pub sender_id: i64,
    /// Older item jobs can recover their source; banner-only jobs cannot.
    #[serde(default)]
    pub grant_id: Option<i64>,
    /// UTC microseconds: item created_at, or the actual banner emission time.
    /// Unversioned jobs cannot safely identify the invitation they belong to.
    #[serde(default)]
    pub invited_at: Option<i64>,
    pub invitation: serde_json::Value,
}
impl Job for RingRequest {
    const CLASS: &'static str = "Notifications::HuddleRingJob";
}

/// Acknowledge new synchronous emissions; safely drain persisted pre-upgrade
/// requests using their authoritative row, never a worker's cached arguments.
pub fn publish_queued_ring(tx: &mut Tx<'_>, id: i64) -> Result<()> {
    let arguments: Option<serde_json::Value> = tx
        .conn()
        .query_row_cached(
            "SELECT arguments FROM background_jobs WHERE id=? AND job_class=?",
            params![id, RingRequest::CLASS],
            |row| row.get(0),
        )
        .optional()?;
    let Some(arguments) = arguments else {
        return Ok(());
    };
    if arguments["delivered"] == 1 || arguments["cancelled"] == 1 || arguments["superseded"] == 1 {
        return Ok(());
    }
    let request = serde_json::from_value(arguments)
        .map_err(|error| crate::Error::Other(error.to_string()))?;
    publish_ring_with_policy(tx, &request, None)
}

/// The next callback supersedes legacy pending frames for this caller/room,
/// across banner and item forms. Dedupe never calls this function.
fn enqueue_ring(tx: &mut Tx<'_>, request: &RingRequest) -> Result<()> {
    if request.invitation["eventType"] == "huddle_started"
        && request.invitation["state"] == "unread"
    {
        let room = request.invitation["roomId"]
            .as_i64()
            .ok_or_else(|| crate::Error::Other("huddle invitation has no room".into()))?;
        if !invitation_allowed(tx.conn(), request.recipient_id, room, tx.now())? {
            return Ok(());
        }
    }
    let item = request.invitation["activityItemId"]
        .as_i64()
        .unwrap_or_default();
    tx.conn().execute_cached(
        "UPDATE background_jobs SET arguments=json_set(arguments,'$.superseded',1) WHERE job_class=? AND json_extract(arguments,'$.recipient_id')=? AND json_extract(arguments,'$.invitation.roomId')=? AND (json_extract(arguments,'$.invitation.activityItemId')=? AND ?!=0 OR json_extract(arguments,'$.sender_id')=?)",
        params![RingRequest::CLASS, request.recipient_id, request.invitation["roomId"].as_i64(), item, item, request.sender_id],
    )?;
    // Rails sends this callback synchronously after commit (activity_item.rb:224,
    // huddle_grant.rb:562). Retain an acknowledged queue envelope for compatibility
    // with older workers; it must never deliver the same frame a second time.
    let mut event = Event::job(request);
    if let Event::Job(job) = &mut event {
        job.arguments["delivered"] = serde_json::json!(1);
    }
    tx.emit_after_commit(event);
    let room_id = ring_room(tx.conn(), request)?;
    let scope = crate::RoomMuteScope::load(tx.conn(), room_id, request.recipient_id)?;
    let sound = !UserStatusSettings::find(tx.conn(), request.recipient_id)?
        .notification_preferences
        .muted_in_scope(room_id, scope, tx.now())
        && ring_allowed(
            tx.conn(),
            request.recipient_id,
            Some(request.sender_id),
            tx.now(),
            None,
        )?;
    publish_current_ring(tx, request, sound)?;
    Ok(())
}

fn invitation_allowed(
    conn: &Connection,
    recipient: i64,
    room: i64,
    now: Timestamp,
) -> Result<bool> {
    let Some(member) = crate::Membership::find_by_room_and_user(conn, room, recipient)? else {
        return Ok(false);
    };
    let scope = crate::RoomMuteScope::load(conn, room, recipient)?;
    let preferences = super::notification_policy::NotificationPreferences::load(conn, recipient)?;
    Ok(!preferences.muted_in_scope(room, scope, now)
        && !matches!(
            preferences.involvement(room, member.involvement),
            Some(crate::Involvement::Nothing | crate::Involvement::Invisible)
        ))
}

fn ring_room(conn: &Connection, request: &RingRequest) -> Result<i64> {
    if let Some(id) = request.grant_id {
        return Ok(HuddleGrant::find_by_id(conn, id)?
            .ok_or(crate::Error::RecordNotFound("HuddleGrant"))?
            .room_id);
    }
    request
        .invitation
        .get("roomId")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| crate::Error::Other("huddle invitation has no room".into()))
}

/// `Huddle::RingPolicy.ring?`: an override replaces the entire sound decision.
/// Production reads the current WS17 settings/cache and the actual caller's allowance.
pub fn ring_allowed(
    conn: &Connection,
    recipient_id: i64,
    caller_id: Option<i64>,
    now: Timestamp,
    quiet_check: Option<&dyn Fn(&UserStatusSettings) -> bool>,
) -> Result<bool> {
    let recipient = UserStatusSettings::find(conn, recipient_id)?;
    if let Some(check) = quiet_check {
        return Ok(!check(&recipient));
    }
    let exceptions =
        super::notification_policy::dnd_exceptions_for(conn, &[recipient_id], caller_id)?;
    Ok(NotificationPolicy {
        room_id: None,
        room_mute_scope: None,
        recipient: Some(&recipient),
        kind: NotificationKind::Huddle,
        room_involvement: None,
        thread_involvement: None,
        mentioned: false,
        reply_to_recipient: false,
        keyword_matched: false,
        dnd_exception: exceptions.contains(&recipient_id),
        now,
    }
    .sound())
}

pub fn publish_ring_with_policy(
    tx: &mut Tx<'_>,
    request: &RingRequest,
    quiet_check: Option<&dyn Fn(&UserStatusSettings) -> bool>,
) -> Result<()> {
    let Some(current) = current_ring(tx, request)? else {
        return Ok(());
    };
    let room_id = ring_room(tx.conn(), &current)?;
    let scope = crate::RoomMuteScope::load(tx.conn(), room_id, current.recipient_id)?;
    let sound = !UserStatusSettings::find(tx.conn(), current.recipient_id)?
        .notification_preferences
        .muted_in_scope(room_id, scope, tx.now())
        && ring_allowed(
            tx.conn(),
            current.recipient_id,
            Some(current.sender_id),
            tx.now(),
            quiet_check,
        )?;
    publish_current_ring(tx, &current, sound)?;
    Ok(())
}

/// WS17 evaluates kind=huddle sound policy, then calls this in its write transaction.
/// The request is not a policy decision and must never be published with an assumed decision.
pub fn publish_ring(tx: &mut Tx<'_>, request: &RingRequest, sound_allowed: bool) -> Result<()> {
    if let Some(current) = current_ring(tx, request)? {
        publish_current_ring(tx, &current, sound_allowed)?;
    }
    Ok(())
}

fn publish_current_ring(tx: &mut Tx<'_>, request: &RingRequest, sound_allowed: bool) -> Result<()> {
    let mut invitation = request.invitation.clone();
    let ignored =
        super::ignore_policy::ignored(tx.conn(), request.recipient_id, request.sender_id)?;
    invitation["silent"] = serde_json::Value::Bool(!sound_allowed || ignored);
    if ignored {
        invitation["unchanged"] = serde_json::Value::Bool(true);
    }
    tx.emit_after_commit(Event::broadcast(&Broadcast::Cable {
        stream: format!("user_{}_activity", request.recipient_id),
        payload: serde_json::json!({"activityItemId":invitation["activityItemId"], "huddleInvitation":invitation}),
    }));
    Ok(())
}

/// Legacy queued jobs recover the current row after access removal, item resolution, or call end.
/// Synchronous ActivityItem callbacks instead use their saved instance below.
fn current_ring(tx: &Tx<'_>, request: &RingRequest) -> Result<Option<RingRequest>> {
    let Some(viewer) =
        User::find_by_id(tx.conn(), request.recipient_id)?.filter(|u| u.is_active() && !u.is_bot())
    else {
        return Ok(None);
    };
    let item_id = request.invitation["activityItemId"]
        .as_i64()
        .unwrap_or_default();
    let current = if item_id != 0 {
        let item = match ActivityItem::find(tx.conn(), item_id) {
            Ok(item) if item.user_id == viewer.id => item,
            Ok(_) | Err(crate::Error::RecordNotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        if request.grant_id.is_some_and(|id| id != item.source_id) {
            return Ok(None);
        }
        if request.invited_at != Some(item.created_at.as_microsecond()) {
            return Ok(None);
        }
        let Some(current) = item_ring_request(tx, &item)? else {
            return Ok(None);
        };
        if request.invitation["eventType"] != current.invitation["eventType"]
            || request.invitation["state"] != current.invitation["state"]
        {
            return Ok(None);
        }
        current
    } else {
        let Some(grant) = request
            .grant_id
            .map(|id| HuddleGrant::find_by_id(tx.conn(), id))
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        if grant.user_id != request.sender_id {
            return Ok(None);
        }
        if request.invited_at.is_none() {
            return Ok(None);
        }
        let Some(room) = Room::find_by_id(tx.conn(), grant.room_id)? else {
            return Ok(None);
        };
        let Some(caller) = User::find_by_id(tx.conn(), grant.user_id)? else {
            return Ok(None);
        };
        RingRequest {
            recipient_id: viewer.id,
            sender_id: caller.id,
            grant_id: Some(grant.id),
            invited_at: request.invited_at,
            invitation: serde_json::json!({"activityItemId":0,"eventType":"huddle_started","state":"unread","roomId":room.id,"roomName":room.direct_display_name(tx.conn(),Some(&viewer),None)?,"roomPath":format!("/rooms/{}",room.id),"callerName":caller.display_name(),"readPath":"","handledPath":""}),
        }
    };
    let grant = HuddleGrant::find_by_id(tx.conn(), current.grant_id.unwrap())?.unwrap();
    let Some(room) = Room::find_by_id(tx.conn(), grant.room_id)? else {
        return Ok(None);
    };
    if crate::Membership::find_by_room_and_user(tx.conn(), room.id, viewer.id)?.is_none() {
        return Ok(None);
    }
    if current.invitation["eventType"] == "huddle_started"
        && current.invitation["state"] == "unread"
    {
        if room.deleted_at.is_some() {
            return Ok(None);
        }
        if !invitation_allowed(tx.conn(), viewer.id, room.id, tx.now())? {
            return Ok(None);
        }
        // Group rings belong to the call: another live participant keeps them
        // going after the starter leaves (HuddleGrant#others_in_call?).
        if grant.revoked() && !tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE room_id=? AND revoked_at IS NULL AND last_seen_at>?)",params![room.id,tx.now().ago(SignedDuration::from_secs(20))],|r|r.get::<_,bool>(0))? { return Ok(None); }
    }
    Ok(Some(current))
}

fn item_ring_request(tx: &Tx<'_>, item: &ActivityItem) -> Result<Option<RingRequest>> {
    if item.source_type != "HuddleGrant"
        || !matches!(item.event_type.as_str(), "huddle_started" | "huddle_missed")
    {
        return Ok(None);
    }
    let Some(grant) = HuddleGrant::find_by_id(tx.conn(), item.source_id)? else {
        return Ok(None);
    };
    let Some(room) = Room::find_by_id(tx.conn(), grant.room_id)? else {
        return Ok(None);
    };
    let Some(caller) = User::find_by_id(tx.conn(), grant.user_id)? else {
        return Ok(None);
    };
    let viewer = User::find(tx.conn(), item.user_id)?;
    let name = if room.direct() {
        let names = query_all(
            tx.conn(),
            "SELECT users.* FROM users INNER JOIN memberships ON users.id=memberships.user_id WHERE memberships.room_id=? AND users.id!=?",
            params![room.id, viewer.id],
            |r| Ok(User::from_row(r)?.display_name().to_owned()),
        )?;
        Some(match names.len() {
            0 => viewer.display_name().to_owned(),
            1 => names[0].clone(),
            2 => format!("{} and {}", names[0], names[1]),
            n => format!("{}, and {}", names[..n - 1].join(", "), names[n - 1]),
        })
    } else {
        room.name.clone()
    };
    Ok(Some(RingRequest {
        recipient_id: viewer.id,
        sender_id: caller.id,
        grant_id: Some(grant.id),
        invited_at: Some(item.created_at.as_microsecond()),
        invitation: serde_json::json!({
            "activityItemId":item.id,"eventType":item.event_type,
            "state":if item.handled_at.is_some(){"handled"}else if item.read_at.is_some(){"read"}else{"unread"},
            "roomId":room.id,"roomName":name,"roomPath":format!("/rooms/{}",room.id),"callerName":caller.display_name(),
            "readPath":format!("/activity/{}/read?state=read",item.id),
            "handledPath":format!("/activity/{}/handled?state=handled",item.id),
        }),
    }))
}

/// Returning false preserves ordinary activity frames for other source/event types.
pub(crate) fn enqueue_item_ring(tx: &mut Tx<'_>, item: &ActivityItem) -> Result<bool> {
    let Some(request) = item_ring_request(tx, item)? else {
        return Ok(false);
    };
    enqueue_ring(tx, &request)?;
    Ok(true)
}

/// Rails runs this after issuance commits. Each item mutation and its durable
/// jobs commit together; a later recipient failing keeps earlier items intact.
pub(crate) fn after_issued(
    tx: &mut Tx<'_>,
    grant: &HuddleGrant,
    previous_issue: Option<Timestamp>,
) -> Result<()> {
    let open = query_all(
        tx.conn(),
        "SELECT ai.id FROM activity_items ai JOIN huddle_grants g ON g.id=ai.source_id WHERE ai.source_type='HuddleGrant' AND ai.event_type IN ('huddle_started','huddle_missed') AND ai.user_id=? AND g.room_id=? AND ai.handled_at IS NULL ORDER BY ai.id",
        params![grant.user_id, grant.room_id],
        |r| r.get::<_, i64>(0),
    )?;
    for id in open {
        crate::database::run_write(tx.conn(), tx.env(), |tx| {
            ActivityItem::find(tx.conn(), id)?.mark_handled(tx)?;
            Ok(())
        })?;
    }
    let banner_invitations = tx.env().huddle_banner_invitations.clone();
    let room_id = grant.room_id;
    let user_id = grant.user_id;
    tx.on_commit_success(move || {
        banner_invitations.mark_joined(room_id, user_id);
    });
    let attempt_at = tx.now();
    let dedup = attempt_at.ago(SignedDuration::from_secs(120));
    if previous_issue.is_some_and(|at|at>=dedup) || tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE room_id=? AND user_id=? AND id!=? AND created_at>=?)",params![grant.room_id,grant.user_id,grant.id,dedup],|r|r.get::<_,bool>(0))? { return Ok(()); }
    let room = Room::find(tx.conn(), grant.room_id)?;
    if !room.direct() {
        return Ok(());
    }
    let involvement = super::notification_policy::involvement_sql("m", "u.inbox_preferences");
    let recipients = query_all(
        tx.conn(),
        &format!(
            "SELECT u.* FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.room_id=? AND u.id!=? AND u.status=0 AND u.role!=2 AND ({involvement} IS NULL OR {involvement} NOT IN ('nothing','invisible')) ORDER BY u.id"
        ),
        params![room.id, grant.user_id],
        User::from_row,
    )?;
    for recipient in recipients {
        crate::database::run_write(tx.conn(), tx.env(), |tx| {
            invite_recipient(tx, grant, &room, &recipient, attempt_at, dedup)
        })?;
    }
    Ok(())
}

fn invite_recipient(
    tx: &mut Tx<'_>,
    grant: &HuddleGrant,
    room: &Room,
    recipient: &User,
    attempt_at: Timestamp,
    dedup: Timestamp,
) -> Result<()> {
    if !invitation_allowed(tx.conn(), recipient.id, room.id, attempt_at)? {
        return Ok(());
    }
    let in_call = tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE room_id=? AND user_id=? AND last_seen_at>?)",params![room.id,recipient.id,attempt_at.ago(SignedDuration::from_secs(20))],|r|r.get::<_,bool>(0))?;
    let recent = tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM activity_items ai JOIN huddle_grants g ON g.id=ai.source_id WHERE ai.source_type='HuddleGrant' AND ai.event_type IN ('huddle_started','huddle_missed') AND ai.user_id=? AND g.room_id=? AND ai.created_at>=?)",params![recipient.id,room.id,dedup],|r|r.get::<_,bool>(0))?;
    if in_call || recent {
        return Ok(());
    }
    if !huddle_notices::invitations_enabled(tx.conn(), recipient.id)? {
        let caller = User::find(tx.conn(), grant.user_id)?;
        let name = room.direct_display_name(tx.conn(), Some(recipient), None)?;
        enqueue_ring(
            tx,
            &RingRequest {
                recipient_id: recipient.id,
                sender_id: caller.id,
                grant_id: Some(grant.id),
                invited_at: Some(attempt_at.as_microsecond()),
                invitation: serde_json::json!({"activityItemId":0,"eventType":"huddle_started","state":"unread","roomId":room.id,"roomName":name,"roomPath":format!("/rooms/{}",room.id),"callerName":caller.display_name(),"readPath":"","handledPath":""}),
            },
        )?;
        // Record every emitted banner so a later grant-scoped leave knows which grant owns the
        // viewer's latest ringing banner; mark it already answered when another participant is
        // live so leave/overdue resolution never posts a false missed note.
        let already_occupied: bool = tx.conn().query_row_cached(
            "SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE room_id=? AND user_id!=? AND revoked_at IS NULL AND last_seen_at>?)",
            params![room.id, grant.user_id, attempt_at.ago(SignedDuration::from_secs(20))],
            |r| r.get(0),
        )?;
        let banner_invitations = tx.env().huddle_banner_invitations.clone();
        let room_id = room.id;
        let grant_id = grant.id;
        let caller_id = caller.id;
        let recipient_id = recipient.id;
        tx.on_commit_success(move || {
            banner_invitations.record(
                room_id,
                crate::database::PendingBannerInvitation {
                    grant_id,
                    caller_id,
                    recipient_id,
                    invited_at: attempt_at,
                    answered: already_occupied,
                },
            );
        });
        return Ok(());
    }
    let owned =
        ActivityItem::find_by_user_and_source(tx.conn(), recipient.id, "HuddleGrant", grant.id)?;
    let item = if let Some(item) = owned {
        if item.handled_at.is_none()
            && item.event_type == "huddle_started"
            && item.created_at >= dedup
        {
            return Ok(());
        }
        refresh(tx, &item, grant.id, attempt_at)?
    } else {
        let attempt = tx.conn().query_row_cached("SELECT ai.id FROM activity_items ai JOIN huddle_grants g ON g.id=ai.source_id WHERE ai.source_type='HuddleGrant' AND ai.event_type IN ('huddle_started','huddle_missed') AND ai.user_id=? AND g.room_id=? AND g.user_id=? AND ai.handled_at IS NULL AND ai.created_at>=? ORDER BY ai.created_at DESC LIMIT 1",params![recipient.id,room.id,grant.user_id,attempt_at.ago(SignedDuration::from_secs(600))],|r|r.get::<_,i64>(0)).optional()?;
        if let Some(id) = attempt {
            let item = ActivityItem::find(tx.conn(), id)?;
            if item.handled_at.is_some() || item.created_at >= dedup {
                return Ok(());
            }
            refresh(tx, &item, grant.id, attempt_at)?
        } else {
            ActivityItem::refresh_unread_at(
                tx,
                recipient.id,
                "HuddleGrant",
                grant.id,
                "huddle_started",
                attempt_at,
            )?
        }
    };
    tx.emit_after_commit(Event::job(&PushInvitationJob {
        activity_item_id: item.id,
    }));
    Ok(())
}

fn refresh(
    tx: &mut Tx<'_>,
    item: &ActivityItem,
    source: i64,
    at: Timestamp,
) -> Result<ActivityItem> {
    tx.conn().execute_cached("UPDATE activity_items SET source_id=?,event_type='huddle_started',read_at=NULL,handled_at=NULL,created_at=?,updated_at=? WHERE id=?",params![source,at,at,item.id])?;
    ActivityItem::broadcast_change(tx, item.user_id, item.id)?;
    ActivityItem::find(tx.conn(), item.id)
}
/// Also used lazily by WS12's inbox. Revoked grants intentionally count as join evidence,
/// as Rails' resolver tests issuance/liveness without the `active` scope.
pub fn resolve_overdue(tx: &mut Tx<'_>, user_id: Option<i64>) -> Result<()> {
    let ids = overdue_ids(tx.conn(), tx.now(), user_id)?;
    for id in ids {
        resolve_item(tx, id)?;
    }
    resolve_overdue_banners(tx, user_id)?;
    Ok(())
}

/// Resolves banner-only (`huddle_invitations == false`) invitations that aged past 45s without a
/// `call_ended` event (e.g. caller disconnected without leaving), recording the deduplicated DM
/// missed note when nobody joined.
pub fn resolve_overdue_banners(tx: &mut Tx<'_>, user_id: Option<i64>) -> Result<()> {
    let now = tx.now();
    let cutoff = now.ago(SignedDuration::from_secs(45));
    let overdue = tx
        .env()
        .huddle_banner_invitations
        .snapshot_overdue(cutoff, user_id);
    for (room_id, entry) in overdue {
        tx.atomic(|tx| {
            if !entry.answered && entry.recipient_id != entry.caller_id {
                let joined: bool = tx.conn().query_row_cached(
                    "SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE room_id=? AND user_id=? AND (last_issued_at>=? OR last_seen_at>?))",
                    params![
                        room_id,
                        entry.recipient_id,
                        entry.invited_at,
                        now.ago(SignedDuration::from_secs(20))
                    ],
                    |r| r.get(0),
                )?;
                if !joined
                    && let Some(room) = Room::find_by_id(tx.conn(), room_id)?
                    && let Some(grant) = HuddleGrant::find_by_id(tx.conn(), entry.grant_id)?
                {
                    huddle_notices::record_missed_huddle_note(tx, &room, &grant, entry.invited_at)?;
                }
            }
            let banner_invitations = tx.env().huddle_banner_invitations.clone();
            let resolved = vec![entry];
            tx.on_commit_success(move || {
                banner_invitations.remove_resolved(room_id, &resolved);
            });
            Ok(())
        })?;
    }
    Ok(())
}

pub fn overdue_for(
    conn: &Connection,
    env: &crate::Env,
    viewer: i64,
    now: Timestamp,
) -> Result<bool> {
    let cutoff = now.ago(SignedDuration::from_secs(45));
    Ok(!env.huddle_banner_invitations.snapshot_overdue(cutoff, Some(viewer)).is_empty()
        || conn.query_row_cached(
            "SELECT EXISTS(SELECT 1 FROM activity_items WHERE user_id=? AND event_type='huddle_started' AND handled_at IS NULL AND created_at<?)",
            params![viewer, cutoff], |row| row.get(0))?)
}

/// The in-process loop commits one item at a time, matching Rails' per-item transactions.
pub fn overdue_ids(
    conn: &crate::Connection,
    now: Timestamp,
    user_id: Option<i64>,
) -> Result<Vec<i64>> {
    query_all(
        conn,
        "SELECT id FROM activity_items WHERE event_type='huddle_started' AND handled_at IS NULL AND created_at<? AND (? IS NULL OR user_id=?) ORDER BY id",
        params![now.ago(SignedDuration::from_secs(45)), user_id, user_id],
        |r| r.get(0),
    )
}

pub fn resolve_item(tx: &mut Tx<'_>, id: i64) -> Result<()> {
    let item = match ActivityItem::find(tx.conn(), id) {
        Ok(item) => item,
        Err(crate::Error::RecordNotFound(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    // An issuance or another resolver may have handled it after the loop's read.
    if item.source_type != "HuddleGrant"
        || item.event_type != "huddle_started"
        || item.handled_at.is_some()
        || item.created_at >= tx.now().ago(SignedDuration::from_secs(45))
    {
        return Ok(());
    }
    let Some(grant) = HuddleGrant::find_by_id(tx.conn(), item.source_id)? else {
        return Ok(());
    };
    let joined=tx.conn().query_row_cached("SELECT EXISTS(SELECT 1 FROM huddle_grants WHERE room_id=? AND user_id=? AND (last_issued_at>=? OR last_seen_at>?))",params![grant.room_id,item.user_id,item.created_at,tx.now().ago(SignedDuration::from_secs(20))],|r|r.get::<_,bool>(0))?;
    if joined {
        item.mark_handled(tx)?;
    } else {
        tx.conn().execute_cached(
            "UPDATE activity_items SET event_type='huddle_missed',updated_at=? WHERE id=?",
            params![tx.now(), item.id],
        )?;
        if let Some(room) = Room::find_by_id(tx.conn(), grant.room_id)? {
            huddle_notices::record_missed_huddle_note(tx, &room, &grant, item.created_at)?;
        }
        ActivityItem::broadcast_change(tx, item.user_id, item.id)?;
    }
    Ok(())
}
