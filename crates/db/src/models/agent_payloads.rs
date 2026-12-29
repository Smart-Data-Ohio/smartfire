//! Agent::Delivery payloads. These readers never perform HTTP.
//! Private repository decisions must be resolved by the GitHub domain before taking a DB
//! transaction. Production batches retain Rails payload order and revalidate their account
//! snapshot on the same connection used for serialization.
use super::agent_delivery::{AgentEvent, MESSAGE_TYPES};
use crate::rich_text::RichText;
use crate::sql::query_one;
use crate::{ChannelThread, Connection, Message, Result, Timestamp, User, Webhook};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// An occurrence in Rails' serialization order. Repository-wide grants alone
/// cannot distinguish a repeated private repository before and after a 401.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RepositoryEntry {
    Thread(i64),
}

/// Owner-specific decisions supplied by GithubConnectedAccount#can_read_repository?.
/// Keep the existing set operations for callers supplying explicit decisions; live
/// batches also bind each occurrence to the final owner/account snapshot.
#[derive(Clone, Debug, Default)]
pub struct RepositoryAccess {
    grants: HashSet<(i64, String, String)>,
    entries: Option<HashSet<(i64, RepositoryEntry)>>,
    event_scope: i64,
    scoped_events: bool,
    guard: Option<(i64, [u8; 32])>,
}
impl std::ops::Deref for RepositoryAccess {
    type Target = HashSet<(i64, String, String)>;
    fn deref(&self) -> &Self::Target {
        &self.grants
    }
}
impl std::ops::DerefMut for RepositoryAccess {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.grants
    }
}
impl<const N: usize> From<[(i64, String, String); N]> for RepositoryAccess {
    fn from(grants: [(i64, String, String); N]) -> Self {
        Self {
            grants: grants.into(),
            ..Default::default()
        }
    }
}
impl From<HashSet<(i64, String, String)>> for RepositoryAccess {
    fn from(grants: HashSet<(i64, String, String)>) -> Self {
        Self {
            grants,
            ..Default::default()
        }
    }
}
impl FromIterator<(i64, String, String)> for RepositoryAccess {
    fn from_iter<T: IntoIterator<Item = (i64, String, String)>>(iter: T) -> Self {
        Self::from(iter.into_iter().collect::<HashSet<_>>())
    }
}
impl PartialEq for RepositoryAccess {
    fn eq(&self, other: &Self) -> bool {
        self.grants == other.grants
    }
}
impl Eq for RepositoryAccess {}
impl RepositoryAccess {
    pub fn batch() -> Self {
        Self {
            entries: Some(HashSet::new()),
            ..Default::default()
        }
    }
    pub fn allow_entry(&mut self, entry: RepositoryEntry, user: i64, owner: String, repo: String) {
        self.grants.insert((user, owner, repo));
        self.entries
            .get_or_insert_with(Default::default)
            .insert((self.event_scope, entry));
    }
    pub fn in_event(&self, event: i64) -> Self {
        let mut access = self.clone();
        if access.scoped_events {
            access.event_scope = event;
        }
        access
    }
    pub fn scope_events(&mut self) {
        self.scoped_events = true;
    }
    pub fn valid(&self, conn: &Connection) -> Result<bool> {
        match self.guard {
            Some((agent, expected)) => Ok(account_fingerprint(conn, agent)? == Some(expected)),
            None => Ok(true),
        }
    }
    /// Seal after every repository has been checked. Rails permits details
    /// already serialized before a later disconnect; the entry decisions retain
    /// that prefix. Any subsequent owner, token, refresh or disconnect change
    /// invalidates the entire batch, including previously allowed entries.
    pub fn seal(&mut self, conn: &Connection, agent: i64, user: i64, account: i64) -> Result<()> {
        let current = conn.query_row("SELECT a.owner_id,c.id FROM agents a LEFT JOIN github_connected_accounts c ON c.user_id=a.owner_id WHERE a.id=?",[agent],|r|Ok((r.get::<_,Option<i64>>(0)?,r.get::<_,Option<i64>>(1)?))).optional()?;
        if current != Some((Some(user), Some(account))) {
            self.grants.clear();
            self.entries = Some(HashSet::new());
        }
        self.guard = account_fingerprint(conn, agent)?.map(|hash| (agent, hash));
        if self.guard.is_none() {
            self.grants.clear();
            self.entries = Some(HashSet::new());
        }
        Ok(())
    }
    fn readable(
        &self,
        conn: &Connection,
        entry: RepositoryEntry,
        user: i64,
        owner: &str,
        repo: &str,
    ) -> Result<bool> {
        if !self.valid(conn)? {
            return Ok(false);
        }
        Ok(self
            .grants
            .contains(&(user, owner.to_lowercase(), repo.to_lowercase()))
            && self
                .entries
                .as_ref()
                .is_none_or(|entries| entries.contains(&(self.event_scope, entry))))
    }
}
fn account_fingerprint(conn: &Connection, agent: i64) -> Result<Option<[u8; 32]>> {
    // Hash encrypted credentials, never plaintext. Same-second relinks and token
    // rotations invalidate snapshots even when updated_at is unchanged.
    let state = conn.query_row("SELECT a.owner_id,c.id,c.updated_at,c.disconnected_reason,c.access_token,c.refresh_token,c.token_expires_at,c.token_source FROM agents a JOIN github_connected_accounts c ON c.user_id=a.owner_id WHERE a.id=?",[agent],|r| {
        let mut fields=vec![];
        for i in 0..8 { fields.push(match r.get_ref(i)? {
            rusqlite::types::ValueRef::Null=>Value::Null,
            rusqlite::types::ValueRef::Integer(v)=>json!(v),
            rusqlite::types::ValueRef::Text(v)=>json!(String::from_utf8_lossy(v)),
            _=>Value::Null,
        }); }
        Ok(fields)
    }).optional()?;
    Ok(
        state
            .map(|fields| Sha256::digest(serde_json::to_vec(&fields).expect("JSON fields")).into()),
    )
}

