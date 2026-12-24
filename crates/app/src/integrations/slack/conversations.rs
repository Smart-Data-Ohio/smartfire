//! Slack channel/DM targets (`app/models/slack/conversation_mapper.rb`).
use super::runner::{conversation_type, present, string, truthy};
use super::users::{self, SLACKBOT_ID};
use campfire_db::models::slack_import::{IssueLevel, SlackImport};
use campfire_db::{Connection, Membership, Result, Room, RoomType, Tx, User};
use indexmap::IndexMap;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub struct Target {
    pub action: &'static str,
    pub room: Option<Room>,
    pub reason: Option<&'static str>,
    pub display_name: Option<&'static str>,
    pub notes: bool,
    pub left_out: Vec<LeftOut>,
}
/// A channel member an import didn't add to a room that isn't open to everyone.
pub struct LeftOut {
    pub slack_id: String,
    pub user: User,
}
impl Target {
    fn skip(reason: &'static str) -> Self {
        Self {
            action: "skip",
            room: None,
            reason: Some(reason),
            display_name: None,
            notes: false,
            left_out: Vec::new(),
        }
    }
    fn room(room: Option<Room>, created: bool) -> Self {
        Self {
            action: if created { "create" } else { "merge" },
            room,
            reason: None,
            display_name: None,
            notes: false,
            left_out: Vec::new(),
        }
    }
    fn left_out(self, left_out: Vec<LeftOut>) -> Self {
        Self { left_out, ..self }
    }
    fn notes(room: Option<Room>, created: bool) -> Self {
        Self {
            display_name: Some(NOTES_NAME),
            notes: true,
            ..Self::room(room, created)
        }
    }
}
pub const NOTES_NAME: &str = "your notes";
/// `slack_import_records.slack_kind` for a channel member left out of the room, by room id.
pub const LEFT_OUT: &str = "left_out_member";

