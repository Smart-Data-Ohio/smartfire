//! JSON sync publications.
use super::Cable;
use super::sync::{self, RendererSlot, SyncRenderer};
use campfire_db::models::activity_item::{ActivityItemsRead, ActivityItemsRemoved};
use campfire_db::models::notification_policy::NotificationPreferences;
use campfire_db::rich_text::RichText;
use campfire_db::{Connection, Involvement, Membership, Message, Room};

#[derive(Clone)]
pub struct Broadcasts {
    server: Cable,
    sync: RendererSlot,
    clock: std::sync::Arc<dyn campfire_db::Clock>,
}

impl Broadcasts {
    pub fn new(server: Cable, clock: std::sync::Arc<dyn campfire_db::Clock>) -> Self {
        Self {
            server,
            sync: RendererSlot::default(),
            clock,
        }
    }

    /// Installs the renderer for sync payloads.
    pub fn install_sync_renderer(&self, renderer: std::sync::Arc<dyn SyncRenderer>) {
        self.sync.install(renderer);
    }

    pub fn user_updated(&self, user: campfire_api_types::User, direct_rooms: &[Room]) {
        sync::user_updated(&self.server, user);
        for room in direct_rooms {
            sync::management_sidebar_rows_later(&self.server, &self.sync, room.id, None);
        }
    }

    /// Drains deferred sync events before test assertions count socket publications.
    #[cfg(feature = "test-support")]
    pub async fn settle_sync(&self) {
        self.sync.settle().await;
    }

    /// `sidebar.row.upserted` after an open-room join. The joiner's row is new. Every other
    /// member's row carries `refreshRoom`, so a room they have open reloads its member count and
    /// members pane.
    pub fn joined_open_room(&self, conn: &Connection, membership_id: i64) {
        sync::joined_open_room(&self.server, &self.sync, conn, membership_id);
    }

    /// `message.created` (or `message.updated`) for a message a broadcast point outside this
    /// type rendered.
    pub fn sync_message(&self, conn: &Connection, message: &Message, created: bool) {
        sync::message(&self.server, &self.sync, conn, message, created);
    }

    pub fn sync_message_checked(
        &self,
        conn: &Connection,
        message: &Message,
        created: bool,
    ) -> bool {
        sync::checked_message(&self.server, &self.sync, conn, message, created)
    }

    pub fn sync_digest_messages(
        &self,
        conn: &Connection,
        messages: &[Message],
    ) -> Option<Vec<i64>> {
        sync::checked_messages(&self.server, &self.sync, conn, messages)
    }

    pub fn sync_digest_message(&self, conn: &Connection, message: &Message) -> bool {
        sync::checked_message(&self.server, &self.sync, conn, message, true)
    }

    /// `thread.indicator` (and `thread.updated`) for the indicator replace of a thread's parent
    /// message, which a broadcast point outside this type rendered: read afresh later.
    pub fn sync_thread_indicator(&self, parent_message_id: i64) {
        sync::thread_indicator_later(&self.server, &self.sync, parent_message_id);
    }

    /// `sidebar.row.upserted` for the people a new message made the room unread for, read
    /// afresh later: their counts changed. For an unread ping a broadcast point outside this
    /// type sent.
    pub fn sync_unread_rows(&self, room_id: i64, user_ids: Vec<i64>) {
        sync::sidebar_rows_later(&self.server, &self.sync, room_id, Some(user_ids));
    }

    /// `activity.item` for an `ActivityChannel` frame (`user_<id>_activity`) a broadcast point
    /// outside this type sent: the item is read afresh later.
    pub fn sync_activity_stream(&self, stream: &str, payload: &serde_json::Value) {
        sync::activity_stream(&self.server, &self.sync, stream, payload);
    }

    /// `activity.item` for an item changed without an `ActivityChannel` frame.
    pub fn sync_activity_item(&self, user_id: i64, item_id: i64) {
        sync::activity_item_later(&self.server, &self.sync, user_id, item_id);
    }

    /// A recording slot, including the room of a source with no personally stored item.
    pub fn sync_activity_recorded(
        &self,
        recorded: campfire_db::models::activity_item::ActivityItemRecorded,
    ) {
        sync::activity_item_in_room_later(
            &self.server,
            &self.sync,
            recorded.user_id,
            recorded.id,
            recorded.room_id,
        );
    }

