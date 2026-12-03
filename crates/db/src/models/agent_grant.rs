//! AgentGrant validations and revocation. Administrative authorization lives in callers.
use super::agent_access::CAPABILITIES;
use crate::sql::{exists, query_all, query_one};
use crate::{Connection, Errors, Result, Timestamp, Tx};
use rusqlite::{Row, params};

#[derive(Debug, Clone)]
pub struct AgentGrant {
    pub id: i64,
    pub agent_id: i64,
    pub room_id: Option<i64>,
    pub capability: String,
    pub granted_by_id: i64,
    pub revoked_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
#[derive(Debug, Clone, Default)]
pub struct NewGrant {
    pub agent_id: i64,
    pub room_id: Option<i64>,
    pub capability: String,
    pub granted_by_id: i64,
    pub revoked_at: Option<Timestamp>,
}
#[derive(Default, Debug, Clone)]
pub struct GrantChanges {
    pub agent_id: Option<i64>,
    pub room_id: Option<Option<i64>>,
    pub capability: Option<String>,
    pub granted_by_id: Option<i64>,
    pub revoked_at: Option<Option<Timestamp>>,
}
/// Grant-row compatibility under the personal-agent policy. SQL expressions are supplied
/// by code, never requests; workspace grants retain their existing interpretation.
pub fn compatible_sql(grant: &str) -> String {
    let capabilities = super::agent_access::PERSONAL_CAPABILITIES
        .map(|capability| format!("'{capability}'"))
        .join(",");
    format!(
        "NOT EXISTS (SELECT 1 FROM agents grant_agent WHERE grant_agent.id={grant}.agent_id AND grant_agent.kind='personal') OR ({grant}.capability IN ({capabilities}) AND EXISTS (SELECT 1 FROM rooms grant_room WHERE grant_room.id={grant}.room_id AND grant_room.type!='Rooms::Direct'))"
    )
}

/// Effective personal grants use the same live policy as authorization. Direct-room
/// grants remain incompatible even when the owner DM has implicit access.
pub fn effective_active_sql(grant: &str) -> String {
    let capability = super::agent_access::capability_sql(
        &format!("{grant}.agent_id"),
        &format!("{grant}.room_id"),
        &format!("{grant}.capability"),
    );
    let compatible = compatible_sql(grant);
    format!(
        "{grant}.revoked_at IS NULL AND ({compatible}) AND (NOT EXISTS (SELECT 1 FROM agents grant_agent WHERE grant_agent.id={grant}.agent_id AND grant_agent.kind='personal') OR ({capability}))"
    )
}

impl AgentGrant {
    /// Persisted revocation state; effective access also requires the live agent policy.
    pub fn active(&self) -> bool {
        self.revoked_at.is_none()
    }
    pub fn revoked(&self) -> bool {
        self.revoked_at.is_some()
    }
    pub fn workspace_wide(&self) -> bool {
        self.room_id.is_none()
    }
    pub fn all_active(conn: &Connection) -> Result<Vec<Self>> {
        query_all(
            conn,
            &format!(
                "SELECT g.* FROM agent_grants g WHERE {} ORDER BY g.id",
                effective_active_sql("g")
            ),
            [],
            Self::from_row,
        )
    }
    pub fn effective_for_agent(conn: &Connection, agent_id: i64) -> Result<Vec<Self>> {
        query_all(
            conn,
            &format!(
                "SELECT g.* FROM agent_grants g WHERE g.agent_id=? AND ({}) ORDER BY g.id",
                effective_active_sql("g")
            ),
            [agent_id],
            Self::from_row,
        )
    }
    pub fn all_revoked(conn: &Connection) -> Result<Vec<Self>> {
        query_all(
            conn,
            "SELECT * FROM agent_grants WHERE revoked_at IS NOT NULL ORDER BY id",
            [],
            Self::from_row,
        )
    }
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get("id")?,
            agent_id: r.get("agent_id")?,
            room_id: r.get("room_id")?,
            capability: r.get("capability")?,
            granted_by_id: r.get("granted_by_id")?,
            revoked_at: r.get("revoked_at")?,
            created_at: r.get("created_at")?,
            updated_at: r.get("updated_at")?,
        })
    }
    pub fn find(conn: &Connection, id: i64) -> Result<Option<Self>> {
        query_one(
            conn,
            "SELECT * FROM agent_grants WHERE id=?",
            [id],
            Self::from_row,
        )
    }
    pub fn validate(conn: &Connection, a: &NewGrant, exclude: Option<i64>) -> Result<Errors> {
        let mut errors = Errors::default();
        if !exists(conn, "SELECT 1 FROM agents WHERE id=?", [a.agent_id])? {
            errors.add("agent", "must exist");
        }
        if !exists(conn, "SELECT 1 FROM users WHERE id=?", [a.granted_by_id])? {
            errors.add("granted_by", "must exist");
        }
        let shape_changed = !exists(
            conn,
            "SELECT 1 FROM agent_grants WHERE id=? AND agent_id=? AND room_id IS ? AND capability=?",
            params![exclude, a.agent_id, a.room_id, a.capability],
        )?;
        if shape_changed {
            Self::validate_shape(conn, a, &mut errors)?;
        }
        let blank = campfire_richtext::ruby::is_blank(&a.capability);
        if a.revoked_at.is_none()
            && !blank
            && exists(
                conn,
                "SELECT 1 FROM agent_grants WHERE agent_id=? AND capability=? AND room_id IS ? AND revoked_at IS NULL AND (? IS NULL OR id!=?)",
                params![a.agent_id, a.capability, a.room_id, exclude, exclude],
            )?
        {
            errors.add("capability", "has already been granted");
        }
        Ok(errors)
    }
    /// Validate a requested shape before an idempotent duplicate lookup. Existing rows may
    /// still be revoked or suspended without revalidating their legacy shape.
    pub fn validate_request_shape(conn: &Connection, a: &NewGrant) -> Result<Errors> {
        let mut errors = Errors::default();
        Self::validate_shape(conn, a, &mut errors)?;
        Ok(errors)
    }
    fn validate_shape(conn: &Connection, a: &NewGrant, errors: &mut Errors) -> Result<()> {
        let blank = campfire_richtext::ruby::is_blank(&a.capability);
        if blank {
            errors.add("capability", "can't be blank");
        }
        if !CAPABILITIES.contains(&a.capability.as_str()) {
            errors.add("capability", "is not included in the list");
        }
        if exists(
            conn,
            "SELECT 1 FROM agents WHERE id=? AND kind='personal'",
            [a.agent_id],
        )? {
            if !super::agent_access::PERSONAL_CAPABILITIES.contains(&a.capability.as_str()) {
                errors.add("capability", "is not available to personal agents");
            }
            if a.room_id.is_none()
                || !exists(
                    conn,
                    "SELECT 1 FROM rooms WHERE id=? AND type!='Rooms::Direct'",
                    [a.room_id],
                )?
            {
                errors.add("room", "must be a non-direct room for a personal agent");
            }
            let room = super::agent_access::personal_room_sql("a.owner_id", "?");
            if !exists(
                conn,
                &format!("SELECT 1 FROM agents a WHERE a.id=? AND ({room})"),
                params![a.agent_id, a.room_id],
            )? {
                errors.add("room", "must be a live room the owner belongs to");
            }
        }
        // Rails room_id? queries an integer attribute: zero is false.
        if let Some(id) = a.room_id
            && id != 0
            && !exists(conn, "SELECT 1 FROM rooms WHERE id=?", [id])?
        {
            errors.add("room", "must be an existing room");
        }
        if a.capability == "dm_anyone" && a.room_id.is_some() {
            errors.add(
                "room",
                "must be blank: dm_anyone is granted workspace-wide only",
            );
        }
        Ok(())
    }
    pub fn create(tx: &Tx<'_>, a: NewGrant) -> Result<Self> {
        Self::validate(tx.conn(), &a, None)?.into_result()?;
        let id=tx.conn().query_row("INSERT INTO agent_grants(agent_id,room_id,capability,granted_by_id,revoked_at,created_at,updated_at) VALUES(?,?,?,?,?,?,?) RETURNING id",params![a.agent_id,a.room_id,a.capability,a.granted_by_id,a.revoked_at,tx.now(),tx.now()],|r|r.get(0))?;
        super::swarm::leases::fence_ineligible_worker(tx, a.agent_id)?;
        Ok(Self::find(tx.conn(), id)?.expect("inserted grant"))
    }
    pub fn update(&mut self, tx: &Tx<'_>, changes: GrantChanges) -> Result<()> {
        let mut candidate =
            Self::find(tx.conn(), self.id)?.ok_or(crate::Error::RecordNotFound("AgentGrant"))?;
        macro_rules! assign {($($field:ident),*)=>{$(if let Some(value)=changes.$field {candidate.$field=value;})*};}
        assign!(agent_id, room_id, capability, granted_by_id, revoked_at);
        Self::validate(
            tx.conn(),
            &NewGrant {
                agent_id: candidate.agent_id,
                room_id: candidate.room_id,
                capability: candidate.capability.clone(),
                granted_by_id: candidate.granted_by_id,
                revoked_at: candidate.revoked_at,
            },
            Some(self.id),
        )?
        .into_result()?;
        let before = Self::find(tx.conn(), self.id)?.expect("loaded row");
        let mut sets: Vec<(&str, Box<dyn rusqlite::ToSql + '_>)> = vec![];
        macro_rules! changed {($($field:ident),*)=>{$(if candidate.$field!=before.$field {sets.push((stringify!($field),Box::new(&candidate.$field)));})*};}
        changed!(agent_id, room_id, capability, granted_by_id, revoked_at);
        if !sets.is_empty() {
            sets.push(("updated_at", Box::new(tx.now())));
            let columns = sets
                .iter()
                .map(|(field, _)| format!("{field}=?"))
                .collect::<Vec<_>>()
                .join(",");
            let mut values: Vec<&dyn rusqlite::ToSql> =
                sets.iter().map(|(_, value)| value.as_ref()).collect();
            values.push(&self.id);
            tx.conn().execute(
                &format!("UPDATE agent_grants SET {columns} WHERE id=?"),
                values.as_slice(),
            )?;
            candidate.updated_at = tx.now();
            super::swarm::leases::fence_ineligible_worker(tx, before.agent_id)?;
            if candidate.agent_id != before.agent_id {
                super::swarm::leases::fence_ineligible_worker(tx, candidate.agent_id)?;
            }
        }
        drop(sets);
        *self = candidate;
        Ok(())
    }
    pub fn destroy(&self, tx: &Tx<'_>) -> Result<()> {
        tx.conn()
            .execute("DELETE FROM agent_grants WHERE id=?", [self.id])?;
        super::swarm::leases::fence_ineligible_worker(tx, self.agent_id)
    }
    pub fn revoke(&mut self, tx: &Tx<'_>) -> Result<()> {
        if self.revoked_at.is_some() {
            return Ok(());
        }
        tx.conn().execute(
            "UPDATE agent_grants SET revoked_at=?,updated_at=? WHERE id=?",
            params![tx.now(), tx.now(), self.id],
        )?;
        self.revoked_at = Some(tx.now());
        self.updated_at = tx.now();
        super::swarm::leases::fence_ineligible_worker(tx, self.agent_id)
    }
    pub fn revoke_for_agent(tx: &Tx<'_>, id: i64) -> Result<usize> {
        let count = tx.conn().execute(
            "UPDATE agent_grants SET revoked_at=?,updated_at=? WHERE agent_id=? AND revoked_at IS NULL",
            params![tx.now(), tx.now(), id],
        )?;
        if count != 0 {
            super::swarm::leases::fence_ineligible_worker(tx, id)?;
        }
        Ok(count)
    }
    pub fn revoke_for_user(tx: &Tx<'_>, user_id: i64) -> Result<usize> {
        Self::revoke_many(
            tx,
            "UPDATE agent_grants SET revoked_at=?1,updated_at=?1
             WHERE agent_id IN (SELECT id FROM agents WHERE user_id=?2)
               AND revoked_at IS NULL RETURNING agent_id",
            params![tx.now(), user_id],
        )
    }

    pub fn revoke_for_membership(tx: &Tx<'_>, user_id: i64, room_id: i64) -> Result<usize> {
        Self::revoke_many(tx,
            "UPDATE agent_grants SET revoked_at=?1,updated_at=?1
             WHERE agent_id IN (SELECT id FROM agents WHERE user_id=?2 OR (kind='personal' AND owner_id=?2))
               AND room_id=?3 AND revoked_at IS NULL RETURNING agent_id",
            params![tx.now(), user_id, room_id],
        )
    }

    pub fn revoke_for_room(tx: &Tx<'_>, room_id: i64) -> Result<usize> {
        Self::revoke_many(
            tx,
            "UPDATE agent_grants SET revoked_at=?1,updated_at=?1
             WHERE room_id=?2 AND revoked_at IS NULL RETURNING agent_id",
            params![tx.now(), room_id],
        )
    }

    fn revoke_many(tx: &Tx<'_>, sql: &str, params: impl rusqlite::Params) -> Result<usize> {
        let mut agents = query_all(tx.conn(), sql, params, |row| row.get(0))?;
        let count = agents.len();
        agents.sort_unstable();
        agents.dedup();
        for agent in agents {
            super::swarm::leases::fence_ineligible_worker(tx, agent)?;
        }
        Ok(count)
    }
}
