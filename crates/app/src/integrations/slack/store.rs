//! SQL-backed transactional operations for the phase runner. No rendering or HTTP lives here.
use super::runner::{
    CATCHUP_LOOKBACK, Operation, Progress, Store, add, array, integer, present, string, truthy,
};
use super::{catalog, conversations, users, writer};
use campfire_db::models::slack_catalog::{SlackTimeWindow, SlackWorkspaceUser};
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
    async fn has_left_out(&self, workspace: i64, conversation: String) -> anyhow::Result<bool> {
        Ok(self
            .db
            .read(move |c| conversations::has_left_out(c, workspace, &conversation))
            .await?)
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
            if SlackImport::cancel_without_permission(tx,&fresh)?{return Ok(None);}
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
            let issues_count: i64 = tx.conn().query_row(
                "SELECT count(*) FROM slack_import_issues WHERE slack_import_id=?",
                [progress.run.id],
                |row| row.get(0),
            )?;
            progress.stats["issues_count"] = json!(issues_count);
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
        Operation::SkipConversation(reason) => skip_conversation(tx, p, Some(reason))?,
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
                let Some(result) = write_page(tx, p, |tx, run, destination, users, _| {
                    writer::history(
                        tx,
                        run,
                        destination,
                        &conversation,
                        array(&messages),
                        bounds,
                        users,
                    )
                })?
                else {
                    return Ok(());
                };
                result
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
                result
                    .parents
                    .iter()
                    .filter(|parent| parent["anchor"].is_null())
                    .count() as i64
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
            let conversation = string(&p.state["convo"]["id"]);
            let parent = string(&p.state["convo"]["thread_ts"]);
            let parent_id = integer(&p.state["convo"]["thread_message_id"]);
            let bounds = writer::Bounds::from_value(&p.state["convo"]["bounds"]);
            let Some(counts) = write_page(tx, p, |tx, run, destination, users, state| {
                writer::replies(
                    tx,
                    run,
                    destination,
                    writer::Replies {
                        conversation: &conversation,
                        parent_ts: &parent,
                        parent_id,
                        messages: array(&messages),
                        bounds,
                        state,
                    },
                    users,
                )
            })?
            else {
                return Ok(());
            };
            p.add_counts(&counts);
            let anchors = integer(&counts["messages"]);
            if anchors > 0 {
                add(&mut p.entry_mut()["messages"], anchors);
                add(&mut p.entry_mut()["threads"], anchors);
            }
            if p.modal() {
                add(&mut p.entry_mut()["replies"], integer(&counts["replies"]));
            }
        }
        Operation::FinishThread => {
            if !p.personal_modal() || p.state["convo"]["room_id"].is_i64() {
                writer::finish_thread(
                    tx,
                    &p.run,
                    &mapping_key(p),
                    &string(&p.state["convo"]["thread_ts"]),
                )?;
            }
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
    Ok(())
}
const MAPPING_INVALID: &str = "A Smartfire mapping is no longer valid";
const MEMBERS_CHANGED: &str = "The target room's members differ from your Slack mapping";
const CONTACT_BLOCKED: &str = "One of these people has blocked direct messages from you.";
const OPEN_UNCONFIRMED: &str =
    "destination room is now Open and was not confirmed for private channel history";

struct PageDestination {
    room: Option<Room>,
    /// The members a personal import puts in the room.
    members: Vec<i64>,
    /// Who may author, by Slack id. Anyone else on the page gets a historical author.
    users: IndexMap<String, campfire_db::User>,
}

fn write_page<T>(
    tx: &mut Tx<'_>,
    p: &mut Progress,
    write: impl FnOnce(
        &mut Tx<'_>,
        &SlackImport,
        writer::Destination<'_>,
        &mut IndexMap<String, campfire_db::User>,
        &mut Value,
    ) -> Result<T>,
) -> Result<Option<T>> {
    let Some(PageDestination {
        room,
        members,
        mut users,
    }) = page_destination(tx, p)?
    else {
        return Ok(None);
    };
    let key = mapping_key(p);
    if let Some(room) = room {
        note_written(p, &key);
        return write(
            tx,
            &p.run,
            writer::Destination::Existing(&room),
            &mut users,
            &mut p.state["convo"]["thread_state"],
        )
        .map(Some);
    }
    let run = p.run.clone();
    let mut thread_state = p.state["convo"]["thread_state"].take();
    let result = write(
        tx,
        &run,
        writer::Destination::Deferred {
            mapping_key: &key,
            materialize: &mut |tx| materialize_modal_dm(tx, p, &key, &members),
        },
        &mut users,
        &mut thread_state,
    )?;
    p.state["convo"]["thread_state"] = thread_state;
    Ok((!truthy(&p.state["convo"]["skipped"])).then_some(result))
}

