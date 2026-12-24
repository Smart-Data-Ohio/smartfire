//! `ActionController::RateLimiting`: `rate_limit to:, within:, by:, with:, store:, name:, scope:`.
//!
//! Rails counts in its cache store: `store.increment("rate-limit:#{scope}:#{name}:#{by}", 1,
//! expires_in: within)`, and the request is limited once the count passes `to`. The expiry is set
//! when the counter starts and not moved by later increments (Redis' `EXPIRE ... NX`, and
//! `MemoryStore` keeps the entry's `expires_at`), so each key gets a fixed window from its first
//! request. A limited request still counts.
//!
//! The kit keeps one [`RateLimitStore`] for the app (what `Rails.cache`, one Redis for every Puma
//! worker, is to Rails; the port is one process). A limit can bring its own store, as
//! `csp_reports` does with its per-process `MemoryStore`.

use std::cmp::Reverse;
use std::collections::hash_map::RandomState;
use std::collections::{BinaryHeap, HashMap};
use std::hash::BuildHasher;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};

/// How many keys get a counter of their own at a time. Callers choose some keys, so past this new
/// ones share the [`SHARED`] counters.
const EXACT: usize = 100_000;
/// How many counters each window length has for the keys beyond [`EXACT`].
const SHARED: u64 = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key {
    /// The key's digest, so a counter takes the same memory whatever the key's length.
    Exact([u8; 32]),
    Shared(SignedDuration, u64),
}

#[derive(Debug, Default)]
struct Counters {
    live: HashMap<Key, u64>,
    /// How many of `live` are exact.
    exact: usize,
    /// Each live counter once, the next to expire first: an expiry never moves.
    expiries: BinaryHeap<Reverse<(Timestamp, Key)>>,
    /// How many expiries have been looked at.
    #[cfg(test)]
    examined: usize,
}

impl Counters {
    /// Drops the counters whose window has ended, and looks at one more.
    fn expire(&mut self, now: Timestamp) {
        while let Some(&Reverse((expires_at, key))) = self.expiries.peek() {
            #[cfg(test)]
            {
                self.examined += 1;
            }
            if expires_at > now {
                return;
            }
            self.expiries.pop();
            self.live.remove(&key);
            self.exact -= usize::from(matches!(key, Key::Exact(_)));
        }
    }

    fn count(&mut self, key: Key, within: SignedDuration, now: Timestamp) -> u64 {
        if let Some(count) = self.live.get_mut(&key) {
            *count += 1;
            return *count;
        }
        self.live.insert(key, 1);
        self.exact += usize::from(matches!(key, Key::Exact(_)));
        self.expiries.push(Reverse((now + within, key)));
        1
    }
}

/// Counters with a fixed expiry each: `ActiveSupport::Cache::Store#increment` with `expires_in`.
///
/// A live counter is never dropped to make room. Once [`EXACT`] keys have one, a new key counts in
/// one of the [`SHARED`] counters of its window length, together with the other keys that hash
/// there. Such a key can be limited early, by its neighbors' requests, but its own always count.
#[derive(Debug)]
pub struct RateLimitStore {
    counters: Mutex<Counters>,
    hasher: RandomState,
    exact: usize,
}

impl Default for RateLimitStore {
    fn default() -> Self {
        Self {
            counters: Mutex::default(),
            hasher: RandomState::new(),
            exact: EXACT,
        }
    }
}

impl RateLimitStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// `increment(key, 1, expires_in: within)`: the count after this request. An expired counter
    /// starts over at 1 with a new window.
    pub fn increment(&self, key: &str, within: SignedDuration, now: Timestamp) -> u64 {
        let mut counters = self
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.expire(now);
        let (exact, shared) = self.keys(key, within);
        // A key that began in a shared counter stays there until that window ends.
        let key = if !counters.live.contains_key(&exact)
            && (counters.exact >= self.exact || counters.live.contains_key(&shared))
        {
            shared
        } else {
            exact
        };
        counters.count(key, within, now)
    }

    /// The count so far for `key`, without adding to it.
    pub fn current(&self, key: &str, within: SignedDuration, now: Timestamp) -> u64 {
        let mut counters = self
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.expire(now);
        let (exact, shared) = self.keys(key, within);
        let count = |key| counters.live.get(&key).copied();
        count(exact).or_else(|| count(shared)).unwrap_or(0)
    }

    /// Takes back one `increment` of `key` whose window is still running.
    pub fn refund(&self, key: &str, within: SignedDuration, now: Timestamp) {
        let mut counters = self
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counters.expire(now);
        let (exact, shared) = self.keys(key, within);
        let key = if counters.live.contains_key(&exact) {
            exact
        } else {
            shared
        };
        if let Some(count) = counters.live.get_mut(&key) {
            *count = count.saturating_sub(1);
        }
    }

    fn keys(&self, key: &str, within: SignedDuration) -> (Key, Key) {
        (
            Key::Exact(Sha256::digest(key).into()),
            Key::Shared(within, self.hasher.hash_one(key) % SHARED),
        )
    }

    /// `Rails.cache.clear`, for tests.
    pub fn clear(&self) {
        *self
            .counters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Counters::default();
    }
}

