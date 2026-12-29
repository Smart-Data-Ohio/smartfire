//! Read-side auth and capability policy from Agent, AgentCredential and AgentGrant.
//! The full agent lifecycle and grant/credential administration remain WS11 work.

use std::sync::LazyLock;

use jiff::SignedDuration;
use rusqlite::params;

use crate::sql::{CachedStatements, exists, query_all, query_one};
use crate::{Agent, ChannelThread, Connection, Result, Room, Timestamp, Tx, User};

pub const CAPABILITIES: [&str; 6] = [
    "read_messages",
    "post_messages",
    "react",
    "external_action",
    "fizzy",
    "dm_anyone",
];
pub const PERSONAL_CAPABILITIES: [&str; 3] = ["read_messages", "post_messages", "react"];

/// SQL expressions here and in capability_sql are supplied by code, never requests.
/// A personal agent is live only while its owner is active and the workspace allows personal
/// agents (`AccountSettings::member_agents_enabled`: off only when stored as JSON `false`).
/// Turning the setting off pauses tokens and grants without rewriting them.
pub fn agent_live(agent: &str) -> String {
    format!(
        "{agent}.suspended_at IS NULL AND EXISTS (SELECT 1 FROM users live_bot WHERE live_bot.id={agent}.user_id AND live_bot.status=0) AND ({agent}.kind!='personal' OR (EXISTS (SELECT 1 FROM users live_owner WHERE live_owner.id={agent}.owner_id AND live_owner.status=0) AND {}))",
        member_agents_enabled_sql()
    )
}

/// SQL for `Account.first.settings.member_agents_enabled()`.
fn member_agents_enabled_sql() -> &'static str {
    "COALESCE((SELECT CASE WHEN json_valid(live_account.settings) THEN json_type(live_account.settings,'$.member_agents_enabled') END FROM accounts live_account ORDER BY live_account.id LIMIT 1),'')!='false'"
}

pub fn legacy_sql(agent: &str) -> String {
    format!(
        "{agent}.kind!='personal' AND NOT EXISTS (SELECT 1 FROM agent_grants legacy_grant WHERE legacy_grant.agent_id={agent}.id)"
    )
}

/// The single capability policy, shared by single, batch and event readers.
/// Workspace membership remains a caller check; personal membership is a boundary here.
pub fn capability_sql(agent: &str, room: &str, cap: &str) -> String {
    capability_policy_sql(agent, room, cap, false)
}

/// Workspace public event history survives room archival. Personal rooms remain live-only.
pub(crate) fn event_capability_sql(agent: &str, room: &str, cap: &str) -> String {
    capability_policy_sql(agent, room, cap, true)
}

pub(super) fn capabilities_sql() -> String {
    CAPABILITIES
        .map(|capability| format!("'{capability}'"))
        .join(",")
}

