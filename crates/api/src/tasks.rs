//! The viewer's Tasks on `/api/v1` (`campfire_api_types::tasks` documents each endpoint). An
//! inbox has one reader: every lookup takes the viewer, and an administrator gets the same 404 as
//! anyone else for an item that isn't theirs.

use std::collections::{BTreeSet, HashMap};

use axum::Router;
use axum::routing::{get, post};
use campfire_api_types as api;
use campfire_app::app::{AppCtx, AppState};
use campfire_db::models::task_item::{
    ActionKind, ActionOutcome, ClosureReason, DestinationKind, Place, READ_LIMIT, Refusal,
    TaskAction, TaskBlock, TaskItem, TaskPosition, TaskSort, TaskState,
};
use campfire_db::{Agent, AgentApproval, Connection, Message, Room, Timestamp, User};
use campfire_kit::{Ctx, Error, Kit, Result, StatusCode, action, unparsed_action};
use campfire_runtime::concerns;
use campfire_runtime::context::db_error;
use campfire_runtime::presenters::accounts;

use crate::agents::{ApprovalCards, human};
use crate::dto;
use crate::endpoints::{before_actions, body, now};
use crate::error::{fail, record_invalid, validation};

/// The most characters of a cited message.
const PREVIEW_LIMIT: usize = 1_000;
const KEY_LIMIT: usize = 255;

endpoint!(
    /// `GET /api/v1/tasks`
    index => index_tasks
);
endpoint!(
    /// `GET /api/v1/tasks/unread`
    unread => show_unread
);
endpoint!(
    /// `POST /api/v1/tasks/read`
    read => mark_read
);
endpoint!(
    /// `GET /api/v1/tasks/:id`
    show => show_task
);
endpoint!(
    /// `POST /api/v1/tasks/:id/actions`
    act => act_on_task
);
endpoint!(
    /// `POST /api/v1/tasks/:id/move`
    reorder => move_task
);

pub fn routes() -> Router<Kit> {
    Router::new()
        .route("/api/v1/tasks", get(action(index)))
        .route("/api/v1/tasks/unread", get(action(unread)))
        .route("/api/v1/tasks/read", post(unparsed_action(read)))
        .route("/api/v1/tasks/{id}", get(action(show)))
        .route("/api/v1/tasks/{id}/actions", post(unparsed_action(act)))
        .route("/api/v1/tasks/{id}/move", post(unparsed_action(reorder)))
}

/// The signed-in person. Agents and bots have no inbox.
async fn viewer(c: &mut Ctx) -> Result<User> {
    before_actions(c).await?;
    match human(c)? {
        Some(viewer) => Ok(viewer),
        None => Err(fail(
            c,
            api::ApiError::Forbidden {
                message: "Forbidden".into(),
            },
        )),
    }
}

fn task_id(c: &Ctx) -> Result<i64> {
    c.param_str("id")
        .and_then(concerns::cast_integer)
        .ok_or(Error::NotFound)
}

fn conflict(c: &mut Ctx, message: &str) -> Error {
    fail(
        c,
        api::ApiError::Conflict {
            message: message.into(),
        },
    )
}

/// Builds items for one viewer, looking each agent and room up once.
struct Cards<'a> {
    conn: &'a Connection,
    app: &'a AppState,
    viewer: &'a User,
    agents: HashMap<i64, i64>,
    rooms: HashMap<i64, String>,
    /// Whose names the cards use.
    people: BTreeSet<i64>,
}

impl<'a> Cards<'a> {
    fn new(conn: &'a Connection, app: &'a AppState, viewer: &'a User) -> Self {
        Self {
            conn,
            app,
            viewer,
            agents: HashMap::new(),
            rooms: HashMap::new(),
            people: BTreeSet::new(),
        }
    }

    fn items(&mut self, items: &[TaskItem]) -> campfire_db::Result<Vec<api::TaskItem>> {
        let sources = TaskItem::readable_sources(self.conn, self.viewer.id, items)?;
        items.iter().map(|item| self.item(item, &sources)).collect()
    }

