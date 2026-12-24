//! Rails activity presentation over the owner's permission-filtered ActivityItem APIs.
use campfire_db::{ActivityItem, Connection, Result, User};
use campfire_presentation::activity::Item;
use std::{cell::RefCell, collections::HashMap};

/// Request-local association preload, after the owner's accessibility query.
pub struct Sources {
    sessions: HashMap<i64, campfire_db::Session>,
    saved: HashMap<i64, i64>,
    messages: HashMap<i64, campfire_db::Message>,
    excerpts: HashMap<i64, String>,
    rooms: HashMap<i64, campfire_db::Room>,
    work_events: HashMap<i64, campfire_db::WorkThreadEvent>,
    nudges: HashMap<i64, campfire_db::BoardSlaNudge>,
    budget_notices: HashMap<i64, campfire_db::AgentBudgetNotice>,
    budget_agents: HashMap<i64, campfire_db::Agent>,
    threads: HashMap<i64, campfire_db::ChannelThread>,
    actors: HashMap<i64, User>,
    room_names: RefCell<HashMap<i64, String>>,
    /// Associations batched for the SPA list by [`Sources::load_spa`].
    events: HashMap<i64, campfire_db::models::calendar_event::CalendarEvent>,
    grants: HashMap<i64, campfire_db::models::huddle_grant::HuddleGrant>,
    approvals: HashMap<i64, campfire_db::AgentApproval>,
    approval_agents: HashMap<i64, campfire_db::Agent>,
    scheduled: HashMap<i64, campfire_db::models::scheduled_message::ScheduledMessage>,
    credentials: HashMap<i64, campfire_db::TwoFactorCredential>,
    users: HashMap<i64, User>,
    message_threads: HashMap<i64, campfire_db::ChannelThread>,
    extra_rooms: HashMap<i64, campfire_db::Room>,
}
impl Sources {
    pub fn load(conn: &Connection, rows: &[ActivityItem]) -> Result<Self> {
        Self::load_for(conn, rows, true)
    }
    pub fn load_json(conn: &Connection, rows: &[ActivityItem]) -> Result<Self> {
        Self::load_for(conn, rows, false)
    }
    /// [`Self::load`] plus every other source, room, thread and person the rows name, read in
    /// one query each, for the single-page app's list ([`spa_row`]).
    pub fn load_spa(
        conn: &Connection,
        app: &crate::app::AppState,
        rows: &[ActivityItem],
    ) -> Result<Self> {
        let mut sources = Self::load_for(conn, rows, true)?;
        if !sources.messages.is_empty() {
            let messages: Vec<_> = sources.messages.values().cloned().collect();
            let presenter = super::Presenter::new(conn, app, None).preload_plain_text(&messages)?;
            for message in &messages {
                sources
                    .excerpts
                    .insert(message.id, presenter.plain_text_body(message)?);
            }
        }
        let ids = |kind: &str| {
            rows.iter()
                .filter(|row| row.source_type == kind)
                .map(|row| row.source_id)
                .collect::<Vec<_>>()
        };
        sources.events =
            campfire_db::models::calendar_event::CalendarEvent::for_ids(conn, &ids("Event"))?
                .into_iter()
                .map(|event| (event.id, event))
                .collect();
        sources.grants =
            campfire_db::models::huddle_grant::HuddleGrant::for_ids(conn, &ids("HuddleGrant"))?
                .into_iter()
                .map(|grant| (grant.id, grant))
                .collect();
        sources.approvals = campfire_db::AgentApproval::for_ids(conn, &ids("AgentApproval"))?
            .into_iter()
            .map(|approval| (approval.id, approval))
            .collect();
        sources.approval_agents = campfire_db::Agent::for_ids(
            conn,
            &sources
                .approvals
                .values()
                .map(|approval| approval.agent_id)
                .collect::<Vec<_>>(),
        )?
        .into_iter()
        .map(|agent| (agent.id, agent))
        .collect();
        sources.scheduled = campfire_db::models::scheduled_message::ScheduledMessage::for_ids(
            conn,
            &ids("ScheduledMessage"),
        )?
        .into_iter()
        .map(|scheduled| (scheduled.id, scheduled))
        .collect();
        sources.credentials =
            campfire_db::TwoFactorCredential::for_ids(conn, &ids("TwoFactorCredential"))?
                .into_iter()
                .map(|credential| (credential.id, credential))
                .collect();
        let thread_ids = sources
            .messages
            .values()
            .filter_map(|message| message.thread_id)
            .filter(|id| !sources.threads.contains_key(id))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        sources.message_threads = campfire_db::ChannelThread::for_ids(conn, &thread_ids)?
            .into_iter()
            .map(|thread| (thread.id, thread))
            .collect();
        let user_ids = sources
            .messages
            .values()
            .map(|message| message.creator_id)
            .chain(sources.events.values().map(|event| event.organizer_id))
            .chain(sources.grants.values().map(|grant| grant.user_id))
            .chain(
                sources
                    .scheduled
                    .values()
                    .map(|scheduled| scheduled.user_id),
            )
            .chain(sources.approval_agents.values().map(|agent| agent.user_id))
            .filter(|id| !sources.actors.contains_key(id))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        if !user_ids.is_empty() {
            sources.users = User::where_ids(conn, &user_ids)?
                .into_iter()
                .map(|user| (user.id, user))
                .collect();
        }
        let room_ids = sources
            .events
            .values()
            .map(|event| event.room_id)
            .chain(sources.grants.values().map(|grant| grant.room_id))
            .chain(
                sources
                    .scheduled
                    .values()
                    .map(|scheduled| scheduled.room_id),
            )
            .filter(|id| !sources.rooms.contains_key(id))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        sources.extra_rooms = campfire_db::Room::for_ids(conn, &room_ids)?
            .into_iter()
            .map(|room| (room.id, room))
            .collect();
        Ok(sources)
    }
    fn load_for(conn: &Connection, rows: &[ActivityItem], extended: bool) -> Result<Self> {
        let session_ids: Vec<_> = rows
            .iter()
            .filter(|row| row.source_type == "Session")
            .map(|row| row.source_id)
            .collect();
        let sessions = campfire_db::Session::for_ids(conn, &session_ids)?
            .into_iter()
            .map(|session| (session.id, session))
            .collect();
        let saved_ids: Vec<_> = rows
            .iter()
            .filter(|row| row.source_type == "SavedItem")
            .map(|row| row.source_id)
            .collect();
        let saved: HashMap<_, _> =
            campfire_db::models::saved_item::SavedItem::for_ids(conn, &saved_ids)?
                .into_iter()
                .map(|saved| (saved.id, saved.message_id))
                .collect();
        let ids: Vec<_> = rows
            .iter()
            .filter(|row| row.source_type == "Message")
            .map(|row| row.source_id)
            .chain(saved.values().copied())
            .collect();
        let messages: HashMap<_, _> = campfire_db::Message::for_ids(conn, &ids)?
            .into_iter()
            .map(|message| (message.id, message))
            .collect();
        let work_ids = rows
            .iter()
            .filter(|row| row.source_type == "WorkThreadEvent")
            .map(|row| row.source_id)
            .collect::<Vec<_>>();
        let work_events = campfire_db::WorkThreadEvent::for_ids(conn, &work_ids)?
            .into_iter()
            .map(|event| (event.id, event))
            .collect::<HashMap<_, _>>();
        let nudge_ids = rows
            .iter()
            .filter(|row| row.source_type == "BoardSlaNudge")
            .map(|row| row.source_id)
            .collect::<Vec<_>>();
        let nudges = campfire_db::BoardSlaNudge::for_ids(conn, &nudge_ids)?
            .into_iter()
            .map(|nudge| (nudge.id, nudge))
            .collect::<HashMap<_, _>>();
        let notice_ids = rows
            .iter()
            .filter(|row| row.source_type == "AgentBudgetNotice")
            .map(|row| row.source_id)
            .collect::<Vec<_>>();
        let budget_notices: HashMap<_, _> =
            campfire_db::AgentBudgetNotice::for_ids(conn, &notice_ids)?
                .into_iter()
                .map(|notice| (notice.id, notice))
                .collect();
        let budget_agents = campfire_db::Agent::for_ids(
            conn,
            &budget_notices
                .values()
                .map(|notice| notice.agent_id)
                .collect::<Vec<_>>(),
        )?
        .into_iter()
        .map(|agent| (agent.id, agent))
        .collect::<HashMap<_, _>>();
        let thread_ids = work_events
            .values()
            .map(|event| event.channel_thread_id)
            .chain(nudges.values().map(|nudge| nudge.channel_thread_id))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let threads = campfire_db::ChannelThread::for_ids(conn, &thread_ids)?
            .into_iter()
            .map(|thread| (thread.id, thread))
            .collect::<HashMap<_, _>>();
        let actor_ids = work_events
            .values()
            .filter(|_| extended)
            .filter_map(|event| event.actor_id)
            .chain(budget_agents.values().map(|agent| agent.user_id))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let actors = if actor_ids.is_empty() {
            HashMap::new()
        } else {
            User::where_ids(conn, &actor_ids)?
                .into_iter()
                .map(|user| (user.id, user))
                .collect()
        };
        let mut room_ids: Vec<_> = messages
            .values()
            .map(|message| message.room_id)
            .chain(
                threads
                    .values()
                    .filter(|_| extended)
                    .map(|thread| thread.room_id),
            )
            .collect();
        room_ids.sort_unstable();
        room_ids.dedup();
        let rooms = campfire_db::Room::for_ids(conn, &room_ids)?
            .into_iter()
            .map(|room| (room.id, room))
            .collect();
        Ok(Self {
            sessions,
            excerpts: HashMap::new(),
            saved,
            messages,
            rooms,
            work_events,
            nudges,
            budget_notices,
            budget_agents,
            threads,
            actors,
            room_names: RefCell::default(),
            events: HashMap::new(),
            grants: HashMap::new(),
            approvals: HashMap::new(),
            approval_agents: HashMap::new(),
            scheduled: HashMap::new(),
            credentials: HashMap::new(),
            users: HashMap::new(),
            message_threads: HashMap::new(),
            extra_rooms: HashMap::new(),
        })
    }
    fn event(
        &self,
        conn: &Connection,
        id: i64,
    ) -> Result<campfire_db::models::calendar_event::CalendarEvent> {
        match self.events.get(&id) {
            Some(event) => Ok(event.clone()),
            None => campfire_db::models::calendar_event::CalendarEvent::find(conn, id),
        }
    }
    fn grant(
        &self,
        conn: &Connection,
        id: i64,
    ) -> Result<Option<campfire_db::models::huddle_grant::HuddleGrant>> {
        match self.grants.get(&id) {
            Some(grant) => Ok(Some(grant.clone())),
            None => campfire_db::models::huddle_grant::HuddleGrant::find_by_id(conn, id),
        }
    }
    fn approval(&self, conn: &Connection, id: i64) -> Result<Option<campfire_db::AgentApproval>> {
        match self.approvals.get(&id) {
            Some(approval) => Ok(Some(approval.clone())),
            None => campfire_db::AgentApproval::find(conn, id),
        }
    }
    fn approval_agent(&self, conn: &Connection, id: i64) -> Result<Option<campfire_db::Agent>> {
        match self.approval_agents.get(&id) {
            Some(agent) => Ok(Some(agent.clone())),
            None => campfire_db::Agent::find(conn, id),
        }
    }
    fn scheduled_message(
        &self,
        conn: &Connection,
        id: i64,
    ) -> Result<Option<campfire_db::models::scheduled_message::ScheduledMessage>> {
        match self.scheduled.get(&id) {
            Some(scheduled) => Ok(Some(scheduled.clone())),
            None => campfire_db::models::scheduled_message::ScheduledMessage::find_by_id(conn, id),
        }
    }
    fn credential(&self, conn: &Connection, id: i64) -> Result<campfire_db::TwoFactorCredential> {
        match self.credentials.get(&id) {
            Some(credential) => Ok(credential.clone()),
            None => campfire_db::TwoFactorCredential::find(conn, id),
        }
    }
    fn user_name(&self, conn: &Connection, id: i64) -> Result<Option<String>> {
        match self.users.get(&id).or_else(|| self.actors.get(&id)) {
            Some(user) => Ok(Some(user.display_name().to_owned())),
            None => Ok(User::find_by_id(conn, id)?.map(|user| user.display_name().to_owned())),
        }
    }
    fn thread_name(&self, conn: &Connection, id: i64) -> Result<String> {
        match self
            .message_threads
            .get(&id)
            .or_else(|| self.threads.get(&id))
        {
            Some(thread) => Ok(thread.name.clone()),
            None => Ok(campfire_db::ChannelThread::find(conn, id)?.name),
        }
    }
    fn any_room(&self, conn: &Connection, id: i64) -> Result<campfire_db::Room> {
        match self.extra_rooms.get(&id).or_else(|| self.rooms.get(&id)) {
            Some(room) => Ok(room.clone()),
            None => campfire_db::Room::find(conn, id),
        }
    }
    fn budget_notice(&self, id: i64) -> Result<&campfire_db::AgentBudgetNotice> {
        self.budget_notices
            .get(&id)
            .ok_or(campfire_db::Error::RecordNotFound("AgentBudgetNotice"))
    }
    fn session(&self, id: i64) -> Result<&campfire_db::Session> {
        self.sessions
            .get(&id)
            .ok_or(campfire_db::Error::RecordNotFound("Session"))
    }
    fn work_event(&self, row: &ActivityItem) -> Result<&campfire_db::WorkThreadEvent> {
        self.work_events
            .get(&row.source_id)
            .ok_or_else(|| rusqlite::Error::QueryReturnedNoRows.into())
    }
    fn thread(&self, id: i64) -> Result<&campfire_db::ChannelThread> {
        self.threads
            .get(&id)
            .ok_or(campfire_db::Error::RecordNotFound("ChannelThread"))
    }
    fn room_name(&self, conn: &Connection, id: i64, viewer: &User) -> Result<String> {
        self.room(id)?;
        if self.room_names.borrow().is_empty() {
            self.room_names
                .replace(campfire_db::Room::display_names_for(
                    conn,
                    &self.rooms.values().cloned().collect::<Vec<_>>(),
                    Some(viewer),
                )?);
        }
        Ok(self.room_names.borrow()[&id].clone())
    }
    fn room(&self, id: i64) -> Result<&campfire_db::Room> {
        self.rooms
            .get(&id)
            .ok_or(campfire_db::Error::RecordNotFound("Room"))
    }
    fn message(&self, row: &ActivityItem) -> Option<&campfire_db::Message> {
        let id = if row.source_type == "SavedItem" {
            *self.saved.get(&row.source_id)?
        } else {
            row.source_id
        };
        self.messages.get(&id)
    }
}

