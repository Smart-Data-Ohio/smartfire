use super::{SwarmError, now_ms};
use crate::sql::query_one;
use crate::{Result, Tx};
use rusqlite::params;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy)]
pub enum ItemSource {
    Message,
    Thread,
    Event,
    Brief,
    Act,
}

impl ItemSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Thread => "thread",
            Self::Event => "event",
            Self::Brief => "brief",
            Self::Act => "act",
        }
    }
}

pub(super) enum ItemOrigin {
    Human(i64),
    Managed {
        agent_id: i64,
        epoch: i64,
        through_seq: i64,
    },
    Snapshot,
}

pub(super) struct NewItem<'a> {
    pub room_id: i64,
    pub thread_id: Option<i64>,
    pub task: Option<(i64, i64)>,
    pub kind: &'static str,
    pub origin: ItemOrigin,
    pub source: ItemSource,
    pub source_id: &'a str,
    pub body: &'a str,
}

pub(super) fn admit(tx: &Tx<'_>, item: &NewItem<'_>) -> Result<i64> {
    let conn = tx.conn();
    let source = item.source.as_str();
    let digest = Sha256::digest(item.body.as_bytes());
    let latest = query_one(
        conn,
        "SELECT i.id,i.source_revision,i.content_digest
         FROM swarm_items i WHERE source_kind=? AND source_id=?
         ORDER BY source_revision DESC LIMIT 1",
        params![source, item.source_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, Vec<u8>>(2)?,
            ))
        },
    )?;
    let revision = match latest {
        Some((id, _, ref previous)) if previous.as_slice() == &digest[..] => return Ok(id),
        Some((_, revision, _)) => revision + 1,
        None => 1,
    };
    let (origin, user, agent, epoch, seq) = match item.origin {
        ItemOrigin::Human(user) => ("human", Some(user), None, None, None),
        ItemOrigin::Managed {
            agent_id,
            epoch,
            through_seq,
        } => (
            "managed",
            None,
            Some(agent_id),
            Some(epoch),
            Some(through_seq),
        ),
        ItemOrigin::Snapshot => ("system", None, None, None, None),
    };
    let (task, attempt) = item.task.unzip();
    let id = conn.query_row(
        "INSERT INTO swarm_items(room_id,thread_id,task_id,attempt,kind,origin,source_kind,source_id,
           source_revision,content_digest,created_ms,author_user_id,agent_id,epoch,through_seq)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) RETURNING id",
        params![item.room_id, item.thread_id, task, attempt, item.kind, origin, source, item.source_id,
          revision, &digest[..], now_ms(tx.now()), user, agent, epoch, seq],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO swarm_item_payloads(item_id,body) VALUES (?,?)",
        params![id, item.body],
    )?;
    Ok(id)
}

pub fn redact(tx: &Tx<'_>, item_id: i64) -> Result<()> {
    let changed = tx.conn().execute(
        "UPDATE swarm_item_payloads SET body=NULL,storage_key=NULL,redacted_ms=?
         WHERE item_id=? AND redacted_ms IS NULL",
        params![now_ms(tx.now()), item_id],
    )?;
    if changed == 0
        && query_one(
            tx.conn(),
            "SELECT 1 FROM swarm_item_payloads WHERE item_id=?",
            [item_id],
            |_| Ok(()),
        )?
        .is_none()
    {
        return Err(SwarmError::Invalid("Item does not exist").into());
    }
    Ok(())
}