    /// `message.notified` for the people a new message's push policy notifies.
    pub fn sync_message_notified(&self, rich_text: std::sync::Arc<dyn RichText>, message_id: i64) {
        sync::message_notified_later(
            &self.server,
            &self.sync,
            rich_text,
            self.clock.now(),
            message_id,
        );
    }

    /// `activity.removed` for removed inbox items.
    pub fn sync_activity_removed(&self, removed: ActivityItemsRemoved) {
        sync::activity_removed_later(&self.server, &self.sync, removed);
    }

    /// `activity.read` for bulk-read inbox items (mark all read or room/thread auto-clear).
    pub fn sync_activity_read(&self, read: ActivityItemsRead) {
        sync::activity_read_later(&self.server, &self.sync, read);
    }

    /// `scheduled.changed` or `scheduled.removed` for a scheduled message's change.
    pub fn sync_scheduled(
        &self,
        change: campfire_db::models::scheduled_message::ScheduledMessageChange,
    ) {
        sync::scheduled_later(&self.server, &self.sync, change);
    }

    /// `agent.status` for an agent's status, note, suspension or working presence change.
    pub fn sync_agent_status(&self, agent_id: i64) {
        sync::agent_status_later(&self.server, &self.sync, agent_id);
    }

    /// `agent.steps` for a parent whose steps changed.
    pub fn sync_agent_steps(&self, message_id: i64) {
        sync::agent_steps_later(&self.server, &self.sync, message_id);
    }

    /// `approval.updated` for an approval request that was decided, cancelled or expired.
    pub fn sync_approval(&self, approval_id: i64) {
        sync::approval_updated_later(&self.server, &self.sync, approval_id);
    }

    /// `tasks.changed` for a change to a person's Tasks.
    pub fn sync_tasks(&self, owner_id: i64) {
        sync::tasks_changed(&self.server, owner_id);
    }

    /// `sidebar.row.upserted`, `sidebar.category.upserted` and `sidebar.category.removed` for a
    /// change to a person's sidebar organisation.
    pub fn sync_organized(&self, change: campfire_db::models::room_category::SidebarOrganized) {
        sync::organized_later(&self.server, &self.sync, change);
    }

    /// The shared layout changed; each member receives only their visible rooms.
    pub fn sync_workspace_organized(
        &self,
        change: campfire_db::models::workspace_category::WorkspaceOrganized,
    ) {
        sync::workspace_organized_later(&self.server, &self.sync, change);
    }

    pub fn sync_workspace_layout_for_user(&self, user_id: i64) {
        sync::workspace_layout_for_user_later(&self.server, &self.sync, user_id);
    }

    /// `poll.updated` and the voter's `poll.ballot` for a vote or a close.
    pub fn sync_poll(&self, change: campfire_db::models::poll::PollChanged) {
        sync::poll_later(&self.server, &self.sync, change);
    }

    /// `events.changed` on the room's topic for a change to one of its events.
    pub fn sync_events_changed(&self, change: campfire_db::models::calendar_event::EventsChanged) {
        sync::events_changed(&self.server, change);
    }

    /// `room_doc.updated` on the room's topic for a change to its shared channel doc.
    pub fn sync_room_doc(&self, room_id: i64) {
        sync::room_doc_later(&self.server, &self.sync, room_id);
    }

    /// `thread_summaries.updated` on the thread's topic when shared summaries change.
    pub fn sync_thread_summaries(&self, room_id: i64, thread_id: i64) {
        sync::thread_summaries_changed(&self.server, room_id, thread_id);
    }

    /// `thread_spin_offs.updated` on the source thread's topic when its spin-offs change.
    pub fn sync_thread_spin_offs(&self, room_id: i64, thread_id: i64) {
        sync::thread_spin_offs_changed(&self.server, room_id, thread_id);
    }

    /// `message.cards` for each of `messages`, for a card slot's replace a broadcast point
    /// outside this type sent.
    pub fn sync_message_cards(&self, conn: &Connection, messages: &[campfire_db::Message]) {
        sync::message_cards(&self.server, &self.sync, conn, messages);
    }

    /// A management write's viewer-qualified row, including a hidden row refresh, after
    /// a broadcast point outside this type replaced its metadata or members.
    /// Read later, under the room's lock: a caller holding a reader (or on the database
    /// writer) never waits for that lock.
    pub fn sync_membership_row(&self, membership_id: i64) {
        sync::membership_row_later(&self.server, &self.sync, membership_id);
    }

