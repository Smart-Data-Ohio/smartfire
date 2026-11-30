//! SQL-backed transactional operations for the phase runner. No rendering or HTTP lives here.
use super::runner::{
    CATCHUP_LOOKBACK, Operation, Progress, Store, add, array, integer, present, string, truthy,
};
use super::{conversations, users, writer};
use campfire_db::models::slack_catalog::SlackTimeWindow;
use campfire_db::models::slack_import::{IssueLevel, SlackImport};
use campfire_db::{Database, Error, Result, Room, Timestamp, Tx};
use indexmap::{IndexMap, IndexSet};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Clone)]
pub struct SqlStore {
    pub db: Database,
    pub lease: Option<String>,
    pub allowed_domains: HashSet<String>,
}
impl Store for SqlStore {
    async fn load(&self, id: i64) -> anyhow::Result<Option<SlackImport>> {
        Ok(self.db.read(move |c| SlackImport::find(c, id)).await?)
    }
    async fn commit(
        &self,
        mut progress: Progress,
        operation: Operation,
    ) -> anyhow::Result<Option<Progress>> {
        let lease = self.lease.clone();
        let domains = self.allowed_domains.clone();
        Ok(self.db.write(move |tx|{
            let Some(fresh)=SlackImport::find(tx.conn(),progress.run.id)?else{return Ok(None);};
            if fresh.status!="running"||lease.as_ref().is_some_and(|token|fresh.state["step_lease_token"]!=*token){return Ok(None);}
            progress.run=fresh.clone();
            if progress.modal()
                && users::run_connection(tx.conn(), &fresh)?.is_none_or(|grant| {
                    grant.disconnected_reason.is_some()
                        || fresh.options["slack_owner_id"] != grant.slack_user_id
                })
            {
                return Err(Error::Other("Slack connection changed after the import was queued".into()));
            }
            // Lease fields are changed by separate JSON mutations, never by a stale progress
            // snapshot. A heartbeat refresh cannot erase a page committed by another step.
            for key in ["step_lease_token","step_started_at"]{progress.state[key]=fresh.state[key].clone();}
            apply(tx,&mut progress,operation,&domains)?;
            if progress.state["phase"]=="done"{
                progress.state.as_object_mut().expect("state").remove("step_lease_token");
                progress.state.as_object_mut().expect("state").remove("step_started_at");
                tx.conn().execute("UPDATE slack_imports SET status='completed',state=?,stats=?,finished_at=?,heartbeat_at=?,updated_at=? WHERE id=? AND status='running'",
                    params![progress.state.to_string(),progress.stats.to_string(),tx.now(),tx.now(),tx.now(),progress.run.id])?;
                SlackImport::kick_next_queued(tx)?;
            }else{
                tx.conn().execute("UPDATE slack_imports SET state=?,stats=?,heartbeat_at=?,updated_at=? WHERE id=? AND status='running'",
                    params![progress.state.to_string(),progress.stats.to_string(),tx.now(),tx.now(),progress.run.id])?;
                if let Some(lease)=lease {SlackImport::refresh_step_lease(tx,progress.run.id,&lease)?;}
            }
            Ok(Some(progress))
        }).await?)
    }
}
fn apply(
    tx: &mut Tx<'_>,
    p: &mut Progress,
    operation: Operation,
    domains: &HashSet<String>,
) -> Result<()> {
    match operation {
        Operation::Save => {
            if p.state["phase"] == "messages" && p.run.state["phase"] == "conversations" {
                for id in array(&p.run.options["conversation_ids"]) {
                    if !array(&p.state["conversation_ids"]).contains(id) {
                        let id = string(id);
                        SlackImport::record_issue(
                            tx,
                            p.run.id,
                            IssueLevel::Warning,
                            Some(&format!("channel:{id}")),
                            &format!(
                                "Requested conversation {id} was not found in this run's scope; skipped"
                            ),
                        )?;
                    }
                }
            }
        }
        Operation::Users(members) => {
            let delta = users::map_page(tx, &p.run, &members, p.dry_run(), domains)?;
            for (key, count) in delta.as_object().expect("user counts") {
                add(&mut p.stats["users"][key], integer(count));
            }
        }
        Operation::Resolve => resolve(tx, p)?,
        Operation::Bounds => {
            let mut oldest = time_bound(&p.run.options["oldest"])?;
            if p.modal() {
                oldest = oldest
                    .map(|oldest| modal_catchup(tx, p, oldest))
                    .transpose()?;
            } else if let Some(catchup) = catchup_oldest(tx, &p.run, &mapping_key(p))? {
                oldest = Some(oldest.map_or(catchup, |old| old.max(catchup)));
            }
            p.state["convo"]["bounds"] =
                json!({"oldest":oldest,"latest":time_bound(&p.run.options["latest"])?});
            note_scanned_from(p);
            // Everything the plan judges a channel by is recorded from here on. A run resumed
            // past this step from an older version stays undated.
            if p.dry_run() {
                p.entry_mut()["dated"] = json!(true);
            }
        }
        Operation::History(messages) => {
            let conversation = string(&p.state["convo"]["id"]);
            let bounds = writer::Bounds::from_value(&p.state["convo"]["bounds"]);
            let result = if p.dry_run() {
                // Again on every page: a run resumed from saved bounds skips `Bounds`.
                note_scanned_from(p);
                let name = string(&p.entry_mut()["name"]);
                writer::dry_history(
                    tx,
                    &p.run,
                    &name,
                    array(&messages),
                    bounds,
                    20usize.saturating_sub(array(&p.stats["samples"]).len()),
                )?
            } else {
                let key = mapping_key(p);
                note_written(p, &key);
                let room = alive_room(tx, integer(&p.state["convo"]["room_id"]))?;
                let mut users = convo_users(tx, p)?;
                writer::history(
                    tx,
                    &p.run,
                    &room,
                    &conversation,
                    array(&messages),
                    bounds,
                    &mut users,
                )?
            };
            p.add_counts(&result.counts);
            // A run that counted messages before last-message dates were recorded can't know its
            // newest one, so it keeps none rather than an older page's.
            let tracks_latest =
                integer(&p.entry_mut()["messages"]) == 0 || !p.entry_mut()["latest"].is_null();
            add(
                &mut p.entry_mut()["messages"],
                integer(&result.counts["messages"]),
            );
            let thread_count = if p.dry_run() {
                integer(&result.counts["threads"])
            } else {
                result.parents.len() as i64
            };
            add(&mut p.entry_mut()["threads"], thread_count);
            if let Some(ts) = result.latest.filter(|_| tracks_latest) {
                let mut latest = present(&p.entry_mut()["latest"]);
                writer::keep_newer(&mut latest, &ts);
                p.entry_mut()["latest"] = json!(latest);
            }
            p.stats["samples"]
                .as_array_mut()
                .expect("samples")
                .extend(result.samples);
            let queue = p.state["convo"]["thread_queue"]
                .as_array_mut()
                .expect("thread queue");
            for parent in result.parents {
                if !queue.contains(&parent) {
                    queue.push(parent);
                }
            }
        }
        Operation::Replies(messages) => {
            let room = alive_room(tx, integer(&p.state["convo"]["room_id"]))?;
            let conversation = string(&p.state["convo"]["id"]);
            let parent = string(&p.state["convo"]["thread_ts"]);
            let mut users = convo_users(tx, p)?;
            let bounds = writer::Bounds::from_value(&p.state["convo"]["bounds"]);
            let counts = writer::replies(
                tx,
                &p.run,
                &room,
                writer::Replies {
                    conversation: &conversation,
                    parent_ts: &parent,
                    parent_id: integer(&p.state["convo"]["thread_message_id"]),
                    messages: array(&messages),
                    bounds,
                    state: &mut p.state["convo"]["thread_state"],
                },
                &mut users,
            )?;
            p.add_counts(&counts);
            if p.modal() {
                add(&mut p.entry_mut()["replies"], integer(&counts["replies"]));
            }
        }
        Operation::FinishThread => {
            writer::finish_thread(
                tx,
                &p.run,
                &mapping_key(p),
                &string(&p.state["convo"]["thread_ts"]),
            )?;
            if p.modal() {
                for key in [
                    "thread_ts",
                    "thread_message_id",
                    "thread_cursor",
                    "thread_pages_done",
                ] {
                    p.state["convo"][key] = Value::Null;
                }
                p.state["convo"]["thread_state"] = json!({});
            }
        }
        Operation::FinishConversation => finish_conversation(tx, p)?,
        Operation::FinishRooms => {
            if !p.dry_run() {
                finish_rooms(tx, p)?;
            }
            p.state["phase"] = json!("done");
            p.stats["phase"] = json!("done");
            p.stats["current"] = Value::Null;
        }
    }
    let count: i64 = tx.conn().query_row(
        "SELECT count(*) FROM slack_import_issues WHERE slack_import_id=?",
        [p.run.id],
        |r| r.get(0),
    )?;
    p.stats["issues_count"] = json!(count);
    Ok(())
}
fn alive_room(tx: &Tx<'_>, id: i64) -> Result<Room> {
    Room::find_by_id(tx.conn(), id)?
        .filter(|r| !r.deleted())
        .ok_or(Error::RecordNotFound("Room"))
}
pub fn convo_users(tx: &mut Tx<'_>, p: &Progress) -> Result<IndexMap<String, campfire_db::User>> {
    if p.personal_modal() {
        let members: Vec<i64> = array(&p.state["convo"]["mapped_members"])
            .iter()
            .filter_map(Value::as_i64)
            .collect();
        let room = alive_room(tx, integer(&p.state["convo"]["room_id"]))?;
        check_modal_dm_room(tx, &room, &members)?;
        let mapped = modal_dm_users(tx, p)?;
        let mut current: Vec<_> = mapped.values().map(|user| user.id).collect();
        current.sort_unstable();
        current.dedup();
        if current != members {
            return Err(Error::Other(
                "A mapped Smartfire member is no longer active".into(),
            ));
        }
        return Ok(mapped);
    }
    let ids = array(&p.state["convo"]["member_ids"]);
    let mut users = users::users_for(tx.conn(), &p.run, ids)?;
    let notes = p.state["convo"]["room_id"]
        .as_i64()
        .map(|id| Room::is_note_to_self_of(tx.conn(), id, p.run.user_id))
        .transpose()?
        .unwrap_or(false);
    if let Some(connection) = users::run_connection(tx.conn(), &p.run)? {
        let key = &connection.slack_user_id;
        if notes || conversations::connected_self_dm(&p.conversation(), ids, key) {
            // Notes stay private to the connected account even if a different user owns
            // the workspace-wide author mapping.
            users.insert(
                key.clone(),
                campfire_db::User::find(tx.conn(), p.run.user_id)?,
            );
        } else if ids.iter().any(|id| string(id) == *key) {
            if let Some(placeholder) = users::mapped_placeholder(tx.conn(), &connection)? {
                // Resolve before moving any history. A run already writing this conversation
                // has cached room and thread IDs that a claim can invalidate.
                if truthy(&p.state["convo"]["resolved"]) {
                    return Err(Error::Other(
                        "The connected Slack user still has an unclaimed placeholder. Restart the import to claim it.".into(),
                    ));
                }
                let owner = campfire_db::User::find(tx.conn(), p.run.user_id)?;
                users::claim_for_import(tx, &p.run, &owner, &placeholder)?;
                // The claim can move multiple aliases of the same placeholder.
                users = users::users_for(tx.conn(), &p.run, ids)?;
            }
            if !users.contains_key(key) {
                let owner = campfire_db::User::find(tx.conn(), p.run.user_id)?;
                if users::mapped_id(tx.conn(), p.run.slack_workspace_id, "user", key)?.is_none() {
                    users::record(tx, &p.run, "user", key, "User", owner.id, false)?;
                }
                users.insert(key.clone(), owner);
            }
        }
    }
    for id in ids {
        let key = string(id);
        if !users.contains_key(&key) {
            users.insert(key.clone(), users::ensure_author(tx, &p.run, &key)?);
        }
    }
    Ok(users)
}
fn modal_dm_users(tx: &Tx<'_>, p: &Progress) -> Result<IndexMap<String, campfire_db::User>> {
    let Some(connection) = users::run_connection(tx.conn(), &p.run)? else {
        return Err(Error::Other("Slack connection is missing".into()));
    };
    if p.run.options["slack_owner_id"] != connection.slack_user_id {
        return Err(Error::Other(
            "Slack identity changed after the import was queued".into(),
        ));
    }
    let mut mapped = IndexMap::new();
    mapped.insert(
        connection.slack_user_id,
        campfire_db::User::find(tx.conn(), p.run.user_id)?,
    );
    let id = string(&p.state["convo"]["id"]);
    if let Some(selections) = p.run.options["user_mappings"][id].as_object() {
        for (slack_id, selection) in selections {
            if let Some(id) = selection.as_i64()
                && let Some(user) = campfire_db::User::find_by_id(tx.conn(), id)?
                && user.status == campfire_db::user::Status::Active
                && user.role != campfire_db::user::Role::Bot
                && !campfire_db::models::agent_access::is_personal_user(tx.conn(), id)?
            {
                mapped.insert(slack_id.clone(), user);
            }
        }
    }
    Ok(mapped)
}

