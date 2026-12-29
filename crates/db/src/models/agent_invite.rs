use super::personal_agents::{self, Access};
use crate::sql::{query_all, query_one};
use crate::{
    Account, Agent, Connection, Error, Errors, NewUser, Result, Timestamp, Tx, User, WakePolicy,
};
use rand::RngCore;
use rusqlite::{Row, params};
use std::collections::HashSet;

pub struct Defaults {
    pub label: Option<String>,
    pub wake_policy: WakePolicy,
    pub listen_to_everyone: bool,
    pub room_ids: Vec<i64>,
    pub capabilities: Vec<String>,
    pub max_uses: Option<i64>,
    pub expires_at: Option<Timestamp>,
}

pub struct Invite {
    pub id: i64,
    pub owner_id: i64,
    pub defaults: Defaults,
    pub uses_count: i64,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

fn missing() -> Error {
    Error::RecordNotFound("AgentInvite")
}

fn list<T: serde::de::DeserializeOwned>(row: &Row<'_>, key: &str) -> rusqlite::Result<Vec<T>> {
    let index = row.as_ref().column_index(key)?;
    serde_json::from_str(&row.get::<_, String>(index)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(e))
    })
}

impl Invite {
    fn row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get("id")?,
            owner_id: r.get("owner_id")?,
            defaults: Defaults {
                label: r.get("label")?,
                wake_policy: r.get("wake_policy")?,
                listen_to_everyone: r.get("listen_to_everyone")?,
                room_ids: list(r, "default_room_ids_json")?,
                capabilities: list(r, "default_capabilities_json")?,
                max_uses: r.get("max_uses")?,
                expires_at: r.get("expires_at")?,
            },
            uses_count: r.get("uses_count")?,
            revoked_at: r.get("revoked_at")?,
            created_at: r.get("created_at")?,
        })
    }

    pub fn for_owner(conn: &Connection, owner: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            "SELECT * FROM agent_invites WHERE owner_id=? ORDER BY id DESC",
            [owner],
            Self::row,
        )
    }

    pub fn create(tx: &Tx<'_>, owner: i64, mut d: Defaults) -> Result<(Self, String)> {
        User::find_by_id(tx.conn(), owner)?
            .filter(|u| u.is_active() && !u.is_bot())
            .ok_or_else(missing)?;
        d.room_ids.sort_unstable();
        d.room_ids.dedup();
        d.capabilities.sort();
        d.capabilities.dedup();
        Access::new(d.room_ids.clone(), d.capabilities.clone())?;
        let grantable = grantable(tx.conn(), owner)?;
        let mut errors = Errors::default();
        if d.room_ids.iter().any(|id| !grantable.contains(id)) {
            errors.add("room_ids", "must be non-direct rooms you belong to");
        }
        if d.max_uses.is_some_and(|n| n <= 0) {
            errors.add("max_uses", "must be positive");
        }
        if d.expires_at.is_some_and(|at| at <= tx.now()) {
            errors.add("expires_at", "must be in the future");
        }
        if d.label
            .as_ref()
            .is_some_and(|s| s.chars().count() > 100 || s.chars().any(char::is_control))
        {
            errors.add("label", "must be at most 100 printable characters");
        }
        errors.into_result()?;
        let mut bytes = [0; 32];
        rand::rng().fill_bytes(&mut bytes);
        let code = hex::encode(bytes);
        let invite = tx.conn().query_row(
            "INSERT INTO agent_invites(owner_id,code_digest,label,wake_policy,listen_to_everyone,
              default_room_ids_json,default_capabilities_json,max_uses,expires_at,created_at,updated_at)
             VALUES (?,?,?,?,?,?,?,?,?,?,?) RETURNING *",
            params![
                owner, crate::user::digest_bot_token(&code), d.label, d.wake_policy,
                d.listen_to_everyone, serde_json::json!(d.room_ids).to_string(),
                serde_json::json!(d.capabilities).to_string(), d.max_uses, d.expires_at,
                tx.now(), tx.now()
            ],
            Self::row,
        )?;
        Ok((invite, code))
    }

    /// Revokes the owner's invite. Answers it unless it was revoked already.
    pub fn revoke(tx: &Tx<'_>, owner: i64, id: i64) -> Result<Option<Self>> {
        let invite = query_one(
            tx.conn(),
            "SELECT * FROM agent_invites WHERE id=? AND owner_id=?",
            [id, owner],
            Self::row,
        )?
        .ok_or_else(missing)?;
        if invite.revoked_at.is_some() {
            return Ok(None);
        }
        tx.conn().execute(
            "UPDATE agent_invites SET revoked_at=?1,updated_at=?1 WHERE id=?2",
            params![tx.now(), id],
        )?;
        Ok(Some(invite))
    }

    pub fn active(conn: &Connection, code: &str, now: Timestamp) -> Result<Self> {
        let invite = query_one(
            conn,
            "SELECT i.* FROM agent_invites i JOIN users u ON u.id=i.owner_id
            WHERE code_digest=?1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?2)
            AND u.status=0 AND u.role IN (0,1)",
            params![crate::user::digest_bot_token(code), now],
            Self::row,
        )?
        .ok_or_else(missing)?;
        if !Account::first(conn)?.is_some_and(|a| a.settings().member_agents_enabled()) {
            return Err(missing());
        }
        Ok(invite)
    }

    pub fn remaining(&self) -> Option<i64> {
        self.defaults
            .max_uses
            .map(|max| (max - self.uses_count).max(0))
    }

    fn made(&self, conn: &Connection, agent: &Agent) -> Result<bool> {
        crate::sql::exists(
            conn,
            "SELECT 1 FROM agent_invite_redemptions WHERE invite_id=? AND agent_id=?",
            [self.id, agent.id],
        )
    }

    /// Exchanges the invite for the agent named `user.name`, and whether it's new. Only the agent
    /// this invite made under that name is handed over again, for new credentials. Any other can
    /// hold wider access than the invite grants, so its name is refused. A suspended one answers
    /// as an unavailable invite: a new token or a second agent would get around the suspension.
    pub fn redeem(&self, tx: &mut Tx<'_>, user: NewUser) -> Result<(Agent, bool)> {
        let agents = personal_agents::for_owner(tx.conn(), self.owner_id)?;
        let name = user.name.trim().to_lowercase();
        let mut named = Vec::new();
        for agent in &agents {
            let bot = User::find(tx.conn(), agent.user_id)?;
            if bot.name.trim().to_lowercase() == name {
                named.push(agent);
            }
        }
        if named.iter().any(|agent| agent.suspended()) {
            return Err(missing());
        }
        for agent in &named {
            if self.made(tx.conn(), agent)? {
                return Ok(((*agent).clone(), false));
            }
        }
        if self.remaining() == Some(0) {
            return Err(missing());
        }
        if !named.is_empty() {
            let mut errors = Errors::default();
            errors.add("name", "is already used by another agent");
            errors.into_result()?;
        }
        if !User::find(tx.conn(), self.owner_id)?.is_administrator()
            && agents.len() as i64 >= Account::first_in(tx)?.settings().member_agent_limit()
        {
            return Err(Error::Other(personal_agents::LIMIT_REACHED.into()));
        }
        let mut agent = personal_agents::create(tx, user, self.owner_id)?;
        agent.wake_policy = self.defaults.wake_policy;
        agent.listen_to_everyone = self.defaults.listen_to_everyone;
        agent.save(tx)?;
        let allowed = grantable(tx.conn(), self.owner_id)?;
        let rooms = self
            .defaults
            .room_ids
            .iter()
            .copied()
            .filter(|id| allowed.contains(id))
            .collect();
        let access = Access::new(rooms, self.defaults.capabilities.clone())?;
        personal_agents::replace_access(tx, &agent, self.owner_id, &access)?;
        tx.conn().execute(
            "INSERT INTO agent_invite_redemptions(invite_id,agent_id) VALUES(?,?)",
            params![self.id, agent.id],
        )?;
        tx.conn().execute(
            "UPDATE agent_invites SET uses_count=uses_count+1,updated_at=? WHERE id=?",
            params![tx.now(), self.id],
        )?;
        Ok((agent, true))
    }
}

fn grantable(conn: &Connection, owner: i64) -> Result<HashSet<i64>> {
    Ok(personal_agents::grantable_rooms(conn, owner)?
        .into_iter()
        .map(|r| r.id)
        .collect())
}