fn capability_policy_sql(agent: &str, room: &str, cap: &str, event_history: bool) -> String {
    let capabilities = capabilities_sql();
    let workspace_room = format!(
        "({}NOT EXISTS (SELECT 1 FROM rooms policy_deleted WHERE policy_deleted.id=({room}) AND policy_deleted.deleted_at IS NOT NULL))",
        if event_history {
            format!("({cap})='read_messages' OR ")
        } else {
            String::new()
        }
    );
    let personal_room = personal_room_sql("policy_agent.owner_id", "policy_room.id");
    let owner_dm = owner_dm_sql("policy_agent", room);
    let live = agent_live("policy_agent");
    let legacy = legacy_sql("policy_agent");
    format!("EXISTS (SELECT 1 FROM agents policy_agent WHERE policy_agent.id=({agent}) AND ({live}) AND ({cap}) IN ({capabilities}) AND (
        (policy_agent.kind!='personal' AND {workspace_room} AND (
            (({cap}) IN ('read_messages','post_messages','react') AND ({legacy})) OR EXISTS (SELECT 1 FROM agent_grants policy_grant WHERE policy_grant.agent_id=policy_agent.id AND policy_grant.capability=({cap}) AND policy_grant.revoked_at IS NULL AND (policy_grant.room_id IS NULL OR policy_grant.room_id=({room})))) )
        OR (policy_agent.kind='personal' AND ({cap}) IN ('read_messages','post_messages','react') AND EXISTS (
            SELECT 1 FROM rooms policy_room JOIN memberships policy_member ON policy_member.room_id=policy_room.id AND policy_member.user_id=policy_agent.user_id
            WHERE policy_room.id=({room}) AND policy_room.deleted_at IS NULL AND (
                (({personal_room}) AND EXISTS (SELECT 1 FROM agent_grants policy_grant WHERE policy_grant.agent_id=policy_agent.id AND policy_grant.capability=({cap}) AND policy_grant.room_id=policy_room.id AND policy_grant.revoked_at IS NULL))
                OR (policy_room.type='Rooms::Direct' AND ({cap}) IN ('read_messages','post_messages','react') AND policy_agent.owner_id!=policy_agent.user_id AND (SELECT COUNT(*) FROM memberships dm_member WHERE dm_member.room_id=policy_room.id)=2 AND EXISTS (SELECT 1 FROM memberships dm_owner WHERE dm_owner.room_id=policy_room.id AND dm_owner.user_id=policy_agent.owner_id))
            )))
        OR (({cap}) IN ('read_messages','post_messages','react') AND ({owner_dm}) AND (policy_agent.chosen_capabilities IS NULL OR EXISTS (SELECT 1 FROM json_each(policy_agent.chosen_capabilities) chosen WHERE chosen.value=({cap}))))
    ))")
}

/// Owner conversations never join the bot, so they send it no events unless it takes part in a
/// 1:1 (`direct_room_agent`). Removing it from one ends this access there.
pub fn owner_dm_sql(agent: &str, room: &str) -> String {
    let removed = super::direct_room_agent::removed_sql(agent, room);
    format!(
        "{agent}.kind='personal' AND {agent}.owner_id!={agent}.user_id AND NOT {removed} AND EXISTS (SELECT 1 FROM rooms owner_dm JOIN memberships owner_member ON owner_member.room_id=owner_dm.id AND owner_member.user_id={agent}.owner_id WHERE owner_dm.id=({room}) AND owner_dm.type='Rooms::Direct' AND owner_dm.deleted_at IS NULL AND NOT EXISTS (SELECT 1 FROM memberships bot_member WHERE bot_member.room_id=owner_dm.id AND bot_member.user_id={agent}.user_id))"
    )
}

/// The abilities the owner last chose, or `None` before any choice.
pub fn chosen_capabilities(conn: &Connection, agent_id: i64) -> Result<Option<Vec<String>>> {
    let chosen: Option<String> = conn.query_row(
        "SELECT chosen_capabilities FROM agents WHERE id=?",
        [agent_id],
        |row| row.get(0),
    )?;
    chosen
        .map(|chosen| {
            serde_json::from_str::<Vec<String>>(&chosen)
                .map(|mut values| {
                    values.retain(|value| CAPABILITIES.contains(&value.as_str()));
                    values
                })
                .map_err(|e| crate::Error::Other(e.to_string()))
        })
        .transpose()
}

/// Whether an agent may still post here. Its unfinished streams outlive its access.
pub fn may_post(conn: &Connection, agent: &Agent, room: i64, thread: Option<i64>) -> Result<bool> {
    let Some(found) = find_room(conn, agent, room)? else {
        return Ok(false);
    };
    Ok(!agent.paused()
        && found.allows_poster(conn, agent.user_id)?
        && capability_for_agent(conn, agent.id, "post_messages", Some(room))?
        && match thread {
            Some(id) => thread_readable(conn, agent, &ChannelThread::find(conn, id)?)?,
            None => true,
        })
}

pub fn is_owner_dm(conn: &Connection, agent_id: i64, room_id: i64) -> Result<bool> {
    exists(
        conn,
        &format!(
            "SELECT 1 FROM agents a WHERE a.id=?1 AND ({})",
            owner_dm_sql("a", "?2")
        ),
        params![agent_id, room_id],
    )
}

