//! The app's half of the `/api/v1/sync` socket: what a connection may follow, what its frames do
//! ([`Session`], mirroring `PresenceChannel`, `TypingNotificationsChannel` and
//! `WorkspacePresenceChannel`), and how the broadcast points render their JSON twins
//! ([`Renderer`]).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
#[cfg(feature = "test-support")]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

use campfire_api_types as api;
use campfire_app::app::AppState;
use campfire_app::cable::CableUser;
use campfire_app::cable::sync::{self as twins, SyncRenderer};
use campfire_cable::sync::{Delivery, SyncHandler, SyncSession, Wire};
use campfire_db::{
    Connection, Membership, Message, Room, RoomCounts, Timestamp, WorkspacePresenceLease,
};
use campfire_runtime::concerns::expire_idle_timed_out_session;
use jiff::SignedDuration;

use crate::dto;

mod access;
mod sidebar;

/// Renders the twins the broadcast points publish. Holds the app weakly: the app holds it.
pub struct Renderer {
    app: Weak<AppState>,
    runtime: tokio::runtime::Handle,
    #[cfg(feature = "test-support")]
    deferred: Arc<DeferredJobs>,
}

#[cfg(feature = "test-support")]
#[derive(Default)]
struct DeferredJobs {
    outstanding: AtomicUsize,
    finished: tokio::sync::Notify,
}

#[cfg(feature = "test-support")]
impl DeferredJobs {
    fn start(self: &Arc<Self>) -> DeferredJob {
        self.outstanding.fetch_add(1, Ordering::AcqRel);
        DeferredJob(self.clone())
    }

    async fn settle(&self) {
        loop {
            let notified = self.finished.notified();
            tokio::pin!(notified);
            // Register before checking: the last job can finish between the check and await.
            notified.as_mut().enable();
            if self.outstanding.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
}

#[cfg(feature = "test-support")]
struct DeferredJob(Arc<DeferredJobs>);

#[cfg(feature = "test-support")]
impl Drop for DeferredJob {
    fn drop(&mut self) {
        if self.0.outstanding.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.finished.notify_waiters();
        }
    }
}

impl Renderer {
    pub fn new(app: &Arc<AppState>, runtime: tokio::runtime::Handle) -> Self {
        Self {
            app: Arc::downgrade(app),
            runtime,
            #[cfg(feature = "test-support")]
            deferred: Arc::default(),
        }
    }
}

impl SyncRenderer for Renderer {
    fn message(&self, conn: &Connection, message: &Message) -> Option<api::MessageDTO> {
        let app = self.app.upgrade()?;
        dto::message(conn, &app, message)
            .inspect_err(|error| tracing::warn!(%error, message_id = message.id, "sync: message not rendered"))
            .ok()
    }

    fn messages(&self, conn: &Connection, messages: &[Message]) -> Option<Vec<api::MessageDTO>> {
        let app = self.app.upgrade()?;
        dto::digest_messages(conn, &app, messages)
            .inspect_err(|error| tracing::warn!(%error, "sync: digest batch not rendered"))
            .ok()
    }

    fn reactions(&self, conn: &Connection, message: &Message) -> Option<api::MessageReactions> {
        let app = self.app.upgrade()?;
        dto::message_reactions(conn, &app, message)
            .inspect_err(|error| tracing::warn!(%error, message_id = message.id, "sync: reactions not rendered"))
            .ok()
    }

    fn sidebar_rows(
        &self,
        conn: &campfire_db::Snapshot<'_>,
        room: &Room,
        memberships: &[&Membership],
    ) -> Vec<campfire_db::Result<Option<api::SidebarRow>>> {
        let Some(app) = self.app.upgrade() else {
            return memberships.iter().map(|_| Ok(None)).collect();
        };
        let now = app.db.env().now();
        let rows = match sidebar::rows(conn, room, memberships, now) {
            Ok(rows) => rows.into_iter().map(Ok).collect(),
            Err(error) => {
                // Isolate bad records without suppressing other members' rows.
                tracing::warn!(%error, room_id=room.id, "sync: retrying sidebar rows individually");
                memberships
                    .iter()
                    .map(|member| dto::sidebar_row(conn, room, member, now))
                    .collect()
            }
        };
        #[cfg(feature = "test-support")]
        for membership in memberships {
            crate::test_hooks::after_sidebar_snapshot(app.db.path(), room.id);
            if crate::test_hooks::read_after_sidebar_snapshot(app.db.path(), room.id) {
                twins::room_read(&app.cable, membership.user_id, room.id);
            }
        }
        rows
    }

    fn workspace_layout(
        &self,
        conn: &Connection,
        user_id: i64,
    ) -> campfire_db::Result<Option<api::WorkspaceLayout>> {
        workspace_layout(conn, user_id).map(Some)
    }

    fn thread(
        &self,
        _conn: &Connection,
        thread: &campfire_db::ChannelThread,
    ) -> Option<api::Thread> {
        let app = self.app.upgrade()?;
        let now = app.db.env().now();
        let dto = Some(dto::thread(thread, now));
        #[cfg(feature = "test-support")]
        crate::test_hooks::after_thread_snapshot(app.db.path(), thread.id);
        dto
    }

    fn thread_indicator(
        &self,
        conn: &Connection,
        parent: &Message,
    ) -> campfire_db::Result<Option<api::ThreadIndicator>> {
        dto::thread_indicator(conn, parent)
    }

