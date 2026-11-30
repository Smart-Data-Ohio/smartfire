//! Slack quotas are shared by callers using the same workspace and API method.
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio::time::{Instant, sleep_until};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MethodBucket {
    Auth,
    UsersList,
    ConversationsList,
    ConversationsMembers,
    ConversationsHistory,
    ConversationsReplies,
}

impl MethodBucket {
    fn quota(self) -> (u32, u32) {
        match self {
            Self::Auth => (50, 4),
            Self::UsersList | Self::ConversationsList => (20, 3),
            Self::ConversationsMembers => (90, 6),
            Self::ConversationsHistory | Self::ConversationsReplies => (50, 5),
        }
    }
}

struct Bucket {
    // When the last reserved token will have been replenished.
    replenished: Instant,
    blocked_until: Instant,
    interval: Duration,
    generation: u64,
}

impl Bucket {
    fn new(method: MethodBucket) -> Self {
        let now = Instant::now();
        Self {
            replenished: now,
            blocked_until: now,
            interval: Duration::from_secs(60) / method.quota().0,
            generation: 0,
        }
    }

    fn reserve(&mut self, burst: u32) -> Instant {
        let now = Instant::now().max(self.blocked_until);
        let slot = self
            .replenished
            .checked_sub(self.interval * (burst - 1))
            .unwrap_or(now)
            .max(now);
        self.replenished = self.replenished.max(slot) + self.interval;
        slot
    }
}

#[derive(Default)]
pub struct SlackRateLimiter {
    buckets: Mutex<HashMap<(i64, MethodBucket), Bucket>>,
}

impl SlackRateLimiter {
    pub async fn acquire(&self, workspace: i64, method: MethodBucket) {
        let key = (workspace, method);
        loop {
            let (slot, generation) = {
                let mut buckets = self.buckets.lock().unwrap();
                let bucket = buckets.entry(key).or_insert_with(|| Bucket::new(method));
                (bucket.reserve(method.quota().1), bucket.generation)
            };
            if slot > Instant::now() {
                sleep_until(slot).await;
            }
            // A 429 while we slept invalidates all earlier reservations.
            if self.buckets.lock().unwrap()[&key].generation == generation {
                return;
            }
        }
    }

    pub fn note_rate_limited(&self, workspace: i64, method: MethodBucket, retry_after: Duration) {
        let mut buckets = self.buckets.lock().unwrap();
        let bucket = buckets
            .entry((workspace, method))
            .or_insert_with(|| Bucket::new(method));
        let (rate, burst) = method.quota();
        // Bound untrusted header arithmetic to a representable monotonic deadline.
        let until = Instant::now() + retry_after.min(Duration::from_secs(u32::MAX.into()));
        bucket.blocked_until = bucket.blocked_until.max(until);
        bucket.interval = (bucket.interval.mul_f64(1.25)).min(Duration::from_secs(120) / rate);
        bucket.replenished = bucket.blocked_until + bucket.interval * (burst - 1);
        bucket.generation += 1;
    }

    pub fn note_success(&self, workspace: i64, method: MethodBucket) {
        if let Some(bucket) = self.buckets.lock().unwrap().get_mut(&(workspace, method)) {
            let base = Duration::from_secs(60) / method.quota().0;
            bucket.interval = bucket.interval.saturating_sub(base / 20).max(base);
        }
    }
}