/// `ActivityItemsHelper#activity_item_source_path`, independent of the JSON source whitelist.
pub fn destination(conn: &Connection, row: &ActivityItem) -> Result<String> {
    let messages = Sources::load(conn, std::slice::from_ref(row))?;
    source_path(conn, row, &messages)
}
fn swarm_review_target(approval: &campfire_db::AgentApproval) -> Option<(i64, i64)> {
    if !approval.swarm_review() {
        return None;
    }
    let payload: serde_json::Value = serde_json::from_str(approval.payload.as_deref()?).ok()?;
    Some((approval.room_id?, payload.get("task_id")?.as_i64()?))
}

fn source_path(conn: &Connection, row: &ActivityItem, messages: &Sources) -> Result<String> {
    let fallback = || "/activity".to_owned();
    Ok(match row.source_type.as_str() {
        "Message" | "SavedItem" => messages
            .message(row)
            .map(|message| {
                if let Some(thread) = message.thread_id {
                    format!(
                        "/rooms/{}?message_id={}&thread={thread}",
                        message.room_id, message.id
                    )
                } else {
                    campfire_routes::room_at_message(message.room_id, message.id)
                }
            })
            .unwrap_or_else(fallback),
        "WorkThreadEvent" => messages
            .work_events
            .get(&row.source_id)
            .and_then(|event| messages.threads.get(&event.channel_thread_id))
            .map(|thread| format!("/rooms/{}?thread={}", thread.room_id, thread.id))
            .unwrap_or_else(fallback),
        "BoardSlaNudge" => messages
            .nudges
            .get(&row.source_id)
            .and_then(|nudge| messages.threads.get(&nudge.channel_thread_id))
            .map(|thread| format!("/rooms/{}?thread={}", thread.room_id, thread.id))
            .unwrap_or_else(fallback),
        "HuddleGrant" => messages
            .grant(conn, row.source_id)?
            .map(|grant| format!("/rooms/{}", grant.room_id))
            .unwrap_or_else(fallback),
        "Event" => {
            let event = messages.event(conn, row.source_id)?;
            format!("/rooms/{}/events/{}", event.room_id, event.id)
        }
        "AgentApproval" => messages
            .approval(conn, row.source_id)?
            .map(|approval| format!("/agents/{}/approvals", approval.agent_id))
            .unwrap_or_else(fallback),
        "AgentBudgetNotice" => messages
            .budget_notices
            .get(&row.source_id)
            .and_then(|notice| messages.budget_agents.get(&notice.agent_id))
            .map(|agent| format!("/account/bots/{}/edit", agent.user_id))
            .unwrap_or_else(fallback),
        "ScheduledMessage" => "/scheduled_messages".into(),
        "TwoFactorCredential" => "/users/me/profile".into(),
        "Session" => "/users/me/sessions".into(),
        _ => fallback(),
    })
}
/// The ids, classic destination and extras behind an inbox row, for the single-page app's
/// `ActivitySource` (`campfire_api::activity`). `sources` must come from [`Sources::load`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceRefs {
    pub room_id: Option<i64>,
    pub thread_id: Option<i64>,
    pub message_id: Option<i64>,
    pub event_id: Option<i64>,
    pub creator_id: Option<i64>,
    pub path: String,
    /// `AgentApproval#effective_status`, for approvals.
    pub approval_status: Option<String>,
    /// `agent_budget_notices.cap`, for budget notices.
    pub budget_cap: Option<String>,
    /// An approval's own heading and summary, which the HTML row renders as a card instead.
    pub approval_title: Option<String>,
    pub approval_body: Option<String>,
}