pub fn connected_self_dm(c: &Value, member_ids: &[Value], owner_key: &str) -> bool {
    let peer = present(&c["user"]);
    !owner_key.is_empty()
        && conversation_type(c) == "im"
        && member_ids.iter().all(|id| string(id) == owner_key)
        && peer.as_ref().is_none_or(|id| id == owner_key)
        && (peer.is_some() || !member_ids.is_empty())
}
#[derive(PartialEq)]
enum Choice {
    Auto,
    New,
    Skip,
    Room(i64),
}
fn choice(run: &SlackImport, id: &str) -> Choice {
    let value = &run.options["room_targets"][id];
    if value == "skip" {
        Choice::Skip
    } else if value == "new" {
        Choice::New
    } else if run.kind == "personal" {
        Choice::Auto
    } else {
        let text = if let Some(id) = value.as_i64() {
            id.to_string()
        } else {
            string(value)
        };
        if !text.is_empty()
            && text.bytes().all(|c| c.is_ascii_digit())
            && let Ok(id) = text.parse()
        {
            Choice::Room(id)
        } else {
            Choice::Auto
        }
    }
}
pub fn describe(conversation: &Value, count: usize) -> String {
    match conversation_type(conversation) {
        "im" => "Direct message".into(),
        "mpim" => {
            if count > 10 {
                present(&conversation["name"]).unwrap_or_else(|| "Group DM".into())
            } else {
                "Group DM".into()
            }
        }
        _ => channel_name(conversation),
    }
}
fn channel_name(c: &Value) -> String {
    let name = present(&c["name"]).unwrap_or_else(|| "slack-channel".into());
    if truthy(&c["is_archived"]) {
        format!("{name} (archived)")
    } else {
        name
    }
}
fn room_type(c: &Value) -> RoomType {
    if truthy(&c["is_private"]) {
        RoomType::Closed
    } else {
        RoomType::Open
    }
}
fn alive_channel(tx: &Tx<'_>, id: i64) -> Result<Option<Room>> {
    Ok(Room::find_by_id(tx.conn(), id)?.filter(|r| !r.deleted() && (r.open() || r.closed())))
}
fn merge_room(tx: &Tx<'_>, run: &SlackImport, c: &Value, target: &Choice) -> Result<Option<Room>> {
    if *target == Choice::New || run.kind == "personal" || truthy(&c["is_private"]) {
        return Ok(None);
    }
    // ConversationMapper#merge_room lowers only the incoming value in Ruby.
    // SQLite LOWER on persisted names folds ASCII; Unicode case pairs differ.
    let name = super::payload::downcase(&channel_name(c));
    let id: Option<i64> = tx.conn().query_row(
        "SELECT id FROM rooms WHERE deleted_at IS NULL AND type=? AND LOWER(name)=? ORDER BY id LIMIT 1",
        rusqlite::params![room_type(c), name],
        |row| row.get(0),
    ).optional()?;
    id.map(|id| Room::find(tx.conn(), id)).transpose()
}
fn mapped_members(member_ids: &[Value], users: &IndexMap<String, User>) -> Vec<i64> {
    let mut result = Vec::new();
    for key in member_ids {
        if let Some(user) = users.get(&string(key))
            && !result.contains(&user.id)
        {
            result.push(user.id);
        }
    }
    result
}
/// The account that gets this Slack person's access. A stored match decides who their history
/// belongs to, but it can predate the current rules, so access needs proof at the time it is
/// given: of the match, or else of the member who signed in to Slack as this person. That member
/// also comes before a deactivated match, such as the author an import made for someone without an
/// email address.
fn access_member(
    conn: &Connection,
    run: &SlackImport,
    slack_id: &str,
    matched: &User,
) -> Result<Option<i64>> {
    let proven = users::identity_proven(conn, run.slack_workspace_id, slack_id, matched.id)?;
    if proven && !matched.is_deactivated() {
        return Ok(Some(matched.id));
    }
    let connected: Option<i64> = conn
        .query_row(
            "SELECT user_id FROM slack_connections WHERE slack_workspace_id=? AND slack_user_id=?",
            params![run.slack_workspace_id, slack_id],
            |row| row.get(0),
        )
        .optional()?;
    let connected = connected.map_or(Ok(None), |id| User::find_by_id(conn, id))?;
    Ok(connected
        .filter(User::is_active)
        .map(|user| user.id)
        .or(proven.then_some(matched.id)))
}
fn room_access(
    conn: &Connection,
    run: &SlackImport,
    member_ids: &[Value],
    users: &IndexMap<String, User>,
) -> Result<(Vec<i64>, Vec<LeftOut>)> {
    let mut grants = Vec::new();
    let mut left_out: Vec<LeftOut> = Vec::new();
    for slack_id in member_ids.iter().map(string) {
        let Some(user) = users.get(&slack_id) else {
            continue;
        };
        match access_member(conn, run, &slack_id, user)? {
            Some(id) if !grants.contains(&id) => grants.push(id),
            Some(_) => (),
            None => left_out.push(LeftOut {
                slack_id,
                user: user.clone(),
            }),
        }
    }
    left_out.retain(|person| !grants.contains(&person.user.id));
    Ok((grants, left_out))
}
/// Remembered so that a later import of the channel can add these people, and only these: someone
/// removed from the room since stays removed.
fn record_left_out(
    tx: &Tx<'_>,
    run: &SlackImport,
    c: &Value,
    room: &Room,
    left_out: &[LeftOut],
) -> Result<()> {
    for person in left_out {
        users::record(
            tx,
            run,
            LEFT_OUT,
            &format!("{}:{}", string(&c["id"]), person.slack_id),
            "Room",
            room.id,
            false,
        )?;
    }
    Ok(())
}
/// Slack ids left out of this conversation's room that no import has added since.
fn left_out_ids(conn: &Connection, workspace: i64, conversation: &str) -> Result<Vec<String>> {
    let mut statement = conn.prepare_cached(
        "SELECT slack_key FROM slack_import_records r
         WHERE slack_workspace_id=?1 AND slack_kind=?2 AND slack_key>=?3 || ':' AND slack_key<?3 || ';'
           AND NOT EXISTS (SELECT 1 FROM slack_import_records m
                           WHERE m.slack_workspace_id=?1 AND m.slack_kind='membership'
                             AND m.slack_key=r.slack_key)
         ORDER BY id",
    )?;
    let keys = statement
        .query_map(params![workspace, LEFT_OUT, conversation], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(keys
        .iter()
        .map(|key| key[conversation.len() + 1..].to_owned())
        .collect())
}
/// A deactivated author an import added to a room as this Slack person, who has since connected
/// Slack as an active member.
struct InactiveAuthor {
    slack_id: String,
    record_id: i64,
    membership_id: i64,
    user_id: i64,
}
fn inactive_authors(
    conn: &Connection,
    workspace: i64,
    conversation: &str,
) -> Result<Vec<InactiveAuthor>> {
    let mut statement = conn.prepare_cached(
        "SELECT person.slack_key,r.id,m.id,author.id FROM slack_import_records r
         JOIN memberships m ON m.id=r.record_id
         JOIN users author ON author.id=m.user_id AND author.status=1
         JOIN slack_import_records person ON person.record_type='User' AND person.record_id=author.id
           AND person.slack_kind='user' AND person.slack_workspace_id=r.slack_workspace_id
         JOIN slack_connections c ON c.slack_workspace_id=r.slack_workspace_id
           AND c.slack_user_id=person.slack_key
         JOIN users member ON member.id=c.user_id AND member.status=0
         WHERE r.slack_workspace_id=?1 AND r.slack_kind='membership'
           AND r.slack_key>=?2 || ':' AND r.slack_key<?2 || ';'
         ORDER BY r.id",
    )?;
    let authors = statement
        .query_map(params![workspace, conversation], |row| {
            Ok(InactiveAuthor {
                slack_id: row.get(0)?,
                record_id: row.get(1)?,
                membership_id: row.get(2)?,
                user_id: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(authors)
}
/// Takes the deactivated authors out of the room and remembers them as left out, so that the
/// members who connected as them are added like anyone else an import left out.
fn leave_out_inactive_authors(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    conversation: &str,
    room: &Room,
    member_ids: &[Value],
) -> Result<()> {
    for author in inactive_authors(tx.conn(), run.slack_workspace_id, conversation)? {
        if !member_ids.iter().any(|id| string(id) == author.slack_id) {
            continue;
        }
        let Some(membership) =
            Membership::find_by_room_and_user(tx.conn(), room.id, author.user_id)?
                .filter(|membership| membership.id == author.membership_id)
        else {
            continue;
        };
        membership.destroy(tx)?;
        tx.conn().execute(
            "UPDATE OR REPLACE slack_import_records
             SET slack_kind=?,slack_key=?,record_type='Room',record_id=?,created_record=0,updated_at=?
             WHERE id=?",
            params![
                LEFT_OUT,
                format!("{conversation}:{}", author.slack_id),
                room.id,
                tx.now(),
                author.record_id
            ],
        )?;
    }
    Ok(())
}
pub fn has_left_out(conn: &Connection, workspace: i64, conversation: &str) -> Result<bool> {
    Ok(!left_out_ids(conn, workspace, conversation)?.is_empty()
        || !inactive_authors(conn, workspace, conversation)?.is_empty())
}
/// Adds the people an earlier import left out who are still in the Slack channel and can be
/// confirmed now, and returns the ones who still can't be.
pub fn add_left_out(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    conversation: &str,
    room: &Room,
    member_ids: &[Value],
    users: &IndexMap<String, User>,
) -> Result<Vec<LeftOut>> {
    leave_out_inactive_authors(tx, run, conversation, room, member_ids)?;
    let mut left_out = Vec::new();
    for slack_id in left_out_ids(tx.conn(), run.slack_workspace_id, conversation)? {
        let Some(user) = users
            .get(&slack_id)
            .filter(|_| member_ids.iter().any(|id| string(id) == slack_id))
        else {
            continue;
        };
        let key = format!("{conversation}:{slack_id}");
        let member = access_member(tx.conn(), run, &slack_id, user)?;
        if Membership::find_by_room_and_user(tx.conn(), room.id, member.unwrap_or(user.id))?
            .is_some()
        {
            // Someone added them by hand, so the room's members are up to people from here on.
            tx.conn().execute(
                "DELETE FROM slack_import_records
                 WHERE slack_workspace_id=? AND slack_kind=? AND slack_key=?",
                params![run.slack_workspace_id, LEFT_OUT, key],
            )?;
            continue;
        }
        let Some(member) = member else {
            left_out.push(LeftOut {
                slack_id,
                user: user.clone(),
            });
            continue;
        };
        room.grant_to(tx, &[member])?;
        if let Some(added) = Membership::find_by_room_and_user(tx.conn(), room.id, member)? {
            users::record(tx, run, "membership", &key, "Membership", added.id, true)?;
        }
    }
    Ok(left_out)
}
fn record_memberships(
    tx: &Tx<'_>,
    run: &SlackImport,
    c: &Value,
    room: &Room,
    users: &IndexMap<String, User>,
    member_ids: &[Value],
    channel: bool,
) -> Result<()> {
    let members: HashSet<_> = member_ids.iter().map(string).collect();
    // Ruby Hash#invert keeps the last alias in the map's insertion order.
    let slack_by_user: HashMap<_, _> = users.iter().map(|(key, user)| (user.id, key)).collect();
    // Match Rails pluck(:id, :user_id): its covering room/user index orders the
    // mapping rows, including inactive Slack members appended after the active grant.
    let mut q = tx
        .conn()
        .prepare("SELECT id,user_id FROM memberships WHERE room_id=?")?;
    let memberships = q
        .query_map([room.id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(q);
    for (membership_id, user_id) in memberships {
        let key = if channel {
            slack_by_user
                .get(&user_id)
                .filter(|key| members.contains(**key))
                .map_or_else(
                    || format!("{}:user-{}", string(&c["id"]), user_id),
                    |key| format!("{}:{key}", string(&c["id"])),
                )
        } else {
            format!("{}:user-{}", string(&c["id"]), user_id)
        };
        // Rails insert_all ignores an existing unique mapping, unlike record_conversation.
        if users::mapped_id(tx.conn(), run.slack_workspace_id, "membership", &key)?.is_none() {
            users::record(
                tx,
                run,
                "membership",
                &key,
                "Membership",
                membership_id,
                true,
            )?;
        }
    }
    Ok(())
}
fn issue(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    c: &Value,
    level: IssueLevel,
    message: &str,
) -> Result<()> {
    SlackImport::record_issue(
        tx,
        run.id,
        level,
        Some(&format!("channel:{}", string(&c["id"]))),
        message,
    )?;
    Ok(())
}
fn target_room(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    c: &Value,
    id: i64,
    dry: bool,
) -> Result<Target> {
    let Some(room) = alive_channel(tx, id)? else {
        if !dry {
            issue(
                tx,
                run,
                c,
                IssueLevel::Error,
                &format!(
                    "Room target {id} for #{} is not an alive Open or Closed room; skipped",
                    string(&c["name"])
                ),
            )?;
        }
        return Ok(Target::skip("invalid room target"));
    };
    if !dry {
        users::record(
            tx,
            run,
            "conversation",
            &string(&c["id"]),
            "Room",
            room.id,
            false,
        )?;
    }
    Ok(Target::room(Some(room), false))
}
pub fn resolve(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    c: &Value,
    member_ids: &[Value],
    users: &IndexMap<String, User>,
    dry: bool,
) -> Result<Target> {
    let normalized = super::payload::fields(
        c,
        &[
            "id",
            "name",
            "is_im",
            "is_mpim",
            "is_private",
            "is_archived",
            "user",
        ],
    )?;
    let c = &normalized;
    let target = choice(run, &string(&c["id"]));
    if target == Choice::Skip {
        return Ok(Target::skip(if dry {
            "skipped"
        } else {
            "skipped by room target"
        }));
    }
    match conversation_type(c) {
        "im" => {
            let owner = users::run_connection(tx.conn(), run)?;
            let owner_key = owner.map(|c| c.slack_user_id).unwrap_or_default();
            let mut peers: Vec<_> = member_ids
                .iter()
                .map(string)
                .filter(|id| *id != owner_key)
                .collect();
            if peers.is_empty()
                && let Some(peer) = present(&c["user"])
                && peer != owner_key
            {
                peers.push(peer);
            }
            if matches!(target, Choice::Room(_)) && !dry {
                issue(
                    tx,
                    run,
                    c,
                    IssueLevel::Error,
                    "Room targets only apply to channels; this DM keeps its own Direct room",
                )?;
            }
            if peers.is_empty() {
                return if connected_self_dm(c, member_ids, &owner_key) {
                    notes(tx, run, c, dry)
                } else {
                    Ok(Target::skip("DM peer not found"))
                };
            }
            // Import checks mapping before Slackbot; preview checks Slackbot first.
            let peer_users: Vec<_> = peers.iter().filter_map(|id| users.get(id)).collect();
            if dry && peers.iter().any(|id| id == SLACKBOT_ID) {
                return Ok(Target::skip("Slackbot DM"));
            }
            if peer_users.is_empty() {
                return Ok(Target::skip(if dry {
                    "DM peer not found"
                } else {
                    "DM peer is not mapped"
                }));
            }
            if peers.iter().any(|id| id == SLACKBOT_ID) {
                return Ok(Target::skip("Slackbot DM"));
            }
            let mut members = vec![run.user_id];
            for user in peer_users {
                if !members.contains(&user.id) {
                    members.push(user.id);
                }
            }
            if members.len() == 1 {
                return notes(tx, run, c, dry);
            }
            direct(tx, run, c, &members, users, member_ids, dry)
        }
        "mpim" => {
            let members = mapped_members(member_ids, users);
            if members.len() < 2 {
                if !dry {
                    issue(
                        tx,
                        run,
                        c,
                        IssueLevel::Warning,
                        &format!(
                            "Group DM {} has fewer than 2 mapped members; skipped",
                            c["name"]
                                .as_str()
                                .unwrap_or_else(|| c["id"].as_str().unwrap_or(""))
                        ),
                    )?;
                }
                return Ok(Target::skip("too few members"));
            }
            if members.len() <= 10 {
                if matches!(target, Choice::Room(_)) && !dry {
                    issue(
                        tx,
                        run,
                        c,
                        IssueLevel::Error,
                        "Room targets only apply to channels; this group DM keeps its own room",
                    )?;
                }
                direct(tx, run, c, &members, users, member_ids, dry)
            } else if let Choice::Room(id) = target {
                target_room(tx, run, c, id, dry)
            } else {
                if dry {
                    return Ok(Target::room(None, true));
                }
                let mut names: Vec<_> = users
                    .values()
                    .map(|u| u.name.clone())
                    .filter(|n| !n.trim().is_empty())
                    .collect();
                names.sort_by_key(|n| super::payload::downcase(n));
                let name = if names.is_empty() {
                    present(&c["name"]).unwrap_or_else(|| "Group DM".into())
                } else if names.len() <= 4 {
                    names.join(", ")
                } else {
                    format!("{} +{}", names[..3].join(", "), names.len() - 3)
                };
                let name = User::clip(&name, campfire_db::room::NAME_LIMIT);
                let room = Room::create(tx, RoomType::Closed, Some(&name), run.user_id)?;
                let (grants, left_out) = room_access(tx.conn(), run, member_ids, users)?;
                room.grant_to(tx, &grants)?;
                record_memberships(tx, run, c, &room, users, member_ids, false)?;
                record_left_out(tx, run, c, &room, &left_out)?;
                users::record(
                    tx,
                    run,
                    "conversation",
                    &string(&c["id"]),
                    "Room",
                    room.id,
                    true,
                )?;
                Ok(Target::room(Some(room), true).left_out(left_out))
            }
        }
        _ => {
            if let Choice::Room(id) = target {
                return target_room(tx, run, c, id, dry);
            }
            if let Some(room) = merge_room(tx, run, c, &target)? {
                if !dry {
                    users::record(
                        tx,
                        run,
                        "conversation",
                        &string(&c["id"]),
                        "Room",
                        room.id,
                        false,
                    )?;
                }
                return Ok(Target::room(Some(room), false));
            }
            if dry {
                return Ok(Target::room(None, true));
            }
            let name = run.options["channel_names"][string(&c["id"])]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map_or_else(|| channel_name(c), str::to_owned);
            let name = User::clip(&name, campfire_db::room::NAME_LIMIT);
            let room = Room::create(tx, room_type(c), Some(&name), run.user_id)?;
            let members = mapped_members(member_ids, users);
            let (grants, left_out) = if room.open() {
                let mut grants = User::active(tx.conn())?
                    .into_iter()
                    .map(|u| {
                        Ok((
                            u.id,
                            campfire_db::models::agent_access::is_personal_user(tx.conn(), u.id)?,
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?
                    .into_iter()
                    .filter_map(|(id, personal)| (!personal).then_some(id))
                    .collect::<Vec<_>>();
                for member in &members {
                    if !grants.contains(member) {
                        grants.push(*member);
                    }
                }
                (grants, Vec::new())
            } else {
                room_access(tx.conn(), run, member_ids, users)?
            };
            room.grant_to(tx, &grants)?;
            for mut membership in room.memberships(tx.conn())? {
                if truthy(&c["is_archived"])
                    || (room.open() && !members.contains(&membership.user_id))
                {
                    membership.update_involvement(tx, campfire_db::Involvement::Invisible)?;
                }
            }
            users::record(
                tx,
                run,
                "conversation",
                &string(&c["id"]),
                "Room",
                room.id,
                true,
            )?;
            record_memberships(tx, run, c, &room, users, member_ids, true)?;
            record_left_out(tx, run, c, &room, &left_out)?;
            Ok(Target::room(Some(room), true).left_out(left_out))
        }
    }
}
fn notes(tx: &mut Tx<'_>, run: &SlackImport, c: &Value, dry: bool) -> Result<Target> {
    campfire_db::models::agent_access::check_direct_members(tx.conn(), &[run.user_id])?;
    let room = Room::note_to_self_for(tx.conn(), run.user_id)?;
    let created = room.is_none();
    if dry {
        return Ok(Target::notes(room, created));
    }
    let room = match room {
        Some(room) => room,
        None => Room::find_or_create_direct_for(tx, &[run.user_id], run.user_id)?,
    };
    let key = users::notes_key(tx.conn(), run, &string(&c["id"]))?;
    if users::mapped_id(tx.conn(), run.slack_workspace_id, "conversation", &key)?.is_none() {
        users::record(tx, run, "conversation", &key, "Room", room.id, false)?;
    }
    Ok(Target::notes(Some(room), created))
}

fn direct(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    c: &Value,
    members: &[i64],
    users: &IndexMap<String, User>,
    member_ids: &[Value],
    dry: bool,
) -> Result<Target> {
    campfire_db::models::agent_access::check_direct_members(tx.conn(), members)?;
    let room = Room::find_direct_for(tx.conn(), members)?;
    if let Some(room) = room {
        if !dry {
            users::record(
                tx,
                run,
                "conversation",
                &string(&c["id"]),
                "Room",
                room.id,
                false,
            )?;
        }
        return Ok(Target::room(Some(room), false));
    }
    if dry {
        return Ok(Target::room(None, true));
    }
    for (slack_id, user) in users {
        if user.id != run.user_id
            && members.contains(&user.id)
            && !users::identity_proven(tx.conn(), run.slack_workspace_id, slack_id, user.id)?
        {
            issue(
                tx,
                run,
                c,
                IssueLevel::Warning,
                &format!(
                    "Direct message skipped: Smartfire can't confirm that {} is the person in Slack",
                    user.name
                ),
            )?;
            return Ok(Target::skip("DM peer is not confirmed"));
        }
    }
    let room = Room::find_or_create_direct_for(tx, members, run.user_id)?;
    users::record(
        tx,
        run,
        "conversation",
        &string(&c["id"]),
        "Room",
        room.id,
        true,
    )?;
    record_memberships(tx, run, c, &room, users, member_ids, false)?;
    Ok(Target::room(Some(room), true))
}
pub fn dry_users(
    tx: &Tx<'_>,
    run: &SlackImport,
    member_ids: &[Value],
) -> Result<IndexMap<String, User>> {
    let owner = User::find(tx.conn(), run.user_id)?;
    let mapped = users::users_for(tx.conn(), run, member_ids)?;
    let connection = users::run_connection(tx.conn(), run)?;
    let verified_key = if let Some(connection) = &connection
        && (mapped
            .get(&connection.slack_user_id)
            .is_none_or(|user| user.id == owner.id)
            || users::mapped_placeholder(tx.conn(), connection)?.is_some())
    {
        Some(&connection.slack_user_id)
    } else {
        None
    };
    Ok(member_ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let mut user = owner.clone();
            let key = string(id);
            if verified_key != Some(&key)
                && mapped.get(&key).is_none_or(|user| user.id != run.user_id)
            {
                user.id = -(i as i64 + 1);
            }
            user.name.clear();
            (key, user)
        })
        .collect())
}