fn resolve_modal_dm(tx: &mut Tx<'_>, p: &mut Progress) -> Result<()> {
    if truthy(&p.state["convo"]["resolved"]) {
        return Ok(());
    }
    let conversation = p.conversation();
    let id = string(&conversation["id"]);
    let connection = users::run_connection(tx.conn(), &p.run)?
        .ok_or(Error::RecordNotFound("SlackConnection"))?;
    let mapped = modal_dm_users(tx, p)?;
    let self_dm = conversations::connected_self_dm(
        &conversation,
        array(&p.state["convo"]["member_ids"]),
        &connection.slack_user_id,
    );
    let mut members: Vec<_> = mapped.values().map(|user| user.id).collect();
    members.sort_unstable();
    members.dedup();
    let peer_is_mapped =
        present(&conversation["user"]).is_some_and(|peer| mapped.contains_key(&peer));
    let eligible =
        self_dm || (members.len() >= 2 && (conversation["is_mpim"] == true || peer_is_mapped));
    let key = if self_dm {
        users::notes_key(tx.conn(), &p.run, &id)?
    } else {
        id.clone()
    };
    let mut room_name = if self_dm {
        conversations::NOTES_NAME.into()
    } else {
        mapped
            .values()
            .filter(|user| user.id != p.run.user_id)
            .map(campfire_db::User::display_name)
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !eligible {
        p.entry_mut()["target"] =
            json!({"action":"skip","room_id":null,"room_name":room_name,"direct":true});
        p.state["convo"]["resolved"] = json!(true);
        p.state["convo"]["skipped"] = json!(true);
        return Ok(());
    }
    if let Some(placeholder) = users::mapped_placeholder(tx.conn(), &connection)? {
        let owner = campfire_db::User::find(tx.conn(), p.run.user_id)?;
        users::claim_for_import(tx, &p.run, &owner, &placeholder)?;
    }
    campfire_db::models::agent_access::check_direct_members(tx.conn(), &members)?;
    let existing = users::mapped_id(tx.conn(), p.run.slack_workspace_id, "conversation", &key)?;
    let (room, created) = if let Some(room_id) = existing {
        let room = alive_room(tx, room_id)?;
        check_modal_dm_room(tx, &room, &members)?;
        (room, false)
    } else if members.len() <= 10 {
        let existing = if self_dm {
            Room::note_to_self_for(tx.conn(), p.run.user_id)?
        } else {
            Room::find_direct_for(tx.conn(), &members)?
        };
        let (room, created) = match existing {
            Some(room) => (room, false),
            None => (
                Room::find_or_create_direct_for(tx, &members, p.run.user_id)?,
                true,
            ),
        };
        check_modal_dm_room(tx, &room, &members)?;
        users::record(
            tx,
            &p.run,
            "conversation",
            &key,
            "Room",
            room.id,
            created && !self_dm,
        )?;
        (room, created)
    } else {
        let room = Room::create(
            tx,
            campfire_db::RoomType::Closed,
            Some(&room_name),
            p.run.user_id,
        )?;
        room.grant_to(tx, &members)?;
        users::record(tx, &p.run, "conversation", &key, "Room", room.id, true)?;
        (room, true)
    };
    if let Some(name) = room.name.as_deref().filter(|name| !name.trim().is_empty()) {
        room_name = name.into();
    }
    let action = if created { "create" } else { "merge" };
    let count = if created {
        "rooms_created"
    } else {
        "rooms_merged"
    };
    add(&mut p.stats["counts"][count], 1);
    set_mapping(p, &id, &key, room.id, self_dm);
    p.state["convo"]["direct"] = json!(room.direct());
    p.state["convo"]["resolved"] = json!(true);
    p.state["convo"]["mapped_members"] = json!(members);
    p.entry_mut()["target"] =
        json!({"action":action,"room_id":room.id,"room_name":room_name,"direct":room.direct()});
    Ok(())
}

fn check_modal_dm_room(tx: &Tx<'_>, room: &Room, members: &[i64]) -> Result<()> {
    let mut actual = room.user_ids(tx.conn())?;
    actual.sort_unstable();
    if actual != members || !(room.direct() || room.closed()) {
        return Err(Error::Other(
            "The target room's members differ from your Slack mapping".into(),
        ));
    }
    Ok(())
}

fn finish_conversation(tx: &Tx<'_>, p: &mut Progress) -> Result<()> {
    let convo = &p.state["convo"];
    if !p.dry_run()
        && !truthy(&convo["skipped"])
        && let Some(room_id) = convo["room_id"].as_i64()
        && let Some(oldest) = convo["bounds"]["oldest"].as_f64()
        && let Some(newest) = convo["bounds"]["latest"].as_f64()
        && let Some(window) = p.run.options["window_preset"]
            .as_str()
            .and_then(SlackTimeWindow::parse)
    {
        let id = string(&convo["id"]);
        let key = if p.conversation()["self_dm"] == true {
            format!("notes:{}:{id}", p.run.user_id)
        } else {
            mapping_key(p)
        };
        let run = p.run.clone();
        let entry = p.entry_mut();
        tx.conn().execute(
            "INSERT INTO slack_import_coverages
             (slack_workspace_id,conversation_key,slack_conversation_id,slack_import_id,
              imported_by_user_id,room_id,action,window_preset,oldest_ts,newest_ts,messages_imported,created_at,updated_at)
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(slack_import_id,conversation_key) DO UPDATE SET
                room_id=excluded.room_id,action=excluded.action,window_preset=excluded.window_preset,
                oldest_ts=excluded.oldest_ts,newest_ts=excluded.newest_ts,
                messages_imported=excluded.messages_imported,updated_at=excluded.updated_at",
            params![run.slack_workspace_id, key, id, run.id, run.user_id, room_id,
                string(&entry["target"]["action"]), window.as_str(), oldest, newest,
                integer(&entry["messages"])+integer(&entry["replies"]), tx.now(), tx.now()],
        )?;
    }
    p.state["convo_index"] = json!(integer(&p.state["convo_index"]) + 1);
    p.state["convo"] = Value::Null;
    p.stats["current"] = Value::Null;
    Ok(())
}

fn modal_catchup(tx: &Tx<'_>, p: &Progress, oldest: f64) -> Result<f64> {
    let room_id = integer(&p.state["convo"]["room_id"]);
    let mapping = mapping_key(p);
    let key = if p.conversation()["self_dm"] == true {
        format!(
            "notes:{}:{}",
            p.run.user_id,
            string(&p.state["convo"]["id"])
        )
    } else {
        mapping.clone()
    };
    let covered: Option<f64> = tx.conn().query_row(
        "SELECT MIN(c.oldest_ts) FROM slack_import_coverages c JOIN slack_imports i ON i.id=c.slack_import_id
         WHERE c.slack_workspace_id=? AND c.conversation_key=? AND c.room_id=? AND i.status!='undone'",
        params![p.run.slack_workspace_id, key, room_id], |r| r.get(0),
    )?;
    if covered.is_none_or(|covered| oldest < covered) {
        return Ok(oldest);
    }
    let latest: Option<f64> = tx.conn().query_row(
        "SELECT MAX(CAST(substr(r.slack_key,?) AS REAL)) FROM slack_import_records r
         JOIN messages m ON m.id=r.record_id
         WHERE r.slack_workspace_id=? AND r.slack_kind='message' AND r.slack_key>=? AND r.slack_key<?
         AND m.room_id=? AND r.slack_import_id!=?",
        params![mapping.len() + 2, p.run.slack_workspace_id, format!("{mapping}:"), format!("{mapping};"),
            room_id, p.run.id], |r| r.get(0),
    )?;
    Ok(latest.map_or(oldest, |latest| {
        oldest.max(latest - CATCHUP_LOOKBACK as f64)
    }))
}

fn resolve(tx: &mut Tx<'_>, p: &mut Progress) -> Result<()> {
    if p.personal_modal() {
        return resolve_modal_dm(tx, p);
    }
    let id = string(&p.state["convo"]["id"]);
    let conversation = p.conversation();
    let members = array(&p.state["convo"]["member_ids"]).to_vec();
    let users = if p.dry_run() {
        conversations::dry_users(tx, &p.run, &members)?
    } else {
        convo_users(tx, p)?
    };
    let preview = conversations::resolve(tx, &p.run, &conversation, &members, &users, true)?;
    let key = if preview.notes {
        users::notes_key(tx.conn(), &p.run, &id)?
    } else {
        id.clone()
    };
    if !p.dry_run()
        && let Some(mapped) =
            users::mapped_id(tx.conn(), p.run.slack_workspace_id, "conversation", &key)?
    {
        if let Some(room) = Room::find_by_id(tx.conn(), mapped)?.filter(|r| !r.deleted()) {
            let own_notes = Room::is_note_to_self_of(tx.conn(), room.id, p.run.user_id)?;
            if (preview.notes && !own_notes)
                || users::notes_owner(tx.conn(), &room)?.is_some_and(|owner| owner != p.run.user_id)
            {
                p.state["convo"]["resolved"] = json!(true);
                p.state["convo"]["skipped"] = json!(true);
                p.entry_mut()["target"] =
                    json!({"action":"skip","room_id":null,"room_name":p.entry_mut()["name"]});
                SlackImport::record_issue(
                    tx,
                    p.run.id,
                    IssueLevel::Warning,
                    Some(&format!("channel:{id}")),
                    "Mapped notes belong to another person; skipped this conversation",
                )?;
                return Ok(());
            }
            let unchanged = truthy(&p.state["convo"]["resolved"])
                && p.entry_mut()["target"]["room_id"] == room.id;
            let action = if unchanged && p.entry_mut()["target"]["action"] == "create" {
                "create"
            } else {
                "merge"
            };
            set_mapping(p, &id, &key, room.id, own_notes);
            p.state["convo"]["direct"] = json!(room.direct());
            p.state["convo"]["resolved"] = json!(true);
            p.state["convo"]["skipped"] = json!(false);
            let name = if own_notes {
                p.entry_mut()["name"] = json!(conversations::NOTES_NAME);
                json!(conversations::NOTES_NAME)
            } else if unchanged && present(&p.entry_mut()["target"]["room_name"]).is_some() {
                p.entry_mut()["target"]["room_name"].clone()
            } else {
                room.name
                    .clone()
                    .filter(|n| !n.trim().is_empty())
                    .map_or_else(|| p.entry_mut()["name"].clone(), |n| json!(n))
            };
            p.entry_mut()["target"] = json!({"action":action,"room_id":room.id,"room_name":name});
            if p.modal() {
                p.entry_mut()["target"]["direct"] = json!(room.direct());
                if !unchanged {
                    add(&mut p.stats["counts"]["rooms_merged"], 1);
                }
            }
            return Ok(());
        }
        p.state["convo"]["resolved"] = json!(true);
        p.state["convo"]["skipped"] = json!(true);
        let name = p.entry_mut()["name"].clone();
        p.entry_mut()["target"] = json!({"action":"skip","room_id":null,"room_name":name});
        SlackImport::record_issue(
            tx,
            p.run.id,
            IssueLevel::Warning,
            Some(&format!("channel:{id}")),
            "mapped room was deleted; undo the earlier run or remove the mapping to re-import",
        )?;
        return Ok(());
    }
    let target = if p.dry_run() {
        preview
    } else {
        conversations::resolve(tx, &p.run, &conversation, &members, &users, false)?
    };
    if p.dry_run() {
        let choice = &p.run.options["room_targets"][&id];
        let explicit = choice.as_i64().or_else(|| {
            choice
                .as_str()
                .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|s| s.parse().ok())
        });
        if let Some(room_id) = explicit
            && !truthy(&p.state["convo"]["resolved"])
        {
            let kind = super::runner::conversation_type(&conversation);
            let message = if kind == "im" || (kind == "mpim" && members.len() <= 10) {
                Some(
                    "Room targets only apply to channels; this DM keeps its own Direct room".into(),
                )
            } else if target.reason == Some("invalid room target") {
                Some(format!(
                    "Room target {room_id} for #{} is not an alive Open or Closed room; skipped",
                    string(&conversation["name"])
                ))
            } else {
                None
            };
            if let Some(message) = message {
                SlackImport::record_issue(
                    tx,
                    p.run.id,
                    IssueLevel::Error,
                    Some(&format!("channel:{id}")),
                    &message,
                )?;
            }
        }
    } else if target.action == "create" {
        add(&mut p.stats["counts"]["rooms_created"], 1);
    } else if target.action == "merge" {
        add(&mut p.stats["counts"]["rooms_merged"], 1);
    }
    let room_id = target.room.as_ref().map(|r| r.id);
    if let Some(room_id) = room_id {
        set_mapping(p, &id, &key, room_id, target.notes);
    } else if target.notes {
        p.state["convo"]["mapping_key"] = json!(key);
        p.entry_mut()["mapping_key"] = json!(key);
    }
    let name = if let Some(name) = target.display_name {
        p.entry_mut()["name"] = json!(name);
        name.to_owned()
    } else {
        target
            .room
            .as_ref()
            .and_then(|r| r.name.clone())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| conversations::describe(&conversation, members.len()))
    };
    p.entry_mut()["target"] = json!({"action":target.action,"room_id":room_id,"room_name":name});
    p.state["convo"]["room_id"] = json!(room_id);
    let direct = target.room.is_some_and(|r| r.direct());
    p.state["convo"]["direct"] = json!(direct);
    if p.modal() {
        p.entry_mut()["target"]["direct"] = json!(direct);
    }
    p.state["convo"]["resolved"] = json!(true);
    p.state["convo"]["skipped"] = json!(target.action == "skip");
    Ok(())
}