pub fn source_refs(
    conn: &Connection,
    app: &crate::app::AppState,
    row: &ActivityItem,
    sources: &Sources,
) -> Result<SourceRefs> {
    let mut refs = SourceRefs {
        path: source_path(conn, row, sources)?,
        ..SourceRefs::default()
    };
    match row.source_type.as_str() {
        "Message" | "SavedItem" => {
            if let Some(message) = sources.message(row) {
                refs.room_id = Some(message.room_id);
                refs.thread_id = message.thread_id;
                refs.message_id = Some(message.id);
                refs.creator_id = Some(message.creator_id);
            }
        }
        "HuddleGrant" => {
            if let Some(grant) = sources.grant(conn, row.source_id)? {
                refs.room_id = Some(grant.room_id);
                refs.creator_id = Some(grant.user_id);
            }
        }
        "WorkThreadEvent" => {
            if let Some(event) = sources.work_events.get(&row.source_id) {
                refs.thread_id = Some(event.channel_thread_id);
                refs.room_id = sources
                    .threads
                    .get(&event.channel_thread_id)
                    .map(|thread| thread.room_id);
                refs.creator_id = event.actor_id;
            }
        }
        "BoardSlaNudge" => {
            if let Some(nudge) = sources.nudges.get(&row.source_id) {
                refs.thread_id = Some(nudge.channel_thread_id);
                if let Some(thread) = sources.threads.get(&nudge.channel_thread_id) {
                    refs.room_id = Some(thread.room_id);
                    refs.creator_id = Some(thread.creator_id);
                }
            }
        }
        "Event" => {
            let event = sources.event(conn, row.source_id)?;
            refs.room_id = Some(event.room_id);
            refs.event_id = Some(event.id);
            refs.creator_id = Some(event.organizer_id);
        }
        "AgentApproval" => {
            if let Some(approval) = sources.approval(conn, row.source_id)? {
                let agent = sources.approval_agent(conn, approval.agent_id)?;
                refs.room_id = approval.room_id;
                refs.thread_id = swarm_review_target(&approval).map(|(_, task)| task);
                refs.creator_id = agent.as_ref().map(|agent| agent.user_id);
                refs.approval_status =
                    Some(approval.effective_status(app.db.env().now()).to_string());
                refs.approval_title = match &agent {
                    Some(agent) => sources.user_name(conn, agent.user_id)?,
                    None => None,
                };
                refs.approval_body = Some(approval_body(&approval));
            }
        }
        "AgentBudgetNotice" => {
            if let Some(notice) = sources.budget_notices.get(&row.source_id) {
                refs.budget_cap = Some(notice.cap.clone());
                refs.creator_id = sources
                    .budget_agents
                    .get(&notice.agent_id)
                    .map(|agent| agent.user_id);
            }
        }
        "ScheduledMessage" => {
            if let Some(scheduled) = sources.scheduled_message(conn, row.source_id)? {
                refs.room_id = Some(scheduled.room_id);
                refs.thread_id = scheduled.thread_id;
                refs.creator_id = Some(scheduled.user_id);
            }
        }
        _ => {}
    }
    Ok(refs)
}

