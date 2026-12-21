//! Quiet, transactional page writes (`app/models/slack/message_writer.rb`).
use super::runner::{add, array, integer, present, string};
use super::{markdown, users};
use campfire_db::models::slack_import::{IssueLevel, SlackImport};
use campfire_db::{
    ChannelThread, Membership, Message, NewChannelThread, NewMessage, Result, Room,
    ThreadMembership, Timestamp, Tx, User,
};
use campfire_richtext::markdown::{Icon, IconCatalog, IconResolver};
use indexmap::{IndexMap, IndexSet};
use rusqlite::{ToSql, params, params_from_iter};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Default)]
pub struct Bounds {
    pub oldest: Option<f64>,
    pub latest: Option<f64>,
}
impl Bounds {
    pub fn from_value(v: &Value) -> Self {
        Self {
            oldest: v["oldest"].as_f64(),
            latest: v["latest"].as_f64(),
        }
    }
    pub fn contains(self, ts: &str) -> Result<bool> {
        let value = ts.parse::<f64>().map_err(|_| {
            campfire_db::Error::Other(format!("invalid value for convert(): {ts:?}"))
        })?;
        Ok(self.oldest.is_none_or(|v| value >= v) && self.latest.is_none_or(|v| value <= v))
    }
}
pub fn slack_time(ts: &str) -> Result<Timestamp> {
    let (negative, ts) = ts.strip_prefix('-').map_or((false, ts), |s| (true, s));
    let ts = ts.strip_prefix('+').unwrap_or(ts);
    let (whole, fraction) = ts.split_once('.').unwrap_or((ts, ""));
    if whole.is_empty()
        || !whole.bytes().all(|c| c.is_ascii_digit())
        || !fraction.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(campfire_db::Error::Other(format!(
            "invalid value for convert(): {ts:?}"
        )));
    }
    let whole = whole
        .parse::<i64>()
        .map_err(|e| campfire_db::Error::Other(e.to_string()))?;
    let mut digits: String = fraction.chars().take(6).collect();
    while digits.len() < 6 {
        digits.push('0');
    }
    let micro = whole
        .checked_mul(1_000_000)
        .and_then(|v| v.checked_add(digits.parse::<i64>().ok()?))
        .ok_or_else(|| campfire_db::Error::Other("Slack timestamp out of range".into()))?;
    let micro = if negative {
        -micro
            - i64::from(
                fraction
                    .get(6..)
                    .is_some_and(|s| s.bytes().any(|c| c != b'0')),
            )
    } else {
        micro
    };
    Ok(Timestamp::from_microsecond(micro))
}
fn unwrap(original: &Value) -> Value {
    if let Some(edited) = markdown::edited_message(original) {
        let mut message = edited.clone();
        if present(&message["ts"]).is_none() {
            message["ts"] = original["ts"].clone();
        }
        message
    } else {
        original.clone()
    }
}
fn counts() -> Value {
    json!({"messages":0,"replies":0,"threads":0,"reactions":0,"pins":0,"files_linked":0,"skipped":0})
}
fn issue(tx: &mut Tx<'_>, run: &SlackImport, key: &str, message: &str) -> Result<()> {
    SlackImport::record_issue(tx, run.id, IssueLevel::Warning, Some(key), message)?;
    Ok(())
}
pub fn enrich(
    tx: &Tx<'_>,
    run: &SlackImport,
    messages: &[Value],
    users: &mut IndexMap<String, User>,
) -> Result<()> {
    let ids: Vec<Value> = mention_ids(messages, users)
        .into_iter()
        .map(Value::String)
        .collect();
    users.extend(users::users_for(tx.conn(), run, &ids)?);
    Ok(())
}

