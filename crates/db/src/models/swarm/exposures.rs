use super::items::{self, ItemOrigin, ItemSource, NewItem};
use super::{SwarmError, boards, now_ms};
use crate::sql::query_one;
use crate::{Database, Result, Tx};
use rusqlite::params;
use serde::Serialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Debug)]
pub struct Disclosure {
    pub room_id: i64,
    pub thread_id: Option<i64>,
    pub source_kind: ItemSource,
    pub source_id: String,
    pub body: String,
}

impl Disclosure {
    pub fn json(
        room_id: i64,
        thread_id: Option<i64>,
        source_kind: ItemSource,
        source_id: String,
        value: &serde_json::Value,
    ) -> Self {
        Self {
            room_id,
            thread_id,
            source_kind,
            source_id,
            body: value.to_string(),
        }
    }
}

pub struct Exposed<T> {
    value: T,
    disclosures: Vec<Disclosure>,
    pending_commit: Option<Arc<AtomicBool>>,
}

impl<T> Exposed<T> {
    #[cfg(test)]
    pub(crate) fn into_undisclosed(self) -> T {
        assert!(self.disclosures.is_empty() && self.pending_commit.is_none());
        self.value
    }

    pub fn new(value: T, disclosures: Vec<Disclosure>) -> Self {
        Self {
            value,
            disclosures,
            pending_commit: None,
        }
    }
}

/// The broker's output after committing its exposures.
///
/// ```compile_fail
/// use campfire_db::models::swarm::exposures::Committed;
/// let forged = Committed("unlogged disclosure");
/// ```
#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct Committed<T>(T);

#[derive(Debug, Clone, Copy)]
pub enum ExposureSource {
    Read,
    Poll,
    Sse,
    Webhook,
    Claim,
}

impl ExposureSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Poll => "poll",
            Self::Sse => "sse",
            Self::Webhook => "webhook",
            Self::Claim => "claim",
        }
    }
}

pub struct ExposureLog;

impl ExposureLog {
    pub async fn commit_batch<T: Send + 'static>(
        db: &Database,
        agent_id: i64,
        source: ExposureSource,
        exposed: Exposed<T>,
    ) -> Result<Committed<T>> {
        let Exposed {
            value,
            disclosures,
            pending_commit,
        } = exposed;
        if pending_commit.is_some_and(|commit| !commit.load(Ordering::Acquire)) {
            return Err(crate::Error::Other(
                "Exposure transaction has not committed".into(),
            ));
        }
        if !disclosures.is_empty() {
            db.exposure_committer()
                .submit(db, agent_id, source, disclosures)
                .await?;
        }
        Ok(Committed(value))
    }

    // Claim already runs inside the durable writer. The outer transaction must commit
    // before its result can reach any serializer.
    pub(super) fn admit_claim<T>(
        tx: &mut Tx<'_>,
        agent_id: i64,
        epoch: i64,
        occurrence: &[u8],
        item_id: i64,
        value: T,
    ) -> Result<Exposed<T>> {
        Self::admit_item(
            tx,
            agent_id,
            epoch,
            occurrence,
            item_id,
            ExposureSource::Claim,
            value,
        )
    }

    pub(super) fn admit_act<T: Serialize>(
        tx: &mut Tx<'_>,
        agent_id: i64,
        epoch: i64,
        source_item_id: i64,
        value: T,
    ) -> Result<Exposed<T>> {
        let (room_id, thread_id, task) = tx.conn().query_row(
            "SELECT room_id,thread_id,task_id,attempt FROM swarm_items WHERE id=?",
            [source_item_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, Option<i64>>(2)?.zip(row.get(3)?),
                ))
            },
        )?;
        let item_id = items::admit(
            tx,
            &NewItem {
                room_id,
                thread_id,
                task,
                kind: "system",
                origin: ItemOrigin::Snapshot,
                source: ItemSource::Act,
                source_id: &format!("swarm-response:{source_item_id}"),
                body: &serde_json::to_string(&value)
                    .map_err(|error| crate::Error::Other(error.to_string()))?,
            },
        )?;
        Self::admit_item(
            tx,
            agent_id,
            epoch,
            uuid::Uuid::new_v4().as_bytes(),
            item_id,
            ExposureSource::Read,
            value,
        )
    }

    fn admit_item<T>(
        tx: &mut Tx<'_>,
        agent_id: i64,
        epoch: i64,
        occurrence: &[u8],
        item_id: i64,
        source: ExposureSource,
        value: T,
    ) -> Result<Exposed<T>> {
        let synchronous: i64 = tx
            .conn()
            .pragma_query_value(None, "synchronous", |row| row.get(0))?;
        if synchronous != 2 {
            return Err(crate::Error::Other(
                "Item exposure requires a durable transaction".into(),
            ));
        }
        append(tx, agent_id, epoch, source, occurrence, item_id)?;
        let committed = Arc::new(AtomicBool::new(false));
        let on_commit = committed.clone();
        tx.on_commit_success(move || on_commit.store(true, Ordering::Release));
        Ok(Exposed {
            value,
            disclosures: Vec::new(),
            pending_commit: Some(committed),
        })
    }
}

