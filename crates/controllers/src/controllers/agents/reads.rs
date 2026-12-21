//! REST/MCP readers over the shared models and owner-specific WorkPayload adapter.
use super::{RoomPolicy, mcp::blank, room_policy, ruby_i64, text};
use crate::{
    app::AppCtx,
    controllers::{messages, presenters::page::db_error},
};
use campfire_db::models::{
    agent_access, agent_payloads,
    agent_reading::{self, Conversation},
    agent_service::ServiceResult,
    direct_agent_access,
    swarm::{
        boards,
        exposures::{Disclosure, Exposed},
        items::ItemSource,
    },
};
use campfire_db::{Agent, Room};
use campfire_kit::{Ctx, Result};
use serde_json::{Value, json};

enum ReadOutcome {
    Denied(ServiceResult),
    Ready(Exposed<Value>),
}

enum WorkSelection {
    Denied(ServiceResult),
    Selected(Vec<campfire_db::ChannelThread>),
}

pub async fn operation(c: &Ctx, agent_id: i64, op: &str, args: Value) -> Result<ServiceResult> {
    match op {
        "list_rooms" => {
            let payload = c
                .app()
                .db
                .read_snapshot(move |conn| {
                    let agent = Agent::find(conn, agent_id)?
                        .ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
                    let mut rooms = Room::for_user(conn, agent.user_id)?;
                    // SQLite LOWER(name) lowercases ASCII only, and sorts NULL before text.
                    rooms.sort_by_key(|room| {
                        room.name.as_ref().map(|name| name.to_ascii_lowercase())
                    });
                    let requests = rooms
                        .iter()
                        .map(|room| (agent_id, Some(room.id)))
                        .collect::<Vec<_>>();
                    let mut visible = std::collections::HashSet::new();
                    for cap in agent_access::CAPABILITIES
                        .iter()
                        .filter(|cap| **cap != "dm_anyone")
                    {
                        for ((_, room), allowed) in
                            agent_access::capabilities_for_agents(conn, cap, &requests)?
                        {
                            if allowed && let Some(room) = room {
                                visible.insert(room);
                            }
                        }
                    }
                    let mut payload = Vec::new();
                    for room in rooms.into_iter().filter(|room| visible.contains(&room.id)) {
                        let kind = room.room_type.class_name().strip_prefix("Rooms::").unwrap();
                        payload.push(json!({
                            "id": room.id, "name": room.name, "type": kind.to_ascii_lowercase(),
                            "board": room.board(), "direct": room.direct()
                        }));
                    }
                    let shared = direct_agent_access::shared_rooms(conn, agent_id)?;
                    let names = Room::display_names_for(conn, &shared, None)?;
                    for room in shared {
                        payload.push(json!({
                            "id": room.id, "name": names.get(&room.id), "type": "direct",
                            "board": false, "direct": true, "read_only": true
                        }));
                    }
                    Ok(Value::Array(payload))
                })
                .await
                .map_err(db_error)?;
            Ok(ServiceResult::ok(payload, 200))
        }
        "read_messages" => history(c, agent_id, args).await,
        _ => work(c, agent_id, op, args).await,
    }
}
// Active Record's ArrayHandler casts each top-level candidate separately.
// After compacting nils, a singleton predicate delegates back to ArrayHandler;
// nested values in a multi-candidate IN predicate serialize independently.
pub(super) fn lookup_ids(value: &Value) -> Vec<i64> {
    fn cast(value: &Value) -> Option<i64> {
        match value {
            Value::Number(n) => n.as_i64().or_else(|| {
                if n.is_u64() {
                    return None;
                }
                n.as_f64()
                    .filter(|n| *n >= i64::MIN as f64 && *n < i64::MAX as f64)
                    .map(|n| n as i64)
            }),
            Value::String(s) => {
                // Ruby's decimal to_i also accepts vertical tab and 0d/0D.
                // Active Model rejects nonnumeric strings and out-of-range IDs.
                let s = s.trim_start_matches([' ', '\t', '\n', '\u{b}', '\u{c}', '\r']);
                let bytes = s.as_bytes();
                let mut offset = usize::from(s.starts_with(['+', '-']));
                let mut decimal = s[..offset].to_owned();
                let numeric = bytes.get(offset).is_some_and(u8::is_ascii_digit);
                if s[offset..].starts_with("0d") || s[offset..].starts_with("0D") {
                    offset += 2;
                }
                let mut digits = 0;
                while let Some(byte) = bytes.get(offset) {
                    if byte.is_ascii_digit() {
                        decimal.push(char::from(*byte));
                        digits += 1;
                        offset += 1;
                    } else if *byte == b'_'
                        && digits > 0
                        && bytes.get(offset + 1).is_some_and(u8::is_ascii_digit)
                    {
                        offset += 1;
                    } else {
                        break;
                    }
                }
                if digits > 0 {
                    decimal.parse().ok()
                } else {
                    // A numeric prefix with no decimal digits still casts to 0
                    // (e.g. 0d or 0d_1), rather than a nonnumeric NULL predicate.
                    numeric.then_some(0)
                }
            }
            Value::Bool(value) => Some(i64::from(*value)),
            _ => None,
        }
    }
    let mut value = value;
    while let Value::Array(values) = value {
        let mut present = values.iter().filter(|v| !v.is_null());
        if let Some(first) = present.next()
            && present.next().is_none()
        {
            value = first;
        } else {
            break;
        }
    }
    let mut ids = match value {
        Value::Array(values) => values.iter().filter_map(cast).collect(),
        other => cast(other).into_iter().collect::<Vec<_>>(),
    };
    ids.sort_unstable();
    ids.dedup();
    ids
}
/// Keep raw MCP Integer candidates separate from serde_json's rounded Float
/// representation. Other JSON fields retain their existing parsing/serialization.
#[derive(Clone)]
pub(super) struct ReaderCandidates(std::collections::BTreeMap<String, Vec<i64>>);
impl ReaderCandidates {
    pub(super) fn parse(body: &[u8]) -> serde_json::Result<Self> {
        use serde_json::value::RawValue;
        type Fields = std::collections::BTreeMap<String, Box<RawValue>>;
        let envelope: Fields = serde_json::from_slice(body)?;
        let params: Fields = serde_json::from_str(envelope["params"].get())?;
        let args: Fields = serde_json::from_str(params["arguments"].get())?;
        let mut values = std::collections::BTreeMap::new();
        for key in ["room_id", "thread_id", "before", "after"] {
            if let Some(raw) = args.get(key) {
                values.insert(key.to_owned(), lookup_json_ids(raw)?);
            }
        }
        Ok(Self(values))
    }
}
fn lookup_json_ids(raw: &serde_json::value::RawValue) -> serde_json::Result<Vec<i64>> {
    use serde_json::value::RawValue;
    fn cast(raw: &RawValue) -> serde_json::Result<Option<i64>> {
        let text = raw.get();
        if text.starts_with(['[', '{']) || text == "null" {
            return Ok(None);
        }
        if (text.starts_with('-') || text.as_bytes()[0].is_ascii_digit())
            && !text.contains(['.', 'e', 'E'])
        {
            return Ok(text.parse::<i64>().ok());
        }
        Ok(lookup_ids(&serde_json::from_str(text)?).first().copied())
    }
    let mut ids = if raw.get().starts_with('[') {
        let values: Vec<&RawValue> = serde_json::from_str(raw.get())?;
        let values: Vec<_> = values.into_iter().filter(|v| v.get() != "null").collect();
        if values.len() == 1 {
            return lookup_json_ids(values[0]);
        }
        values
            .into_iter()
            .map(cast)
            .collect::<serde_json::Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
    } else {
        cast(raw)?.into_iter().collect()
    };
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}
async fn history(c: &Ctx, agent_id: i64, args: Value) -> Result<ServiceResult> {
    let candidates = ["room_id", "thread_id", "before", "after"].map(|key| {
        c.current::<ReaderCandidates>()
            .and_then(|ids| ids.0.get(key))
            .cloned()
            .unwrap_or_else(|| lookup_ids(&args[key]))
    });
    let [room_ids, thread_ids, before_ids, after_ids] = candidates;
    // Agents::Reading resolves the conversation and its current read grant before
    // limit conversion, then resolves each cursor inside that conversation.
    let outcome = messages::present(c, move |p| {
        let snapshot = campfire_db::Snapshot::begin(p.conn)?;
        let room_given = args.get("room_id").is_some_and(|v| !blank(v));
        let thread_given = args.get("thread_id").is_some_and(|v| !blank(v));
        if room_given && thread_given {
            return Ok(ReadOutcome::Denied(ServiceResult::fail(
                "Pass only one of room_id, thread_id",
                422,
            )));
        }
        if !room_given && !thread_given {
            return Ok(ReadOutcome::Denied(ServiceResult::fail(
                "room_id or thread_id is required",
                422,
            )));
        }
        let agent =
            Agent::find(p.conn, agent_id)?.ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
        let conversation = if room_given {
            let ids = &room_ids;
            let member = Room::for_user(p.conn, agent.user_id)?
                .into_iter()
                .map(|room| Conversation::Member {
                    room_id: room.id,
                    thread_id: None,
                });
            let shared = direct_agent_access::shared_rooms(&snapshot, agent_id)?
                .into_iter()
                .map(|room| Conversation::SharedDirect(room.id));
            let Some(selected) = member
                .chain(shared)
                .filter(|c| ids.contains(&c.room_id()))
                .min_by_key(|c| c.room_id())
            else {
                return Ok(ReadOutcome::Denied(ServiceResult::fail(
                    "Room not found",
                    404,
                )));
            };
            selected
        } else {
            let thread = agent_reading::thread_by_ids(p.conn, &thread_ids)?;
            let Some(thread) = thread else {
                return Ok(ReadOutcome::Denied(ServiceResult::fail(
                    "Thread not found",
                    404,
                )));
            };
            let Some(room) = Room::find_for_user(p.conn, agent.user_id, thread.room_id)? else {
                return Ok(ReadOutcome::Denied(ServiceResult::fail(
                    "Thread not found",
                    404,
                )));
            };
            if !thread.readable_by(p.conn, agent.user_id)? {
                return Ok(ReadOutcome::Denied(ServiceResult::fail(
                    "Thread not found",
                    404,
                )));
            }
            Conversation::Member {
                room_id: room.id,
                thread_id: Some(thread.id),
            }
        };
        let room_id = conversation.room_id();
        if matches!(conversation, Conversation::Member { .. })
            && !agent_access::capability_for_agent(
                p.conn,
                agent_id,
                "read_messages",
                Some(room_id),
            )?
        {
            return Ok(ReadOutcome::Denied(ServiceResult::fail(
                "Forbidden: agent lacks read_messages capability",
                403,
            )));
        }
        let managed = boards::is_enabled(p.conn, room_id)?;
        if managed {
            match boards::authorize_worker(p.conn, room_id, agent_id) {
                Ok(_) => {}
                Err(campfire_db::Error::Swarm(error)) => {
                    return Ok(ReadOutcome::Denied(ServiceResult::fail(
                        error.code(),
                        error.status(),
                    )));
                }
                Err(error) => return Err(error),
            }
        }
        let limit = args.get("limit").filter(|value| !blank(value));
        if limit.is_some_and(|value| !value.is_string() && !value.is_number()) {
            return Err(campfire_db::Error::Other(
                "Reading limit does not support to_i".into(),
            ));
        }
        let limit = limit.map_or(50, ruby_i64).clamp(1, 100);
        let mut anchors = [None, None];
        for (i, (key, ids)) in [("before", before_ids), ("after", after_ids)]
            .into_iter()
            .enumerate()
        {
            if args.get(key).is_some_and(|value| !blank(value)) {
                anchors[i] = conversation.anchor(p.conn, &ids)?;
                if anchors[i].is_none() {
                    return Ok(ReadOutcome::Denied(ServiceResult::fail(
                        "Message not found",
                        404,
                    )));
                }
            }
        }
        let [before, after] = anchors;
        let records = conversation.window(p.conn, before, after, false, limit)?;
        let (before, after) = conversation.more(p.conn, &records)?;
        let first = records.first().map(|m| m.id);
        let last = records.last().map(|m| m.id);
        let payloads = match conversation {
            Conversation::Member { .. } => p.agent_message_payloads(&records)?,
            Conversation::SharedDirect(_) => p.shared_direct_texts(&records)?,
        };
        let disclosures = if managed {
            records
                .iter()
                .zip(payloads.iter())
                .map(|(record, payload)| Disclosure {
                    room_id,
                    thread_id: record.thread_id,
                    source_kind: ItemSource::Message,
                    source_id: format!("read:message:{}", record.id),
                    body: payload.to_string(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let page = json!({
            "messages": payloads,
            "before": first,
            "after": last,
            "has_more_before": before,
            "has_more_after": after,
        });
        Ok(ReadOutcome::Ready(Exposed::new(page, disclosures)))
    })
    .await?;
    match outcome {
        ReadOutcome::Denied(result) => Ok(result),
        ReadOutcome::Ready(exposed) => super::commit_read_result(c, agent_id, exposed, 200).await,
    }
}
async fn work(c: &Ctx, agent_id: i64, op: &str, args: Value) -> Result<ServiceResult> {
    let single = op == "get_work";
    let board_posts = op == "list_board_posts";
    let board_room_id = board_posts.then(|| args.get("room_id").map_or(0, ruby_i64));
    let owned = single || op == "list_work";
    let selection = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let agent =
                Agent::find(conn, agent_id)?.ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
            let threads = if single {
                let ids = args.get("work_id").map(lookup_ids).unwrap_or_default();
                let selected = agent_reading::visible_work_by_ids(conn, &agent, &ids, true)?;
                let thread = match selected
                    .first()
                    .map(|thread| {
                        campfire_db::models::agent_work::show_work(conn, &agent, thread.id)
                    })
                    .transpose()?
                {
                    Some(campfire_db::models::agent_work::Outcome::Success { payload, .. }) => {
                        Some(payload)
                    }
                    _ => None,
                };
                if let Some(thread) = &thread
                    && boards::is_enabled(conn, thread.room_id)?
                {
                    match boards::authorize_worker(conn, thread.room_id, agent_id) {
                        Ok(_) => {}
                        Err(campfire_db::Error::Swarm(error)) => {
                            return Ok(WorkSelection::Denied(ServiceResult::fail(
                                error.code(),
                                error.status(),
                            )));
                        }
                        Err(error) => return Err(error),
                    }
                }
                thread.into_iter().collect()
            } else if let Some(room_id) = board_room_id {
                if boards::is_enabled(conn, room_id)? {
                    match boards::authorize_worker(conn, room_id, agent_id) {
                        Ok(_) => {}
                        Err(campfire_db::Error::Swarm(error)) => {
                            return Ok(WorkSelection::Denied(ServiceResult::fail(
                                error.code(),
                                error.status(),
                            )));
                        }
                        Err(error) => return Err(error),
                    }
                }
                let status = text(args.get("status")).unwrap_or_default();
                let status = campfire_richtext::ruby::strip(&status);
                let status = if status.is_empty() { "open" } else { status };
                let owner = text(args.get("owner")).unwrap_or_default();
                let owner = campfire_richtext::ruby::strip(&owner);
                let tag = text(args.get("tag")).unwrap_or_default();
                let tag = campfire_richtext::ruby::strip(&tag).to_lowercase();
                agent_reading::board_posts(conn, room_id, agent.user_id, status, owner, &tag)?
            } else {
                let rooms = Room::for_user(conn, agent.user_id)?
                    .into_iter()
                    .map(|r| r.id)
                    .collect::<Vec<_>>();
                let allowed = agent_access::capabilities_for_users_in_rooms(
                    conn,
                    &[agent.user_id],
                    &rooms,
                    "read_messages",
                )?;
                let mut policies = std::collections::HashMap::new();
                let mut visible_rooms = Vec::new();
                for room in rooms {
                    if !allowed.contains(&(agent.user_id, room)) {
                        continue;
                    }
                    match room_policy(conn, &mut policies, Some(room), agent_id) {
                        Ok(RoomPolicy::Unmanaged | RoomPolicy::ManagedAllowed) => {
                            visible_rooms.push(room);
                        }
                        Ok(RoomPolicy::ManagedDenied) => {}
                        Err(campfire_db::Error::Swarm(error)) => {
                            return Ok(WorkSelection::Denied(ServiceResult::fail(
                                error.code(),
                                error.status(),
                            )));
                        }
                        Err(error) => return Err(error),
                    }
                }
                agent_reading::owned_work(conn, agent.user_id, &visible_rooms)?
            };
            let allowed = agent_access::capabilities_for_users_in_rooms(
                conn,
                &[agent.user_id],
                &threads.iter().map(|t| t.room_id).collect::<Vec<_>>(),
                "read_messages",
            )?;
            Ok(WorkSelection::Selected(
                threads
                    .into_iter()
                    .filter(|thread| allowed.contains(&(agent.user_id, thread.room_id)))
                    .collect::<Vec<_>>(),
            ))
        })
        .await
        .map_err(db_error)?;
    let records = match selection {
        WorkSelection::Denied(result) => return Ok(result),
        WorkSelection::Selected(records) => records,
    };
    let ids = records.iter().map(|thread| thread.id).collect();
    let access = c
        .app()
        .agent_repositories
        .resolve_work(&c.app().db, agent_id, ids)
        .await
        .map_err(db_error)?;
    let outcome = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let agent =
                Agent::find(conn, agent_id)?.ok_or(campfire_db::Error::RecordNotFound("Agent"))?;
            let owner = agent.owner_id;
            let mut current = agent_reading::visible_work_by_ids(
                conn,
                &agent,
                &records.iter().map(|thread| thread.id).collect::<Vec<_>>(),
                owned,
            )?;
            let mut policies = std::collections::HashMap::new();
            if let Some(room_id) = board_room_id {
                if boards::is_enabled(conn, room_id)? {
                    match boards::authorize_worker(conn, room_id, agent_id) {
                        Ok(_) => {
                            policies.insert(room_id, RoomPolicy::ManagedAllowed);
                        }
                        Err(campfire_db::Error::Swarm(error)) => {
                            return Ok(ReadOutcome::Denied(ServiceResult::fail(
                                error.code(),
                                error.status(),
                            )));
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    policies.insert(room_id, RoomPolicy::Unmanaged);
                }
            } else if single {
                let Some(thread) = current.first() else {
                    return Ok(ReadOutcome::Denied(ServiceResult::fail(
                        "Work not found",
                        404,
                    )));
                };
                if boards::is_enabled(conn, thread.room_id)? {
                    match boards::authorize_worker(conn, thread.room_id, agent_id) {
                        Ok(_) => {
                            policies.insert(thread.room_id, RoomPolicy::ManagedAllowed);
                        }
                        Err(campfire_db::Error::Swarm(error)) => {
                            return Ok(ReadOutcome::Denied(ServiceResult::fail(
                                error.code(),
                                error.status(),
                            )));
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    policies.insert(thread.room_id, RoomPolicy::Unmanaged);
                }
            } else {
                let mut filtered = Vec::with_capacity(current.len());
                for thread in current {
                    match room_policy(conn, &mut policies, Some(thread.room_id), agent_id) {
                        Ok(RoomPolicy::Unmanaged | RoomPolicy::ManagedAllowed) => {
                            filtered.push(thread);
                        }
                        Ok(RoomPolicy::ManagedDenied) => {}
                        Err(campfire_db::Error::Swarm(error)) => {
                            return Ok(ReadOutcome::Denied(ServiceResult::fail(
                                error.code(),
                                error.status(),
                            )));
                        }
                        Err(error) => return Err(error),
                    }
                }
                current = filtered;
            }
            let values = agent_payloads::work_payloads(conn, &current, owner, &access)?;
            let mut disclosures = Vec::new();
            for (thread, value) in current.iter().zip(values.iter()) {
                if policies.get(&thread.room_id).copied() == Some(RoomPolicy::ManagedAllowed) {
                    disclosures.push(Disclosure {
                        room_id: thread.room_id,
                        thread_id: Some(thread.id),
                        source_kind: ItemSource::Thread,
                        source_id: format!("work:{}", thread.id),
                        body: value.to_string(),
                    });
                }
            }
            let payload = if single {
                values.into_iter().next().expect("single work payload")
            } else {
                values.into()
            };
            Ok(ReadOutcome::Ready(Exposed::new(payload, disclosures)))
        })
        .await
        .map_err(db_error)?;
    match outcome {
        ReadOutcome::Denied(result) => Ok(result),
        ReadOutcome::Ready(exposed) => super::commit_read_result(c, agent_id, exposed, 200).await,
    }
}

#[cfg(test)]
mod id_cast_tests {
    use serde_json::{Value, json};

    #[test]
    fn ws11_next3_active_record_integer_candidates() {
        let vector: Value =
            serde_json::from_str(include_str!("../../../../../vectors/agent_id_casting.json"))
                .unwrap();
        for case in vector["cases"].as_array().unwrap() {
            assert_eq!(
                json!(super::lookup_ids(&case["input"])),
                case["candidates"],
                "{}",
                case["input"]
            );
            let raw = serde_json::value::to_raw_value(&case["input"]).unwrap();
            assert_eq!(
                json!(super::lookup_json_ids(&raw).unwrap()),
                case["candidates"],
                "raw {}",
                case["input"]
            );
        }
    }
    #[test]
    fn ws11_next4_numeric_boundaries_match_rails_predicates() {
        let vector: Value = serde_json::from_str(include_str!(
            "../../../../../vectors/next4_numeric_ids.json"
        ))
        .unwrap();
        let allowed: Vec<i64> = vector["allowed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect();
        let mut mismatches = Vec::new();
        let mut rounded_mismatches = 0;
        for case in vector["cases"].as_array().unwrap() {
            // Deserialize raw input, rather than reserializing a rounded Value.
            let input: Box<serde_json::value::RawValue> =
                serde_json::from_str(case["input_json"].as_str().unwrap()).unwrap();
            let selected: Vec<i64> = super::lookup_json_ids(&input)
                .unwrap()
                .into_iter()
                .filter(|id| allowed.contains(id))
                .collect();
            // The previous Value-only parser is an independent negative control.
            let rounded: Value = serde_json::from_str(input.get()).unwrap();
            let rounded: Vec<_> = super::lookup_ids(&rounded)
                .into_iter()
                .filter(|id| allowed.contains(id))
                .collect();
            rounded_mismatches += usize::from(json!(rounded) != case["selected"]);
            if json!(selected) != case["selected"] {
                mismatches.push(format!(
                    "input={} actual={:?} expected={}",
                    case["input_json"], selected, case["selected"]
                ));
            }
        }
        println!(
            "WS11 next4 numeric IDs: {} cases; {} mismatches",
            vector["cases"].as_array().unwrap().len(),
            mismatches.len()
        );
        assert_eq!(
            rounded_mismatches, 36,
            "rounding control must expose the regression"
        );
        println!("WS11 next4 rounding control: {rounded_mismatches} mismatches rejected");
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }
    #[test]
    fn pr214_scalar_array_corpus_matches_rails_predicates() {
        static VECTOR: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        let vector = VECTOR.get_or_init(|| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../vectors/pr214_id_corpus.json");
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            serde_json::from_str(&text).unwrap()
        });
        let allowed = vector["allowed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_i64().unwrap())
            .collect::<Vec<_>>();
        let mut mismatches = Vec::new();
        for case in vector["cases"].as_array().unwrap() {
            let selected = super::lookup_ids(&case["input"])
                .into_iter()
                .filter(|id| allowed.contains(id))
                .collect::<Vec<_>>();
            let raw = serde_json::value::to_raw_value(&case["input"]).unwrap();
            let raw_selected: Vec<_> = super::lookup_json_ids(&raw)
                .unwrap()
                .into_iter()
                .filter(|id| allowed.contains(id))
                .collect();
            if json!(raw_selected) != case["selected"] {
                mismatches.push(format!(
                    "raw input={} actual={:?} expected={}",
                    case["input"], raw_selected, case["selected"]
                ));
            }
            if json!(selected) != case["selected"] {
                mismatches.push(format!(
                    "form={} position={} input={} actual={:?} expected={}",
                    case["form"], case["position"], case["input"], selected, case["selected"]
                ));
            }
        }
        println!(
            "PR214 ID corpus: {} scalar forms; {} positions; {} cases; {} mismatches",
            vector["scalar_forms"],
            vector["positions"],
            vector["cases"].as_array().unwrap().len(),
            mismatches.len()
        );
        assert!(
            mismatches.is_empty(),
            "{}",
            mismatches
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