fn page_destination(tx: &mut Tx<'_>, p: &mut Progress) -> Result<Option<PageDestination>> {
    let pending = p.personal_modal() && p.state["convo"]["room_id"].is_null();
    let room = if pending {
        mapped_room(tx, p, &mapping_key(p))?
    } else {
        Room::find_by_id(tx.conn(), integer(&p.state["convo"]["room_id"]))?
            .filter(|room| !room.deleted())
    };
    if room.is_none() && !pending {
        if p.modal() {
            skip_conversation(tx, p, Some("The destination room was removed"))?;
            return Ok(None);
        }
        return Err(Error::RecordNotFound("Room"));
    }
    if room
        .as_ref()
        .is_some_and(|room| unconfirmed_open_room(p, room))
    {
        skip_conversation(tx, p, Some(OPEN_UNCONFIRMED))?;
        return Ok(None);
    }
    let (members, users) = if p.personal_modal() {
        let Some(mapped) = modal_dm_users(tx, p)? else {
            skip_conversation(tx, p, Some(MAPPING_INVALID))?;
            return Ok(None);
        };
        let members = mapped_members(&mapped);
        let warning = if p.state["convo"]["mapped_members"] != json!(members) {
            Some(MAPPING_INVALID)
        } else if let Some(room) = &room
            && !modal_dm_room_matches(tx, room, &members)?
        {
            Some(MEMBERS_CHANGED)
        } else if contact_blocked(tx, p.run.user_id, &members)? {
            Some(CONTACT_BLOCKED)
        } else {
            None
        };
        if let Some(warning) = warning {
            skip_conversation(tx, p, Some(warning))?;
            return Ok(None);
        }
        // A mapping that appeared after resolution can already own messages on this page.
        if pending && let Some(room) = &room {
            let key = mapping_key(p);
            let name = string(&p.entry_mut()["target"]["room_name"]);
            set_modal_dm_room(tx, p, room, &key, name, false, false)?;
        }
        (members, proven_authors(tx, p, mapped)?)
    } else {
        (Vec::new(), convo_users(tx, p)?)
    };
    Ok(Some(PageDestination {
        room,
        members,
        users,
    }))
}

/// The importing member chooses who is in the room, but that choice alone never puts messages
/// under another member's name.
fn proven_authors(
    tx: &Tx<'_>,
    p: &Progress,
    mapped: IndexMap<String, campfire_db::User>,
) -> Result<IndexMap<String, campfire_db::User>> {
    let mut authors = IndexMap::new();
    for (slack_id, user) in mapped {
        if user.id == p.run.user_id
            || users::identity_proven(tx.conn(), p.run.slack_workspace_id, &slack_id, user.id)?
        {
            authors.insert(slack_id, user);
        }
    }
    Ok(authors)
}

fn unconfirmed_open_room(p: &Progress, room: &Room) -> bool {
    p.modal()
        && p.run.kind == "workspace"
        && room.open()
        && p.conversation()["is_private"] == true
        && !array(&p.run.options["allow_open_rooms"]).contains(&p.state["convo"]["id"])
}

fn contact_blocked(tx: &Tx<'_>, importer: i64, members: &[i64]) -> Result<bool> {
    let others: Vec<i64> = members
        .iter()
        .copied()
        .filter(|&id| id != importer)
        .collect();
    match campfire_db::models::ignore_policy::require_contact(tx.conn(), importer, &others) {
        Ok(()) => Ok(false),
        Err(Error::RecordNotFound("User")) => Ok(true),
        Err(error) => Err(error),
    }
}

