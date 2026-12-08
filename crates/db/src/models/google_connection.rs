//! Connection state changes and durable producers (`Google::ConnectionsController`).
use super::{
    audit_log::{AuditLog, Context, NewAuditLog, Target},
    google_account::{ConnectionGrant, GoogleAccount},
    google_calendar::{
        CleanupOwner, DisconnectCleanupJob, MeetLinkJob, MeetingRefreshJob, SyncEntryJob,
        WatchChannelJob,
    },
};
use crate::{Event, Result, Tx, User};
use rails_compat::{Secrets, ar_encryption::ArEncryption};
use serde_json::json;
pub fn finish(
    tx: &mut Tx<'_>,
    enc: &ArEncryption,
    grant: ConnectionGrant,
    user: &User,
    context: &Context,
) -> Result<bool> {
    let account = GoogleAccount::save_connection(tx, enc, grant)?;
    if !account.calendar() {
        return Ok(false);
    }
    AuditLog::record(
        tx,
        NewAuditLog {
            action: "google.account.connect".into(),
            target: Some(Target::from(user)),
            changes: Some(json!({"email":account.email})),
            ..Default::default()
        },
        context,
    )?;
    let events=tx.conn().prepare("SELECT ea.event_id FROM event_attendances ea JOIN events e ON e.id=ea.event_id WHERE ea.user_id=? AND ea.response IN ('going','maybe') AND e.cancelled_at IS NULL AND COALESCE(e.ends_at,e.starts_at)>=?")?.query_map(rusqlite::params![user.id,tx.now()],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for event_id in events {
        tx.emit_after_commit(Event::job(&SyncEntryJob {
            event_id,
            user_id: user.id,
        }));
    }
    let events=tx.conn().prepare("SELECT id FROM events WHERE organizer_id=? AND meet_link_requested=1 AND (meet_link IS NULL OR meet_link='') ORDER BY id")?.query_map([user.id],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    for event_id in events {
        tx.emit_after_commit(Event::job(&MeetLinkJob { event_id }));
    }
    tx.emit_after_commit(Event::job(&WatchChannelJob((user.id,))));
    let enabled = tx.conn().query_row(
        "SELECT meeting_status_enabled OR ooo_calendar_enabled FROM users WHERE id=?",
        [user.id],
        |r| r.get::<_, bool>(0),
    )?;
    if enabled {
        tx.emit_after_commit(Event::job(&MeetingRefreshJob { user_id: user.id }));
    }
    Ok(true)
}
/// The push channel a disconnect removed: the one its remote stop ends.
#[derive(Clone)]
pub struct CapturedChannel {
    pub channel_id: String,
    pub resource_id: Option<String>,
}

/// What a committed disconnect removed and still has to stop at Google: the grant, as it was
/// stored, and its push channel.
pub struct Disconnected {
    pub account: GoogleAccount,
    pub channel: Option<CapturedChannel>,
}

/// Removes the member's Google grant. Every local change commits together with the durable
/// cleanup that deletes the entries' remote copies and revokes the grant: the meeting cache and
/// the organizer's Meet links, the calendar entries, the push channels, the grant and the audit.
/// A rejected cleanup job rolls all of it back. Returns what the caller stops remotely once this
/// commits, or `None`, writing nothing, when the member has no grant.
pub fn disconnect(
    tx: &mut Tx<'_>,
    user: &User,
    secrets: &Secrets,
    context: &Context,
) -> Result<Option<Disconnected>> {
    use rusqlite::OptionalExtension;
    let id = user.id;
    let Some(account) = GoogleAccount::for_user(tx.conn(), id)? else {
        return Ok(None);
    };
    let channel = tx
        .conn()
        .query_row(
            "SELECT channel_id,resource_id FROM calendar_push_channels WHERE user_id=?",
            [id],
            |r| {
                Ok(CapturedChannel {
                    channel_id: r.get(0)?,
                    resource_id: r.get(1)?,
                })
            },
        )
        .optional()?;
    let removed = tx
        .conn()
        .execute("DELETE FROM calendar_meeting_caches WHERE user_id=?", [id])?;
    if removed != 0 {
        let status = crate::UserStatusSettings::find(tx.conn(), id)?;
        status.claim_ooo_broadcast(tx, status.out_of_office(tx.now()), tx.now())?;
        // claim_ooo_broadcast deliberately keeps the loaded attributes, as update_all does.
        status.announce_ooo(tx)?;
    }
    // The cleared Meet links must leave the open calendar screens of every room they were in.
    let rooms = tx
        .conn()
        .prepare(
            "SELECT DISTINCT room_id FROM events WHERE organizer_id=? AND meet_link IS NOT NULL AND meet_link!='' ORDER BY room_id",
        )?
        .query_map([id], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    tx.conn().execute("UPDATE events SET meet_link=NULL WHERE organizer_id=? AND meet_link IS NOT NULL AND meet_link!=''", [id])?;
    for room_id in rooms {
        super::calendar_event::broadcast_room_events(tx, room_id);
    }
    let remote_ids = tx
        .conn()
        .prepare("SELECT google_event_id FROM event_calendar_entries WHERE user_id=?")?
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    super::google_entry::delete_all_for_user(tx, id)?;
    tx.conn()
        .execute("DELETE FROM calendar_push_channels WHERE user_id=?", [id])?;
    tx.conn()
        .execute("DELETE FROM google_accounts WHERE id=?", [account.id])?;
    if let Some(blob) = account.cleanup_snapshot(secrets, tx.now().jiff()) {
        tx.emit_after_commit(Event::job(&DisconnectCleanupJob((
            remote_ids,
            json!(blob),
            Some(account.id),
            Some(CleanupOwner::of(&account)),
        ))));
    }
    AuditLog::record(
        tx,
        NewAuditLog {
            action: "google.account.disconnect".into(),
            target: Some(Target::from(user)),
            changes: Some(json!({"email":account.email})),
            ..Default::default()
        },
        context,
    )?;
    Ok(Some(Disconnected { account, channel }))
}

/// Google state in User#deactivate. Durable cleanup and entry syncs share the user write.
/// The authorized application caller stops the remote channel before taking the writer.
pub fn deactivate(tx: &mut Tx<'_>, user_id: i64, secrets: &Secrets) -> Result<()> {
    let ids = tx
        .conn()
        .prepare("SELECT event_id FROM event_calendar_entries WHERE user_id=?")?
        .query_map([user_id], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut account = GoogleAccount::for_user(tx.conn(), user_id)?;
    if let Some(account) = &mut account
        && account.usable(tx, &ArEncryption::new(secrets))?
    {
        let snapshot = account.cleanup_snapshot(secrets, tx.now().jiff());
        tx.emit_after_commit(Event::job(&DisconnectCleanupJob((
            vec![],
            json!(snapshot),
            Some(account.id),
            Some(CleanupOwner::of(account)),
        ))));
    }
    tx.conn().execute(
        "DELETE FROM calendar_push_channels WHERE user_id=?",
        [user_id],
    )?;
    tx.conn().execute(
        "DELETE FROM calendar_meeting_caches WHERE user_id=?",
        [user_id],
    )?;
    if let Some(account) = &mut account {
        account.mark_disconnected(tx, "Account deactivated")?;
    }
    for event_id in ids {
        tx.emit_after_commit(Event::job(&SyncEntryJob { event_id, user_id }));
    }
    Ok(())
}