pub fn item(
    conn: &Connection,
    app: &crate::app::AppState,
    item: &ActivityItem,
    viewer: &User,
    messages: &Sources,
) -> Result<Item> {
    item_with(conn, app, item, viewer, messages, true)
}

/// The single-page app's row: [`item`]'s title, body and time without the HTML approval card
/// (the wire carries the approval's own fields, [`source_refs`]), and the row's source ids.
/// `sources` should come from [`Sources::load_spa`].
pub fn spa_row(
    conn: &Connection,
    app: &crate::app::AppState,
    row: &ActivityItem,
    viewer: &User,
    sources: &Sources,
) -> Result<(Item, SourceRefs)> {
    let mut refs = source_refs(conn, app, row, sources)?;
    if row.source_type == "AgentApproval"
        && let (Some(room), Some(thread)) = (refs.room_id, refs.thread_id)
    {
        if campfire_db::Room::find_for_user(conn, viewer.id, room)?.is_some() {
            refs.path = format!("/rooms/{room}?thread={thread}");
        } else {
            refs.thread_id = None;
        }
    }
    Ok((item_with(conn, app, row, viewer, sources, false)?, refs))
}

fn item_with(
    conn: &Connection,
    app: &crate::app::AppState,
    item: &ActivityItem,
    viewer: &User,
    messages: &Sources,
    cards: bool,
) -> Result<Item> {
    let mut result = Item {
        id: item.id,
        state: item.state().into(),
        event_label: event_label(&item.event_type).into(),
        created_at: None,
        approval: None,
        title: "Unavailable source".into(),
        author: None,
        body: "This source is no longer available.".into(),
    };
    match item.source_type.as_str() {
        "AgentApproval" => {
            if let Some(approval) = messages.approval(conn, item.source_id)? {
                result.created_at = Some(approval.created_at.jiff());
                if cards {
                    result.approval = Some(super::agents::history::approval(
                        conn,
                        &app.secrets,
                        &approval,
                        viewer,
                        app.db.env().now(),
                    )?);
                }
            }
        }
        "Message" | "SavedItem" => {
            if let Some(message) = messages.message(item) {
                result.created_at = Some(message.created_at.jiff());
                result.title = messages.room_name(conn, message.room_id, viewer)?;
                if let Some(id) = message.thread_id {
                    result.title += &format!(" · {}", messages.thread_name(conn, id)?);
                }
                result.author = messages.user_name(conn, message.creator_id)?;
                result.body = match messages.excerpts.get(&message.id) {
                    Some(text) => text.clone(),
                    None => message.plain_text_body(conn, &*app.db.env().rich_text)?,
                };
                if item.event_type == "message_reminder" {
                    result.body = format!(
                        "You asked to be reminded about this message: {}",
                        result.body
                    );
                }
            }
        }
        "AgentBudgetNotice" => {
            let notice = messages.budget_notice(item.source_id)?;
            let agent = messages
                .budget_agents
                .get(&notice.agent_id)
                .ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
            let user = messages
                .actors
                .get(&agent.user_id)
                .ok_or(campfire_db::Error::RecordNotFound("User"))?;
            let cap = notice.cap.clone();
            let created = notice.created_at;
            let (label, _) = budget_details(agent, &cap);
            result.created_at = Some(created.jiff());
            result.title = format!("{} · daily {label} budget", user.display_name());
            result.body = budget_body(agent, user.display_name(), &cap);
            result.author = Some(user.display_name().to_owned());
        }
        "Event" => {
            let event = messages.event(conn, item.source_id)?;
            result.created_at = Some(event.created_at.jiff());
            result.title = format!(
                "{} · {}",
                super::accounts::room_display_name(
                    conn,
                    &messages.any_room(conn, event.room_id)?,
                    viewer
                )?,
                event.title
            );
            result.author = messages.user_name(conn, event.organizer_id)?;
            result.body = event_body(conn, &event, &item.event_type)?;
        }
        "HuddleGrant" => {
            let grant = messages
                .grant(conn, item.source_id)?
                .ok_or(campfire_db::Error::RecordNotFound("HuddleGrant"))?;
            result.created_at = Some(item.created_at.jiff());
            result.title = super::accounts::room_display_name(
                conn,
                &messages.any_room(conn, grant.room_id)?,
                viewer,
            )?;
            result.author = messages.user_name(conn, grant.user_id)?;
            let caller = result.author.as_deref().unwrap_or("Someone");
            result.body = if item.event_type == "huddle_missed" {
                format!("You missed a huddle from {caller}")
            } else {
                format!("{caller} started a huddle")
            };
        }
        "WorkThreadEvent" => {
            let event = messages.work_event(item)?;
            let thread = messages.thread(event.channel_thread_id)?;
            result.created_at = Some(event.created_at.jiff());
            result.title = format!(
                "{} · {}",
                messages.room_name(conn, thread.room_id, viewer)?,
                thread.name
            );
            result.author = Some(
                event
                    .actor_id
                    .and_then(|id| messages.actors.get(&id))
                    .map(|user| user.display_name().to_owned())
                    .unwrap_or_else(|| "Work thread".into()),
            );
            result.body = work_event_body(event);
        }
        "BoardSlaNudge" => {
            let nudge = messages
                .nudges
                .get(&item.source_id)
                .ok_or(campfire_db::Error::RecordNotFound("BoardSlaNudge"))?;
            let thread = messages.thread(nudge.channel_thread_id)?;
            result.created_at = Some(nudge.created_at.jiff());
            result.title = format!(
                "{} · {}",
                messages.room_name(conn, thread.room_id, viewer)?,
                thread.name
            );
            let minutes = nudge.waited_minutes(app.db.env().now());
            let age = if minutes >= 60 {
                format!("{:.1} hours", (minutes as f64 / 6.0).round() / 10.0)
            } else {
                format!("{minutes} minutes")
            };
            result.body = format!(
                "{} in {} for {age}",
                if nudge.stage == "escalation" {
                    "Escalated: sitting"
                } else {
                    "Sitting"
                },
                humanize(Some(&nudge.work_status))
            );
        }
        "ScheduledMessage" => {
            let scheduled = messages
                .scheduled_message(conn, item.source_id)?
                .ok_or(campfire_db::Error::RecordNotFound("ScheduledMessage"))?;
            result.created_at = Some(scheduled.created_at.jiff());
            result.title = super::accounts::room_display_name(
                conn,
                &messages.any_room(conn, scheduled.room_id)?,
                viewer,
            )?;
            result.author = messages.user_name(conn, scheduled.user_id)?;
            // The source is Markdown with no rendered HTML: spoilers are redacted as the
            // scheduled-message excerpts are, so the feed never shows the hidden words.
            let excerpt = campfire_richtext::markdown::redacted_excerpt(&scheduled.markdown_source);
            result.body = if let Some(reason) = scheduled
                .drop_reason
                .filter(|s| !campfire_richtext::ruby::is_blank(s))
            {
                format!("Your scheduled message was not sent ({reason}): {excerpt}")
            } else {
                format!(
                    "You no longer have access to this room, so your scheduled message was not sent: {excerpt}"
                )
            };
        }
        "TwoFactorCredential" => {
            let credential = messages.credential(conn, item.source_id)?;
            result.created_at = Some(credential.created_at.jiff());
            result.title = "Two-step sign-in".into();
            result.body = "Several wrong sign-in codes were entered for your account.".into();
        }
        "Session" => {
            let session = messages.session(item.source_id)?;
            result.created_at = Some(session.created_at.jiff());
            result.title = "Account security".into();
            result.body = session_body(item.created_at, session);
        }
        other => {
            return Err(campfire_db::Error::Other(format!(
                "Unknown activity source: {other}"
            )));
        }
    }
    if result.body.chars().count() > 500 {
        result.body = result.body.chars().take(497).collect::<String>() + "...";
    }
    Ok(result)
}
fn event_label(kind: &str) -> &str {
    match kind {
        "mention" => "Mention",
        "reply" => "Reply",
        "keyword_alert" => "Keyword alert",
        "thread_activity" => "Followed thread",
        "work_assignment" => "Work assignment",
        "work_update" => "Work update",
        "work_sla" => "SLA breach",
        "huddle_started" => "Incoming huddle",
        "huddle_missed" => "Missed huddle",
        "event_invitation" => "Event invitation",
        "event_update" => "Event update",
        "event_cancelled" => "Event cancelled",
        "event_reminder" => "Event reminder",
        "pr_review_request" => "Review requested",
        "agent_approval_request" => "Approval request",
        "agent_budget_exceeded" => "Budget exceeded",
        "message_reminder" => "Reminder",
        "scheduled_message_dropped" => "Scheduled message not sent",
        "two_factor_lockout" => "Sign-in lockout",
        "new_sign_in" => "New sign-in",
        _ => kind,
    }
}