fn mention_ids(messages: &[Value], users: &IndexMap<String, User>) -> IndexSet<String> {
    static MENTIONS: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"<@([A-Z0-9]+)(?:\|[^>]+)?>").unwrap());
    let mut ids = IndexSet::new();
    for original in messages {
        let message = unwrap(original);
        let mut parts = vec![string(&message["text"])];
        for attachment in array(&message["attachments"]) {
            for key in ["pretext", "text", "fallback"] {
                parts.push(string(&attachment[key]));
            }
        }
        for capture in MENTIONS.captures_iter(&parts.join("\n")) {
            if !users.contains_key(&capture[1]) {
                ids.insert(capture[1].to_owned());
            }
        }
    }
    ids
}
struct Planned {
    source: Value,
    ts: String,
    key: String,
    author: i64,
    converted: markdown::Converted,
    created: Timestamp,
    edited: Option<Timestamp>,
}
struct PageScope<'a> {
    conversation: &'a str,
    bounds: Bounds,
    known: &'a HashMap<String, i64>,
    names: &'a mut PageNames,
    history: bool,
}
fn prepare(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    original: &Value,
    users: &mut IndexMap<String, User>,
    counts: &mut Value,
    scope: PageScope<'_>,
) -> Result<Option<Planned>> {
    let PageScope {
        conversation,
        bounds,
        known,
        names,
        history,
    } = scope;
    let source = unwrap(original);
    let ts = string(&source["ts"]);
    let key = format!("{conversation}:{ts}");
    let author_key = present(&source["user"]);
    let personal_modal = run.kind == "personal" && run.options["modal_workflow"] == true;
    if ts.trim().is_empty()
        || known.contains_key(&key)
        || markdown::skipped(&source, history)
        || !bounds.contains(&ts)?
        || (personal_modal
            && author_key
                .as_ref()
                .is_none_or(|key| !users.contains_key(key))
            && !markdown::has_renderable_content(&source))
    {
        add(&mut counts["skipped"], 1);
        return Ok(None);
    }
    let author = if personal_modal {
        None
    } else if let Some(key) = &author_key {
        if !users.contains_key(key) {
            let user = users::import_author(tx, run, key)?;
            names.mapped.insert(key.clone(), user.name.clone());
            users.insert(key.clone(), user);
        }
        Some(users[key].id)
    } else {
        Some(users::bot_user(tx, run, &source)?.id)
    };
    let converted =
        markdown::try_convert_with_display_names(&source, &names.mapped, &names.display)?;
    if converted.markdown.trim().is_empty() {
        add(&mut counts["skipped"], 1);
        return Ok(None);
    }
    let author = if let Some(author) = author {
        author
    } else {
        let key = author_key.unwrap_or_else(|| users::bot_key(&source));
        if !users.contains_key(&key) {
            users.insert(key.clone(), users::import_author(tx, run, &key)?);
        }
        users[&key].id
    };
    let created = slack_time(&ts)?;
    let edited = present(&source["edited"]["ts"])
        .or_else(|| present(&source["edited_ts"]))
        .map(|s| slack_time(&s))
        .transpose()?;
    Ok(Some(Planned {
        source,
        ts,
        key,
        author,
        converted,
        created,
        edited,
    }))
}
fn record_ids(
    tx: &Tx<'_>,
    workspace: i64,
    kind: &str,
    keys: &[String],
) -> Result<HashMap<String, i64>> {
    let mut found = HashMap::new();
    for chunk in keys.chunks(900) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT slack_key,record_id FROM slack_import_records
             WHERE slack_workspace_id=? AND slack_kind=? AND slack_key IN ({placeholders})"
        );
        let args = [&workspace as &dyn ToSql, &kind]
            .into_iter()
            .chain(chunk.iter().map(|key| key as &dyn ToSql));
        let mut statement = tx.conn().prepare_cached(&sql)?;
        let rows =
            statement.query_map(params_from_iter(args), |row| Ok((row.get(0)?, row.get(1)?)))?;
        for row in rows {
            let (key, id) = row?;
            found.insert(key, id);
        }
    }
    Ok(found)
}

fn known(
    tx: &Tx<'_>,
    run: &SlackImport,
    conversation: &str,
    messages: &[Value],
) -> Result<HashMap<String, i64>> {
    let keys: Vec<_> = messages
        .iter()
        .map(|message| {
            let ts = markdown::edited_message(message)
                .and_then(|edited| edited["ts"].as_str())
                .filter(|ts| !ts.trim().is_empty())
                .or_else(|| message["ts"].as_str())
                .unwrap_or_default();
            format!("{conversation}:{ts}")
        })
        .collect();
    record_ids(tx, run.slack_workspace_id, "message", &keys)
}