    /// `sidebar.row.removed` after a person left a room (`Membership#broadcast_room_removal_to_user`,
    /// which the cable sink sends on the database writer): published later under the room's
    /// lock, after any row of the room read before the leave.
    pub fn sync_row_removed(&self, user_id: i64, room_id: i64) {
        sync::sidebar_row_removed_later(&self.server, &self.sync, user_id, room_id);
    }

    /// `Rooms::ReadsController#destroy`: the requester's other sessions mark the row unread.
    pub fn mark_room_unread(&self, user_id: i64, room_id: i64) {
        sync::room_unread(&self.server, user_id, room_id, None, false);
        // Its red count now takes in the pings after the new read position.
        self.sync_read_row(user_id, room_id);
    }

    /// Refresh the unread row after a reply or its parent was deleted.
    pub fn thread_refresh(&self, user_id: i64, room_id: i64, thread_id: i64) {
        sync::thread_unread(&self.server, user_id, thread_id, room_id, true);
    }

    /// A thread was started.
    pub fn thread_created(&self, thread_id: i64) {
        sync::thread_changed_later(&self.server, &self.sync, thread_id, true);
    }

    /// A thread was renamed, closed, reopened, locked or unlocked.
    pub fn thread_updated(&self, thread_id: i64) {
        sync::thread_changed_later(&self.server, &self.sync, thread_id, false);
    }

    /// A thread was deleted: its pings leave the room's red counts.
    pub fn thread_removed(&self, thread_id: i64, room_id: i64) {
        sync::thread_removed(&self.server, thread_id, room_id);
        sync::sidebar_rows_later(&self.server, &self.sync, room_id, None);
    }

    /// The person read a thread: its pings leave the room's red count.
    pub fn thread_read(&self, user_id: i64, thread_id: i64, room_id: i64) {
        sync::thread_read(&self.server, user_id, thread_id, room_id);
        self.sync_read_row(user_id, room_id);
    }

    /// Access grants also change discovery and existing subscriptions.
    pub fn thread_access_changed(
        &self,
        change: campfire_db::models::channel_thread::ThreadAccessChange,
    ) {
        sync::thread_access_changed(&self.server, &self.sync, change);
    }

    /// `sidebar.row.upserted` for the person's own row after they read the room or one of its
    /// threads, left a thread, or marked it unread, read afresh later: the server's count agrees
    /// with the read (and with the client's own clearing of it), so a reload doesn't bring a
    /// badge back.
    pub fn sync_read_row(&self, user_id: i64, room_id: i64) {
        sync::sidebar_rows_later(&self.server, &self.sync, room_id, Some(vec![user_id]));
    }

    // Message::Broadcasts (reference/app/models/message/broadcasts.rb)

    /// `message.broadcast_create`: append the message to its conversation (`thread || room`),
    /// then, unless it's a thread message or a system note, `broadcast_unread_room`.
    pub fn message_create(
        &self,
        conn: &Connection,
        room: &Room,
        message: &Message,
        rich_text: &dyn RichText,
    ) -> campfire_db::Result<()> {
        if !self.sync_message_checked(conn, message, true) {
            return Err(campfire_db::Error::Other(
                "message JSON publication failed".into(),
            ));
        }
        if message.thread_id.is_none() && !message.system_note {
            self.unread_room(conn, room, message, rich_text)?;
        }
        Ok(())
    }

    /// `broadcast_unread_room`: `{ roomId: }` to each member's `user_<id>_unreads`, leaving out
    /// active room mutes and legacy muted members the message doesn't mention (`unread_user_ids`).
    pub fn unread_room(
        &self,
        conn: &Connection,
        room: &Room,
        message: &Message,
        rich_text: &dyn RichText,
    ) -> campfire_db::Result<()> {
        if !self.server.sync_wanted() {
            return Ok(());
        }
        let user_ids = unread_user_ids(conn, room, message, rich_text, self.clock.now())?;
        let mentioned: Vec<i64> = message
            .mentionees(conn, rich_text)?
            .iter()
            .map(|user| user.id)
            .collect();
        let blockers = campfire_db::models::ignore_policy::blockers_of(conn, message.creator_id)?;
        // Authors still need their sidebar refreshed, but never get an unread ping.
        for &user_id in user_ids.iter().filter(|id| **id != message.creator_id) {
            sync::room_unread_with_policy(
                &self.server,
                user_id,
                room.id,
                Some(message.id),
                mentioned.contains(&user_id),
                blockers.contains(&user_id),
            );
        }
        // A direct row previews its newest root, so every member's row changes with one.
        if room.direct() && previews(message) {
            self.direct_preview_later(room, message);
        } else {
            sync::sidebar_rows_later(&self.server, &self.sync, room.id, Some(user_ids));
        }
        Ok(())
    }