/// The address a per-address limit counts by. An IPv6 subscriber holds at least a /64 and can send
/// from any address in it, so IPv6 callers count by that network. Not for bans or the audit log,
/// which keep the exact address.
pub fn address_key(address: &str) -> String {
    match address.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(IpAddr::V6(ip)) => {
            let [a, b, c, d, ..] = ip.segments();
            format!("{a:x}:{b:x}:{c:x}:{d:x}::/64")
        }
        Ok(ip) => ip.to_string(),
        Err(_) => address.to_string(),
    }
}

/// One `rate_limit` declaration. `scope` defaults to the controller path and `by` (given when
/// checking) to the caller's address ([`address_key`]).
#[derive(Debug, Clone)]
pub struct RateLimit {
    pub to: u64,
    pub within: SignedDuration,
    pub scope: &'static str,
    pub name: Option<&'static str>,
    /// `store:`; `None` is the app's store.
    pub store: Option<Arc<RateLimitStore>>,
}

impl RateLimit {
    /// `rate_limit to:, within:` in the controller at `scope` (its `controller_path`).
    pub fn new(scope: &'static str, to: u64, within: SignedDuration) -> Self {
        Self {
            to,
            within,
            scope,
            name: None,
            store: None,
        }
    }

    /// `name:`, for a second limit in the same controller.
    pub fn named(mut self, name: &'static str) -> Self {
        self.name = Some(name);
        self
    }