    fn one(&mut self, item: &TaskItem) -> campfire_db::Result<api::TaskItem> {
        let sources =
            TaskItem::readable_sources(self.conn, self.viewer.id, std::slice::from_ref(item))?;
        self.item(item, &sources)
    }

    fn item(
        &mut self,
        item: &TaskItem,
        readable: &HashMap<i64, Message>,
    ) -> campfire_db::Result<api::TaskItem> {
        let agent_user_id = self.agent_user(item.agent_id)?;
        self.people.insert(agent_user_id);
        let sources = item
            .sources
            .iter()
            .map(|id| self.source(*id, readable.get(id)))
            .collect::<campfire_db::Result<_>>()?;
        let answer = match item.answered() {
            true => Some(api::TaskAnswer {
                option_ids: item.answer_option_ids.clone(),
                body: item.answer_body.clone(),
                message: self.message(item.answer_message_id)?,
            }),
            false => None,
        };
        Ok(api::TaskItem {
            id: item.id,
            agent_user_id,
            title: item.title.clone(),
            description: item.description.clone(),
            blocks: item.blocks.iter().map(block).collect(),
            sources,
            options: item
                .options
                .iter()
                .map(|option| api::TaskOption {
                    id: option.id.clone(),
                    label: option.label.clone(),
                })
                .collect(),
            multiple: item.multiple,
            destination: self.destination(item)?,
            state: match item.state {
                TaskState::Open => api::TaskState::Open,
                TaskState::Closed => api::TaskState::Closed,
            },
            closure_reason: item.closure_reason.map(|reason| match reason {
                ClosureReason::Answered => api::TaskClosureReason::Answered,
                ClosureReason::Done => api::TaskClosureReason::Done,
                ClosureReason::Dismissed => api::TaskClosureReason::Dismissed,
            }),
            answer,
            version: item.version,
            unread: item.unread,
            created_at: dto::time(item.created_at),
            updated_at: dto::time(item.updated_at),
            closed_at: item.closed_at.map(dto::time),
        })
    }

    fn agent_user(&mut self, agent_id: i64) -> campfire_db::Result<i64> {
        if let Some(id) = self.agents.get(&agent_id) {
            return Ok(*id);
        }
        let agent =
            Agent::find(self.conn, agent_id)?.ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
        self.agents.insert(agent_id, agent.user_id);
        Ok(agent.user_id)
    }

    /// The caller has checked that the viewer belongs to the room.
    fn room_name(&mut self, room: &Room) -> campfire_db::Result<String> {
        if let Some(name) = self.rooms.get(&room.id) {
            return Ok(name.clone());
        }
        let name = accounts::room_display_name(self.conn, room, self.viewer)?;
        self.rooms.insert(room.id, name.clone());
        Ok(name)
    }

    fn source(
        &mut self,
        message_id: i64,
        message: Option<&Message>,
    ) -> campfire_db::Result<api::TaskSource> {
        let preview = match message {
            Some(message) => {
                self.people.insert(message.creator_id);
                let text =
                    message.plain_text_body(self.conn, self.app.db.env().rich_text.as_ref())?;
                let room = Room::find(self.conn, message.room_id)?;
                Some(api::TaskSourcePreview {
                    creator_id: message.creator_id,
                    room_id: message.room_id,
                    room_name: self.room_name(&room)?,
                    thread_id: message.thread_id,
                    body: excerpt(text),
                    created_at: dto::time(message.created_at),
                })
            }
            None => None,
        };
        Ok(api::TaskSource {
            message_id,
            available: preview.is_some(),
            preview,
        })
    }