const MAX_GROUP: usize = 64;

#[derive(Default)]
pub(crate) struct ExposureCommitter {
    pending: std::sync::Mutex<Pending>,
}

#[derive(Default)]
struct Pending {
    queue: std::collections::VecDeque<Admission>,
    running: bool,
}

struct Admission {
    agent_id: i64,
    source: ExposureSource,
    disclosures: Vec<Disclosure>,
    reply: tokio::sync::oneshot::Sender<Result<()>>,
}

impl ExposureCommitter {
    async fn submit(
        &self,
        db: &Database,
        agent_id: i64,
        source: ExposureSource,
        disclosures: Vec<Disclosure>,
    ) -> Result<()> {
        let (reply, result) = tokio::sync::oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            pending.queue.push_back(Admission {
                agent_id,
                source,
                disclosures,
                reply,
            });
            if !pending.running {
                pending.running = true;
                tokio::spawn(Self::run(db.clone()));
            }
        }
        result.await.map_err(|_| crate::Error::WriterGone)?
    }

    async fn run(db: Database) {
        // Give simultaneous callers a short window to join the first transaction.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        loop {
            let group: Vec<_> = {
                let mut pending = db.exposure_committer().pending.lock().unwrap();
                if pending.queue.is_empty() {
                    pending.running = false;
                    return;
                }
                let len = pending.queue.len().min(MAX_GROUP);
                pending.queue.drain(..len).collect()
            };
            let (mut inputs, mut replies) = (
                Vec::with_capacity(group.len()),
                Vec::with_capacity(group.len()),
            );
            for Admission {
                agent_id,
                source,
                disclosures,
                reply,
            } in group
            {
                inputs.push((agent_id, source, disclosures));
                replies.push(reply);
            }
            let results = db
                .write_durable(move |tx| {
                    let mut results = Vec::with_capacity(inputs.len());
                    for (agent_id, source, disclosures) in inputs {
                        let result =
                            tx.savepoint(|tx| admit_disclosures(tx, agent_id, source, disclosures));
                        match result {
                            Ok(()) | Err(crate::Error::Swarm(_)) => results.push(result),
                            Err(error) => return Err(error),
                        }
                    }
                    Ok(results)
                })
                .await;
            match results {
                Ok(results) => {
                    for (reply, result) in replies.into_iter().zip(results) {
                        let _ = reply.send(result);
                    }
                }
                Err(error) => {
                    let message = error.to_string();
                    for reply in replies {
                        let _ = reply.send(Err(crate::Error::Other(message.clone())));
                    }
                }
            }
        }
    }
}

