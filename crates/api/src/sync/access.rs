//! The permission checks a batch needs before it goes out, read together for every socket asking.
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use campfire_app::app::AppState;
use campfire_db::{Result, Snapshot};
use tokio::sync::oneshot;

use super::{BatchIds, ViewerAccess};

/// A message to a room wakes everyone in it at once, each socket needing the same few rows. One
/// read answers all that are waiting when it starts, so each answer is from a snapshot taken
/// after its socket asked, as a read of its own would be.
#[derive(Default)]
pub(super) struct AccessReads {
    queue: Mutex<Queue>,
}

#[derive(Default)]
struct Queue {
    waiting: Vec<Ask>,
    reading: bool,
}

struct Ask {
    viewer: i64,
    ids: BatchIds,
    answer: oneshot::Sender<Result<ViewerAccess>>,
}

impl AccessReads {
    pub async fn load(
        self: &Arc<Self>,
        app: &Arc<AppState>,
        viewer: i64,
        ids: BatchIds,
    ) -> Result<ViewerAccess> {
        let (answer, answered) = oneshot::channel();
        let start = {
            let mut queue = self.queue.lock().unwrap();
            queue.waiting.push(Ask {
                viewer,
                ids,
                answer,
            });
            !std::mem::replace(&mut queue.reading, true)
        };
        if start {
            tokio::spawn(self.clone().read_waiting(app.clone()));
        }
        answered
            .await
            .unwrap_or_else(|_| Err(campfire_db::Error::Other("access not read".into())))
    }

    async fn read_waiting(self: Arc<Self>, app: Arc<AppState>) {
        loop {
            let asks = {
                let mut queue = self.queue.lock().unwrap();
                if queue.waiting.is_empty() {
                    queue.reading = false;
                    return;
                }
                std::mem::take(&mut queue.waiting)
            };
            let render = app.clone();
            let read = app
                .db
                .read_snapshot(move |conn| {
                    answer(conn, &render, asks);
                    Ok(())
                })
                .await;
            // Its asks' answers were dropped with it, so each socket hears that it failed.
            if let Err(error) = read {
                tracing::warn!(%error, "sync: access not read");
            }
        }
    }
}

fn answer(conn: &Snapshot<'_>, app: &AppState, asks: Vec<Ask>) {
    let (rooms_only, others): (Vec<_>, Vec<_>) =
        asks.into_iter().partition(|ask| ask.ids.rooms_only());
    match shared_rooms(conn, &rooms_only) {
        Ok(mut rooms) => {
            for ask in rooms_only {
                let mut access = ViewerAccess::default();
                access.messages.rooms = rooms.remove(&ask.viewer).unwrap_or_default();
                access
                    .messages
                    .rooms
                    .retain(|id| ask.ids.rooms.contains(id));
                let _ = ask.answer.send(Ok(access));
            }
        }
        Err(error) => tracing::warn!(%error, "sync: room access not read"),
    }
    for ask in others {
        let _ = ask
            .answer
            .send(ViewerAccess::load(conn, app, ask.viewer, ask.ids));
    }
}

/// The live rooms each asking viewer is in, of those any of them asked about.
fn shared_rooms(conn: &Snapshot<'_>, asks: &[Ask]) -> Result<HashMap<i64, BTreeSet<i64>>> {
    let mut rooms = HashMap::<i64, BTreeSet<i64>>::new();
    if asks.is_empty() {
        return Ok(rooms);
    }
    let asked: BTreeSet<i64> = asks
        .iter()
        .flat_map(|ask| &ask.ids.rooms)
        .copied()
        .collect();
    let viewers: BTreeSet<i64> = asks.iter().map(|ask| ask.viewer).collect();
    let mut statement = conn.prepare_cached(
        "SELECT m.user_id,r.id FROM rooms r CROSS JOIN memberships m ON m.room_id=r.id
         WHERE r.id IN (SELECT value FROM json_each(?1)) AND r.deleted_at IS NULL
         AND m.user_id IN (SELECT value FROM json_each(?2))",
    )?;
    let mut rows = statement.query(rusqlite::params![
        serde_json::json!(asked).to_string(),
        serde_json::json!(viewers).to_string()
    ])?;
    while let Some(row) = rows.next()? {
        rooms.entry(row.get(0)?).or_default().insert(row.get(1)?);
    }
    Ok(rooms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_viewer_gets_their_own_live_rooms() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE rooms(id INTEGER PRIMARY KEY, deleted_at TEXT);
             CREATE TABLE memberships(room_id INTEGER, user_id INTEGER);
             INSERT INTO rooms VALUES (1,NULL),(2,NULL),(3,'2026-01-01'),(4,NULL);
             INSERT INTO memberships VALUES (1,10),(2,10),(3,10),(2,11),(4,11),(1,12);",
        )
        .unwrap();
        let ask = |viewer, rooms: &[i64]| Ask {
            viewer,
            ids: BatchIds {
                rooms: rooms.iter().copied().collect(),
                ..Default::default()
            },
            answer: oneshot::channel().0,
        };
        let conn = Snapshot::begin(&conn).unwrap();
        let asks = [
            ask(10, &[1, 3]),
            ask(11, &[2]),
            ask(10, &[2]),
            ask(13, &[1]),
        ];
        let rooms = shared_rooms(&conn, &asks).unwrap();
        // Among every room asked about; `answer` narrows each to its own.
        assert_eq!(rooms[&10], [1, 2].into());
        assert_eq!(rooms[&11], [2].into());
        assert!(!rooms.contains_key(&12) && !rooms.contains_key(&13));
        assert!(shared_rooms(&conn, &[]).unwrap().is_empty());
    }
}