pub enum Payload {
    Ready {
        body: String,
        sync_message: Option<Box<Message>>,
    },
    Unavailable(String),
}

pub fn build(
    conn: &Connection,
    rich_text: &dyn RichText,
    event: &AgentEvent,
    access: &RepositoryAccess,
) -> Result<Payload> {
    if crate::Agent::find(conn, event.agent_id)?.is_some_and(|agent| agent.paused())
        || AgentEvent::find(conn, event.id)?
            .is_some_and(|event| event.outcome.as_deref() == Some("suppressed"))
    {
        return Ok(Payload::Unavailable(
            "Agent paused or event suppressed".into(),
        ));
    }
    if !super::agent_event_access::delivery_authorized(conn, event.id)? {
        let missing_message = event
            .message_id
            .map(|id| Message::find_by_id(conn, id))
            .transpose()?
            .flatten()
            .is_none();
        let reason = if MESSAGE_TYPES.contains(&event.event_type.as_str()) && missing_message {
            "Message no longer available"
        } else {
            "Event access removed"
        };
        return Ok(Payload::Unavailable(reason.into()));
    }
    let scoped = access.in_event(event.id);
    let access = &scoped;
    let (user_id,owner_id,name,owner):(i64,Option<i64>,String,Option<String>)=conn.query_row(
        &format!("SELECT a.user_id,a.owner_id,{},{} FROM agents a JOIN users u ON u.id=a.user_id LEFT JOIN users o ON o.id=a.owner_id WHERE a.id=?", User::projection("u", "agent_"), User::projection("o", "owner_")),
        [event.agent_id],|r|Ok((r.get(0)?,r.get(1)?,User::from_prefixed_row(r, "agent_")?.display_name().to_owned(),
            r.get::<_, Option<i64>>("owner_id")?.map(|_| User::from_prefixed_row(r, "owner_").map(|owner| owner.display_name().to_owned())).transpose()?)))?;
    let thread_id = event
        .message_id
        .map(|id| Message::find_by_id(conn, id))
        .transpose()?
        .flatten()
        .and_then(|message| message.thread_id)
        .or_else(|| {
            event
                .metadata
                .get("thread_id")
                .and_then(serde_json::Value::as_i64)
        });
    if let Some(id) = thread_id {
        // An agent taking part in a 1:1 reads its threads without being a member there.
        let guest = crate::Agent::find(conn, event.agent_id)?;
        match ChannelThread::find_by_id(conn, id)? {
            Some(thread)
                if !match &guest {
                    Some(agent) => super::agent_access::thread_readable(conn, agent, &thread)?,
                    None => thread.readable_by(conn, user_id)?,
                } =>
            {
                return Ok(Payload::Unavailable("Thread access removed".into()));
            }
            None if event
                .metadata
                .get("thread_visibility")
                .and_then(Value::as_str)
                == Some("private") =>
            {
                return Ok(Payload::Unavailable("Thread no longer available".into()));
            }
            _ => (),
        }
    }
    let agent = json!({"id":event.agent_id,"name":name,"owner":owner,"delivery_id":event.id});
    let metadata = &event.metadata;
    let data = if MESSAGE_TYPES.contains(&event.event_type.as_str()) {
        let Some(message) = event
            .message_id
            .map(|id| Message::find_by_id(conn, id))
            .transpose()?
            .flatten()
        else {
            return Ok(Payload::Unavailable("Message no longer available".into()));
        };
        let Some(webhook) = Webhook::find_by_user(conn, user_id)? else {
            return Ok(Payload::Unavailable("Webhook no longer available".into()));
        };
        let pr = pull_request_for_message(conn, &message, owner_id, access)?;
        let body =
            webhook.payload_for_agent(conn, rich_text, &message, event.agent_id, event.id, &pr)?;
        return Ok(Payload::Ready {
            body,
            sync_message: Some(Box::new(message)),
        });
    } else if event.event_type == "approval_decided" {
        let mut approval = event
            .agent_approval_id
            .map(|id| approval_payload(conn, id))
            .transpose()?
            .flatten();
        if approval.is_none()
            && let Some(id) = metadata
                .get("approval_id")
                .map(super::agent_delivery::ruby_i64)
        {
            approval = approval_payload(conn, id)?;
        }
        let Some(approval) = approval else {
            return Ok(Payload::Unavailable("Approval no longer available".into()));
        };
        json!({"agent":agent,"approval":approval})
    } else if event.event_type == "slash_command" {
        let actor = event
            .actor_id
            .map(|id| {
                query_one(conn, "SELECT * FROM users WHERE id=?", [id], |r| {
                    let user = User::from_row(r)?;
                    Ok(json!({"id":user.id,"name":user.display_name()}))
                })
            })
            .transpose()?
            .flatten();
        let room = event
            .room_id
            .map(|id| {
                query_one(conn, "SELECT id,name FROM rooms WHERE id=?", [id], |r| {
                    Ok(json!({"id":r.get::<_,i64>(0)?,"name":r.get::<_,Option<String>>(1)?}))
                })
            })
            .transpose()?
            .flatten();
        let mut data = compact(
            json!({"agent":agent,"event_type":event.event_type,"user":actor,"room":room,"thread_id":metadata.get("thread_id"),"command":{"name":metadata.get("command"),"arguments":metadata.get("arguments")}}),
        );
        if let Some(options) = metadata.get("options") {
            data["command"]["options"] = options.clone();
        }
        data
    } else if ["github_action_completed", "fizzy_action_completed"]
        .contains(&event.event_type.as_str())
    {
        let mut data = json!({"agent":agent});
        data[if event.event_type == "github_action_completed" {
            "github_action"
        } else {
            "fizzy_action"
        }] = compact(
            json!({"approval_id":metadata.get("approval_id"),"action":metadata.get("action"),"status":metadata.get("status"),"url":metadata.get("url"),"message":metadata.get("message")}),
        );
        data
    } else {
        return Ok(Payload::Unavailable(format!(
            "Event type {} has no webhook payload",
            event.event_type
        )));
    };
    Ok(Payload::Ready {
        body: rails_json(&data),
        sync_message: None,
    })
}