    /// `message.broadcast_remove`: `broadcast_remove_to message_stream_target, :messages`.
    /// MessagesController#destroy and `User#remove_banned_content`.
    pub fn message_remove(&self, room: &Room, message: &Message) {
        sync::message_removed(&self.server, message);
        if let Some(thread_id) = message.thread_id {
            sync::room_files_changed_later(&self.server, &self.sync, thread_id);
        }
        // Its unread count and pings, and their inbox items, went with it; every member's row
        // is read afresh, which also moves a direct row's preview back to the message before.
        sync::sidebar_rows_later(&self.server, &self.sync, room.id, None);
    }

    /// A direct row previews its newest root message (`SidebarRow.lastMessage`): after one is
    /// created, edited or removed, every member's row is read afresh if it is (or was) the
    /// newest, so the preview follows (or falls back to the message before).
    fn direct_preview_later(&self, room: &Room, message: &Message) {
        if room.direct() && previews(message) {
            sync::direct_preview_later(&self.server, &self.sync, message);
        }
    }

    /// A message edit also changes the newest direct-message preview.
    pub fn message_replace(&self, room: &Room, message: &Message) {
        sync::message_updated_later(&self.server, &self.sync, message.id);
        self.direct_preview_later(room, message);
    }

    pub fn message_reactions_replace(&self, message: &Message) {
        sync::message_reactions_later(&self.server, &self.sync, message.id);
    }

    pub fn room_remove(&self, room: &Room) {
        sync::room_removed(&self.server, &self.sync, room.id);
    }

    pub fn sync_management_sidebar_rows(&self, room_id: i64) {
        sync::management_sidebar_rows_later(&self.server, &self.sync, room_id, None);
    }

    pub fn open_room_create(&self, room: &Room) {
        sync::management_sidebar_rows_later(&self.server, &self.sync, room.id, None);
    }

    pub fn open_room_update(&self, room: &Room) {
        sync::management_sidebar_rows_later(&self.server, &self.sync, room.id, None);
    }

    pub fn closed_room_create(&self, conn: &Connection, room: &Room) -> campfire_db::Result<()> {
        let user_ids = room.user_ids(conn)?;
        sync::management_sidebar_rows_later(&self.server, &self.sync, room.id, Some(user_ids));
        Ok(())
    }

    pub fn closed_room_update(&self, conn: &Connection, room: &Room) -> campfire_db::Result<()> {
        self.closed_room_create(conn, room)
    }

    pub fn direct_room_create(&self, room: &Room) {
        sync::management_sidebar_rows_later(&self.server, &self.sync, room.id, None);
    }

    pub fn involvement_change(&self, room: &Room, membership: &Membership) {
        sync::sidebar_rows_later(
            &self.server,
            &self.sync,
            room.id,
            Some(vec![membership.user_id]),
        );
    }
}

/// `unread_user_ids`: resolve the effective room policy before filtering active room mutes
/// and legacy muted members the message doesn't mention.
fn unread_user_ids(
    conn: &Connection,
    room: &Room,
    message: &Message,
    rich_text: &dyn RichText,
    now: campfire_db::Timestamp,
) -> campfire_db::Result<Vec<i64>> {
    let mut members = Membership::for_room_with_preferences(conn, room.id)?;
    members.retain(|(membership, preferences)| !preferences.muted_for_room(membership, room, now));
    let muted = |(membership, preferences): &(Membership, NotificationPreferences)| {
        preferences.involvement(room.id, membership.involvement) == Some(Involvement::Muted)
    };
    let mentioned: Vec<i64> = if members.iter().any(muted) {
        let mentionees = message.mentionees(conn, rich_text)?;
        mentionees.iter().map(|user| user.id).collect()
    } else {
        Vec::new()
    };
    Ok(members
        .iter()
        .filter(|member| !muted(member) || mentioned.contains(&member.0.user_id))
        .map(|(membership, _)| membership.user_id)
        .collect())
}

/// Whether a direct row could preview `message`: a root message that isn't a system note.
fn previews(message: &Message) -> bool {
    message.thread_id.is_none() && !message.system_note
}