    fn activity_item(
        &self,
        conn: &Connection,
        user_id: i64,
        item_id: i64,
    ) -> campfire_db::Result<Option<api::ActivityItemChanged>> {
        let Some(app) = self.app.upgrade() else {
            return Ok(None);
        };
        let snapshot = campfire_db::Snapshot::begin(conn)?;
        let Some(viewer) = campfire_db::User::find_by_id(&snapshot, user_id)? else {
            return Ok(None);
        };
        if let Some(changed) = crate::activity::changed(&snapshot, &app, &viewer, item_id)? {
            return Ok(Some(changed));
        }
        let unread =
            campfire_db::ActivityItem::unread_snapshot(&snapshot, user_id, app.db.env().now())?;
        Ok(Some(api::ActivityItemChanged {
            item: None,
            unread_count: unread.count,
            unread_revision: unread.revision,
            evaluated_at: unread.evaluated_at.to_evaluation_time(),
        }))
    }

    fn activity_unread_count(
        &self,
        conn: &Connection,
        user_id: i64,
    ) -> campfire_db::Result<Option<campfire_db::models::activity_item::ActivityUnread>> {
        let Some(app) = self.app.upgrade() else {
            return Ok(None);
        };
        campfire_db::ActivityItem::unread_snapshot(conn, user_id, app.db.env().now()).map(Some)
    }

    fn scheduled_message(
        &self,
        conn: &Connection,
        id: i64,
    ) -> campfire_db::Result<Option<api::ScheduledMessage>> {
        let Some(app) = self.app.upgrade() else {
            return Ok(None);
        };
        let Some(row) = campfire_db::ScheduledMessage::find_by_id(conn, id)? else {
            return Ok(None);
        };
        Ok(crate::composer::scheduled_rows(conn, &[row], app.db.env().now(), &app)?.pop())
    }

    fn agent_status(
        &self,
        conn: &Connection,
        agent_id: i64,
    ) -> campfire_db::Result<Option<api::AgentStatusChanged>> {
        let Some(app) = self.app.upgrade() else {
            return Ok(None);
        };
        let Some(agent) = campfire_db::Agent::find(conn, agent_id)? else {
            return Ok(None);
        };
        let now = app.db.env().now();
        let working_presence = agent.working_presence_text(now).map(str::to_string);
        Ok(Some(api::AgentStatusChanged {
            agent_id,
            user_id: agent.user_id,
            status: dto::agent_status(&agent.status),
            status_note: agent.status_note.clone(),
            status_changed_at: agent.status_changed_at.map(dto::time),
            updated_at: dto::row_version(agent.updated_at),
            paused: agent.paused(),
            suspended: agent.suspended_at.is_some(),
            working_presence_expires_at: working_presence
                .as_ref()
                .and(agent.working_presence_expires_at)
                .map(dto::time),
            working_presence,
        }))
    }

    fn agent_steps(
        &self,
        conn: &Connection,
        id: i64,
    ) -> campfire_db::Result<Option<api::AgentStepsChanged>> {
        let Some(message) = Message::find_by_id(conn, id)? else {
            return Ok(None);
        };
        let steps = dto::message_steps(conn, &[id])?
            .remove(&id)
            .unwrap_or_default();
        Ok(Some(api::AgentStepsChanged {
            room_id: message.room_id,
            message_id: id,
            thread_id: message.thread_id,
            steps,
        }))
    }

    fn approval_updated(
        &self,
        conn: &Connection,
        approval_id: i64,
        user_id: i64,
    ) -> campfire_db::Result<Option<api::ApprovalUpdated>> {
        let Some(app) = self.app.upgrade() else {
            return Ok(None);
        };
        let snapshot = campfire_db::Snapshot::begin(conn)?;
        crate::agents::approval_update(&snapshot, &app, approval_id, user_id, app.db.env().now())
    }

    fn poll(
        &self,
        conn: &Connection,
        poll_id: i64,
        voter_id: Option<i64>,
    ) -> campfire_db::Result<Option<(api::PollUpdated, Option<api::PollBallot>)>> {
        let Some(app) = self.app.upgrade() else {
            return Ok(None);
        };
        crate::cards::poll_changed(
            conn,
            poll_id,
            voter_id,
            app.db.env().now(),
            &*app.storage.verifier,
        )
    }

    fn message_cards(
        &self,
        conn: &Connection,
        messages: &[Message],
    ) -> campfire_db::Result<Vec<api::MessageCards>> {
        let Some(app) = self.app.upgrade() else {
            return Ok(Vec::new());
        };
        crate::cards::message_cards(conn, &app, messages)
    }

    fn room_doc(
        &self,
        conn: &Connection,
        room_id: i64,
    ) -> campfire_db::Result<Option<api::RoomDocUpdated>> {
        let Some(app) = self.app.upgrade() else {
            return Ok(None);
        };
        crate::room_doc::sync_payload(conn, &app, room_id)
    }

    fn defer(&self, job: Box<dyn FnOnce(&Connection) + Send>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        #[cfg(feature = "test-support")]
        let deferred = self.deferred.start();
        self.runtime.spawn(async move {
            let result = app
                .db
                .read(move |conn| {
                    // A cancelled async read may leave its blocking reader running. Keep the
                    // guard with that reader until its job has really finished publishing.
                    #[cfg(feature = "test-support")]
                    let _deferred = deferred;
                    job(conn);
                    Ok(())
                })
                .await;
            if let Err(error) = result {
                tracing::warn!(%error, "sync: deferred twin not read");
            }
        });
    }

