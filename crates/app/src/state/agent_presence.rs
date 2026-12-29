//! A poll describes the cursor the listener sent, not the next cursor the server returned.
use campfire_api_types::{AgentListens, AgentPresence, ListenerHealth};
use campfire_db::{Connection, Database, Result, Timestamp, models::agent_access};
use jiff::SignedDuration;
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Default)]
pub struct State(Arc<Inner>);

#[derive(Default)]
struct Inner {
    agents: Mutex<HashMap<i64, Snapshot>>,
    flushing: tokio::sync::Mutex<()>,
}

#[derive(Clone, Default, PartialEq)]
struct Snapshot {
    last_seen_at: Option<Timestamp>,
    last_poll_at: Option<Timestamp>,
    listens: Option<AgentListens>,
    cursor: Option<i64>,
    cursor_since: Option<Timestamp>,
    waiting: Option<bool>,
    waiting_since: Option<Timestamp>,
    poll_order: u64,
    dirty: bool,
}

impl Snapshot {
    fn fresh(&self, now: Timestamp) -> bool {
        self.last_poll_at
            .is_some_and(|at| at >= now.ago(SignedDuration::from_secs(60)))
    }

    fn health(&self, now: Timestamp) -> ListenerHealth {
        if !self.fresh(now) {
            ListenerHealth::Offline
        } else if self.waiting == Some(true)
            && self
                .waiting_since
                .is_some_and(|at| at < now.ago(SignedDuration::from_mins(10)))
        {
            ListenerHealth::Stuck
        } else {
            ListenerHealth::Active
        }
    }

    fn polled(&mut self, poll: Poll, listens: AgentListens, cursor: Option<i64>, has_events: bool) {
        if poll.order <= self.poll_order || self.last_poll_at.is_some_and(|t| t > poll.at) {
            return;
        }
        let changed = self.cursor != cursor || self.listens.as_ref() != Some(&listens);
        if changed {
            self.cursor_since = cursor.map(|_| poll.at);
        }
        let waiting = cursor.map(|_| has_events);
        if waiting != Some(true) {
            self.waiting_since = None;
        } else if changed || !self.fresh(poll.at) || self.waiting_since.is_none() {
            self.waiting_since = Some(poll.at);
        }
        self.waiting = waiting;
        self.cursor = cursor;
        self.listens = Some(listens);
        self.last_poll_at = Some(poll.at);
        self.poll_order = poll.order;
        self.dirty = true;
    }
}

pub struct Poll {
    at: Timestamp,
    order: u64,
}

impl Poll {
    pub fn start(at: Timestamp) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            at,
            order: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }
}

impl State {
    fn snapshot(&self, conn: &Connection, id: i64) -> Result<Snapshot> {
        if let Some(current) = self.0.agents.lock().unwrap().get(&id) {
            return Ok(current.clone());
        }
        let seed = conn.query_row(
            "SELECT last_seen_at,last_poll_at,presence_listens_json,
            presence_cursor,presence_cursor_since,presence_waiting,presence_waiting_since
            FROM agents WHERE id=?",
            [id],
            |r| {
                Ok(Snapshot {
                    last_seen_at: r.get(0)?,
                    last_poll_at: r.get(1)?,
                    listens: r
                        .get::<_, Option<String>>(2)?
                        .and_then(|s| serde_json::from_str(&s).ok()),
                    cursor: r.get(3)?,
                    cursor_since: r.get(4)?,
                    waiting: r.get(5)?,
                    waiting_since: r.get(6)?,
                    ..Default::default()
                })
            },
        )?;
        Ok(self
            .0
            .agents
            .lock()
            .unwrap()
            .entry(id)
            .or_insert(seed)
            .clone())
    }

    pub fn seen(&self, conn: &Connection, id: i64, now: Timestamp) -> Result<()> {
        self.snapshot(conn, id)?;
        let mut agents = self.0.agents.lock().unwrap();
        let s = agents.get_mut(&id).expect("loaded agent");
        if s.last_seen_at < Some(now) {
            s.last_seen_at = Some(now);
            s.dirty = true;
        }
        Ok(())
    }

    pub fn polled(
        &self,
        id: i64,
        poll: Poll,
        listens: AgentListens,
        cursor: Option<i64>,
        has_events: bool,
    ) {
        if let Some(agent) = self.0.agents.lock().unwrap().get_mut(&id) {
            agent.polled(poll, listens, cursor, has_events);
        }
    }