/// The lowest of `room_ids` that is an owner DM.
pub fn first_owner_dm(conn: &Connection, agent_id: i64, room_ids: &[i64]) -> Result<Option<i64>> {
    Ok(conn.query_row(
        &format!(
            "SELECT MIN(wanted.value) FROM agents a JOIN json_each(?2) wanted WHERE a.id=?1 AND ({})",
            owner_dm_sql("a", "wanted.value")
        ),
        params![agent_id, serde_json::json!(room_ids).to_string()],
        |row| row.get(0),
    )?)
}

pub fn find_room(conn: &Connection, agent: &Agent, room_id: i64) -> Result<Option<Room>> {
    if let Some(room) = Room::find_for_user(conn, agent.user_id, room_id)? {
        return Ok(Some(room));
    }
    if is_owner_dm(conn, agent.id, room_id)? {
        return Room::find_by_id(conn, room_id);
    }
    Ok(None)
}

pub fn owner_dms(conn: &Connection, agent_id: i64) -> Result<Vec<Room>> {
    query_all(
        conn,
        &format!(
            "SELECT r.* FROM agents a JOIN memberships m ON m.user_id=a.owner_id JOIN rooms r ON r.id=m.room_id WHERE a.id=? AND r.type='Rooms::Direct' AND ({}) ORDER BY r.id",
            owner_dm_sql("a", "r.id")
        ),
        [agent_id],
        Room::from_row,
    )
}

pub fn thread_readable(conn: &Connection, agent: &Agent, thread: &ChannelThread) -> Result<bool> {
    if thread.readable_by(conn, agent.user_id)? {
        return Ok(true);
    }
    Ok(
        thread.visibility == super::channel_thread::ThreadVisibility::Public
            && is_owner_dm(conn, agent.id, thread.room_id)?
            && match agent.owner_id {
                Some(owner) => thread.readable_by(conn, owner)?,
                None => false,
            },
    )
}

/// A personal grant can name only a live non-direct room its active owner belongs to.
/// This is shared by the grant writer, member room choices, and capability checks.
pub fn personal_room_sql(owner: &str, room: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM rooms grant_room JOIN memberships grant_owner ON grant_owner.room_id=grant_room.id JOIN users grant_user ON grant_user.id=grant_owner.user_id WHERE grant_room.id=({room}) AND grant_room.type!='Rooms::Direct' AND grant_room.deleted_at IS NULL AND grant_owner.user_id=({owner}) AND grant_user.status=0)"
    )
}

pub fn is_personal_user(conn: &Connection, user_id: i64) -> Result<bool> {
    exists(
        conn,
        "SELECT 1 FROM agents WHERE user_id=? AND kind='personal'",
        [user_id],
    )
}

pub fn check_direct_members(conn: &Connection, member_ids: &[i64]) -> Result<()> {
    let members: std::collections::HashSet<_> = member_ids.iter().copied().collect();
    let personal = query_all(
        conn,
        "SELECT user_id,owner_id FROM agents WHERE kind='personal' AND user_id IN (SELECT value FROM json_each(?))",
        [serde_json::json!(member_ids).to_string()],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
    )?;
    for (bot, owner) in personal {
        if members.len() != 2 || owner.is_none_or(|owner| owner == bot || !members.contains(&owner))
        {
            return Err(crate::Error::Other("PersonalAgentDirect".into()));
        }
    }
    Ok(())
}

pub fn capability_for_agent(
    conn: &Connection,
    agent_id: i64,
    capability: &str,
    room_id: Option<i64>,
) -> Result<bool> {
    static SQL: LazyLock<String> =
        LazyLock::new(|| format!("SELECT {}", capability_sql("?1", "?2", "?3")));
    Ok(
        conn.query_row_cached(&SQL, params![agent_id, room_id, capability], |row| {
            row.get(0)
        })?,
    )
}

/// SQL for "`user` can read `room`": anyone who isn't an agent, or an agent with the capability.
fn reads_sql(user: &str, room: &str) -> String {
    format!(
        "(NOT EXISTS (SELECT 1 FROM agents WHERE user_id={user}) OR EXISTS (SELECT 1 FROM agents reader WHERE reader.user_id={user} AND ({})))",
        event_capability_sql("reader.id", room, "'read_messages'")
    )
}

