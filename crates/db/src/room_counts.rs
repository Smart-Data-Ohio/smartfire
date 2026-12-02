//! Which live connections hold a count in each membership's `connections`, shared by every
//! protocol that counts them (the SPA's sync connections and the classic `PresenceChannel`), so a
//! connection takes back only a count it still holds and never one that belongs to the person's
//! other tabs. [`crate::Database`] owns one per database.
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{Membership, Result, Tx};

/// `(user_id, room_id)`: one membership.
type Key = (i64, i64);

/// The holders of each membership's count. Read inside the write that changes the count and
/// updated after it commits; the database's one writer keeps the two in step.
#[derive(Default)]
pub struct RoomCounts {
    holders: Mutex<HashMap<Key, HashSet<u64>>>,
    next_connection: AtomicU64,
}

impl RoomCounts {
    /// A number for a new connection, unique among this database's connections.
    pub fn next_connection(&self) -> u64 {
        self.next_connection.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Whether `connection` holds a count in the membership of `user_id` in `room_id`.
    pub fn holds(&self, user_id: i64, room_id: i64, connection: u64) -> bool {
        self.lock()
            .get(&(user_id, room_id))
            .is_some_and(|holders| holders.contains(&connection))
    }

    /// Counts `connection` in the membership's connections, or renews the count it already
    /// holds. With `read`, as `PresenceChannel#present` does, it also reads the room. A count that
    /// lapsed (nobody renewed it within `CONNECTION_TTL`) is reset: the connection then holds the
    /// only one.
    pub fn count(
        self: &Arc<Self>,
        tx: &mut Tx<'_>,
        membership: &mut Membership,
        connection: u64,
        read: bool,
    ) -> Result<()> {
        let key = (membership.user_id, membership.room_id);
        let lapsed = !membership.is_connected(tx.now());
        let held = !lapsed && self.holds(key.0, key.1, connection);
        match (read, held) {
            (true, true) => Membership::connect(tx, membership, membership.connections)?,
            (true, false) => membership.present(tx)?,
            (false, true) => membership.refresh_connection(tx)?,
            (false, false) => membership.connected(tx)?,
        }
        let counts = self.clone();
        tx.after_commit(move |_| {
            counts.hold(key, connection, lapsed);
            Ok(())
        });
        Ok(())
    }

    /// `refresh_connection` for `connection`: renews the membership's count. One that lapsed is
    /// reset to this connection's alone, as [`Self::count`] resets it.
    pub fn refresh(
        self: &Arc<Self>,
        tx: &mut Tx<'_>,
        membership: &mut Membership,
        connection: u64,
    ) -> Result<()> {
        let key = (membership.user_id, membership.room_id);
        let lapsed = !membership.is_connected(tx.now());
        membership.refresh_connection(tx)?;
        if lapsed {
            let counts = self.clone();
            tx.after_commit(move |_| {
                counts.hold(key, connection, true);
                Ok(())
            });
        }
        Ok(())
    }

    /// Takes `connection`'s count out of the membership's connections, when it still holds one:
    /// a count that lapsed and was reset by another connection belongs to that one.
    pub fn release(
        self: &Arc<Self>,
        tx: &mut Tx<'_>,
        membership: &mut Membership,
        connection: u64,
    ) -> Result<()> {
        let key = (membership.user_id, membership.room_id);
        if !self.holds(key.0, key.1, connection) {
            return Ok(());
        }
        let lapsed = !membership.is_connected(tx.now());
        membership.disconnected(tx)?;
        let counts = self.clone();
        tx.after_commit(move |_| {
            counts.released(key, connection, lapsed);
            Ok(())
        });
        Ok(())
    }

    /// Forgets `connection` in `room_id` (every room with `None`), for a closed connection or a
    /// room it can no longer count in. The database is left as it is.
    pub fn forget(&self, connection: u64, room_id: Option<i64>) {
        self.lock().retain(|&(_, room), holders| {
            if room_id.is_none_or(|id| id == room) {
                holders.remove(&connection);
            }
            !holders.is_empty()
        });
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<Key, HashSet<u64>>> {
        self.holders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `connection` now holds a count. After a lapsed aggregate was reset, it's the only one.
    fn hold(&self, key: Key, connection: u64, lapsed: bool) {
        let mut counts = self.lock();
        let holders = counts.entry(key).or_default();
        if lapsed {
            holders.clear();
        }
        holders.insert(connection);
    }

    /// `connection` gave its count back. A lapsed aggregate took every other count with it.
    fn released(&self, key: Key, connection: u64, lapsed: bool) {
        let mut counts = self.lock();
        if let Some(holders) = counts.get_mut(&key) {
            if lapsed {
                holders.clear();
            } else {
                holders.remove(&connection);
            }
            if holders.is_empty() {
                counts.remove(&key);
            }
        }
    }
}