    pub fn for_viewer(
        &self,
        conn: &Connection,
        id: i64,
        viewer: i64,
        now: Timestamp,
    ) -> Result<AgentPresence> {
        let mut s = self.snapshot(conn, id)?;
        if let Some(listens) = &mut s.listens
            && !listens.channel_ids.is_empty()
        {
            let mut query = conn.prepare("SELECT r.id FROM rooms r JOIN memberships m ON r.id=m.room_id
                WHERE m.user_id=? AND r.deleted_at IS NULL AND r.id IN (SELECT value FROM json_each(?)) ORDER BY r.id")?;
            let ids = query.query_map(
                params![viewer, json!(listens.channel_ids).to_string()],
                |r| r.get::<_, i64>(0),
            )?;
            listens.channel_ids.clear();
            for room in ids {
                let room = room?;
                if agent_access::reads_room(conn, viewer, room)? {
                    listens.channel_ids.push(room);
                }
            }
        }
        Ok(AgentPresence {
            health: s.health(now),
            last_seen_at: s.last_seen_at.map(Timestamp::to_wire),
            last_poll_at: s.last_poll_at.map(Timestamp::to_wire),
            listens: s.listens,
            cursor: s.cursor,
            cursor_since: s.cursor_since.map(Timestamp::to_wire),
            waiting: s.waiting,
            waiting_since: s.waiting_since.map(Timestamp::to_wire),
        })
    }

    pub async fn flush(&self, db: &Database) -> Result<()> {
        let _guard = self.0.flushing.lock().await;
        let batch: Vec<_> = self
            .0
            .agents
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, s)| s.dirty)
            .map(|(&id, s)| (id, s.clone()))
            .collect();
        if batch.is_empty() {
            return Ok(());
        }
        let written = db.write(move |tx| {
            let mut update = tx.conn().prepare(
                "UPDATE agents SET
                 last_seen_at=CASE WHEN last_seen_at>?1 THEN last_seen_at ELSE ?1 END,
                 last_poll_at=?2,presence_listens_json=?3,presence_cursor=?4,presence_cursor_since=?5,
                 presence_waiting=?6,presence_waiting_since=?7 WHERE id=?8"
            )?;
            for (id, s) in &batch {
                let listens = s.listens.as_ref().map(|l| json!(l).to_string());
                update.execute(params![
                    s.last_seen_at, s.last_poll_at, listens, s.cursor, s.cursor_since,
                    s.waiting, s.waiting_since, id
                ])?;
            }
            Ok(batch)
        }).await?;
        let mut agents = self.0.agents.lock().unwrap();
        for (id, s) in written {
            if let Some(current) = agents.get_mut(&id)
                && *current == s
            {
                current.dirty = false;
            }
        }
        Ok(())
    }

    pub async fn run(&self, db: &Database) {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if let Err(error) = self.flush(db).await {
                tracing::warn!(%error,"Could not save agent presence");
            }
        }
    }
}

pub fn agent_json(p: &AgentPresence) -> Value {
    let listens = p.listens.as_ref().map(|l| {
        json!({
            "mode": l.mode, "channel_ids": l.channel_ids
        })
    });
    json!({
        "last_seen_at": p.last_seen_at,
        "last_poll_at": p.last_poll_at,
        "listens": listens,
        "cursor": p.cursor,
        "cursor_since": p.cursor_since,
        "waiting": p.waiting,
        "waiting_since": p.waiting_since,
        "health": p.health
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use campfire_api_types::ListenMode;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_jiff(jiff::Timestamp::from_second(seconds).unwrap())
    }

    fn filter(room: i64) -> AgentListens {
        AgentListens {
            mode: ListenMode::Channels,
            channel_ids: vec![room],
        }
    }

    #[test]
    fn listener_health_requires_ten_minutes_of_continuous_backlog() {
        let mut s = Snapshot::default();
        assert_eq!(s.health(at(0)), ListenerHealth::Offline);
        s.polled(Poll::start(at(0)), filter(1), None, true);
        assert_eq!(s.waiting, None);
        for t in (1..=601).step_by(60) {
            s.polled(Poll::start(at(t)), filter(1), Some(0), true);
        }
        assert_eq!(s.health(at(601)), ListenerHealth::Active);
        assert_eq!(s.health(at(602)), ListenerHealth::Stuck);
        assert_eq!(s.health(at(662)), ListenerHealth::Offline);
        s.polled(Poll::start(at(662)), filter(1), Some(0), true);
        assert_eq!(s.waiting_since, Some(at(662)));
        assert_eq!(s.cursor_since, Some(at(1)));
        s.polled(Poll::start(at(663)), filter(2), Some(0), true);
        assert_eq!(s.cursor_since, Some(at(663)));
        assert_eq!(s.waiting_since, Some(at(663)));
        s.polled(Poll::start(at(664)), filter(2), Some(5), true);
        assert_eq!(s.waiting_since, Some(at(664)));
        s.polled(Poll::start(at(665)), filter(2), Some(5), false);
        assert_eq!(s.waiting, Some(false));
        assert_eq!(s.waiting_since, None);
        s.polled(Poll::start(at(666)), filter(2), Some(5), true);
        assert_eq!(s.waiting_since, Some(at(666)));
    }

    #[test]
    fn late_polls_cannot_replace_a_newer_poll_even_at_the_same_time() {
        let mut s = Snapshot::default();
        let first = Poll::start(at(7));
        let second = Poll::start(at(8));
        s.polled(Poll::start(at(8)), filter(1), Some(6), false);
        s.polled(second, filter(2), Some(5), true);
        s.polled(first, filter(3), Some(4), true);
        assert_eq!(s.cursor, Some(6));
        assert_eq!(s.listens, Some(filter(1)));
        assert_eq!(s.waiting, Some(false));
    }
}