    fn defer_unread(&self, job: twins::UnreadJob) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        #[cfg(feature = "test-support")]
        let deferred = self.deferred.start();
        // A blocking thread, not a reader: the job may wait on a lock before it reads.
        self.runtime.spawn_blocking(move || {
            #[cfg(feature = "test-support")]
            let _deferred = deferred;
            job(&PooledReader(&app.db));
        });
    }

    #[cfg(feature = "test-support")]
    fn settle(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(self.deferred.settle())
    }
}

/// A reader from the app's pool, borrowed for one `read` at a time.
struct PooledReader<'a>(&'a campfire_db::Database);

impl twins::Reader for PooledReader<'_> {
    fn read(&self, read: &mut dyn FnMut(&Connection)) {
        let result = self.0.read_blocking(|conn| {
            read(conn);
            Ok(())
        });
        if let Err(error) = result {
            tracing::warn!(%error, "sync: deferred twin not read");
        }
    }
}

/// Opens a [`Session`] per connection.
pub struct Handler {
    app: Weak<AppState>,
    /// The database's, shared with the classic `PresenceChannel`.
    room_counts: Arc<RoomCounts>,
    access: Arc<access::AccessReads>,
}

impl Handler {
    pub fn new(app: &Arc<AppState>) -> Self {
        Self {
            app: Arc::downgrade(app),
            room_counts: app.db.room_counts().clone(),
            access: Arc::default(),
        }
    }
}

#[async_trait::async_trait]
impl SyncHandler<CableUser> for Handler {
    fn user_id(&self, user: &CableUser) -> i64 {
        user.id
    }

    async fn open(
        &self,
        user: Arc<CableUser>,
        device_class: Option<api::DeviceClass>,
        active: Option<bool>,
        active_age_secs: Option<u32>,
    ) -> Box<dyn SyncSession> {
        let mut session = Session {
            app: self.app.clone(),
            user,
            connection: self.room_counts.next_connection(),
            room_counts: self.room_counts.clone(),
            access: self.access.clone(),
            lease: None,
            device_class: device_class.map(dto::device_class),
            present: BTreeMap::new(),
            room_connections_active: false,
        };
        if let Some(app) = session.app.upgrade() {
            let active_age = SignedDuration::from_secs(active_age_secs.unwrap_or(0).into());
            session
                .establish(&app, active.unwrap_or(true), active_age, None)
                .await;
            session.room_connections_active = session.lease_active(&app);
        }
        Box::new(session)
    }
}

/// One connection's person, the workspace presence lease it holds, and the rooms it's looking at.
pub struct Session {
    app: Weak<AppState>,
    user: Arc<CableUser>,
    /// This connection's number in `room_counts`.
    connection: u64,
    room_counts: Arc<RoomCounts>,
    access: Arc<access::AccessReads>,
    lease: Option<WorkspacePresenceLease>,
    device_class: Option<campfire_db::DeviceClass>,
    /// The rooms the person is looking at (at most [`MAX_PRESENT_ROOMS`], each one they're a
    /// member of), and whether this connection may hold a count in each one's membership
    /// connections (`room_counts` says whether it does).
    present: BTreeMap<i64, bool>,
    /// Whether this connection holds a membership connection in each room in `present`. Only an
    /// active tab does: an idle one looks at its rooms without reading them, so their messages
    /// still mark them unread and push to the person's phone.
    room_connections_active: bool,
}

impl Drop for Session {
    /// A connection that ended holds no counts, even one whose release didn't go through.
    fn drop(&mut self) {
        self.room_counts.forget(self.connection, None);
    }
}

/// How many rooms one connection may report looking at. The app shows one at a time; the cap
/// bounds what a client can make the server remember.
const MAX_PRESENT_ROOMS: usize = 64;

/// The outcome of applying a change to the person's membership in a room.
enum MembershipChange {
    /// Saved.
    Applied,
    /// The person isn't a member of the room.
    NotMember,
    /// The write failed (and was logged).
    Failed,
}

/// A conversation topic: `room:<id>` or `thread:<id>`.
#[derive(Clone, Copy)]
enum Conversation {
    Room(i64),
    Thread(i64),
}

impl Conversation {
    fn parse(topic: &str) -> Option<Self> {
        let digits = |rest: &str| {
            rest.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| rest.parse().ok())
                .flatten()
        };
        if let Some(rest) = topic.strip_prefix("room:") {
            digits(rest).map(Self::Room)
        } else {
            topic
                .strip_prefix("thread:")
                .and_then(digits)
                .map(Self::Thread)
        }
    }

    /// The alive room the person is a member of that holds the conversation, if any.
    fn room(self, conn: &Connection, user_id: i64) -> campfire_db::Result<Option<Room>> {
        let room_id = match self {
            Self::Room(room_id) => room_id,
            Self::Thread(thread_id) => {
                let Some(thread) = campfire_db::ChannelThread::find_by_id(conn, thread_id)? else {
                    return Ok(None);
                };
                if !thread.readable_by(conn, user_id)? {
                    return Ok(None);
                }
                thread.room_id
            }
        };
        Room::find_for_user(conn, user_id, room_id)
    }
}