/// Whether a payload for this viewer may carry other people's content from the room. False only
/// for an agent without `read_messages` there; people and bots without an agent row pass, and
/// their membership stays a caller check. Follows the event policy, so a workspace agent keeps
/// its public history of an archived room.
pub fn reads_room(conn: &Connection, user_id: i64, room_id: i64) -> Result<bool> {
    static SQL: LazyLock<String> = LazyLock::new(|| format!("SELECT {}", reads_sql("?1", "?2")));
    Ok(conn.query_row_cached(&SQL, params![user_id, room_id], |row| row.get(0))?)
}

/// The rooms `user_id` belongs to and can read, limited to `among` when given. An agent also
/// belongs to each 1:1 it takes part in, where only the two people hold memberships.
pub fn joined_readable_rooms(
    conn: &Connection,
    user_id: i64,
    among: Option<&[i64]>,
) -> Result<Vec<i64>> {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        format!(
            "SELECT r.id FROM rooms r WHERE r.id IN (
                SELECT m.room_id FROM memberships m WHERE m.user_id=?1
                UNION
                SELECT dra.room_id FROM direct_room_agents dra JOIN agents guest ON guest.id=dra.agent_id
                WHERE guest.user_id=?1 AND ({}))
             AND r.deleted_at IS NULL AND (?2 IS NULL OR r.id IN (SELECT value FROM json_each(?2)))
             AND {} ORDER BY r.id",
            super::direct_room_agent::participating_sql("guest", "dra.room_id"),
            reads_sql("?1", "r.id")
        )
    });
    query_all(
        conn,
        &SQL,
        params![user_id, among.map(|ids| serde_json::json!(ids).to_string())],
        |row| row.get(0),
    )
}

pub fn capabilities_for_agents(
    conn: &Connection,
    capability: &str,
    requests: &[(i64, Option<i64>)],
) -> Result<std::collections::HashMap<(i64, Option<i64>), bool>> {
    Ok(query_all(
        conn, &format!("SELECT json_extract(request.value,'$[0]'),json_extract(request.value,'$[1]'),{} FROM json_each(?1) request", capability_sql("json_extract(request.value,'$[0]')", "json_extract(request.value,'$[1]')", "?2")),
        params![serde_json::json!(requests).to_string(),capability],
        |row| Ok(((row.get(0)?, row.get(1)?), row.get(2)?)))?
    .into_iter()
    .collect())
}

pub fn capabilities_for_user_in_room(
    conn: &Connection,
    user_id: i64,
    room_id: i64,
    capabilities: &[&str],
) -> Result<std::collections::HashMap<String, Option<bool>>> {
    Ok(query_all(
        conn, &format!("SELECT requested.value,CASE WHEN a.id IS NULL THEN NULL ELSE EXISTS (SELECT 1 FROM rooms WHERE id=?2 AND deleted_at IS NULL) AND ({}) END FROM json_each(?1) requested LEFT JOIN agents a ON a.user_id=?3",capability_sql("a.id","?2","requested.value")),
        params![serde_json::json!(capabilities).to_string(),room_id,user_id],
        |row| Ok((row.get(0)?, row.get(1)?)))?
    .into_iter()
    .collect())
}

pub fn capabilities_for_users_in_rooms(
    conn: &Connection,
    users: &[i64],
    rooms: &[i64],
    capability: &str,
) -> Result<std::collections::HashSet<(i64, i64)>> {
    Ok(query_all(
        conn,
        &format!("SELECT a.user_id,r.id FROM agents a CROSS JOIN rooms r WHERE a.user_id IN (SELECT value FROM json_each(?1)) AND r.id IN (SELECT value FROM json_each(?2)) AND r.deleted_at IS NULL AND ({})",capability_sql("a.id","r.id","?3")
        ),params![serde_json::json!(users).to_string(),serde_json::json!(rooms).to_string(),capability],
        |row| Ok((row.get(0)?,row.get(1)?)))?.into_iter().collect())
}

