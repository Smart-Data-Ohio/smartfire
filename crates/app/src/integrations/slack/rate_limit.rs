//! Slack quotas are shared by callers using the same workspace and API method.
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

use tokio::time::{Instant, sleep_until};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MethodBucket {
    Auth,
    UsersList,
    ConversationsList,
    ConversationsMembers,
    ConversationsHistory,
    ConversationsInfo,
    ConversationsReplies,
}

impl MethodBucket {
    fn quota(self) -> (u32, u32) {
        match self {
            Self::Auth => (50, 4),
            Self::UsersList | Self::ConversationsList => (20, 3),
            Self::ConversationsMembers => (90, 6),
            Self::ConversationsHistory | Self::ConversationsReplies | Self::ConversationsInfo => {
                (50, 5)
            }
        }
    }
}

struct Bucket {
    // When the last consumed token will have been replenished.
    replenished: Instant,
    blocked_until: Instant,
    interval: Duration,
    queue: VecDeque<u64>,
    changed: Arc<Notify>,
}

impl Bucket {
    fn new(method: MethodBucket) -> Self {
        let now = Instant::now();
        Self {
            replenished: now,
            blocked_until: now,
            interval: Duration::from_secs(60) / method.quota().0,
            queue: VecDeque::new(),
            changed: Arc::new(Notify::new()),
        }
    }

    fn slot(&self, burst: u32, position: u32, now: Instant) -> Instant {
        let now = now.max(self.blocked_until);
        (self.replenished.max(now) + self.interval * position)
            .checked_sub(self.interval * (burst - 1))
            .unwrap_or(now)
            .max(now)
    }
}

type BucketKey = (i64, MethodBucket);

pub const MAX_RETRY_AFTER: u64 = 900;

#[derive(Default)]
pub struct SlackRateLimiter {
    buckets: Mutex<HashMap<BucketKey, Bucket>>,
    next_ticket: AtomicU64,
}

struct Reservation<'a> {
    limiter: &'a SlackRateLimiter,
    key: BucketKey,
    ticket: u64,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut buckets = self.limiter.buckets.lock().unwrap();
        let bucket = buckets.get_mut(&self.key).expect("registered bucket");
        if let Some(position) = bucket
            .queue
            .iter()
            .position(|ticket| *ticket == self.ticket)
        {
            bucket.queue.remove(position);
            bucket.changed.notify_waiters();
        }
    }
}

impl SlackRateLimiter {
    pub async fn acquire(&self, workspace: i64, method: MethodBucket) {
        self.acquire_with_max_wait(workspace, method, Duration::MAX)
            .await
            .expect("unbounded wait");
    }

    pub async fn acquire_with_max_wait(
        &self,
        workspace: i64,
        method: MethodBucket,
        max_wait: Duration,
    ) -> Result<(), Duration> {
        let key = (workspace, method);
        let started = Instant::now();
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        let changed = {
            let mut buckets = self.buckets.lock().unwrap();
            let bucket = buckets.entry(key).or_insert_with(|| Bucket::new(method));
            bucket.queue.push_back(ticket);
            bucket.changed.clone()
        };
        let _reservation = Reservation {
            limiter: self,
            key,
            ticket,
        };
        loop {
            let notified = changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let wake_at = {
                let mut buckets = self.buckets.lock().unwrap();
                let bucket = buckets.get_mut(&key).expect("registered bucket");
                let now = Instant::now();
                let position = bucket
                    .queue
                    .iter()
                    .position(|queued| *queued == ticket)
                    .expect("registered reservation");
                let slot = bucket.slot(method.quota().1, position as u32, now);
                if position == 0 && slot == now {
                    bucket.replenished = bucket.replenished.max(now) + bucket.interval;
                    bucket.queue.pop_front();
                    changed.notify_waiters();
                    return Ok(());
                }
                if slot.saturating_duration_since(started) > max_wait
                    || now.saturating_duration_since(started) >= max_wait
                {
                    return Err(slot.saturating_duration_since(now));
                }
                if position == 0 {
                    Some(slot)
                } else {
                    started.checked_add(max_wait)
                }
            };
            if let Some(slot) = wake_at {
                tokio::select! {
                    () = &mut notified => {}
                    () = sleep_until(slot) => {}
                }
            } else {
                (&mut notified).await;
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
        let until = Instant::now() + retry_after.min(Duration::from_secs(MAX_RETRY_AFTER));
        bucket.blocked_until = bucket.blocked_until.max(until);
        bucket.interval = (bucket.interval.mul_f64(1.25)).min(Duration::from_secs(120) / rate);
        bucket.replenished = bucket.blocked_until + bucket.interval * (burst - 1);
        bucket.changed.notify_waiters();
    }

    pub fn note_success(&self, workspace: i64, method: MethodBucket) {
        if let Some(bucket) = self.buckets.lock().unwrap().get_mut(&(workspace, method)) {
            let base = Duration::from_secs(60) / method.quota().0;
            bucket.interval = bucket.interval.saturating_sub(base / 20).max(base);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn slack_queue_wakes_all_waiters_after_the_head_is_cancelled() {
        let limiter = SlackRateLimiter::default();
        let bucket = MethodBucket::ConversationsHistory;
        for _ in 0..5 {
            limiter.acquire(1, bucket).await;
        }

        let mut waiters: Vec<_> = (0..7)
            .map(|_| Box::pin(limiter.acquire(1, bucket)))
            .collect();
        for waiter in &mut waiters {
            assert!(futures_util::FutureExt::now_or_never(waiter).is_none());
        }
        drop(waiters.remove(0));
        let started = Instant::now();
        let first = tokio::time::timeout(Duration::from_millis(1201), &mut waiters[0]);
        first
            .await
            .expect("cancelling the head wakes the next reservation");
        assert_eq!(started.elapsed(), Duration::from_millis(1200));
        drop(waiters.remove(0));
        tokio::time::timeout(
            Duration::from_secs(7),
            futures_util::future::join_all(waiters),
        )
        .await
        .expect("each consumed token wakes the next reservation");
        assert_eq!(started.elapsed(), Duration::from_millis(7200));
    }
}