impl Session {
    /// `WorkspacePresenceChannel#subscribed`: a lease for this connection, idle from the start
    /// unless the tab reported input (`active_age` ago), or `previous_active_at`, a pruned
    /// lease's input time, is still recent.
    async fn establish(
        &mut self,
        app: &AppState,
        active: bool,
        active_age: SignedDuration,
        previous_active_at: Option<Timestamp>,
    ) {
        let (user_id, session_id) = (self.user.id, self.user.session_id);
        let user = self.user.clone();
        let presence_app = self.app.clone();
        let device_class = self.device_class;
        match app
            .db
            .write(move |tx| {
                let lease = WorkspacePresenceLease::reestablish_for_device(
                    tx,
                    user_id,
                    session_id,
                    device_class,
                    active,
                    active_age,
                    previous_active_at,
                )?;
                if lease.is_some() {
                    publish_presence_after_commit(tx, presence_app, &user);
                }
                Ok(lease)
            })
            .await
        {
            Ok(lease) => self.lease = lease,
            Err(error) => tracing::warn!(%error, user_id, "sync: presence lease not established"),
        }
    }

    /// Whether the person used this tab within `IDLE_AFTER`.
    fn lease_active(&self, app: &AppState) -> bool {
        let now = app.db.env().now();
        self.lease
            .as_ref()
            .is_some_and(|lease| lease.is_active(now))
    }

    fn room_update(&self) -> RoomUpdate {
        RoomUpdate {
            counts: self.room_counts.clone(),
            connection: self.connection,
            user_id: self.user.id,
            rooms: self.present.clone(),
        }
    }

    async fn sync_room_connections(&mut self, app: &AppState) {
        let active = self.lease_active(app);
        let update = self.room_update();
        match app.db.write(move |tx| update.apply(tx, active)).await {
            Ok(rooms) => {
                self.present = rooms;
                self.room_connections_active = active;
            }
            Err(error) => tracing::warn!(%error, "sync: room presence not saved"),
        }
    }

    /// Entering a room also marks it read, as PresenceChannel#subscribed does.
    async fn count_room(&self, app: &AppState, room_id: i64) -> MembershipChange {
        let (counts, connection) = (self.room_counts.clone(), self.connection);
        self.with_membership(app, room_id, move |membership, tx| {
            counts.count(tx, membership, connection, true)
        })
        .await
    }

    /// Takes this connection's count out of the room's membership connections, when it still
    /// holds one: a count that lapsed and was reset by another tab belongs to that tab.
    async fn release_room(&self, app: &AppState, room_id: i64) -> MembershipChange {
        let (counts, connection) = (self.room_counts.clone(), self.connection);
        self.with_membership(app, room_id, move |membership, tx| {
            counts.release(tx, membership, connection)
        })
        .await
    }

    /// Whether the person is a member of `room_id`, read without changing anything.
    async fn is_member(&self, app: &AppState, room_id: i64) -> bool {
        let user_id = self.user.id;
        app.db
            .read(move |conn| Membership::find_by_room_and_user(conn, room_id, user_id))
            .await
            .inspect_err(
                |error| tracing::warn!(%error, room_id, user_id, "sync: membership not read"),
            )
            .is_ok_and(|membership| membership.is_some())
    }