#[derive(serde::Serialize)]
pub struct Payload {
    id: i64,
    event_type: String,
    state: &'static str,
    read_at: Option<String>,
    handled_at: Option<String>,
    created_at: String,
    pub source: Option<Source>,
}
#[derive(serde::Serialize)]
pub struct Source {
    #[serde(rename = "type")]
    kind: String,
    id: i64,
    room_id: Option<i64>,
    thread_id: Option<i64>,
    creator_id: Option<i64>,
    body: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
}
pub fn payload(
    conn: &Connection,
    app: &crate::app::AppState,
    row: &ActivityItem,
) -> Result<Payload> {
    let messages = Sources::load_json(conn, std::slice::from_ref(row))?;
    payload_with_sources(conn, app, row, &messages)
}
pub fn payload_with_sources(
    conn: &Connection,
    app: &crate::app::AppState,
    row: &ActivityItem,
    messages: &Sources,
) -> Result<Payload> {
    let mut source = Source {
        kind: row.source_type.clone(),
        id: row.source_id,
        room_id: None,
        thread_id: None,
        creator_id: None,
        body: String::new(),
        path: "/activity".into(),
        status: None,
    };
    let source = match row.source_type.as_str() {
        "Message" | "SavedItem" => {
            let message = messages
                .message(row)
                .ok_or(campfire_db::Error::RecordNotFound("Message"))?;
            let room = messages.room(message.room_id)?;
            source.room_id = Some(message.room_id);
            source.thread_id = message.thread_id;
            source.creator_id = Some(message.creator_id);
            source.path = if let Some(thread) = message.thread_id {
                format!(
                    "/rooms/{}?message_id={}&thread={thread}",
                    room.id, message.id
                )
            } else {
                campfire_routes::room_at_message(room.id, message.id)
            };
            source.body = message.plain_text_body(conn, &*app.db.env().rich_text)?;
            // Message JSON is always plain text; SavedItem uses the reminder helper.
            if row.source_type == "SavedItem" && row.event_type == "message_reminder" {
                source.body = format!(
                    "You asked to be reminded about this message: {}",
                    source.body
                );
            }
            Some(source)
        }
        "HuddleGrant" => {
            let grant =
                campfire_db::models::huddle_grant::HuddleGrant::find_by_id(conn, row.source_id)?
                    .ok_or(campfire_db::Error::RecordNotFound("HuddleGrant"))?;
            let caller = campfire_db::User::find_by_id(conn, grant.user_id)?
                .map(|user| user.display_name().to_owned())
                .unwrap_or_else(|| "Someone".into());
            source.body = if row.event_type == "huddle_missed" {
                format!("You missed a huddle from {caller}")
            } else {
                format!("{caller} started a huddle")
            };
            source.room_id = Some(grant.room_id);
            source.creator_id = Some(grant.user_id);
            source.path = format!("/rooms/{}", grant.room_id);
            Some(source)
        }
        "WorkThreadEvent" => {
            let event = messages.work_event(row)?;
            source.body = work_event_body(event);
            let thread = messages.thread(event.channel_thread_id)?;
            source.room_id = Some(thread.room_id);
            source.thread_id = Some(thread.id);
            source.creator_id = event.actor_id;
            source.path = format!("/rooms/{}?thread={}", thread.room_id, thread.id);
            Some(source)
        }
        "Event" => {
            let event =
                campfire_db::models::calendar_event::CalendarEvent::find(conn, row.source_id)?;
            source.body = event_body(conn, &event, &row.event_type)?;
            source.room_id = Some(event.room_id);
            source.creator_id = Some(event.organizer_id);
            source.path = format!("/rooms/{}/events/{}", event.room_id, event.id);
            Some(source)
        }
        "AgentApproval" => {
            let approval = campfire_db::AgentApproval::find(conn, row.source_id)?
                .ok_or(campfire_db::Error::RecordNotFound("AgentApproval"))?;
            let agent = campfire_db::Agent::find(conn, approval.agent_id)?
                .ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
            source.room_id = approval.room_id;
            source.creator_id = Some(agent.user_id);
            source.body = approval_body(&approval);
            source.path = format!("/agents/{}/approvals", agent.id);
            source.status = Some(approval.effective_status(app.db.env().now()).into());
            Some(source)
        }
        "AgentBudgetNotice" => {
            let notice = messages.budget_notice(row.source_id)?;
            let agent = messages
                .budget_agents
                .get(&notice.agent_id)
                .ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
            let user = messages
                .actors
                .get(&agent.user_id)
                .ok_or(campfire_db::Error::RecordNotFound("User"))?;
            let cap = notice.cap.clone();
            source.body = budget_body(agent, user.display_name(), &cap);
            source.creator_id = Some(agent.user_id);
            source.path = format!("/account/bots/{}/edit", agent.user_id);
            source.status = Some(cap);
            Some(source)
        }
        "Session" => {
            let session = messages.session(row.source_id)?;
            source.body = session_body(row.created_at, session);
            source.path = "/users/me/sessions".into();
            Some(source)
        }
        // Rails intentionally has no JSON source branch for these three models.
        "BoardSlaNudge" | "ScheduledMessage" | "TwoFactorCredential" => None,
        _ => None,
    };
    let source = source.map(|mut source| {
        source.body = truncate(source.body);
        source
    });
    let stamp = |t: campfire_db::Timestamp| t.jiff().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    Ok(Payload {
        id: row.id,
        event_type: row.event_type.clone(),
        state: row.state(),
        read_at: row.read_at.map(stamp),
        handled_at: row.handled_at.map(stamp),
        created_at: stamp(row.created_at),
        source,
    })
}
/// The request's summary, which says so when it doesn't hold all the text the request posts.
fn approval_body(approval: &campfire_db::AgentApproval) -> String {
    let summary = truncate(approval.summary.clone());
    if approval.summary_incomplete() {
        // First, so that a client that cuts the body short still shows it.
        format!("Not the full text, open to read it all: {summary}")
    } else {
        summary
    }
}
fn truncate(text: String) -> String {
    if text.chars().count() > 500 {
        text.chars().take(497).collect::<String>() + "..."
    } else {
        text
    }
}
fn humanize(value: Option<&str>) -> String {
    let value = value
        .filter(|v| !campfire_richtext::ruby::is_blank(v))
        .unwrap_or("None")
        .replace('_', " ");
    let mut chars = value.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().to_string() + &rails_compat::unicode::downcase(chars.as_str()))
        .unwrap_or_default()
}