    /// `store:`
    pub fn store(mut self, store: Arc<RateLimitStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// `["rate-limit", scope, name, by].compact.join(":")`
    pub fn cache_key(&self, by: &str) -> String {
        [Some("rate-limit"), Some(self.scope), self.name, Some(by)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(":")
    }

    /// Counts this request in `store` (or the limit's own) and says whether it's over the limit.
    pub fn exceeded(&self, store: &RateLimitStore, by: &str, now: Timestamp) -> bool {
        self.count(store, by, now) > self.to
    }

    /// Counts this request in `store` (or the limit's own) and returns the count.
    pub fn count(&self, store: &RateLimitStore, by: &str, now: Timestamp) -> u64 {
        let store = self.store.as_deref().unwrap_or(store);
        store.increment(&self.cache_key(by), self.within, now)
    }

    /// Whether the requests counted so far use the limit up, without counting this one.
    pub fn reached(&self, store: &RateLimitStore, by: &str, now: Timestamp) -> bool {
        let store = self.store.as_deref().unwrap_or(store);
        store.current(&self.cache_key(by), self.within, now) >= self.to
    }

    /// Takes back a request counted by [`RateLimit::exceeded`], for a limit on failures only.
    pub fn refund(&self, store: &RateLimitStore, by: &str, now: Timestamp) {
        let store = self.store.as_deref().unwrap_or(store);
        store.refund(&self.cache_key(by), self.within, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_767_268_800 + seconds).unwrap()
    }

    #[test]
    fn a_limit_is_reached_by_what_was_counted_and_asking_counts_nothing() {
        let store = RateLimitStore::new();
        let limit = RateLimit::new("users", 2, SignedDuration::from_mins(15));
        assert!(!limit.reached(&store, "a", at(0)));
        assert_eq!(limit.count(&store, "a", at(0)), 1);
        assert!(!limit.reached(&store, "a", at(1)));
        assert_eq!(limit.count(&store, "a", at(1)), 2);
        assert!(limit.reached(&store, "a", at(2)));
        assert!(!limit.reached(&store, "b", at(2)));
        assert!(!limit.reached(&store, "a", at(15 * 60)));
    }

    #[test]
    fn cache_keys_match_rails() {
        let limit = RateLimit::new("sessions", 10, SignedDuration::from_mins(3));
        assert_eq!(limit.cache_key("10.3.0.1"), "rate-limit:sessions:10.3.0.1");
        assert_eq!(
            limit.clone().named("google").cache_key("10.3.0.1"),
            "rate-limit:sessions:google:10.3.0.1"
        );
    }

    #[test]
    fn limits_after_to_requests_until_the_window_from_the_first_ends() {
        let store = RateLimitStore::new();
        let limit = RateLimit::new("sessions", 3, SignedDuration::from_mins(3));
        let hits: Vec<bool> = (0..5)
            .map(|i| limit.exceeded(&store, "10.0.0.1", at(i * 30)))
            .collect();
        assert_eq!(hits, [false, false, false, true, true]);
        assert!(
            !limit.exceeded(&store, "10.0.0.2", at(150)),
            "each `by` has its own counter"
        );
        // Later hits didn't move the expiry: the window ends 3 minutes after the first.
        assert!(limit.exceeded(&store, "10.0.0.1", at(179)));
        assert!(!limit.exceeded(&store, "10.0.0.1", at(180)), "reset");
        assert!(!limit.exceeded(&store, "10.0.0.1", at(181)));
    }

    #[test]
    fn a_refunded_request_leaves_room_for_another() {
        let store = RateLimitStore::new();
        let limit = RateLimit::new("sessions", 1, SignedDuration::from_mins(3));
        for second in 0..5 {
            assert!(!limit.exceeded(&store, "a", at(second)));
            limit.refund(&store, "a", at(second));
        }
        assert!(!limit.exceeded(&store, "a", at(5)));
        assert!(limit.exceeded(&store, "a", at(6)));
        // Nothing to take back once the window ended, or for a key that never counted.
        limit.refund(&store, "a", at(200));
        limit.refund(&store, "b", at(200));
        assert!(!limit.exceeded(&store, "a", at(200)));
        assert!(limit.exceeded(&store, "a", at(201)));
    }

    #[test]
    fn counting_looks_only_at_expired_counters() {
        let store = RateLimitStore::new();
        let within = SignedDuration::from_mins(1);
        for i in 0..1000 {
            assert_eq!(store.increment(&format!("key {i}"), within, at(0)), 1);
        }
        assert!(store.counters.lock().unwrap().examined <= 1000);
        assert_eq!(store.increment("later", within, at(30)), 1);
        assert_eq!(store.increment("key 7", within, at(59)), 2);
        assert_eq!(store.increment("key 7", within, at(60)), 1);
        let counters = store.counters.lock().unwrap();
        assert_eq!(counters.live.len(), 2, "every ended window is dropped");
        assert_eq!(counters.expiries.len(), 2);
        assert_eq!(counters.exact, 2);
        assert!(counters.examined <= 2003, "{}", counters.examined);
    }

    #[test]
    fn a_full_store_forgets_no_counter_and_stays_bounded() {
        let store = RateLimitStore {
            exact: 100,
            ..RateLimitStore::new()
        };
        let within = SignedDuration::from_mins(1);
        for _ in 0..5 {
            store.increment("limited", within, at(0));
        }
        for i in 0..100_000 {
            store.increment(&format!("other {i}"), within, at(1));
        }
        let live = store.counters.lock().unwrap().live.len();
        assert!(live <= 100 + SHARED as usize, "{live} counters");
        assert_eq!(store.increment("limited", within, at(2)), 6);

        // A key without a counter of its own is still counted.
        let before = store.increment("late", within, at(2));
        assert!(store.increment("late", within, at(3)) > before);
        // Also once there is room again: its shared counter is still live.
        let store = RateLimitStore { exact: 1, ..store };
        store.clear();
        store.increment("first", within, at(0));
        assert_eq!(store.increment("second", within, at(30)), 1);
        assert_eq!(store.increment("second", within, at(70)), 2);
        assert_eq!(store.increment("second", within, at(90)), 1);
    }

    #[test]
    fn addresses_count_by_ipv4_address_or_ipv6_network() {
        assert_eq!(address_key("203.0.113.7"), "203.0.113.7");
        assert_eq!(address_key("::ffff:203.0.113.7"), "203.0.113.7");
        assert_eq!(address_key("2001:db8:1:2::1"), "2001:db8:1:2::/64");
        assert_eq!(
            address_key("2001:db8:1:2:ffff:ffff:ffff:ffff"),
            address_key("2001:db8:1:2::1")
        );
        assert_ne!(
            address_key("2001:db8:1:3::1"),
            address_key("2001:db8:1:2::1")
        );
        assert_eq!(address_key(""), "");
    }

    #[test]
    fn a_limit_with_its_own_store_counts_there() {
        let (app, own) = (RateLimitStore::new(), Arc::new(RateLimitStore::new()));
        let limit =
            RateLimit::new("csp_reports", 1, SignedDuration::from_mins(1)).store(own.clone());
        assert!(!limit.exceeded(&app, "ip", at(0)));
        assert!(limit.exceeded(&app, "ip", at(1)));
        assert_eq!(
            app.increment(
                "rate-limit:csp_reports:ip",
                SignedDuration::from_mins(1),
                at(2)
            ),
            1
        );
        own.clear();
        assert!(!limit.exceeded(&app, "ip", at(3)));
    }
}