    /// Applies `change` to the person's membership in `room_id`.
    async fn with_membership(
        &self,
        app: &AppState,
        room_id: i64,
        change: impl FnOnce(&mut Membership, &mut campfire_db::Tx<'_>) -> campfire_db::Result<()>
        + Send
        + 'static,
    ) -> MembershipChange {
        let user_id = self.user.id;
        let result = app
            .db
            .write(move |tx| {
                let Some(mut membership) =
                    Membership::find_by_room_and_user(tx.conn(), room_id, user_id)?
                else {
                    return Ok(MembershipChange::NotMember);
                };
                change(&mut membership, tx)?;
                Ok(MembershipChange::Applied)
            })
            .await;
        result.unwrap_or_else(|error| {
            tracing::warn!(%error, room_id, user_id, "sync: membership presence not saved");
            MembershipChange::Failed
        })
    }
}

/// Applied in the lease transaction. Only install the returned state after commit, just
/// as RoomCounts updates its holders after commit. Renewing a room never marks it read.
struct RoomUpdate {
    counts: Arc<RoomCounts>,
    connection: u64,
    user_id: i64,
    rooms: BTreeMap<i64, bool>,
}

impl RoomUpdate {
    fn apply(
        self,
        tx: &mut campfire_db::Tx<'_>,
        active: bool,
    ) -> campfire_db::Result<BTreeMap<i64, bool>> {
        let Self {
            counts,
            connection,
            user_id,
            mut rooms,
        } = self;
        let mut departed = Vec::new();
        for (&room_id, counted) in &mut rooms {
            let Some(mut membership) =
                Membership::find_by_room_and_user(tx.conn(), room_id, user_id)?
            else {
                departed.push(room_id);
                continue;
            };
            if active {
                counts.count(tx, &mut membership, connection, false)?;
            } else if *counted {
                counts.release(tx, &mut membership, connection)?;
            }
            *counted = active;
        }
        for room in departed {
            rooms.remove(&room);
            let counts = counts.clone();
            tx.after_commit(move |_| {
                counts.forget(connection, Some(room));
                Ok(())
            });
        }
        Ok(rooms)
    }
}

fn publish_presence_after_commit(
    tx: &mut campfire_db::Tx<'_>,
    app: Weak<AppState>,
    user: &CableUser,
) {
    if !user.active_human() {
        return;
    }
    let user_id = user.id;
    tx.after_commit(move |after| {
        let Some(app) = app.upgrade() else {
            return Ok(());
        };
        if !app.cable.sync_wanted() {
            return Ok(());
        }
        // Even an "offline" row would tell when someone Invisible connects.
        if campfire_db::UserStatusSettings::find(after.conn(), user_id)?.invisible() {
            return Ok(());
        }
        match dto::presences(after.conn(), &[user_id], after.now()) {
            Ok(presences) => {
                for presence in presences {
                    app.cable.sync_presence(presence);
                }
            }
            Err(error) => tracing::warn!(%error, user_id, "sync: presence not read"),
        }
        Ok(())
    });
}

fn event_thread_id(event: &api::SyncEvent) -> Option<i64> {
    if matches!(event.payload, api::SyncPayload::ThreadRemoved(_)) {
        return None;
    }
    if let Some(id) = event
        .topic
        .strip_prefix("thread:")
        .and_then(|id| id.parse().ok())
    {
        return Some(id);
    }
    match &event.payload {
        api::SyncPayload::ThreadCreated(thread) | api::SyncPayload::ThreadUpdated(thread) => {
            Some(thread.id)
        }
        api::SyncPayload::ThreadIndicator(change) => {
            change.thread.as_ref().map(|thread| thread.thread_id)
        }
        api::SyncPayload::ThreadUnread(change) => Some(change.thread_id),
        api::SyncPayload::MessageNotified(notified) => notified.thread_id,
        api::SyncPayload::RoomFilesChanged(change) => Some(change.thread_id),
        api::SyncPayload::ThreadRead(change) => Some(change.thread_id),
        api::SyncPayload::ThreadGithubUpdated(change) => Some(change.thread_id),
        api::SyncPayload::MessageCreated(message) | api::SyncPayload::MessageUpdated(message) => {
            message.thread_id
        }
        api::SyncPayload::MessageRemoved(message) => message.thread_id,
        api::SyncPayload::MessageReactions(reactions) => reactions.thread_id,
        api::SyncPayload::MessageCards(cards) => cards.thread_id,
        api::SyncPayload::PollUpdated(poll) => poll.thread_id,
        api::SyncPayload::PollBallot(ballot) => ballot.thread_id,
        api::SyncPayload::AgentSteps(steps) => steps.thread_id,
        api::SyncPayload::ThreadSummariesUpdated(updated) => Some(updated.thread_id),
        api::SyncPayload::ThreadSpinOffsUpdated(updated) => Some(updated.thread_id),
        api::SyncPayload::ActivityItem(change) => {
            change.item.as_ref().and_then(|item| item.source.thread_id)
        }
        api::SyncPayload::BlocksUpdated(_)
        | api::SyncPayload::SettingsUpdated(_)
        | api::SyncPayload::UserUpdated(_)
        | api::SyncPayload::WorkspaceUpdated(_)
        | api::SyncPayload::WorkspaceStylesUpdated(_)
        | api::SyncPayload::Typing(_)
        | api::SyncPayload::RoomUnread(_)
        | api::SyncPayload::RoomRead(_)
        | api::SyncPayload::SidebarRowUpserted(_)
        | api::SyncPayload::SidebarRowRemoved(_)
        | api::SyncPayload::Presence(_)
        | api::SyncPayload::MessagePinned(_)
        | api::SyncPayload::ThreadRemoved(_)
        | api::SyncPayload::SavedChanged(_)
        | api::SyncPayload::ActivityRemoved(_)
        | api::SyncPayload::ActivityRead(_)
        | api::SyncPayload::ScheduledChanged(_)
        | api::SyncPayload::ScheduledRemoved(_)
        | api::SyncPayload::SidebarCategoryUpserted(_)
        | api::SyncPayload::SidebarCategoryRemoved(_)
        | api::SyncPayload::EventsChanged(_)
        | api::SyncPayload::RoomDocUpdated(_)
        | api::SyncPayload::AgentStatus(_)
        | api::SyncPayload::ApprovalUpdated(_)
        | api::SyncPayload::TasksChanged(_)
        | api::SyncPayload::HuddleAfkMoved(_)
        | api::SyncPayload::HuddlePresence(_)
        | api::SyncPayload::HuddleRole(_)
        | api::SyncPayload::HuddleNotice(_)
        | api::SyncPayload::HuddleRing(_)
        | api::SyncPayload::HuddleSoundboard(_)
        | api::SyncPayload::StageUpdated(_)
        | api::SyncPayload::StageStreamStopped(_)
        | api::SyncPayload::WorkspaceLayoutUpdated(_) => None,
    }
}

#[derive(Default)]
struct ViewerAccess {
    messages: campfire_db::models::announcement::ReplayAccess,
    spin_offs: HashMap<i64, api::SpinOffOrigin>,
    readable: BTreeSet<i64>,
    pins: HashMap<i64, (i64, i64)>,
    scheduled: HashMap<i64, api::ScheduledMessage>,
}

#[derive(Default)]
struct BatchIds {
    rooms: BTreeSet<i64>,
    copies: BTreeSet<i64>,
    /// Root messages, any of which may be a spin-off.
    roots: BTreeSet<i64>,
    threads: BTreeSet<i64>,
    pins: BTreeSet<i64>,
    scheduled: BTreeSet<i64>,
}

impl BatchIds {
    fn rooms_only(&self) -> bool {
        self.copies.is_empty()
            && self.roots.is_empty()
            && self.threads.is_empty()
            && self.pins.is_empty()
            && self.scheduled.is_empty()
    }
}

impl ViewerAccess {
    fn load(
        conn: &campfire_db::Snapshot<'_>,
        app: &AppState,
        viewer: i64,
        ids: BatchIds,
    ) -> campfire_db::Result<Self> {
        // A room removal can still be queued behind a paused sidebar snapshot.
        // Recheck the grant even for unchanged messages, including replay.
        let messages = if !ids.copies.is_empty() {
            campfire_db::models::announcement::replay_access(conn, viewer, ids.rooms, ids.copies)?
        } else {
            let mut access = campfire_db::models::announcement::ReplayAccess::default();
            if !ids.rooms.is_empty() {
                let mut statement = conn.prepare_cached(
                    "SELECT r.id FROM rooms r JOIN memberships m ON m.room_id=r.id
                     WHERE m.user_id=?1 AND r.deleted_at IS NULL
                     AND r.id IN (SELECT value FROM json_each(?2))",
                )?;
                access.rooms = statement
                    .query_map(
                        rusqlite::params![viewer, serde_json::json!(ids.rooms).to_string()],
                        |row| row.get(0),
                    )?
                    .collect::<rusqlite::Result<_>>()?;
            }
            access
        };
        let roots: Vec<i64> = ids.roots.into_iter().collect();
        let spin_offs = dto::spin_off_origins_by_message(conn, &roots, viewer)?;
        let readable = if ids.threads.is_empty() {
            BTreeSet::new()
        } else {
            let predicate =
                campfire_db::models::channel_thread::readable_by_sql("channel_threads.id", "?2");
            let mut statement = conn.prepare_cached(&format!(
                "SELECT id FROM channel_threads
                 WHERE id IN (SELECT value FROM json_each(?1)) AND {predicate}"
            ))?;
            statement
                .query_map(
                    rusqlite::params![serde_json::json!(ids.threads).to_string(), viewer],
                    |row| row.get::<_, i64>(0),
                )?
                .collect::<rusqlite::Result<BTreeSet<_>>>()?
        };
        let mut pins = HashMap::new();
        if !ids.pins.is_empty() {
            let pin_access =
                campfire_db::models::channel_thread::readable_by_sql("m.thread_id", "?2");
            let mut statement = conn.prepare_cached(&format!(
                "SELECT m.id, m.room_id FROM messages m
                 JOIN memberships mm ON mm.room_id=m.room_id AND mm.user_id=?2
                 JOIN rooms r ON r.id=m.room_id AND r.deleted_at IS NULL
                 WHERE m.id IN (SELECT value FROM json_each(?1))
                 AND (m.thread_id IS NULL OR {pin_access})"
            ))?;
            let pin_messages = statement
                .query_map(
                    rusqlite::params![serde_json::json!(ids.pins).to_string(), viewer],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut counts = std::collections::HashMap::new();
            for (message_id, room_id) in pin_messages {
                let count = match counts.get(&room_id) {
                    Some(count) => *count,
                    None => {
                        let count =
                            campfire_db::MessagePin::count_for_viewer(conn, room_id, viewer)?;
                        counts.insert(room_id, count);
                        count
                    }
                };
                pins.insert(message_id, (room_id, count));
            }
        }
        let mut scheduled_rows = Vec::new();
        for id in ids.scheduled {
            if let Some(row) = campfire_db::ScheduledMessage::find_by_id(conn, id)?
                && row.user_id == viewer
            {
                scheduled_rows.push(row);
            }
        }
        let scheduled = if scheduled_rows.is_empty() {
            HashMap::new()
        } else {
            crate::composer::scheduled_rows(conn, &scheduled_rows, app.db.env().now(), app)?
                .into_iter()
                .map(|message| (message.id, message))
                .collect()
        };
        Ok(Self {
            messages,
            spin_offs,
            readable,
            pins,
            scheduled,
        })
    }
}

#[async_trait::async_trait]
impl SyncSession for Session {
    async fn events_for_viewer<'a>(&mut self, wires: &[Wire<'a>]) -> Vec<Cow<'a, str>> {
        #[cfg(feature = "test-support")]
        if let Some(app) = self.app.upgrade() {
            crate::test_hooks::before_sync_delivery(app.db.path(), self.user.id, wires).await;
        }
        if wires
            .iter()
            .all(|wire| matches!(wire.delivery, Delivery::Shared))
        {
            return wires.iter().map(|wire| Cow::Borrowed(wire.json)).collect();
        }
        let mut ids = BatchIds::default();
        let events: Vec<_> = wires
            .iter()
            .filter_map(|wire| {
                let event = match wire.delivery {
                    Delivery::Shared => None,
                    Delivery::Room(id) => {
                        ids.rooms.insert(id);
                        None
                    }
                    Delivery::Inspect => {
                        Some(serde_json::from_str::<Box<api::SyncEvent>>(wire.json).ok()?)
                    }
                };
                Some((*wire, event))
            })
            .collect();
        for event in events.iter().filter_map(|(_, event)| event.as_deref()) {
            if let api::SyncPayload::ScheduledChanged(message) = &event.payload {
                ids.scheduled.insert(message.id);
            }
            if let api::SyncPayload::MessagePinned(state) = &event.payload {
                ids.pins.insert(state.message_id);
            }
            if let Some(id) = event_thread_id(event) {
                ids.threads.insert(id);
            }
            if let api::SyncPayload::MessageCreated(message)
            | api::SyncPayload::MessageUpdated(message) = &event.payload
            {
                ids.rooms.insert(message.room_id);
                if message.announcement_copy || message.announcement_source.is_some() {
                    ids.copies.insert(message.id);
                }
                if message.thread_id.is_none() {
                    ids.roots.insert(message.id);
                }
                if let Some(indicator) = &message.thread {
                    ids.threads.insert(indicator.thread_id);
                }
            }
        }
        if ids.rooms.is_empty()
            && ids.threads.is_empty()
            && ids.pins.is_empty()
            && ids.scheduled.is_empty()
        {
            return events
                .into_iter()
                .map(|(wire, _)| Cow::Borrowed(wire.json))
                .collect();
        }
        let viewer = self.user.id;
        let access = if let Some(app) = self.app.upgrade() {
            self.access
                .load(&app, viewer, ids)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "sync: batch delivery not authorized");
                    app.cable.sync_skipped_for(viewer);
                    Default::default()
                })
        } else {
            Default::default()
        };
        events
            .into_iter()
            .filter_map(|(wire, event)| {
                let original = Cow::Borrowed(wire.json);
                let Some(mut event) = event else {
                    return match wire.delivery {
                        Delivery::Shared => Some(original),
                        Delivery::Room(room) if access.messages.rooms.contains(&room) => {
                            Some(original)
                        }
                        _ => None,
                    };
                };
                // Removal is a control event: it must reach a revoked viewer to clear their pane
                // and unsubscribe even though their access has already gone.
                if let Some(id) = event_thread_id(&event)
                    && !access.readable.contains(&id)
                {
                    return None;
                }
                match &mut event.payload {
                    api::SyncPayload::ScheduledChanged(message) => {
                        *message = access.scheduled.get(&message.id)?.clone();
                        serde_json::to_string(&event).ok().map(Cow::Owned)
                    }
                    api::SyncPayload::MessagePinned(state) => {
                        let (room_id, count) = access.pins.get(&state.message_id)?;
                        state.room_id = *room_id;
                        state.pin_count = *count;
                        serde_json::to_string(&event).ok().map(Cow::Owned)
                    }
                    api::SyncPayload::MessageCreated(message)
                    | api::SyncPayload::MessageUpdated(message) => {
                        if !access.messages.rooms.contains(&message.room_id) {
                            return None;
                        }
                        let hide_thread = message.thread.as_ref().is_some_and(|indicator| {
                            !access.readable.contains(&indicator.thread_id)
                        });
                        if hide_thread {
                            message.thread = None;
                        }
                        let source = access.messages.sources.get(&message.id).map(|source| {
                            api::AnnouncementSource {
                                room_id: source.room_id,
                                message_id: source.message_id,
                                room_name: source.room_name.clone(),
                            }
                        });
                        let spun_off_from = access.spin_offs.get(&message.id).cloned();
                        if !hide_thread
                            && message.announcement_source == source
                            && message.spun_off_from == spun_off_from
                        {
                            return Some(original);
                        }
                        message.announcement_source = source;
                        message.spun_off_from = spun_off_from;
                        serde_json::to_string(&event).ok().map(Cow::Owned)
                    }
                    _ => Some(original),
                }
            })
            .collect()
    }

    async fn authorize(&mut self, topics: &[String]) -> Option<HashSet<String>> {
        let app = self.app.upgrade()?;
        let user_id = self.user.id;
        let topics = topics.to_vec();
        let allowed = app
            .db
            .read(move |conn| {
                let mut allowed = HashSet::new();
                for topic in topics {
                    if let Some(conversation) = Conversation::parse(&topic)
                        && conversation.room(conn, user_id)?.is_some()
                    {
                        allowed.insert(topic);
                    }
                }
                Ok(allowed)
            })
            .await;
        allowed
            .inspect_err(|error| tracing::warn!(%error, "sync: topics not checked"))
            .ok()
    }

    async fn typing(&mut self, topic: &str, on: bool) {
        let allowed = self.authorize(&[topic.to_string()]).await;
        if allowed.is_none_or(|allowed| allowed.is_empty()) {
            return;
        }
        let Some(app) = self.app.upgrade() else {
            return;
        };
        twins::typing(&app.cable, topic, self.user.id, on);
    }

    /// `PresenceChannel#subscribed`: the person is in the room, which they've now read. An idle
    /// tab only notes the room; it connects (without reading it) once the person is back.
    async fn present(&mut self, room_id: i64) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        if self.present.contains_key(&room_id) {
            return;
        }
        if self.present.len() >= MAX_PRESENT_ROOMS {
            tracing::debug!(
                room_id,
                user_id = self.user.id,
                "sync: too many rooms present"
            );
            return;
        }
        if self.room_connections_active != self.lease_active(&app) {
            self.sync_room_connections(&app).await;
        }
        if !self.room_connections_active {
            if self.is_member(&app, room_id).await {
                self.present.insert(room_id, false);
            }
            return;
        }
        if let MembershipChange::Applied = self.count_room(&app, room_id).await {
            self.present.insert(room_id, true);
            campfire_app::cable::sync::room_read(&app.cable, self.user.id, room_id);
            app.broadcasts.sync_read_row(self.user.id, room_id);
        }
    }

    /// `PresenceChannel#unsubscribed`.
    async fn absent(&mut self, room_id: i64) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        if self.present.remove(&room_id) == Some(true)
            && let MembershipChange::NotMember = self.release_room(&app, room_id).await
        {
            // No membership left to count in: drop the hold now rather than at close.
            self.room_counts.forget(self.connection, Some(room_id));
        }
    }

    /// `WorkspacePresenceChannel#heartbeat` (and `PresenceChannel#refresh` for the rooms open).
    /// An admin's session that idled out is destroyed here, as the classic channel does; unlike
    /// it, this connection then ends too.
    async fn heartbeat(&mut self, active: bool) -> bool {
        let Some(app) = self.app.upgrade() else {
            return true;
        };
        let (session_id, timeout, lease) = (
            self.user.session_id,
            app.config.admin_session_idle_timeout,
            self.lease.clone(),
        );
        let user = self.user.clone();
        let presence_app = self.app.clone();
        let update = self.room_update();
        let device_class = self.device_class;
        let result = app
            .db
            .write(move |tx| {
                expire_idle_timed_out_session(tx, session_id, timeout)?;
                match campfire_db::Session::find(tx.conn(), session_id) {
                    Ok(_) => {}
                    Err(campfire_db::Error::RecordNotFound(_)) => return Ok(None),
                    Err(error) => return Err(error),
                }
                let mut lease = lease;
                let previous = lease.as_ref().and_then(|lease| lease.last_active_at);
                let refreshed = match &mut lease {
                    Some(lease) => lease.refresh(tx, active)?,
                    None => false,
                };
                let deleted = lease.as_ref().is_some_and(|lease| lease.destroyed);
                if !refreshed {
                    lease = WorkspacePresenceLease::reestablish_for_device(
                        tx,
                        user.id,
                        session_id,
                        device_class,
                        active,
                        SignedDuration::ZERO,
                        previous,
                    )?;
                }
                if deleted || lease.is_some() {
                    publish_presence_after_commit(tx, presence_app, &user);
                }
                let online = lease
                    .as_ref()
                    .is_some_and(|lease| lease.is_active(tx.now()));
                let rooms = update.apply(tx, online)?;
                Ok(Some((lease, online, rooms)))
            })
            .await;
        match result {
            Ok(None) => return false,
            Ok(Some((lease, online, rooms))) => {
                self.lease = lease;
                self.room_connections_active = online;
                self.present = rooms;
            }
            Err(error) => {
                tracing::warn!(%error, user_id = self.user.id, "sync: heartbeat not saved")
            }
        }
        true
    }

    async fn close(&mut self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let mut update = self.room_update();
        update.rooms.retain(|_, counted| *counted);
        self.present.clear();
        let lease = self.lease.take();
        if lease.is_none() && update.rooms.is_empty() {
            return;
        }
        let user = self.user.clone();
        let presence_app = self.app.clone();
        if let Err(error) = app
            .db
            .write(move |tx| {
                update.apply(tx, false)?;
                if let Some(mut lease) = lease {
                    lease.delete(tx)?;
                    publish_presence_after_commit(tx, presence_app, &user);
                }
                Ok(())
            })
            .await
        {
            tracing::warn!(%error, user_id = self.user.id, "sync: presence not removed");
        }
    }
}