pub fn has_capability_anywhere(conn: &Connection, agent_id: i64, capability: &str) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT ({}) OR EXISTS (SELECT 1 FROM rooms anywhere_room WHERE ({}))",
            capability_sql("?1", "NULL", "?2"),
            capability_sql("?1", "anywhere_room.id", "?2")
        ),
        params![agent_id, capability],
        |row| row.get(0),
    )?)
}

/// Whether any room could send the agent events. Only the rooms it could be are checked: those a
/// workspace agent was granted, those a personal one is in, and the 1:1s it takes part in (an
/// owner DM it is neither in nor part of sends none).
pub fn receives_events(conn: &Connection, agent_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        &format!(
            "SELECT ({}) OR EXISTS (SELECT 1 FROM (
                SELECT granted.room_id FROM agents a JOIN agent_grants granted ON granted.agent_id=a.id
                WHERE a.id=?1 AND a.kind!='personal' AND granted.capability='read_messages' AND granted.revoked_at IS NULL AND granted.room_id IS NOT NULL
                UNION ALL
                SELECT member.room_id FROM agents a JOIN memberships member ON member.user_id=a.user_id
                WHERE a.id=?1 AND a.kind='personal'
                UNION ALL
                SELECT dra.room_id FROM direct_room_agents dra JOIN agents a ON a.id=dra.agent_id
                WHERE a.id=?1 AND ({})
             ) event_room WHERE ({}))",
            capability_sql("?1", "NULL", "'read_messages'"),
            super::direct_room_agent::participating_sql("a", "dra.room_id"),
            capability_sql("?1", "event_room.room_id", "'read_messages'")
        ),
        [agent_id],
        |row| row.get(0),
    )?)
}

/// AgentCredential.authenticate plus Agent#active?, record_use! and touch_last_seen!.
/// Both activity stamps use conditional updates (Rails update_all, without callbacks).
#[derive(Debug, Clone)]
pub struct AuthenticatedAgent {
    pub user: User,
    pub agent_id: i64,
    pub credential_id: i64,
    pub oauth: bool,
    pub paused: bool,
}

pub fn authenticate(tx: &Tx<'_>, secret: &str, ip: &str) -> Result<Option<User>> {
    Ok(authenticate_identity(tx, secret, ip)?.map(|identity| identity.user))
}
/// Request identity for the REST/MCP callers; the credential policy also works independently
/// of an Agent's activity, as AgentCredential.authenticate does in Rails.
pub fn authenticate_identity(
    tx: &Tx<'_>,
    secret: &str,
    ip: &str,
) -> Result<Option<AuthenticatedAgent>> {
    let identity = verify_identity(tx.conn(), secret, tx.now(), &tx.env().default_url_origin)?;
    if let Some(identity) = &identity {
        record_identity_use(tx, identity, ip)?;
    }
    Ok(identity)
}

/// The activity stamps of one authenticated request, for an identity [`verify_identity`] found.
pub fn record_identity_use(tx: &Tx<'_>, identity: &AuthenticatedAgent, ip: &str) -> Result<()> {
    super::agent_credential::AgentCredential::stamp_use(tx, identity.credential_id, Some(ip))?;
    let now = tx.now();
    let cutoff = now.ago(SignedDuration::from_mins(1));
    tx.conn().execute_cached(
        "UPDATE agents SET last_seen_at=? WHERE id=? AND (last_seen_at IS NULL OR last_seen_at<=?)",
        params![now, identity.agent_id, cutoff],
    )?;
    Ok(())
}