fn mapping_key(p: &Progress) -> String {
    present(&p.state["convo"]["mapping_key"]).unwrap_or_else(|| string(&p.state["convo"]["id"]))
}

fn set_mapping(p: &mut Progress, id: &str, key: &str, room: i64, notes: bool) {
    if p.state["convo"]["room_id"]
        .as_i64()
        .is_some_and(|old| old != room)
    {
        for field in [
            "history_cursor",
            "thread_ts",
            "thread_message_id",
            "thread_cursor",
        ] {
            p.state["convo"][field] = Value::Null;
        }
        p.state["convo"]["history_done"] = json!(false);
        p.state["convo"]["thread_queue"] = json!([]);
        p.state["convo"]["thread_state"] = json!({});
        p.state["convo"]
            .as_object_mut()
            .expect("conversation")
            .remove("bounds");
    }
    p.state["convo"]["room_id"] = json!(room);
    if notes || key != id {
        p.state["convo"]["mapping_key"] = json!(key);
        p.entry_mut()["mapping_key"] = json!(key);
    }
}
fn time_bound(value: &Value) -> Result<Option<f64>> {
    present(value)
        .map(|s| {
            s.parse::<jiff::Timestamp>()
                .map(|t| t.as_second() as f64 + f64::from(t.subsec_microsecond()) / 1_000_000.0)
                .map_err(|e| Error::Other(e.to_string()))
        })
        .transpose()
}
fn note_written(p: &mut Progress, id: &str) {
    if p.state.get("written_conversation_ids").is_none() {
        p.state["written_conversation_ids"] = json!([]);
    }
    let ids = p.state["written_conversation_ids"]
        .as_array_mut()
        .expect("written conversations");
    if !ids.contains(&json!(id)) {
        ids.push(json!(id));
    }
}
/// Records a dry run's oldest bound for the conversation, so the plan can't call it quiet from
/// messages the run didn't read. Import rows stay as Rails recorded them.
fn note_scanned_from(p: &mut Progress) {
    let oldest = p.state["convo"]["bounds"]["oldest"].clone();
    if p.dry_run() && !oldest.is_null() {
        p.entry_mut()["scanned_from"] = oldest;
    }
}
fn catchup_oldest(tx: &Tx<'_>, run: &SlackImport, conversation: &str) -> Result<Option<f64>> {
    let mut stmt=tx.conn().prepare("SELECT id FROM slack_imports WHERE slack_workspace_id=? AND mode='import' AND status='completed' AND id != ?")?;
    let ids = stmt
        .query_map(params![run.slack_workspace_id, run.id], |r| {
            r.get::<_, i64>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut full = Vec::new();
    for id in ids {
        let r = SlackImport::find(tx.conn(), id)?.expect("run");
        if present(&r.options["oldest"]).is_none()
            && array(&r.stats["conversations"]).iter().any(|e| {
                present(&e["mapping_key"]).unwrap_or_else(|| string(&e["id"])) == conversation
                    && truthy(&e["done"])
                    && e["target"]["action"] != "skip"
            })
        {
            full.push(r);
        }
    }
    let mut stmt=tx.conn().prepare("SELECT id FROM slack_imports WHERE slack_workspace_id=? AND mode='import' AND status='undone'")?;
    let ids = stmt
        .query_map([run.slack_workspace_id], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let undone = ids
        .into_iter()
        .map(|id| SlackImport::find(tx.conn(), id))
        .collect::<Result<Vec<_>>>()?;
    if !full.iter().any(|r| {
        r.finished_at.is_none_or(|finished| {
            !undone.iter().flatten().any(|u| {
                u.touched_mapping_keys().contains(conversation)
                    && u.started_at.is_some_and(|t| t < finished)
                    && u.finished_at.is_some_and(|t| t > finished)
            })
        })
    }) {
        return Ok(None);
    }
    let latest:Option<f64>=tx.conn().query_row("SELECT MAX(CAST(substr(slack_key,?) AS REAL)) FROM slack_import_records WHERE slack_workspace_id=? AND slack_kind='message' AND slack_key>=? AND slack_key<? AND slack_import_id != ?",params![conversation.chars().count() as i64+2,run.slack_workspace_id,format!("{conversation}:"),format!("{conversation};"),run.id],|r|r.get(0))?;
    Ok(latest.map(|v| v - CATCHUP_LOOKBACK as f64))
}
pub fn finish_rooms(tx: &mut Tx<'_>, p: &Progress) -> Result<()> {
    // Runner#finish_rooms concatenates written ids and mapping rows, then uniqs.
    let mut ids: IndexSet<_> = array(&p.state["written_conversation_ids"])
        .iter()
        .map(string)
        .collect();
    let mut statement=tx.conn().prepare("SELECT slack_key FROM slack_import_records WHERE slack_import_id=? AND slack_kind='conversation'")?;
    ids.extend(
        statement
            .query_map([p.run.id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?,
    );
    drop(statement);
    for (index, id) in ids.into_iter().enumerate() {
        if index % 25 == 0
            && let Some(token) = present(&p.run.state["step_lease_token"])
        {
            SlackImport::refresh_step_lease(tx, p.run.id, &token)?;
        }
        let Some(room_id) =
            users::mapped_id(tx.conn(), p.run.slack_workspace_id, "conversation", &id)?
        else {
            continue;
        };
        let Some(room) = Room::find_by_id(tx.conn(), room_id)?.filter(|r| !r.deleted()) else {
            continue;
        };
        if users::notes_owner(tx.conn(), &room)?.is_some_and(|owner| owner != p.run.user_id) {
            continue;
        }
        let last:Option<(i64,Timestamp)>=tx.conn().query_row("SELECT m.id,m.created_at FROM messages m JOIN slack_import_records r ON r.record_id=m.id WHERE r.slack_workspace_id=? AND r.slack_import_id=? AND r.slack_kind='message' AND r.slack_key>=? AND r.slack_key<? ORDER BY m.created_at DESC,m.id DESC LIMIT 1",params![p.run.slack_workspace_id,p.run.id,format!("{id}:"),format!("{id};")],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((last_id, created)) = last else {
            continue;
        };
        let created_here:bool=tx.conn().query_row("SELECT slack_import_id=? AND created_record FROM slack_import_records WHERE slack_workspace_id=? AND slack_kind='conversation' AND slack_key=?",params![p.run.id,p.run.slack_workspace_id,id],|r|r.get(0))?;
        tx.conn().execute(
            "UPDATE rooms SET updated_at=? WHERE id=?",
            params![
                if created_here {
                    created
                } else {
                    room.updated_at.max(created)
                },
                room.id
            ],
        )?;
        if p.modal() && !created_here {
            continue;
        }
        let mut statement=tx.conn().prepare("SELECT r.record_id,r.slack_import_id,m.last_read_message_id,m.unread_at FROM slack_import_records r JOIN memberships m ON m.id=r.record_id WHERE r.slack_workspace_id=? AND r.slack_kind='membership' AND r.slack_key>=? AND r.slack_key<?")?;
        let memberships = statement
            .query_map(
                params![p.run.slack_workspace_id, format!("{id}:"), format!("{id};")],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<Timestamp>>(3)?,
                    ))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        for (membership, owner, last_read, unread) in memberships {
            if owner != p.run.id {
                if unread.is_some() {
                    continue;
                }
                if let Some(last_read) = last_read
                    && let Some(current) = campfire_db::Message::find_by_id(tx.conn(), last_read)?
                    && (current.created_at, current.id) >= (created, last_id)
                {
                    continue;
                }
            }
            tx.conn().execute("UPDATE memberships SET last_read_message_id=?,unread_at=NULL,updated_at=? WHERE id=?",params![last_id,tx.now(),membership])?;
        }
    }
    Ok(())
}
pub fn allowed_domains() -> HashSet<String> {
    static DOMAIN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"\A[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)+\z",
        )
        .unwrap()
    });
    std::env::var("GOOGLE_SIGN_IN_DOMAINS")
        .unwrap_or_default()
        .split(',')
        .map(|s| {
            super::payload::downcase(s.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\0'))
        })
        .filter(|s| DOMAIN.is_match(s))
        .collect()
}