pub fn convo_users(tx: &mut Tx<'_>, p: &Progress) -> Result<IndexMap<String, campfire_db::User>> {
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
fn modal_dm_users(
    tx: &Tx<'_>,
    p: &Progress,
) -> Result<Option<IndexMap<String, campfire_db::User>>> {
    use campfire_db::user::{Role, slack_placeholder::is_unclaimed_slack_placeholder};
    let Some(connection) = users::run_connection(tx.conn(), &p.run)? else {
        return Err(Error::Other("Slack connection is missing".into()));
    };
    if p.run.options["slack_owner_id"] != connection.slack_user_id {
        return Err(Error::Other(
            "Slack identity changed after the import was queued".into(),
        ));
    }
    let mut mapped = IndexMap::new();
    let mut targets = HashSet::from([p.run.user_id]);
    let Some(owner) = campfire_db::User::find_by_id(tx.conn(), p.run.user_id)? else {
        return Ok(None);
    };
    if !owner.is_active()
        || !matches!(owner.role, Role::Administrator | Role::Member)
        || is_unclaimed_slack_placeholder(tx.conn(), owner.id)?
        || campfire_db::models::agent_access::is_personal_user(tx.conn(), owner.id)?
    {
        return Ok(None);
    }
    mapped.insert(connection.slack_user_id, owner);
    let id = string(&p.state["convo"]["id"]);
    if let Some(selections) = p.run.options["user_mappings"][id].as_object() {
        for (slack_id, selection) in selections {
            let Some(id) = selection.as_i64() else {
                return Ok(None);
            };
            let Some(user) = campfire_db::User::find_by_id(tx.conn(), id)? else {
                return Ok(None);
            };
            if !targets.insert(id)
                || mapped.contains_key(slack_id)
                || !array(&p.state["convo"]["member_ids"])
                    .iter()
                    .any(|member| member == slack_id)
                || !user.is_active()
                || !matches!(user.role, Role::Administrator | Role::Member)
                || is_unclaimed_slack_placeholder(tx.conn(), id)?
                || campfire_db::models::agent_access::is_personal_user(tx.conn(), id)?
                || catalog::identity_conflicts(tx.conn(), p.run.slack_workspace_id, slack_id, id)?
            {
                return Ok(None);
            }
            mapped.insert(slack_id.clone(), user);
        }
    }
    Ok(Some(mapped))
}

fn mapped_members(mapped: &IndexMap<String, campfire_db::User>) -> Vec<i64> {
    let mut members: Vec<_> = mapped.values().map(|user| user.id).collect();
    members.sort_unstable();
    members
}

fn group_dm_name(
    tx: &Tx<'_>,
    p: &Progress,
    mapped: &IndexMap<String, campfire_db::User>,
) -> Result<String> {
    let ids: Vec<_> = array(&p.state["convo"]["member_ids"])
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let directory: IndexMap<_, _> =
        SlackWorkspaceUser::list_for_ids(tx.conn(), p.run.slack_workspace_id, &ids)?
            .into_iter()
            .map(|user| (user.slack_user_id, user.display_name))
            .collect();
    Ok(mapped
        .values()
        .map(campfire_db::User::display_name)
        .chain(
            ids.into_iter()
                .filter(|id| !mapped.contains_key(*id))
                .map(|id| {
                    directory
                        .get(id)
                        .filter(|name| !name.trim().is_empty())
                        .map_or(id, String::as_str)
                }),
        )
        .collect::<Vec<_>>()
        .join(", "))
}

fn resolve_modal_dm(tx: &mut Tx<'_>, p: &mut Progress) -> Result<()> {
    if truthy(&p.state["convo"]["resolved"]) {
        return Ok(());
    }
    let conversation = p.conversation();
    let id = string(&conversation["id"]);
    let connection = users::run_connection(tx.conn(), &p.run)?
        .ok_or(Error::RecordNotFound("SlackConnection"))?;
    let Some(mapped) = modal_dm_users(tx, p)? else {
        return skip_conversation(tx, p, Some(MAPPING_INVALID));
    };
    let self_dm = conversations::connected_self_dm(
        &conversation,
        array(&p.state["convo"]["member_ids"]),
        &connection.slack_user_id,
    );
    let members = mapped_members(&mapped);
    let peer_is_mapped =
        present(&conversation["user"]).is_some_and(|peer| mapped.contains_key(&peer));
    let eligible =
        self_dm || (members.len() >= 2 && (conversation["is_mpim"] == true || peer_is_mapped));
    let key = if self_dm {
        users::notes_key(tx.conn(), &p.run, &id)?
    } else {
        id.clone()
    };
    let mut room_name: String = if self_dm {
        conversations::NOTES_NAME.into()
    } else if conversation["is_mpim"] == true && members.len() == 2 {
        group_dm_name(tx, p, &mapped)?
    } else {
        mapped
            .values()
            .filter(|user| user.id != p.run.user_id)
            .map(campfire_db::User::display_name)
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !eligible {
        return skip_conversation(tx, p, None);
    }
    if contact_blocked(tx, p.run.user_id, &members)? {
        return skip_conversation(tx, p, Some(CONTACT_BLOCKED));
    }
    room_name = room_name.chars().take(100).collect();
    if let Some(placeholder) = users::mapped_placeholder(tx.conn(), &connection)? {
        let owner = campfire_db::User::find(tx.conn(), p.run.user_id)?;
        users::claim_for_import(tx, &p.run, &owner, &placeholder)?;
    }
    campfire_db::models::agent_access::check_direct_members(tx.conn(), &members)?;
    let (existing, needs_mapping) = existing_modal_dm_room(tx, p, &key, &members)?;
    if let Some(room) = &existing
        && !modal_dm_room_matches(tx, room, &members)?
    {
        return skip_conversation(tx, p, Some(MEMBERS_CHANGED));
    }
    p.state["convo"]["resolved"] = json!(true);
    p.state["convo"]["mapped_members"] = json!(members);
    set_mapping_key(p, &id, &key, self_dm);
    if let Some(room) = existing {
        set_modal_dm_room(tx, p, &room, &key, room_name, false, needs_mapping)?;
    } else {
        let direct = members.len() <= 10;
        p.state["convo"]["room_id"] = Value::Null;
        p.state["convo"]["direct"] = json!(direct);
        p.entry_mut()["target"] =
            json!({"action":"pending","room_id":null,"room_name":room_name,"direct":direct});
    }
    Ok(())
}

fn named_modal_group(p: &Progress, members: &[i64]) -> bool {
    members.len() == 2 && p.conversation()["is_mpim"] == true
}

fn existing_modal_dm_room(
    tx: &Tx<'_>,
    p: &Progress,
    key: &str,
    members: &[i64],
) -> Result<(Option<Room>, bool)> {
    if let Some(room) = mapped_room(tx, p, key)? {
        return Ok((Some(room), false));
    }
    let room = if members == [p.run.user_id] {
        Room::note_to_self_for(tx.conn(), p.run.user_id)?
    } else if members.len() <= 10 && !named_modal_group(p, members) {
        Room::find_direct_for(tx.conn(), members)?
    } else {
        None
    };
    Ok((room, true))
}

fn materialize_modal_dm(
    tx: &mut Tx<'_>,
    p: &mut Progress,
    key: &str,
    members: &[i64],
) -> Result<Option<Room>> {
    // A member may have opened the same DM while the history page was in flight.
    let (existing, needs_mapping) = existing_modal_dm_room(tx, p, key, members)?;
    let room_name = string(&p.entry_mut()["target"]["room_name"]);
    let (room, created) = if let Some(room) = existing {
        if !modal_dm_room_matches(tx, &room, members)? {
            skip_conversation(tx, p, Some(MEMBERS_CHANGED))?;
            return Ok(None);
        }
        (room, false)
    } else {
        let room = if named_modal_group(p, members) {
            Room::create_named_direct_for(tx, &room_name, p.run.user_id, members)?
        } else if members.len() <= 10 {
            Room::find_or_create_direct_for(tx, members, p.run.user_id)?
        } else {
            Room::create_for(
                tx,
                campfire_db::RoomType::Closed,
                Some(&room_name),
                p.run.user_id,
                members,
            )?
        };
        (room, true)
    };
    set_modal_dm_room(tx, p, &room, key, room_name, created, needs_mapping)?;
    note_written(p, key);
    Ok(Some(room))
}

fn set_modal_dm_room(
    tx: &Tx<'_>,
    p: &mut Progress,
    room: &Room,
    key: &str,
    mut room_name: String,
    created: bool,
    needs_mapping: bool,
) -> Result<()> {
    let self_dm = array(&p.state["convo"]["mapped_members"]).len() == 1;
    if needs_mapping {
        users::record(
            tx,
            &p.run,
            "conversation",
            key,
            "Room",
            room.id,
            created && !self_dm,
        )?;
        if created && !self_dm {
            for membership in room.memberships(tx.conn())? {
                users::record(
                    tx,
                    &p.run,
                    "membership",
                    &format!("{key}:user-{}", membership.user_id),
                    "Membership",
                    membership.id,
                    true,
                )?;
            }
        }
    }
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
    p.state["convo"]["room_id"] = json!(room.id);
    p.state["convo"]["direct"] = json!(room.direct());
    p.entry_mut()["target"] =
        json!({"action":action,"room_id":room.id,"room_name":room_name,"direct":room.direct()});
    Ok(())
}

fn modal_dm_room_matches(tx: &Tx<'_>, room: &Room, members: &[i64]) -> Result<bool> {
    let mut actual = room.user_ids(tx.conn())?;
    actual.sort_unstable();
    Ok(actual == members && (room.direct() || room.closed()))
}

fn skip_conversation(tx: &mut Tx<'_>, p: &mut Progress, warning: Option<&str>) -> Result<()> {
    let name = p.entry_mut()["name"].clone();
    let resolved = truthy(&p.state["convo"]["resolved"])
        && !(p.personal_modal() && p.state["convo"]["room_id"].is_null());
    if let Some(warning) = warning {
        let id = string(&p.state["convo"]["id"]);
        let label = if p.personal_modal() {
            string(&name)
        } else {
            format!("#{}", string(&name))
        };
        let action = if resolved {
            "Stopped partial import of"
        } else {
            "Skipped"
        };
        SlackImport::record_issue(
            tx,
            p.run.id,
            IssueLevel::Warning,
            Some(&format!("channel:{id}")),
            &format!("{action} {label}: {warning}"),
        )?;
    }
    if !resolved {
        p.entry_mut()["target"] = json!({"action":"skip","room_id":null,"room_name":name});
    }
    p.state["convo"]["resolved"] = json!(true);
    p.state["convo"]["skipped"] = json!(true);
    Ok(())
}

fn mapped_room(tx: &Tx<'_>, p: &Progress, key: &str) -> Result<Option<Room>> {
    let workspace = p.run.slack_workspace_id;
    let Some(id) = users::mapped_id(tx.conn(), workspace, "conversation", key)? else {
        return Ok(None);
    };
    let room = Room::find_by_id(tx.conn(), id)?.filter(|room| !room.deleted());
    if room.is_none() && p.modal() {
        // Keep Undo ownership of the old records while freeing their keys for the new room.
        tx.conn().execute(
            "UPDATE slack_import_records SET slack_key='retired:' || id || ':' || slack_key
             WHERE slack_workspace_id=?1 AND (
                 (slack_kind='conversation' AND slack_key=?2) OR
                 (slack_kind IN ('membership','left_out_member','message','thread','thread_membership','reaction','pin')
                  AND slack_key>=?2 || ':' AND slack_key<?2 || ';')
             )",
            params![workspace, key],
        )?;
    }
    Ok(room)
}

fn finish_conversation(tx: &Tx<'_>, p: &mut Progress) -> Result<()> {
    let convo = &p.state["convo"];
    if p.personal_modal() && !truthy(&convo["skipped"]) && convo["room_id"].is_null() {
        let entry = p.entry_mut();
        entry["target"] = json!({"action":"skip","room_id":null,"room_name":entry["name"]});
    } else if !p.dry_run()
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
    let Some(room_id) = p.state["convo"]["room_id"].as_i64() else {
        return Ok(oldest);
    };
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
    completed_coverage_oldest(tx.conn(), p.run.slack_workspace_id, &key, room_id, oldest)
}

fn completed_coverage_oldest(
    conn: &campfire_db::Connection,
    workspace: i64,
    key: &str,
    room_id: i64,
    oldest: f64,
) -> Result<f64> {
    let mut query = conn.prepare_cached(
        "SELECT c.oldest_ts, c.newest_ts FROM slack_import_coverages c
         JOIN slack_imports i ON i.id=c.slack_import_id
         WHERE c.slack_workspace_id=? AND c.conversation_key=? AND c.room_id=? AND i.status='completed'
         ORDER BY c.oldest_ts ASC",
    )?;
    let intervals = query.query_map(params![workspace, key, room_id], |row| {
        Ok((row.get::<_, f64>(0)?, row.get::<_, f64>(1)?))
    })?;
    let micros = |seconds: f64| (seconds * 1e6).round() as i64;
    let oldest_us = micros(oldest);
    let mut end: Option<i64> = None;
    for interval in intervals {
        let (start, newest) = interval?;
        let start = micros(start);
        let newest = micros(newest);
        if let Some(current) = end
            && start > current
        {
            if current >= oldest_us {
                break;
            }
            end = None;
        }
        if end.is_none() && start > oldest_us {
            break;
        }
        end = Some(end.map_or(newest, |current| current.max(newest)));
    }
    Ok(end.map_or(oldest, |end| {
        oldest.max(end as f64 / 1e6 - CATCHUP_LOOKBACK as f64)
    }))
}

fn resolve(tx: &mut Tx<'_>, p: &mut Progress) -> Result<()> {
    if p.personal_modal() {
        return resolve_modal_dm(tx, p);
    }
    let id = string(&p.state["convo"]["id"]);
    let conversation = p.conversation();
    let members = array(&p.state["convo"]["member_ids"]).to_vec();
    if let Some(room_id) = p.run.options["room_targets"][&id].as_i64()
        && let Some(room) = Room::find_by_id(tx.conn(), room_id)?.filter(|room| !room.deleted())
        && unconfirmed_open_room(p, &room)
    {
        return skip_conversation(tx, p, Some(OPEN_UNCONFIRMED));
    }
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
        && users::mapped_id(tx.conn(), p.run.slack_workspace_id, "conversation", &key)?.is_some()
    {
        if let Some(room) = mapped_room(tx, p, &key)? {
            if p.modal()
                && (p.run.options["room_targets"][&id].as_i64() != Some(room.id)
                    || !(room.open() || room.closed()))
                && !truthy(&p.state["convo"]["resolved"])
            {
                return skip_conversation(
                    tx,
                    p,
                    Some(
                        "The channel's target room changed. Rescan and select that room to catch up.",
                    ),
                );
            }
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
            if room.closed() && !truthy(&p.state["convo"]["resolved"]) {
                let left_out =
                    conversations::add_left_out(tx, &p.run, &id, &room, &members, &users)?;
                warn_left_out(tx, p, &left_out)?;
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
        if !p.modal() {
            SlackImport::record_issue(
                tx,
                p.run.id,
                IssueLevel::Warning,
                Some(&format!("channel:{id}")),
                "mapped room was deleted; undo the earlier run or remove the mapping to re-import",
            )?;
            return skip_conversation(tx, p, None);
        }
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
    warn_left_out(tx, p, &target.left_out)?;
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

const LEFT_OUT_CHANNELS_NAMED: usize = 5;

/// One warning per person and run. It grows as the run leaves them out of more channels.
fn warn_left_out(
    tx: &mut Tx<'_>,
    p: &mut Progress,
    left_out: &[conversations::LeftOut],
) -> Result<()> {
    let channel = string(&p.entry_mut()["name"]);
    for person in left_out.iter().filter(|person| person.user.is_active()) {
        let slack_ref = format!("user:{}", person.slack_id);
        let mut noted = p.state["left_out"][&person.slack_id].clone();
        let earlier = (!noted.is_null()).then(|| left_out_message(&noted));
        if noted.is_null() {
            noted = json!({"name":person.user.display_name(),"channels":[],"more":0});
        }
        if array(&noted["channels"]).len() < LEFT_OUT_CHANNELS_NAMED {
            noted["channels"]
                .as_array_mut()
                .expect("channel names")
                .push(json!(channel));
        } else {
            add(&mut noted["more"], 1);
        }
        let message = left_out_message(&noted);
        if let Some(earlier) = earlier {
            tx.conn().execute(
                "UPDATE slack_import_issues SET message=?
                 WHERE slack_import_id=? AND slack_ref=? AND message=?",
                params![message, p.run.id, slack_ref, earlier],
            )?;
        } else {
            SlackImport::record_issue(
                tx,
                p.run.id,
                IssueLevel::Warning,
                Some(&slack_ref),
                &message,
            )?;
        }
        if p.state["left_out"].is_null() {
            p.state["left_out"] = json!({});
        }
        p.state["left_out"][&person.slack_id] = noted;
    }
    Ok(())
}

fn left_out_message(noted: &Value) -> String {
    let name = string(&noted["name"]);
    let mut channels = array(&noted["channels"])
        .iter()
        .map(|channel| format!("#{}", string(channel)))
        .collect::<Vec<_>>()
        .join(", ");
    let more = integer(&noted["more"]);
    if more > 0 {
        channels = format!("{channels} and {more} more");
    }
    format!(
        "{name} was not added to {channels}: Smartfire can't confirm that they are this person in Slack. An administrator can add them, or they can connect Slack and you can import again"
    )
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
    set_mapping_key(p, id, key, notes);
}

fn set_mapping_key(p: &mut Progress, id: &str, key: &str, notes: bool) {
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
        let mut statement=tx.conn().prepare("SELECT m.id,m.last_read_message_id FROM slack_import_records r JOIN memberships m ON m.id=r.record_id WHERE r.slack_workspace_id=? AND r.slack_kind='membership' AND r.slack_key>=? AND r.slack_key<? AND m.unread_at IS NULL")?;
        let memberships = statement
            .query_map(
                params![p.run.slack_workspace_id, format!("{id}:"), format!("{id};")],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        for (membership, last_read) in memberships {
            if let Some(last_read) = last_read
                && let Some(current) = campfire_db::Message::find_by_id(tx.conn(), last_read)?
                && (current.created_at, current.id) >= (created, last_id)
            {
                continue;
            }
            tx.conn().execute(
                "UPDATE memberships SET last_read_message_id=?,updated_at=? WHERE id=?",
                params![last_id, tx.now(), membership],
            )?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_catchup_uses_only_contiguous_completed_coverage() {
        let conn = campfire_db::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE slack_imports (id INTEGER PRIMARY KEY, status TEXT);
             CREATE TABLE slack_import_coverages (
                 slack_workspace_id INTEGER, conversation_key TEXT, room_id INTEGER,
                 slack_import_id INTEGER, oldest_ts REAL, newest_ts REAL
             );
             CREATE TABLE messages (id INTEGER PRIMARY KEY, room_id INTEGER);
             CREATE TABLE slack_import_records (
                 slack_workspace_id INTEGER, slack_kind TEXT, slack_key TEXT, slack_import_id INTEGER, record_id INTEGER
             );"
        ).unwrap();
        let day = |day: i64| (day * 86_400) as f64;
        let insert = |id, status, key, first, last| {
            conn.execute(
                "INSERT INTO slack_imports VALUES (?,?)",
                params![id, status],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO slack_import_coverages VALUES (1,?,7,?,?,?)",
                params![key, id, day(first), day(last)],
            )
            .unwrap();
        };
        insert(1, "completed", "cancelled-gap", 0, 30);
        insert(2, "cancelled", "cancelled-gap", 68, 100);
        conn.execute("INSERT INTO messages VALUES (1,7)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO slack_import_records VALUES (1,'message',?,2,1)",
            [format!("cancelled-gap:{}", day(99))],
        )
        .unwrap();
        assert_eq!(
            completed_coverage_oldest(&conn, 1, "cancelled-gap", 7, day(0)).unwrap(),
            day(0)
        );

        insert(3, "completed", "later-gap", 10, 100);
        insert(4, "completed", "later-gap", 293, 300);
        assert_eq!(
            completed_coverage_oldest(&conn, 1, "later-gap", 7, day(121)).unwrap(),
            day(121)
        );
        assert_eq!(
            completed_coverage_oldest(&conn, 1, "later-gap", 7, day(10)).unwrap(),
            day(70)
        );
        assert_eq!(
            completed_coverage_oldest(&conn, 1, "later-gap", 8, day(10)).unwrap(),
            day(10)
        );

        insert(5, "completed", "later-gap", 100, 293);
        insert(6, "undone", "later-gap", 300, 400);
        assert_eq!(
            completed_coverage_oldest(&conn, 1, "later-gap", 7, day(10)).unwrap(),
            day(270)
        );
        assert_eq!(
            completed_coverage_oldest(&conn, 1, "later-gap", 7, day(0)).unwrap(),
            day(0)
        );

        insert(7, "completed", "fractional-gap", 0, 100);
        insert(8, "completed", "fractional-gap", 100, 300);
        conn.execute(
            "UPDATE slack_import_coverages SET oldest_ts=oldest_ts+0.5 WHERE slack_import_id=8",
            [],
        )
        .unwrap();
        let oldest = completed_coverage_oldest(&conn, 1, "fractional-gap", 7, day(0)).unwrap();
        assert_eq!(oldest, day(70));
        assert!(
            writer::Bounds {
                oldest: Some(oldest),
                latest: None
            }
            .contains(&format!("{:.6}", day(100) + 0.25))
            .unwrap()
        );
    }
}