fn event_body(
    conn: &Connection,
    event: &campfire_db::models::calendar_event::CalendarEvent,
    kind: &str,
) -> Result<String> {
    let start = campfire_presentation::time::Zone::for_user(Some(&event.time_zone))
        .format(event.starts_at.jiff(), "%B %-d, %Y at %-I:%M %p %Z");
    Ok(match kind {
        "event_invitation" => {
            if let (Some(rule), Some(until)) = (
                event
                    .recurrence_rule
                    .as_deref()
                    .filter(|r| !campfire_richtext::ruby::is_blank(r)),
                event.recurrence_until,
            ) {
                format!(
                    "You are invited: {start} (repeats {} until {}).",
                    campfire_db::models::calendar_event::recurrence::phrase(rule),
                    until.strftime("%B %-d, %Y")
                )
            } else {
                format!("You are invited: {start}.")
            }
        }
        "event_update" => format!("The time changed: {start}."),
        "event_cancelled" => "This event was cancelled.".into(),
        "event_reminder" => {
            if let Some(id) = event.venue_room_id {
                format!(
                    "Starts in 15 minutes: {} in {}.",
                    event.title,
                    campfire_db::Room::find(conn, id)?.name.unwrap_or_default()
                )
            } else {
                format!("Starts in 15 minutes: {}.", event.title)
            }
        }
        _ => format!("Event updated: {start}."),
    })
}
fn work_event_body(event: &campfire_db::WorkThreadEvent) -> String {
    let mut changes = Vec::new();
    if event.from_status != event.to_status {
        changes.push(format!(
            "Status: {} → {}",
            humanize(event.from_status.as_deref()),
            humanize(event.to_status.as_deref())
        ));
    }
    if event.from_owner_id != event.to_owner_id {
        let name = |value: Option<&str>| {
            value
                .filter(|v| !campfire_richtext::ruby::is_blank(v))
                .unwrap_or("unassigned")
                .to_owned()
        };
        changes.push(format!(
            "Owner: {} → {}",
            name(event.from_owner_name.as_deref()),
            name(event.to_owner_name.as_deref())
        ));
    }
    if changes.is_empty() {
        "Work thread updated".into()
    } else {
        campfire_presentation::helpers::to_sentence(&changes, " and ")
    }
}
fn session_body(created_at: campfire_db::Timestamp, session: &campfire_db::Session) -> String {
    let at = created_at
        .jiff()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .strftime("%B %-d, %Y at %-I:%M %p %Z");
    format!(
        "New sign-in to your account from {}, {at}. Wasn't you? Review your sessions.",
        crate::authentication::device_description(session)
    )
}
fn budget_details<'a>(agent: &campfire_db::Agent, cap: &'a str) -> (&'a str, Option<i64>) {
    match cap {
        "messages" => ("messages", agent.daily_message_cap),
        "board_posts" => ("board posts", agent.daily_board_post_cap),
        "external_actions" => ("external actions", agent.daily_external_action_cap),
        _ => (cap, None),
    }
}
fn budget_body(agent: &campfire_db::Agent, name: &str, cap: &str) -> String {
    let (label, limit) = budget_details(agent, cap);
    format!(
        "{name} hit its daily {label} budget ({}/day).",
        limit.map(|v| v.to_string()).unwrap_or_default()
    )
}
