//! Workspace-wide Slack author mapping (`app/models/slack/user_mapper.rb`).
use std::collections::{HashMap, HashSet};

use super::runner::{present, string, truthy};
use campfire_db::audit_log::Context;
use campfire_db::models::slack::SlackConnection;
use campfire_db::models::slack_import::{IssueLevel, SlackImport};
use campfire_db::user::email_addresses::{
    EmailAddress, ExternalEmailMatch, match_external_addresses, normalize,
};
use campfire_db::user::slack_placeholder::{
    audit_claim, claim_slack_placeholder, has_running_slack_import, is_unclaimed_slack_placeholder,
};
use campfire_db::{CachedStatements, Connection, Error, NewUser, Result, Room, Tx, User};
use indexmap::{IndexMap, IndexSet};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

pub const SLACKBOT_ID: &str = "USLACKBOT";

pub fn mapped_id(conn: &Connection, workspace: i64, kind: &str, key: &str) -> Result<Option<i64>> {
    Ok(conn.query_row("SELECT record_id FROM slack_import_records WHERE slack_workspace_id=? AND slack_kind=? AND slack_key=?",
        params![workspace,kind,key],|r|r.get(0)).optional()?)
}

/// Whether something other than an importing member's choice says this Slack person is this
/// member: their own Slack sign-in, the account an import created for them, or their Slack
/// address when the member is known to own it.
pub fn identity_proven(
    conn: &Connection,
    workspace: i64,
    slack_id: &str,
    user_id: i64,
) -> Result<bool> {
    let linked: bool = conn.query_row_cached(
        "SELECT EXISTS(SELECT 1 FROM slack_connections
                       WHERE slack_workspace_id=?1 AND slack_user_id=?2 AND user_id=?3)
             OR EXISTS(SELECT 1 FROM slack_import_records
                       WHERE slack_workspace_id=?1 AND slack_kind='user' AND slack_key=?2
                         AND record_type='User' AND record_id=?3 AND created_record=1)",
        params![workspace, slack_id, user_id],
        |row| row.get(0),
    )?;
    if linked {
        return Ok(true);
    }
    let email: Option<String> = conn
        .query_row_cached(
            "SELECT email FROM slack_workspace_users
             WHERE slack_workspace_id=? AND slack_user_id=? AND NOT is_bot AND NOT is_deleted",
            params![workspace, slack_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    match email {
        Some(email) => EmailAddress::ownership_proven(conn, user_id, &email),
        None => Ok(false),
    }
}

/// The member an import may give this Slack person's history to: the last address match that is
/// proven theirs, or the member who signed in to Slack as this person. Once that member's account
/// is deactivated, the person gets a new one to claim instead.
fn proven_match(
    conn: &Connection,
    address: Option<&str>,
    matches: &HashMap<String, ExternalEmailMatch>,
    connected: Option<i64>,
) -> Result<Option<User>> {
    if let Some(address) = address
        && let Some(ExternalEmailMatch::Existing(users)) = matches.get(address)
    {
        for user in users.iter().rev() {
            if EmailAddress::ownership_proven(conn, user.id, address)? {
                return Ok(Some(user.clone()));
            }
        }
    }
    let connected = connected.map_or(Ok(None), |id| User::find_by_id(conn, id))?;
    Ok(connected.filter(|user| !user.is_deactivated()))
}

/// The members who signed in to Slack, by the Slack user they signed in as.
fn connected_members(conn: &Connection, workspace: i64) -> Result<HashMap<String, i64>> {
    Ok(conn
        .prepare_cached(
            "SELECT slack_user_id, user_id FROM slack_connections WHERE slack_workspace_id=?",
        )?
        .query_map([workspace], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn run_connection(
    conn: &Connection,
    run: &SlackImport,
) -> Result<Option<SlackConnection>> {
    Ok(run
        .slack_connection_id
        .map(|id| SlackConnection::find(conn, id))
        .transpose()?
        .flatten()
        .filter(|connection| {
            connection.user_id == run.user_id
                && connection.slack_workspace_id == run.slack_workspace_id
        }))
}

pub(crate) fn mapped_placeholder(
    conn: &Connection,
    connection: &SlackConnection,
) -> Result<Option<User>> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT record_id FROM slack_import_records
             WHERE slack_workspace_id = ? AND slack_kind = 'user' AND slack_key = ?
               AND record_type = 'User' AND record_id != ?",
            params![
                connection.slack_workspace_id,
                connection.slack_user_id,
                connection.user_id
            ],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = id
        && is_unclaimed_slack_placeholder(conn, id)?
    {
        return User::find_by_id(conn, id);
    }
    Ok(None)
}

pub(crate) fn claim_for_import(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    owner: &User,
    placeholder: &User,
) -> Result<()> {
    if has_running_slack_import(tx.conn(), Some(run.id))? {
        return Err(Error::Other(
            "Another Slack import is active. Retry this import after it finishes.".into(),
        ));
    }
    claim_slack_placeholder(tx, owner, placeholder)?;
    audit_claim(tx, owner, placeholder.id, &Context::default())
}

pub fn notes_owner(conn: &Connection, room: &Room) -> Result<Option<i64>> {
    if room.direct() {
        let members = room.user_ids(conn)?;
        if let [owner] = members.as_slice()
            && Room::is_note_to_self_of(conn, room.id, *owner)?
        {
            return Ok(Some(*owner));
        }
    }
    Ok(None)
}

pub fn notes_key(conn: &Connection, run: &SlackImport, conversation: &str) -> Result<String> {
    let scoped = format!("notes:{}:{conversation}", run.user_id);
    let Some(room) = Room::note_to_self_for(conn, run.user_id)? else {
        return Ok(scoped);
    };
    for key in [scoped.as_str(), conversation] {
        if mapped_id(conn, run.slack_workspace_id, "conversation", key)? == Some(room.id)
            || conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM slack_import_records r JOIN messages m ON m.id=r.record_id WHERE r.slack_workspace_id=? AND r.slack_kind='message' AND r.slack_key>=? AND r.slack_key<? AND m.room_id=?)",
                params![run.slack_workspace_id, format!("{key}:"), format!("{key};"), room.id],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(key.to_owned());
        }
    }
    Ok(scoped)
}

pub fn conversation_key(
    conn: &Connection,
    run: &SlackImport,
    room: &Room,
    conversation: &str,
) -> Result<String> {
    if notes_owner(conn, room)?.is_some_and(|owner| owner != run.user_id) {
        return Err(campfire_db::Error::Other(
            "Slack import target is another person's notes".into(),
        ));
    }
    if Room::is_note_to_self_of(conn, room.id, run.user_id)? {
        notes_key(conn, run, conversation)
    } else {
        Ok(conversation.to_owned())
    }
}
pub fn record(
    tx: &Tx<'_>,
    run: &SlackImport,
    kind: &str,
    key: &str,
    record_type: &str,
    id: i64,
    created: bool,
) -> Result<()> {
    tx.conn().execute("INSERT INTO slack_import_records (slack_workspace_id,slack_import_id,slack_kind,slack_key,record_type,record_id,created_record,created_at,updated_at) VALUES (?,?,?,?,?,?,?,?,?)",
        params![run.slack_workspace_id,run.id,kind,key,record_type,id,created,tx.now(),tx.now()])?;
    Ok(())
}
pub fn users_for(
    conn: &Connection,
    run: &SlackImport,
    ids: &[Value],
) -> Result<IndexMap<String, User>> {
    let ids: IndexSet<_> = ids
        .iter()
        .map(string)
        .filter(|id| !id.trim().is_empty())
        .collect();
    let mut users = IndexMap::new();
    if ids.is_empty() {
        return Ok(users);
    }
    let (sql, bindings) = users_query(run.slack_workspace_id, &ids);
    let mut statement = conn.prepare(&sql)?;
    let mappings = statement
        .query_map(rusqlite::params_from_iter(bindings), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (key, id) in mappings {
        if let Some(user) = User::find_by_id(conn, id)? {
            users.insert(key, user);
        }
    }
    Ok(users)
}

pub fn users_query(
    workspace: i64,
    ids: &IndexSet<String>,
) -> (String, Vec<rusqlite::types::Value>) {
    records_query(
        workspace,
        ids,
        r#""slack_import_records"."slack_key", "slack_import_records"."record_id""#,
    )
}

fn records_query(
    workspace: i64,
    ids: &IndexSet<String>,
    columns: &str,
) -> (String, Vec<rusqlite::types::Value>) {
    use rusqlite::types::Value as SqlValue;

    // UserMapper#records_for, with the pinned SQLite adapter's 999-bind limit.
    // Rails inlines the entire relation above that limit. The SQL shape matters:
    // after ANALYZE, large IN lists can scan rows instead of the identity index.
    let bound = ids.len() + 2 <= 999;
    let (workspace, kind, bindings, values) = if bound {
        let mut bindings = vec![SqlValue::Integer(workspace), SqlValue::Text("user".into())];
        bindings.extend(ids.iter().cloned().map(SqlValue::Text));
        (
            "?".to_owned(),
            "?".to_owned(),
            bindings,
            vec!["?".to_owned(); ids.len()],
        )
    } else {
        // SQLite3::Database.quote doubles single quotes; backslashes stay literal.
        let values = ids
            .iter()
            .map(|id| format!("'{}'", id.replace('\'', "''")))
            .collect();
        (
            workspace.to_string(),
            "'user'".to_owned(),
            Vec::new(),
            values,
        )
    };
    let predicate = if values.len() == 1 {
        format!("= {}", values[0])
    } else {
        format!("IN ({})", values.join(", "))
    };
    let sql = format!(
        r#"SELECT {columns} FROM "slack_import_records" WHERE "slack_import_records"."slack_workspace_id" = {workspace} AND "slack_import_records"."slack_kind" = {kind} AND "slack_import_records"."slack_key" {predicate}"#
    );
    (sql, bindings)
}

fn existing_keys(conn: &Connection, workspace: i64, members: &[Value]) -> Result<HashSet<String>> {
    let ids: IndexSet<_> = members
        .iter()
        .filter(|member| truthy(&member["id"]))
        .map(|member| string(&member["id"]))
        .collect();
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let (sql, bindings) = records_query(workspace, &ids, r#""slack_import_records"."slack_key""#);
    Ok(conn
        .prepare(&sql)?
        .query_map(rusqlite::params_from_iter(bindings), |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn matchable_users(
    conn: &Connection,
    members: &[&Value],
) -> Result<HashMap<String, ExternalEmailMatch>> {
    // Rails deduplicates the original emails before String#downcase, and indexes
    // users in id order so the last matching user wins, including deactivated rows.
    let emails: IndexSet<_> = members
        .iter()
        .filter(|member| !placeholder_only(member))
        .filter_map(|member| email(member))
        .collect();
    let addresses: Vec<_> = emails.iter().map(String::as_str).collect();
    match_external_addresses(conn, &addresses, super::payload::downcase)
}

pub fn ensure_author(tx: &mut Tx<'_>, run: &SlackImport, key: &str) -> Result<User> {
    if let Some(id) = mapped_id(tx.conn(), run.slack_workspace_id, "user", key)?
        && let Some(user) = User::find_by_id(tx.conn(), id)?
    {
        return Ok(user);
    }
    placeholder(tx, run, key, "Unknown Slack user")
}
pub fn bot_user(tx: &mut Tx<'_>, run: &SlackImport, message: &Value) -> Result<User> {
    let key = bot_key(message);
    if let Some(id) = mapped_id(tx.conn(), run.slack_workspace_id, "user", &key)?
        && let Some(user) = User::find_by_id(tx.conn(), id)?
    {
        return Ok(user);
    }
    placeholder(
        tx,
        run,
        &key,
        present(&message["username"])
            .as_deref()
            .unwrap_or("Slack bot"),
    )
}
fn placeholder(tx: &mut Tx<'_>, run: &SlackImport, key: &str, name: &str) -> Result<User> {
    let user = User::create_slack_placeholder(
        tx,
        NewUser {
            name: User::clip(name, campfire_db::user::NAME_LIMIT),
            ..Default::default()
        },
        false,
        None,
        false,
    )?;
    record(tx, run, "user", key, "User", user.id, true)?;
    Ok(user)
}
pub fn bot_key(message: &Value) -> String {
    present(&message["bot_id"]).map_or_else(
        || {
            format!(
                "botname:{}",
                present(&message["username"])
                    .as_deref()
                    .unwrap_or("unknown")
            )
        },
        |id| format!("bot:{id}"),
    )
}
pub fn display_name(member: &Value) -> Option<String> {
    [
        &member["profile"]["real_name"],
        &member["profile"]["display_name"],
        &member["real_name"],
        &member["name"],
    ]
    .into_iter()
    .find_map(present)
}
fn member_name(member: &Value) -> String {
    display_name(member).unwrap_or_else(|| "Slack user".into())
}
fn bot_like(member: &Value) -> bool {
    member["id"] == SLACKBOT_ID || truthy(&member["is_bot"]) || truthy(&member["is_app_user"])
}
fn placeholder_only(member: &Value) -> bool {
    bot_like(member)
        || ["deleted", "is_restricted", "is_ultra_restricted"]
            .iter()
            .any(|key| truthy(&member[*key]))
}
fn email(member: &Value) -> Option<String> {
    present(&member["profile"]["email"])
        .or_else(|| present(&member["email"]))
        .map(|s| {
            s.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\0')
                .to_owned()
        })
}

pub fn map_page(
    tx: &mut Tx<'_>,
    run: &SlackImport,
    members: &Value,
    dry: bool,
    allowed_domains: &HashSet<String>,
) -> Result<Value> {
    let mut delta = json!({"matched":0,"placeholders":0,"deactivated":0,"bots":0,"total":0});
    let members = super::payload::array(members);
    if members.is_empty() {
        return Ok(delta);
    }
    for member in &members {
        super::payload::at(member, "id")?;
    }
    // Load existing mappings and matches once for the page, before creating any placeholder.
    let known = existing_keys(tx.conn(), run.slack_workspace_id, &members)?;
    // Rails excludes already mapped identities before looking up profile emails. Dry
    // previews also inspect blank-id rows while building their email index; real imports
    // discard those rows first.
    for member in &members {
        if known.contains(&string(&member["id"]))
            || (!dry && present(&member["id"]).is_none())
            || placeholder_only(member)
        {
            continue;
        }
        if member.is_string() {
            return Err(super::payload::no_method("dig", member).into());
        }
        if let Some(profile) = member.get("profile").filter(|p| !p.is_null())
            && !profile.is_object()
        {
            return Err(if profile.is_array() {
                super::payload::type_error()
            } else {
                super::payload::Error {
                    class: "TypeError",
                    message: format!(
                        "{} does not have #dig method",
                        match profile {
                            Value::Bool(false) => "FalseClass",
                            Value::Bool(true) => "TrueClass",
                            Value::String(_) => "String",
                            Value::Number(n) if n.is_f64() => "Float",
                            _ => "Integer",
                        }
                    ),
                }
            }
            .into());
        }
    }
    let fresh: Vec<_> = members
        .iter()
        .filter(|m| present(&m["id"]).is_some() && !known.contains(&string(&m["id"])))
        .collect();
    let candidates: Vec<_> = members
        .iter()
        .filter(|member| {
            !known.contains(&string(&member["id"])) && (dry || present(&member["id"]).is_some())
        })
        .collect();
    let connection = run_connection(tx.conn(), run)?;
    let owner = connection
        .as_ref()
        .map(|c| User::find_by_id(tx.conn(), c.user_id))
        .transpose()?
        .flatten();
    if let (Some(connection), Some(owner)) = (&connection, &owner)
        && known.contains(&connection.slack_user_id)
        && let Some(placeholder) = mapped_placeholder(tx.conn(), connection)?
    {
        if !dry {
            claim_for_import(tx, run, owner, &placeholder)?;
        }
        delta["matched"] = json!(1);
        delta["total"] = json!(1);
    }
    let email_index = matchable_users(tx.conn(), &candidates)?;
    let connected = connected_members(tx.conn(), run.slack_workspace_id)?;
    let mut new_claims = HashSet::new();
    for member in fresh {
        let key = string(&member["id"]);
        let name = member_name(member);
        let mut email = email(member);
        let mut unconfirmed = false;
        let (bucket, existing) = if connection.as_ref().is_some_and(|c| c.slack_user_id == key)
            && owner.is_some()
        {
            ("matched", owner.clone())
        } else if !placeholder_only(member)
            && let Some(user) = proven_match(
                tx.conn(),
                email.as_deref(),
                &email_index,
                connected.get(&key).copied(),
            )?
        {
            ("matched", Some(user))
        } else if bot_like(member) {
            ("bots", None)
        } else if placeholder_only(member) || email.as_ref().is_none_or(|s| s.trim().is_empty()) {
            ("deactivated", None)
        } else {
            let address = email.as_deref().expect("nonempty email");
            match email_index.get(address) {
                Some(ExternalEmailMatch::Existing(_)) => {
                    // The member keeps the address, so the placeholder goes without it.
                    unconfirmed = true;
                    email = None;
                    ("placeholders", None)
                }
                Some(ExternalEmailMatch::Taken) => return Err(email_in_use(&key)),
                None if new_claims.insert(normalize(address)) => ("placeholders", None),
                None => return Err(email_in_use(&key)),
            }
        };
        if !dry {
            let created = existing.is_none();
            let user = if let Some(user) = existing {
                user
            } else {
                let active = bucket == "placeholders";
                let name = if key == SLACKBOT_ID {
                    "Slackbot".to_owned()
                } else {
                    name.clone()
                };
                let domain = super::payload::downcase(
                    email
                        .as_ref()
                        .and_then(|s| s.rsplit('@').next())
                        .unwrap_or("")
                        .trim(),
                );
                User::create_slack_placeholder(
                    tx,
                    NewUser {
                        name: User::clip(&name, campfire_db::user::NAME_LIMIT),
                        email_address: active.then(|| email.clone()).flatten(),
                        bio: active
                            .then(|| present(&member["profile"]["title"]))
                            .flatten()
                            .map(|title| User::clip(&title, campfire_db::user::BIO_LIMIT)),
                        ..Default::default()
                    },
                    active,
                    present(&member["tz"]).as_deref(),
                    active && allowed_domains.contains(&domain),
                )?
            };
            record(tx, run, "user", &key, "User", user.id, created)?;
            if unconfirmed {
                SlackImport::record_issue(
                    tx,
                    run.id,
                    IssueLevel::Warning,
                    Some(&format!("user:{key}")),
                    &format!(
                        "Slack user {name} was not matched because a member uses the same email address without having confirmed it; imported as a separate account. The person can claim it by connecting Slack"
                    ),
                )?;
            }
            if bucket == "deactivated"
                && !placeholder_only(member)
                && email.as_ref().is_none_or(|s| s.trim().is_empty())
            {
                SlackImport::record_issue(
                    tx,
                    run.id,
                    IssueLevel::Warning,
                    Some(&format!("user:{key}")),
                    &format!("Slack user {name} has no email address; imported as deactivated"),
                )?;
            }
        }
        super::runner::add(&mut delta[bucket], 1);
        super::runner::add(&mut delta["total"], 1);
    }
    Ok(delta)
}

fn email_in_use(key: &str) -> Error {
    Error::Other(format!(
        "Slack user {key}'s email address is already in use"
    ))
}

/// The author for a Slack person a personal import can't tie to a member. Slack lets people pick
/// their own display name, so the label says where the name comes from. Earlier imports left
/// unlabeled authors under `historical:` keys, which stay as they are.
pub fn import_author(tx: &mut Tx<'_>, run: &SlackImport, key: &str) -> Result<User> {
    if run.kind != "personal" || run.options["modal_workflow"] != true {
        return ensure_author(tx, run, key);
    }
    let history_key = format!("historical-labeled:{key}");
    if let Some(id) = mapped_id(tx.conn(), run.slack_workspace_id, "user", &history_key)?
        && let Some(user) = User::find_by_id(tx.conn(), id)?
    {
        return Ok(user);
    }
    let name: Option<String> = tx.conn().query_row(
        "SELECT display_name FROM slack_workspace_users WHERE slack_workspace_id=? AND slack_user_id=?",
        params![run.slack_workspace_id, key], |row| row.get(0),
    ).optional()?;
    const LABEL: &str = " (Slack)";
    let name = User::clip(
        name.as_deref().unwrap_or("Slack user"),
        campfire_db::user::NAME_LIMIT - LABEL.len(),
    );
    placeholder(tx, run, &history_key, &format!("{name}{LABEL}"))
}