    fn destination(&mut self, item: &TaskItem) -> campfire_db::Result<api::TaskDestination> {
        let kind = match item.destination {
            DestinationKind::Dm => api::TaskDestinationKind::Dm,
            DestinationKind::Room => api::TaskDestinationKind::Room,
            DestinationKind::Thread => api::TaskDestinationKind::Thread,
        };
        let place = item.place(self.conn)?;
        let available = place.is_some();
        let (room, thread_id, message_id) = match place {
            None | Some(Place::Dm(None, _)) => (None, None, None),
            Some(Place::Dm(Some(room), _) | Place::Room(room)) => (Some(room), None, None),
            Some(Place::Thread(room, anchor, thread)) => {
                (Some(room), thread.map(|thread| thread.id), Some(anchor.id))
            }
        };
        Ok(api::TaskDestination {
            kind,
            available,
            room_id: room.as_ref().map(|room| room.id),
            room_name: room.map(|room| self.room_name(&room)).transpose()?,
            thread_id,
            message_id,
        })
    }

    /// A posted answer the viewer can still open.
    fn message(&self, id: Option<i64>) -> campfire_db::Result<Option<api::TaskMessage>> {
        let Some(id) = id else {
            return Ok(None);
        };
        match Message::find_reachable(self.conn, self.viewer.id, id) {
            Ok(message) => Ok(Some(api::TaskMessage {
                id,
                room_id: message.room_id,
                thread_id: message.thread_id,
            })),
            Err(campfire_db::Error::RecordNotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn users(self, now: Timestamp) -> campfire_db::Result<Vec<api::User>> {
        dto::users(self.conn, &self.app.secrets, self.people, now)
    }
}

fn block(block: &TaskBlock) -> api::TaskBlock {
    match block {
        TaskBlock::Text { text } => api::TaskBlock::Text { text: text.clone() },
        TaskBlock::Quote { message_id } => api::TaskBlock::Quote {
            message_id: *message_id,
        },
    }
}

fn excerpt(text: String) -> String {
    match text.char_indices().nth(PREVIEW_LIMIT) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text,
    }
}

async fn index_tasks(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?;
    let state = match c.param_str("archived") {
        Some("true") => TaskState::Closed,
        _ => TaskState::Open,
    };
    let sort = match c.param_str("sort").filter(|sort| !sort.is_empty()) {
        None => TaskSort::Manual,
        Some(sort) => match TaskSort::parse(sort) {
            Some(sort) => sort,
            None => return Err(fail(c, validation("sort", "is not included in the list"))),
        },
    };
    let descending = match c.param_str("direction").filter(|word| !word.is_empty()) {
        None => sort == TaskSort::Latest,
        Some("asc") => false,
        Some("desc") => true,
        Some(_) => return Err(fail(c, validation("direction", "must be asc or desc"))),
    };
    let (app, now) = (c.app().clone(), now(c));
    let list = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let rows = TaskItem::list(conn, viewer.id, state, sort, descending)?;
            let mut cards = Cards::new(conn, &app, &viewer);
            let items = cards.items(&rows)?;
            let mut approvals = Vec::new();
            let mut requests = ApprovalCards::new(conn, &viewer);
            for (request, agent_user_id) in AgentApproval::pending_for(conn, viewer.id, now)? {
                cards.people.insert(agent_user_id);
                approvals.push(requests.card(&request, agent_user_id, now)?);
            }
            let counts = TaskItem::counts(conn, viewer.id)?;
            Ok(api::TaskList {
                items,
                counts: api::TaskCounts {
                    open: counts.open,
                    archived: counts.archived,
                    pending_approvals: approvals.len() as i64,
                },
                approvals,
                order_version: TaskItem::order_version(conn, viewer.id)?,
                users: cards.users(now)?,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &list)
}

fn unread_counts(
    conn: &Connection,
    viewer_id: i64,
    now: Timestamp,
) -> campfire_db::Result<api::TaskUnread> {
    let counts = TaskItem::counts(conn, viewer_id)?;
    Ok(api::TaskUnread {
        unread: counts.unread,
        open: counts.open,
        pending_approvals: AgentApproval::pending_count_for(conn, viewer_id, now)?,
    })
}

async fn show_unread(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?;
    let now = now(c);
    let counts = c
        .app()
        .db
        .read_snapshot(move |conn| unread_counts(conn, viewer.id, now))
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &counts)
}

async fn mark_read(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?;
    let api::ReadTasks { ids } = body(c).await?;
    if ids.len() > READ_LIMIT {
        return Err(fail(c, validation("ids", "has too many (maximum is 200)")));
    }
    let now = now(c);
    let counts = c
        .app()
        .db
        .write(move |tx| {
            TaskItem::mark_read(tx, viewer.id, &ids)?;
            unread_counts(tx.conn(), viewer.id, now)
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &counts)
}

async fn show_task(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?;
    let id = task_id(c)?;
    let (app, now) = (c.app().clone(), now(c));
    let detail = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let row = TaskItem::find_owned(conn, viewer.id, id)?;
            let mut cards = Cards::new(conn, &app, &viewer);
            Ok(api::TaskDetail {
                item: cards.one(&row)?,
                users: cards.users(now)?,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &detail)
}

async fn act_on_task(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?;
    let id = task_id(c)?;
    let key = c
        .request
        .header("idempotency-key")
        .map(str::trim)
        .filter(|key| !key.is_empty() && key.len() <= KEY_LIMIT)
        .map(str::to_owned);
    let Some(key) = key else {
        return Err(fail(
            c,
            validation("Idempotency-Key", "must be a header of 1 to 255 characters"),
        ));
    };
    let request: api::ActOnTask = body(c).await?;
    let action = TaskAction {
        kind: match request.action {
            api::TaskActionKind::Answer => ActionKind::Answer,
            api::TaskActionKind::Done => ActionKind::Done,
            api::TaskActionKind::Dismiss => ActionKind::Dismiss,
            api::TaskActionKind::Restore => ActionKind::Restore,
        },
        version: request.version,
        option_ids: request.option_ids,
        body: request.body,
    };
    let viewer_id = viewer.id;
    let outcome = c
        .app()
        .db
        .write(move |tx| TaskItem::act(tx, viewer_id, id, &key, &action))
        .await
        .map_err(db_error)?;
    let (item, message_id) = match outcome {
        ActionOutcome::Committed {
            item,
            message_id,
            created_thread_id,
        } => {
            if let Some(thread_id) = created_thread_id {
                c.app().broadcasts.thread_created(thread_id);
            }
            (item, message_id)
        }
        ActionOutcome::Refused(Refusal::Conflict(message)) => return Err(conflict(c, &message)),
        ActionOutcome::Refused(Refusal::Invalid(errors)) => {
            return Err(fail(c, record_invalid(&errors, &[])));
        }
    };
    let app = c.app().clone();
    let result = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let mut cards = Cards::new(conn, &app, &viewer);
            Ok(api::TaskActionResult {
                item: cards.one(&item)?,
                message: cards.message(message_id)?,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(StatusCode::OK, &result)
}

async fn move_task(c: &mut Ctx) -> Result {
    let viewer = viewer(c).await?;
    let id = task_id(c)?;
    let request: api::MoveTask = body(c).await?;
    let position = match (request.before_id, request.after_id) {
        (Some(_), Some(_)) => {
            return Err(fail(
                c,
                validation("beforeId", "can't be combined with afterId"),
            ));
        }
        (Some(id), None) => TaskPosition::Before(id),
        (None, Some(id)) => TaskPosition::After(id),
        (None, None) => TaskPosition::End,
    };
    let version = c
        .app()
        .db
        .write(move |tx| TaskItem::move_to(tx, viewer.id, id, request.order_version, position))
        .await
        .map_err(db_error)?;
    match version {
        Some(order_version) => c.json(StatusCode::OK, &api::TaskOrder { order_version }),
        None => Err(conflict(c, "The order has changed")),
    }
}