fn approval_payload(conn: &Connection, id: i64) -> Result<Option<Value>> {
    query_one(
        conn,
        &format!(
            "SELECT a.id,a.status,a.decision_note,{} FROM agent_approvals a LEFT JOIN users u ON u.id=a.decided_by_id WHERE a.id=?",
            User::projection("u", "decider_")
        ),
        [id],
        |r| {
            let decider = r
                .get::<_, Option<i64>>("decider_id")?
                .map(|_| {
                    User::from_prefixed_row(r, "decider_")
                        .map(|user| user.display_name().to_owned())
                })
                .transpose()?;
            Ok(
                json!({"approval_id":r.get::<_,i64>(0)?,"status":r.get::<_,String>(1)?,"decided_by":decider,"note":r.get::<_,Option<String>>(2)?}),
            )
        },
    )
}
pub(crate) fn compact(mut value: Value) -> Value {
    if let Some(map) = value.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    value
}
pub fn rails_json(value: &Value) -> String {
    value
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}
pub(crate) fn json_time(time: Timestamp) -> String {
    format!(
        "{}.{:03}Z",
        time.jiff().strftime("%Y-%m-%dT%H:%M:%S"),
        time.subsec_microsecond() / 1000
    )
}

pub fn pull_request_for_message(
    conn: &Connection,
    message: &Message,
    owner_id: Option<i64>,
    access: &RepositoryAccess,
) -> Result<Value> {
    let pr=message.thread_id.map(|id|query_one(conn,"SELECT github_pull_request_id FROM github_pull_request_threads WHERE channel_thread_id=? LIMIT 1",[id],|r|r.get::<_,i64>(0))).transpose()?.flatten();
    let payload = pr
        .map(|id| {
            pull_request_payload(
                conn,
                id,
                owner_id,
                access,
                RepositoryEntry::Thread(message.thread_id.expect("thread PR")),
            )
        })
        .transpose()?
        .flatten()
        .unwrap_or(Value::Null);
    if !access.valid(conn)? {
        return pull_request_for_message(conn, message, owner_id, &RepositoryAccess::default());
    }
    Ok(payload)
}
fn pull_request_payload(
    conn: &Connection,
    id: i64,
    owner_id: Option<i64>,
    access: &RepositoryAccess,
    entry: RepositoryEntry,
) -> Result<Option<Value>> {
    let allowed = owner_id
        .map(|user| {
            let names: Option<(String, String)> = query_one(
                conn,
                "SELECT owner,repo FROM github_pull_requests WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            names
                .map(|(owner, repo)| access.readable(conn, entry, user, &owner, &repo))
                .transpose()
                .map(|value| value.unwrap_or(false))
        })
        .transpose()?
        .unwrap_or(false);
    query_one(
        conn,
        "SELECT * FROM github_pull_requests WHERE id=?",
        [id],
        |r| {
            pull_request_row(
                r,
                r.get::<_, Option<bool>>("private")? == Some(false) || allowed,
            )
        },
    )
}
fn pull_request_row(r: &rusqlite::Row<'_>, visible: bool) -> rusqlite::Result<Value> {
    let owner: String = r.get("owner")?;
    let repo: String = r.get("repo")?;
    let number: i64 = r.get("number")?;
    let url = r
        .get::<_, Option<String>>("html_url")?
        .filter(|s| !campfire_richtext::ruby::is_blank(s))
        .unwrap_or_else(|| format!("https://github.com/{owner}/{repo}/pull/{number}"));
    Ok(
        json!({"url":url,"owner":owner,"repo":repo,"number":number,"title":if visible {r.get::<_,Option<String>>("title")?} else {None},"state":r.get::<_,Option<String>>("state")?,"head_branch":if visible {r.get::<_,Option<String>>("head_branch")?} else {None},"base_branch":if visible {r.get::<_,Option<String>>("base_branch")?} else {None},"review_decision":r.get::<_,Option<String>>("review_decision")?,"checks_state":r.get::<_,Option<String>>("check_status")?}),
    )
}