fn admit_disclosures(
    tx: &mut Tx<'_>,
    agent_id: i64,
    source: ExposureSource,
    disclosures: Vec<Disclosure>,
) -> Result<()> {
    let mut epoch = None;
    let mut authorized_rooms = std::collections::HashSet::new();
    let mut authorized_threads = std::collections::HashSet::new();
    let user_id = query_one(
        tx.conn(),
        "SELECT user_id FROM agents WHERE id=?",
        [agent_id],
        |row| row.get(0),
    )?
    .ok_or(SwarmError::Forbidden)?;
    let occurrence = uuid::Uuid::new_v4();
    for disclosure in disclosures {
        if authorized_rooms.insert(disclosure.room_id) {
            boards::authorize_worker(tx.conn(), disclosure.room_id, agent_id)?;
        }
        if let Some(thread_id) = disclosure.thread_id
            && !authorized_threads.contains(&(disclosure.room_id, thread_id))
        {
            match crate::ChannelThread::find_by_id(tx.conn(), thread_id)? {
                Some(thread)
                    if thread.room_id == disclosure.room_id
                        && thread.readable_by(tx.conn(), user_id)? =>
                {
                    authorized_threads.insert((disclosure.room_id, thread_id));
                }
                None if matches!(disclosure.source_kind, ItemSource::Event) => {}
                _ => return Err(SwarmError::Forbidden.into()),
            }
        }
        let epoch = match epoch {
            Some(value) => value,
            None => {
                let value = active_epoch(tx, agent_id)?;
                epoch = Some(value);
                value
            }
        };
        let item = items::admit(
            tx,
            &NewItem {
                room_id: disclosure.room_id,
                thread_id: disclosure.thread_id,
                task: None,
                kind: match disclosure.source_kind {
                    ItemSource::Message => "message",
                    ItemSource::Thread => "board_revision",
                    _ => "system",
                },
                origin: ItemOrigin::Snapshot,
                source: disclosure.source_kind,
                source_id: &disclosure.source_id,
                body: &disclosure.body,
            },
        )?;
        append(tx, agent_id, epoch, source, occurrence.as_bytes(), item)?;
    }
    Ok(())
}

pub(super) fn active_epoch(tx: &Tx<'_>, agent_id: i64) -> Result<i64> {
    if let Some(epoch) = query_one(
        tx.conn(),
        "SELECT epoch FROM swarm_agent_epochs WHERE agent_id=? AND sealed_ms IS NULL",
        [agent_id],
        |row| row.get(0),
    )? {
        return Ok(epoch);
    }
    Ok(tx.conn().query_row(
        "INSERT INTO swarm_agent_epochs(agent_id,epoch,opened_ms,coverage)
         SELECT ?1, COALESCE(MAX(epoch),0)+1, ?2, 'unknown'
         FROM swarm_agent_epochs WHERE agent_id=?1 RETURNING epoch",
        params![agent_id, now_ms(tx.now())],
        |row| row.get(0),
    )?)
}

fn append(
    tx: &Tx<'_>,
    agent_id: i64,
    epoch: i64,
    source: ExposureSource,
    occurrence: &[u8],
    item_id: i64,
) -> Result<()> {
    tx.conn().execute(
        "INSERT INTO agent_exposures(agent_id,epoch,seq,source_kind,source_id,occurrence,admitted_ms)
         SELECT agent_id,epoch,last_seq+1,?3,?4,?5,?6
         FROM swarm_agent_epochs WHERE agent_id=?1 AND epoch=?2 AND sealed_ms IS NULL
           AND NOT EXISTS (SELECT 1 FROM agent_exposures
             WHERE agent_id=?1 AND epoch=?2 AND source_kind=?3 AND source_id=?4 AND occurrence=?5)",
        params![agent_id, epoch, source.as_str(), item_id, occurrence, now_ms(tx.now())],
    )?;
    Ok(())
}