/// The identity behind a credential, without recording its use: for the request's before-action,
/// which records it once, and to recheck the current policy inside a later write.
pub fn verify_identity(
    conn: &Connection,
    secret: &str,
    now: Timestamp,
    app_url: &str,
) -> Result<Option<AuthenticatedAgent>> {
    let Some((credential, oauth)) = credential_for_secret(conn, secret, now, app_url)? else {
        return Ok(None);
    };
    identity_for_credential(conn, &credential, oauth)
}
fn credential_for_secret(
    conn: &Connection,
    secret: &str,
    now: Timestamp,
    app_url: &str,
) -> Result<Option<(super::agent_credential::AgentCredential, bool)>> {
    if let Some(credential) =
        super::agent_credential::AgentCredential::authenticate(conn, secret, now)?
    {
        return Ok(Some((credential, false)));
    }
    Ok(
        super::oauth::OAuthToken::authenticate(conn, secret, now, app_url)?
            .map(|credential| (credential, true)),
    )
}
/// A personal agent reads its owner's DMs, so only a credential its owner issued speaks for it.
fn identity_for_credential(
    conn: &Connection,
    credential: &super::agent_credential::AgentCredential,
    oauth: bool,
) -> Result<Option<AuthenticatedAgent>> {
    static SQL: LazyLock<String> = LazyLock::new(|| {
        format!(
            "SELECT a.user_id,a.paused_at IS NOT NULL FROM agents a WHERE a.id=?1 AND (?2=0 OR a.kind='personal') AND (a.kind!='personal' OR a.owner_id=?3) AND ({})",
            agent_live("a")
        )
    });
    let agent_id = credential.agent_id;
    let identity = query_one(
        conn,
        &SQL,
        params![agent_id, oauth, credential.created_by_id],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?)),
    )?;
    let Some((user_id, paused)) = identity else {
        return Ok(None);
    };
    let Some(user) = User::find_by_id(conn, user_id)?.filter(User::is_active) else {
        return Ok(None);
    };
    Ok(Some(AuthenticatedAgent {
        user,
        agent_id,
        credential_id: credential.id,
        oauth,
        paused,
    }))
}

/// None for a legacy bot without an Agent row. A revoked grant still disables the legacy
/// fallback; workspace-wide and room-scoped active grants both count. No policy cache.
pub fn capability_for_user(
    conn: &Connection,
    user_id: i64,
    capability: &str,
    room_id: i64,
) -> Result<Option<bool>> {
    let agent = query_one(
        conn,
        "SELECT id FROM agents WHERE user_id=? LIMIT 1",
        [user_id],
        |r| r.get::<_, i64>(0),
    )?;
    let Some(agent) = agent else {
        return Ok(None);
    };
    if !exists(
        conn,
        "SELECT 1 FROM rooms WHERE id=? AND deleted_at IS NULL",
        [room_id],
    )? {
        return Ok(Some(false));
    }
    Ok(Some(capability_for_agent(
        conn,
        agent,
        capability,
        Some(room_id),
    )?))
}

/// Agent#ensure_webhook_signing_secret!, shared by every agent payload type.
pub fn ensure_webhook_signing_secret(
    tx: &Tx<'_>,
    encryption: &rails_compat::ar_encryption::ArEncryption,
    agent_id: i64,
) -> Result<String> {
    let encrypted: Option<String> = tx.conn().query_row_cached(
        "SELECT webhook_signing_secret FROM agents WHERE id = ?",
        [agent_id],
        |row| row.get(0),
    )?;
    if let Some(encrypted) = encrypted {
        let secret = encryption
            .decrypt(&encrypted)
            .map_err(|error| crate::Error::Other(error.to_string()))?;
        if !campfire_richtext::ruby::is_blank(&secret) {
            return Ok(secret);
        }
    }
    reset_webhook_signing_secret(tx, encryption, agent_id)
}

/// `reset_webhook_signing_secret!`: the writer's BEGIN IMMEDIATE is the
/// SQLite row lock. Refuse an unprotected after-commit write.
pub fn reset_webhook_signing_secret(
    tx: &Tx<'_>,
    encryption: &rails_compat::ar_encryption::ArEncryption,
    agent_id: i64,
) -> Result<String> {
    if !tx.in_transaction() {
        return Err(crate::Error::Other(
            "agent signing secret reset requires the writer transaction".into(),
        ));
    }
    let (secret, encrypted) = super::webhook::new_signing_secret(encryption);
    let previous: Timestamp = tx.conn().query_row(
        "SELECT updated_at FROM agents WHERE id=?",
        [agent_id],
        |row| row.get(0),
    )?;
    let revision = tx.revision_after(previous);
    tx.conn().execute_cached(
        "UPDATE agents SET webhook_signing_secret = ?, updated_at = ? WHERE id = ?",
        params![encrypted, revision, agent_id],
    )?;
    Ok(secret)
}
