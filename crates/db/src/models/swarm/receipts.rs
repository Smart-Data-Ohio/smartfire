use super::exposures::{Exposed, ExposureLog, active_epoch};
use super::leases::{self, LiveLease};
use super::{SwarmError, boards, now_ms, tasks};
use crate::sql::query_one;
use crate::{ChannelThread, Error, Result, Tx};
use rusqlite::params;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(super) struct ReportReceipt<'a> {
    pub agent_id: i64,
    pub key: &'a str,
    pub digest: [u8; 32],
}

impl ReportReceipt<'_> {
    pub fn replay(&self, tx: &Tx<'_>) -> Result<Option<i64>> {
        let previous = query_one(
            tx.conn(),
            "SELECT request_digest,json_extract(response,'$.report_id') FROM swarm_receipts
             WHERE principal_kind='agent' AND principal_id=?1 AND operation='report' AND command_key=?2",
            params![self.agent_id.to_string(), self.key.as_bytes()],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?)),
        )?;
        match previous {
            Some((digest, _)) if digest.as_slice() != self.digest => {
                Err(SwarmError::Conflict.into())
            }
            Some((_, report_id)) => Ok(Some(report_id)),
            None => Ok(None),
        }
    }

    pub fn store(&self, tx: &Tx<'_>, accepted: super::reports::AcceptedRecord) -> Result<()> {
        let changed = tx.conn().execute(
            "INSERT INTO swarm_receipts(principal_kind,principal_id,operation,command_key,
               request_digest,room_id,task_id,lease_generation,item_id,response,created_ms)
             VALUES ('agent',?1,'report',?2,?3,?4,?5,?6,?7,json_object('report_id',?8),?9)",
            params![
                self.agent_id.to_string(),
                self.key.as_bytes(),
                &self.digest[..],
                accepted.board_id,
                accepted.task_id,
                accepted.generation,
                accepted.item_id,
                accepted.report_id,
                super::now_ms(tx.now()),
            ],
        )?;
        if changed != 1 {
            return Err(Error::Other("Report receipt was not recorded".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Request,
    Usage,
}

impl Operation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Usage => "usage",
        }
    }
}

pub(super) struct AgentCommand<'a> {
    pub board_id: i64,
    pub task_id: i64,
    pub agent_id: i64,
    pub user_id: i64,
    operation: Operation,
    key: &'a str,
    digest: [u8; 32],
}

impl<'a> AgentCommand<'a> {
    pub fn new(
        tx: &Tx<'_>,
        task_id: i64,
        agent_id: i64,
        operation: Operation,
        key: &'a str,
        submission: &impl Serialize,
    ) -> Result<Self> {
        if key.trim().is_empty() || key.len() > 64 {
            return Err(
                SwarmError::Invalid("An idempotency key of 1 to 64 bytes is required").into(),
            );
        }
        let conn = tx.conn();
        let board_id = tasks::board_for_task(conn, task_id)?;
        boards::authorize_worker(conn, board_id, agent_id)?;
        let user_id =
            conn.query_row("SELECT user_id FROM agents WHERE id=?", [agent_id], |row| {
                row.get(0)
            })?;
        let thread = ChannelThread::find(conn, task_id)?;
        if !thread.readable_by(conn, user_id)? {
            return Err(SwarmError::Forbidden.into());
        }
        let bytes = serde_json::to_vec(&(task_id, submission)).map_err(json_error)?;
        Ok(Self {
            board_id,
            task_id,
            agent_id,
            user_id,
            operation,
            key,
            digest: Sha256::digest(bytes).into(),
        })
    }

    pub fn replay(&self, tx: &mut Tx<'_>) -> Result<Option<Exposed<Value>>> {
        let previous = query_one(
            tx.conn(),
            "SELECT request_digest,room_id,task_id,item_id,response FROM swarm_receipts
             WHERE principal_kind='agent' AND principal_id=?1 AND operation=?2 AND command_key=?3",
            params![
                self.agent_id.to_string(),
                self.operation.as_str(),
                self.key.as_bytes()
            ],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?;
        let Some((digest, board_id, task_id, item_id, response)) = previous else {
            return Ok(None);
        };
        if digest.as_slice() != self.digest || board_id != self.board_id || task_id != self.task_id
        {
            return Err(SwarmError::Conflict.into());
        }
        let thread_id: i64 = tx.conn().query_row(
            "SELECT thread_id FROM swarm_items WHERE id=?1 AND room_id=?2",
            [item_id, board_id],
            |row| row.get(0),
        )?;
        let thread =
            ChannelThread::find_by_id(tx.conn(), thread_id)?.ok_or(SwarmError::Forbidden)?;
        if thread.room_id != board_id || !thread.readable_by(tx.conn(), self.user_id)? {
            return Err(SwarmError::Forbidden.into());
        }
        let response = serde_json::from_str(&response).map_err(json_error)?;
        let epoch = active_epoch(tx, self.agent_id)?;
        self.expose(tx, epoch, item_id, response).map(Some)
    }

    pub fn verify(
        &self,
        tx: &Tx<'_>,
        fence: &str,
        secret: &[u8],
        attempt: Option<i64>,
        generation: Option<i64>,
    ) -> Result<LiveLease> {
        let live = leases::verify(tx, self.task_id, self.agent_id, fence, secret)?;
        if attempt.is_some_and(|attempt| attempt != live.attempt)
            || generation.is_some_and(|generation| generation != live.generation)
        {
            return Err(SwarmError::LeaseLost.into());
        }
        Ok(live)
    }

    pub fn through_seq(&self, tx: &Tx<'_>, live: &LiveLease) -> Result<i64> {
        Ok(tx.conn().query_row(
            "SELECT last_seq FROM swarm_agent_epochs WHERE agent_id=? AND epoch=?",
            [self.agent_id, live.epoch],
            |row| row.get(0),
        )?)
    }

    pub fn accept(
        &self,
        tx: &mut Tx<'_>,
        live: &LiveLease,
        item_id: i64,
        response: Value,
    ) -> Result<Exposed<Value>> {
        tx.conn().execute(
            "INSERT INTO swarm_receipts(principal_kind,principal_id,operation,command_key,
               request_digest,room_id,task_id,lease_generation,item_id,response,created_ms)
             VALUES ('agent',?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                self.agent_id.to_string(),
                self.operation.as_str(),
                self.key.as_bytes(),
                &self.digest[..],
                self.board_id,
                self.task_id,
                live.generation,
                item_id,
                response.to_string(),
                now_ms(tx.now()),
            ],
        )?;
        self.expose(tx, live.epoch, item_id, response)
    }

    fn expose(
        &self,
        tx: &mut Tx<'_>,
        epoch: i64,
        item_id: i64,
        response: Value,
    ) -> Result<Exposed<Value>> {
        ExposureLog::admit_act(tx, self.agent_id, epoch, item_id, response)
    }
}

fn json_error(error: serde_json::Error) -> Error {
    Error::Other(format!("Invalid swarm command JSON: {error}"))
}