/// The shared hierarchy in the same snapshot as the member's sidebar or live publication.
pub(crate) fn workspace_layout(
    conn: &Connection,
    user_id: i64,
) -> campfire_db::Result<api::WorkspaceLayout> {
    let viewer = campfire_db::User::find(conn, user_id)?;
    let rooms = campfire_db::WorkspaceCategory::visible_rooms(conn, user_id)?;
    Ok(api::WorkspaceLayout {
        categories: campfire_db::WorkspaceCategory::ordered(conn)?
            .into_iter()
            .filter(|category| {
                viewer.is_administrator()
                    || rooms
                        .iter()
                        .any(|room| room.workspace_category_id == Some(category.id))
            })
            .map(|row| api::WorkspaceCategory {
                id: row.id,
                name: row.name,
                position: row.position,
            })
            .collect(),
        rooms: rooms
            .into_iter()
            .map(|row| api::WorkspaceRoomPosition {
                room_id: row.room_id,
                workspace_category_id: row.workspace_category_id,
                position: row.position,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::Conversation;

    #[test]
    fn only_room_and_thread_topics_with_ids_are_conversations() {
        assert!(matches!(
            Conversation::parse("room:12"),
            Some(Conversation::Room(12))
        ));
        assert!(matches!(
            Conversation::parse("thread:3"),
            Some(Conversation::Thread(3))
        ));
        for topic in [
            "room:",
            "room:-1",
            "room:1x",
            "user",
            "thread:+2",
            "rooms:1",
        ] {
            assert!(Conversation::parse(topic).is_none(), "{topic}");
        }
    }
}
