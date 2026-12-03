use super::SwarmError;
use crate::sql::query_one;
use crate::{Error, Result, Tx};
use rusqlite::params;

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