struct PageNames {
    mapped: HashMap<String, String>,
    display: HashMap<String, String>,
}

fn page_names(
    tx: &Tx<'_>,
    run: &SlackImport,
    messages: &[Value],
    users: &IndexMap<String, User>,
) -> Result<PageNames> {
    let mapped = users
        .iter()
        .map(|(id, user)| (id.clone(), user.name.clone()))
        .collect();
    let mut display = HashMap::new();
    if run.kind == "personal" && run.options["modal_workflow"] == true {
        let ids = mention_ids(messages, users);
        let ids: Vec<_> = ids.iter().map(String::as_str).collect();
        let directory = campfire_db::models::slack_catalog::SlackWorkspaceUser::list_for_ids(
            tx.conn(),
            run.slack_workspace_id,
            &ids,
        )?;
        display.extend(
            directory
                .into_iter()
                .map(|user| (user.slack_user_id, user.display_name)),
        );
    }
    Ok(PageNames { mapped, display })
}

fn reaction_name(name: &str) -> &str {
    if let Some((base, tone)) = name.rsplit_once("::skin-tone-")
        && !tone.is_empty()
        && tone.bytes().all(|c| c.is_ascii_digit())
    {
        base
    } else {
        name
    }
}

struct PageLeaves<'a> {
    room: &'a Room,
    conversation: &'a str,
    icons: Option<IconCatalog>,
    reactions: HashMap<String, i64>,
    pins: HashMap<String, i64>,
    pin_count: i64,
}

impl<'a> PageLeaves<'a> {
    fn load(
        tx: &Tx<'_>,
        run: &SlackImport,
        room: &'a Room,
        conversation: &'a str,
        planned: &[Planned],
    ) -> Result<Self> {
        let mut reaction_keys = Vec::new();
        let mut pin_keys = Vec::new();
        let mut any_reactions = false;
        for message in planned {
            if array(&message.source["pinned_to"])
                .iter()
                .any(|value| value == conversation)
            {
                pin_keys.push(message.key.clone());
            }
            for reaction in array(&message.source["reactions"]) {
                any_reactions = true;
                let name = reaction_name(reaction["name"].as_str().unwrap_or_default());
                for user in array(&reaction["users"]) {
                    let user = user.as_str().unwrap_or_default();
                    reaction_keys.push(format!("{}:{name}:{user}", message.key));
                }
            }
        }
        Ok(Self {
            room,
            conversation,
            icons: any_reactions
                .then(|| crate::icons::icons(tx.conn()).map_err(campfire_db::Error::Other))
                .transpose()?,
            reactions: record_ids(tx, run.slack_workspace_id, "reaction", &reaction_keys)?,
            pins: record_ids(tx, run.slack_workspace_id, "pin", &pin_keys)?,
            pin_count: if pin_keys.is_empty() {
                0
            } else {
                tx.conn().query_row(
                    "SELECT COUNT(*) FROM message_pins WHERE room_id=?",
                    [room.id],
                    |r| r.get(0),
                )?
            },
        })
    }
}

fn covered_threads(
    tx: &Tx<'_>,
    run: &SlackImport,
    room: &Room,
    mapping: &str,
    parents: &[Value],
) -> Result<HashSet<i64>> {
    if parents.is_empty() {
        return Ok(HashSet::new());
    }
    let mut stmt = tx.conn().prepare_cached(
        "WITH wanted AS (
            SELECT value->>'message_id' AS message_id, value->>'ts' AS ts,
                   value->>'reply_count' AS reply_count, value->>'latest_reply' AS latest
            FROM json_each(?1)
         )
         SELECT w.message_id FROM wanted w
         JOIN slack_import_records t ON t.slack_workspace_id=?2 AND t.slack_kind='thread'
              AND t.slack_key=?3 || ':' || w.ts
         JOIN channel_threads thread ON thread.id=t.record_id
              AND thread.room_id=?4 AND thread.parent_message_id=w.message_id
         WHERE (SELECT COUNT(*) FROM messages m
                JOIN slack_import_records r ON r.record_type='Message' AND r.record_id=m.id
                     AND r.slack_workspace_id=?2 AND r.slack_kind='message'
                     AND r.slack_key>=?3 || ':' AND r.slack_key<?3 || ';'
                WHERE m.thread_id=thread.id) >= w.reply_count
            AND (w.latest IS NULL OR EXISTS (
                SELECT 1 FROM slack_import_records r JOIN messages m ON m.id=r.record_id
                WHERE r.slack_workspace_id=?2 AND r.slack_kind='message'
                    AND r.slack_key=?3 || ':' || w.latest AND m.thread_id=thread.id
            ))",
    )?;
    Ok(stmt
        .query_map(
            params![
                json!(parents).to_string(),
                run.slack_workspace_id,
                mapping,
                room.id
            ],
            |row| row.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?)
}

fn create(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    room: &Room,
    planned: &Planned,
    thread: Option<i64>,
    reply: Option<i64>,
) -> Result<Message> {
    let message = Message::create_imported(
        tx,
        NewMessage {
            room_id: room.id,
            creator_id: planned.author,
            markdown_source: Some(planned.converted.markdown.clone()),
            thread_id: thread,
            reply_to_message_id: reply,
            ..Default::default()
        },
        planned.created,
        planned.edited,
    )?;
    if thread.is_none() {
        campfire_db::models::direct_agent_access::reset_for_history_import(tx, room)?;
    }
    users::record(
        tx,
        run,
        "message",
        &planned.key,
        "Message",
        message.id,
        true,
    )?;
    if planned.converted.truncated {
        issue(
            tx,
            run,
            &planned.key,
            "Message exceeded 50000 characters and was truncated",
        )?;
    }
    Ok(message)
}
fn leaves(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    written: (&Message, &Planned),
    page: &mut PageLeaves<'_>,
    users: &mut IndexMap<String, User>,
    counts: &mut Value,
) -> Result<()> {
    let (message, planned) = written;
    let (room, conversation) = (page.room, page.conversation);
    let mut truncated = Vec::new();
    for reaction in array(&planned.source["reactions"]) {
        let name = string(&reaction["name"]);
        let base = reaction_name(&name);
        let candidate = format!(":{base}:");
        let icon = page.icons.as_ref().and_then(|icons| icons.find(base));
        let (content, valid) = match icon {
            Some(Icon::Emoji(character)) => (character, true),
            Some(Icon::Brand { name, .. } | Icon::Custom { name, .. }) => {
                (format!(":{name}:"), true)
            }
            None => (
                candidate.clone(),
                !base.is_empty()
                    && base
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                    && candidate.chars().count() <= 16,
            ),
        };
        let reactors = array(&reaction["users"]);
        if integer(&reaction["count"]) > reactors.len() as i64 && !truncated.contains(&name) {
            truncated.push(name.clone());
        }
        for reactor in reactors {
            let reactor = string(reactor);
            let key = format!("{}:{base}:{reactor}", planned.key);
            if !valid {
                issue(
                    tx,
                    run,
                    &key,
                    &format!(
                        "Skipped reaction :{name}: on {conversation}:{}: unknown emoji",
                        string(&planned.source["ts"])
                    ),
                )?;
                continue;
            }
            if page.reactions.contains_key(&key) {
                continue;
            }
            if !users.contains_key(&reactor) {
                users.insert(reactor.clone(), users::import_author(tx, run, &reactor)?);
            }
            let id=tx.conn().query_row("INSERT INTO boosts (message_id,booster_id,content,created_at,updated_at) VALUES (?,?,?,?,?) RETURNING id",params![message.id,users[&reactor].id,content,message.created_at,tx.now()],|r|r.get(0))?;
            users::record(tx, run, "reaction", &key, "Boost", id, true)?;
            page.reactions.insert(key, id);
            add(&mut counts["reactions"], 1);
        }
    }
    if !truncated.is_empty() {
        issue(
            tx,
            run,
            &planned.key,
            &format!(
                "Slack truncated the reaction list on {conversation}:{} ({}); imported the listed users only",
                string(&planned.source["ts"]),
                truncated.join(", ")
            ),
        )?;
    }
    if array(&planned.source["pinned_to"]).contains(&json!(conversation))
        && !page.pins.contains_key(&planned.key)
    {
        if page.pin_count >= 50 {
            issue(
                tx,
                run,
                &planned.key,
                &format!(
                    "Room {} already has 50 pins; extras skipped",
                    room.name.as_deref().unwrap_or("")
                ),
            )?;
        } else {
            let id=tx.conn().query_row("INSERT INTO message_pins (message_id,room_id,pinner_id,created_at,updated_at) VALUES (?,?,?,?,?) RETURNING id",params![message.id,room.id,run.user_id,message.created_at,tx.now()],|r|r.get(0))?;
            users::record(tx, run, "pin", &planned.key, "MessagePin", id, true)?;
            page.pin_count += 1;
            add(&mut counts["pins"], 1);
        }
    }
    Ok(())
}
pub struct History {
    pub counts: Value,
    pub parents: Vec<Value>,
    pub samples: Vec<Value>,
    /// A dry run's newest counted message or thread reply (a Slack `ts`).
    pub latest: Option<String>,
}
/// Keeps the newer of `latest` and `ts`, both Slack timestamps.
pub fn keep_newer(latest: &mut Option<String>, ts: &str) {
    let Ok(candidate) = slack_time(ts) else {
        return;
    };
    if latest
        .as_deref()
        .and_then(|current| slack_time(current).ok())
        .is_none_or(|current| candidate > current)
    {
        *latest = Some(ts.to_owned());
    }
}

pub(super) fn reply_anchor_eligible(message: &Value) -> bool {
    integer(&message["reply_count"]) > 0 && !markdown::skipped(message, true)
}

pub enum Destination<'a> {
    Existing(&'a Room),
    Deferred {
        mapping_key: &'a str,
        materialize: &'a mut dyn FnMut(&mut Tx<'_>) -> Result<Option<Room>>,
    },
}

impl<'a> From<&'a Room> for Destination<'a> {
    fn from(room: &'a Room) -> Self {
        Self::Existing(room)
    }
}

impl<'a> Destination<'a> {
    fn room(&self) -> Option<&Room> {
        match self {
            Self::Existing(room) => Some(room),
            Self::Deferred { .. } => None,
        }
    }

    fn key(&self, tx: &Tx<'_>, run: &SlackImport, conversation: &str) -> Result<String> {
        match self {
            Self::Existing(room) => users::conversation_key(tx.conn(), run, room, conversation),
            Self::Deferred { mapping_key, .. } => Ok((*mapping_key).to_owned()),
        }
    }

    fn materialize(self, tx: &mut Tx<'_>) -> Result<Option<Cow<'a, Room>>> {
        match self {
            Self::Existing(room) => Ok(Some(Cow::Borrowed(room))),
            Self::Deferred { materialize, .. } => Ok(materialize(tx)?.map(Cow::Owned)),
        }
    }
}

pub fn history<'a>(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    destination: impl Into<Destination<'a>>,
    conversation: &str,
    messages: &[Value],
    bounds: Bounds,
    users: &mut IndexMap<String, User>,
) -> Result<History> {
    let destination = destination.into();
    let mut counts = counts();
    let mut parents = Vec::new();
    if run.kind != "personal" || run.options["modal_workflow"] != true {
        enrich(tx, run, messages, users)?;
    }
    let mapping_key = destination.key(tx, run, conversation)?;
    let mut known_messages = HashMap::new();
    if let Some(room) = destination.room() {
        known_messages = known(tx, run, &mapping_key, messages)?;
        for original in messages {
            let message = unwrap(original);
            let ts = string(&message["ts"]);
            let key = format!("{mapping_key}:{ts}");
            if !ts.is_empty()
                && reply_anchor_eligible(&message)
                && bounds.contains(&ts)?
                && let Some(&id) = known_messages.get(&key)
                && Message::find_by_id(tx.conn(), id)?
                    .is_some_and(|parent| parent.room_id == room.id)
            {
                parents.push(json!({"ts":ts,"message_id":id,
                    "reply_count":integer(&message["reply_count"]),"latest_reply":present(&message["latest_reply"])}));
            }
        }
        if run.options["modal_workflow"] == true {
            let covered = covered_threads(tx, run, room, &mapping_key, &parents)?;
            parents.retain(|parent| !covered.contains(&integer(&parent["message_id"])));
        }
        for parent in &mut parents {
            *parent = json!({"ts":parent["ts"],"message_id":parent["message_id"]});
        }
    }
    let mut names = page_names(tx, run, messages, users)?;
    let mut planned = Vec::new();
    let mut deferred = HashSet::new();
    for message in messages {
        if let Some(p) = prepare(
            tx,
            run,
            message,
            users,
            &mut counts,
            PageScope {
                conversation: &mapping_key,
                bounds,
                known: &known_messages,
                names: &mut names,
                history: true,
            },
        )? {
            planned.push(p);
        } else {
            let source = unwrap(message);
            let ts = string(&source["ts"]);
            if reply_anchor_eligible(&source)
                && !ts.trim().is_empty()
                && !known_messages.contains_key(&format!("{mapping_key}:{ts}"))
                && bounds.contains(&ts)?
                && !markdown::has_renderable_content(&source)
                && deferred.insert(ts.clone())
            {
                let anchor = json!({
                    "ts": ts, "text": "[File omitted]", "user": source["user"],
                    "bot_id": source["bot_id"], "username": source["username"],
                    "edited": source["edited"], "edited_ts": source["edited_ts"],
                    "reactions": source["reactions"], "pinned_to": source["pinned_to"],
                });
                parents.push(json!({"ts":ts, "anchor":anchor}));
            }
        }
    }
    if !planned.is_empty()
        && let Some(room) = destination.materialize(tx)?
    {
        let mut page_leaves = PageLeaves::load(tx, run, &room, conversation, &planned)?;
        for p in planned {
            let message = create(tx, run, &room, &p, None, None)?;
            add(&mut counts["messages"], 1);
            add(&mut counts["files_linked"], p.converted.files_linked as i64);
            leaves(
                tx,
                run,
                (&message, &p),
                &mut page_leaves,
                users,
                &mut counts,
            )?;
            if integer(&p.source["reply_count"]) > 0 && bounds.contains(&p.ts)? {
                parents.push(json!({"ts":p.ts,"message_id":message.id}));
            }
        }
    }
    Ok(History {
        counts,
        parents,
        samples: Vec::new(),
        latest: None,
    })
}
fn deleted_thread(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    key: &str,
    state: &mut Value,
    message: &str,
) -> Result<Option<i64>> {
    if state["deleted_reported"] != true {
        state["deleted_reported"] = json!(true);
        issue(tx, run, key, message)?;
    }
    Ok(None)
}
fn ensure_thread(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    room: &Room,
    conversation: &str,
    parent_ts: &str,
    parent_id: i64,
    state: &mut Value,
) -> Result<Option<i64>> {
    let mapping_key = users::conversation_key(tx.conn(), run, room, conversation)?;
    let key = format!("{mapping_key}:{parent_ts}");
    let Some(parent) =
        Message::find_by_id(tx.conn(), parent_id)?.filter(|parent| parent.room_id == room.id)
    else {
        return deleted_thread(
            tx,
            run,
            &key,
            state,
            &format!(
                "Parent message {key} was deleted after import; skipped its thread's new replies"
            ),
        );
    };
    let id = state["thread_id"].as_i64().or(users::mapped_id(
        tx.conn(),
        run.slack_workspace_id,
        "thread",
        &key,
    )?);
    if let Some(id) = id {
        state["thread_id"] = json!(id);
        if ChannelThread::find_by_id(tx.conn(), id)?.is_some_and(|thread| {
            thread.room_id == room.id && thread.parent_message_id == Some(parent_id)
        }) {
            return Ok(Some(id));
        }
        return deleted_thread(
            tx,
            run,
            &key,
            state,
            &format!("Thread {key} was deleted after import; skipped its new replies"),
        );
    }
    let thread = ChannelThread::create(
        tx,
        NewChannelThread {
            room_id: room.id,
            creator_id: run.user_id,
            parent_message_id: Some(parent_id),
            last_activity_at: Some(parent.created_at),
            ..Default::default()
        },
    )?;
    users::record(tx, run, "thread", &key, "ChannelThread", thread.id, true)?;
    state["thread_id"] = json!(thread.id);
    state["created_now"] = json!(true);
    Ok(Some(thread.id))
}
pub struct Replies<'a> {
    pub conversation: &'a str,
    pub parent_ts: &'a str,
    pub parent_id: i64,
    pub messages: &'a [Value],
    pub bounds: Bounds,
    pub state: &'a mut Value,
}
pub fn replies<'a>(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    destination: impl Into<Destination<'a>>,
    page: Replies<'_>,
    users: &mut IndexMap<String, User>,
) -> Result<Value> {
    let destination = destination.into();
    let mut counts = counts();
    let mapping_key = destination.key(tx, run, page.conversation)?;
    let parent_key = format!("{mapping_key}:{}", page.parent_ts);
    let anchor = page.state["anchor"].clone();
    let mut parent_id = None;
    let mut known_messages = HashMap::new();
    if let Some(room) = destination.room() {
        parent_id = if anchor.is_null() {
            Some(page.parent_id)
        } else {
            users::mapped_id(tx.conn(), run.slack_workspace_id, "message", &parent_key)?
        };
        let parent = parent_id
            .map(|id| Message::find_by_id(tx.conn(), id))
            .transpose()?
            .flatten();
        if parent
            .as_ref()
            .is_some_and(|parent| parent.room_id != room.id)
            || (parent.is_none() && parent_id.is_some() && (room.direct() || !anchor.is_null()))
        {
            deleted_thread(
                tx,
                run,
                &parent_key,
                page.state,
                "Reply parent is missing from the destination room; skipped its new replies",
            )?;
            add(
                &mut counts["skipped"],
                page.messages
                    .iter()
                    .filter(|message| message["ts"] != page.parent_ts)
                    .count() as i64,
            );
            return Ok(counts);
        }
        known_messages = known(tx, run, &mapping_key, page.messages)?;
    }
    if run.kind != "personal" || run.options["modal_workflow"] != true {
        enrich(tx, run, page.messages, users)?;
    }
    let mut names = page_names(tx, run, page.messages, users)?;
    let mut planned = Vec::new();
    for message in page.messages {
        if message["ts"] == page.parent_ts
            || markdown::edited_message(message)
                .is_some_and(|edited| edited["ts"] == page.parent_ts)
        {
            continue;
        }
        if let Some(p) = prepare(
            tx,
            run,
            message,
            users,
            &mut counts,
            PageScope {
                conversation: &mapping_key,
                bounds: page.bounds,
                known: &known_messages,
                names: &mut names,
                history: false,
            },
        )? {
            planned.push(p);
        }
    }
    if planned.is_empty() {
        return Ok(counts);
    }
    let Some(room) = destination.materialize(tx)? else {
        return Ok(counts);
    };
    let room = room.as_ref();
    if parent_id.is_none() {
        let anchor = prepare(
            tx,
            run,
            &anchor,
            users,
            &mut counts,
            PageScope {
                conversation: &mapping_key,
                bounds: page.bounds,
                known: &known_messages,
                names: &mut names,
                history: true,
            },
        )?
        .ok_or_else(|| campfire_db::Error::Other("Could not prepare Slack thread parent".into()))?;
        let mut page_leaves = PageLeaves::load(
            tx,
            run,
            room,
            page.conversation,
            std::slice::from_ref(&anchor),
        )?;
        let parent = create(tx, run, room, &anchor, None, None)?;
        leaves(
            tx,
            run,
            (&parent, &anchor),
            &mut page_leaves,
            users,
            &mut counts,
        )?;
        parent_id = Some(parent.id);
        add(&mut counts["messages"], 1);
        add(&mut counts["skipped"], -1);
    }
    let parent_id = parent_id.expect("thread parent ID");
    let thread = if !room.direct() {
        let id = ensure_thread(
            tx,
            run,
            room,
            page.conversation,
            page.parent_ts,
            parent_id,
            page.state,
        )?;
        if id.is_none() {
            add(&mut counts["skipped"], planned.len() as i64);
            return Ok(counts);
        }
        id
    } else {
        None
    };
    let mut page_leaves = PageLeaves::load(tx, run, room, page.conversation, &planned)?;
    let mut checked_followers = HashSet::new();
    for p in planned {
        let message = create(
            tx,
            run,
            room,
            &p,
            thread,
            room.direct().then_some(parent_id),
        )?;
        if let Some(thread) = thread {
            if page.state["created_now"] == true {
                add(&mut counts["threads"], 1);
                page.state["created_now"] = json!(false);
            }
            let key = format!("{}:{}:follow:{}", mapping_key, page.parent_ts, p.author);
            if checked_followers.insert(p.author)
                && users::mapped_id(tx.conn(), run.slack_workspace_id, "thread_membership", &key)?
                    .is_none()
                && ThreadMembership::find_by_thread_and_user(tx.conn(), thread, p.author)?.is_none()
                && Membership::find_by_room_and_user(tx.conn(), room.id, p.author)?.is_some()
            {
                let follow = ThreadMembership::join(tx, thread, p.author)?;
                users::record(
                    tx,
                    run,
                    "thread_membership",
                    &key,
                    "ThreadMembership",
                    follow.id,
                    true,
                )?;
            }
        }
        add(&mut counts["replies"], 1);
        add(&mut counts["files_linked"], p.converted.files_linked as i64);
        leaves(
            tx,
            run,
            (&message, &p),
            &mut page_leaves,
            users,
            &mut counts,
        )?;
    }
    Ok(counts)
}
pub fn finish_thread(
    tx: &Tx<'_>,
    run: &SlackImport,
    conversation: &str,
    parent_ts: &str,
) -> Result<()> {
    let key = format!("{conversation}:{parent_ts}");
    if let Some(id) = users::mapped_id(tx.conn(), run.slack_workspace_id, "thread", &key)?
        && let Some(thread) = ChannelThread::find_by_id(tx.conn(), id)?
    {
        ChannelThread::refresh_messages_count(tx, id)?;
        tx.conn().execute("UPDATE channel_threads SET last_activity_at=COALESCE((SELECT MAX(created_at) FROM messages WHERE thread_id=?),(SELECT created_at FROM messages WHERE id=?),created_at) WHERE id=?",params![id,thread.parent_message_id,id])?;
    }
    Ok(())
}
pub fn dry_history(
    tx: &Tx<'_>,
    run: &SlackImport,
    conversation_name: &str,
    messages: &[Value],
    bounds: Bounds,
    remaining: usize,
) -> Result<History> {
    let mut counts = counts();
    let mut samples = Vec::new();
    let mut latest = None;
    let mut users = IndexMap::new();
    enrich(tx, run, messages, &mut users)?;
    let names = users
        .iter()
        .map(|(id, user)| (id.clone(), user.name.clone()))
        .collect();
    for original in messages {
        let message = unwrap(original);
        let ts = string(&message["ts"]);
        if ts.trim().is_empty() || markdown::skipped(&message, true) || !bounds.contains(&ts)? {
            add(&mut counts["skipped"], 1);
            continue;
        }
        let converted = markdown::try_convert(&message, &names)?;
        if converted.markdown.trim().is_empty() {
            add(&mut counts["skipped"], 1);
            continue;
        }
        add(&mut counts["messages"], 1);
        add(&mut counts["files_linked"], converted.files_linked as i64);
        keep_newer(&mut latest, &ts);
        if integer(&message["reply_count"]) > 0 {
            add(&mut counts["threads"], 1);
            add(&mut counts["replies"], integer(&message["reply_count"]));
            let reply = string(&message["latest_reply"]);
            if !reply.trim().is_empty() && bounds.contains(&reply).unwrap_or(false) {
                keep_newer(&mut latest, &reply);
            }
        }
        if samples.len() < remaining {
            samples.push(json!({"conversation":conversation_name,"slack_text":truncate(&string(&message["text"]),200),"markdown":truncate(&converted.markdown,500)}));
        }
    }
    Ok(History {
        counts,
        parents: Vec::new(),
        samples,
        latest,
    })
}
fn truncate(s: &str, limit: usize) -> String {
    if s.chars().count() <= limit {
        s.into()
    } else {
        format!("{}...", s.chars().take(limit - 3).collect::<String>())
    }
}
