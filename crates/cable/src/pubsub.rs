//! Disconnect subscriptions share a sequence with the sync ring.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::stream::{BoxStream, StreamExt};
use tokio::sync::broadcast;

use crate::socket::Frame;

/// Publication order is assigned under the hub lock, shared across broadcastings (including
/// the internal disconnect channel). It stays off the wire.
#[derive(Clone)]
pub(crate) struct Delivery {
    pub sequence: u64,
    pub frame: Frame,
}

pub struct Hub {
    capacity: usize,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    streams: HashMap<String, broadcast::Sender<Delivery>>,
    sequence: u64,
    #[cfg(feature = "test-support")]
    publications: Option<std::sync::Weak<Publications>>,
    /// Record publications to broadcastings nobody follows too.
    #[cfg(feature = "test-support")]
    capture_unfollowed: bool,
}

/// Explicit test observer of real publications, before asynchronous socket delivery.
/// The hub retains only a weak handle; dropping the capture stops recording.
#[cfg(feature = "test-support")]
pub struct PublicationCapture(Arc<Publications>);

#[cfg(feature = "test-support")]
type Publications = Mutex<Vec<(String, String)>>;

#[cfg(feature = "test-support")]
impl PublicationCapture {
    pub fn take(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RecvError {
    /// The subscriber missed messages; its connection must be closed.
    Lagged,
    Closed,
}

impl Hub {
    pub fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            capacity,
            state: Mutex::new(State::default()),
        })
    }

    /// Publishes to every current subscriber of `broadcasting`. Returns how many received it.
    pub fn broadcast(&self, broadcasting: &str, payload: &str) -> usize {
        let mut state = self.state.lock().unwrap();
        state.sequence += 1;
        let sequence = state.sequence;
        #[cfg(feature = "test-support")]
        if (state.capture_unfollowed || state.streams.contains_key(broadcasting))
            && let Some(capture) = state
                .publications
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
        {
            // The same lock assigns sequence and sends to subscribers. Never sort this log.
            capture
                .lock()
                .unwrap()
                .push((broadcasting.into(), payload.into()));
        }
        state
            .streams
            .get(broadcasting)
            .and_then(|sender| {
                sender
                    .send(Delivery {
                        sequence,
                        frame: payload.into(),
                    })
                    .ok()
            })
            .unwrap_or(0)
    }

    /// Takes the next publication sequence for something published outside the broadcastings
    /// (the sync ring), running `publish` under the same lock so it lands in sequence order.
    pub(crate) fn sequenced<R>(&self, publish: impl FnOnce(u64) -> R) -> R {
        let mut state = self.state.lock().unwrap();
        state.sequence += 1;
        publish(state.sequence)
    }

    /// A refused publication keeps the current sequence. Check and publish under the hub lock.
    pub(crate) fn try_sequenced<R, E>(
        &self,
        publish: impl FnOnce(u64) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut state = self.state.lock().unwrap();
        let sequence = state.sequence + 1;
        let result = publish(sequence)?;
        state.sequence = sequence;
        Ok(result)
    }

    /// The latest publication sequence taken: every publication from here on gets a later one.
    pub(crate) fn sequence(&self) -> u64 {
        self.state.lock().unwrap().sequence
    }

    pub(crate) fn subscribe(self: &Arc<Self>, broadcasting: &str) -> Subscriber {
        let mut state = self.state.lock().unwrap();
        let receiver = state
            .streams
            .entry(broadcasting.to_string())
            .or_insert_with(|| broadcast::channel(self.capacity).0)
            .subscribe();
        Subscriber {
            hub: self.clone(),
            broadcasting: broadcasting.to_string(),
            receiver: Some(receiver),
        }
    }

    /// Number of broadcastings with at least one live subscriber channel.
    pub fn stream_count(&self) -> usize {
        self.state.lock().unwrap().streams.len()
    }

    #[cfg(feature = "test-support")]
    pub fn capture_publications(&self) -> PublicationCapture {
        let capture = Arc::new(Mutex::new(Vec::new()));
        self.state.lock().unwrap().publications = Some(Arc::downgrade(&capture));
        PublicationCapture(capture)
    }

    /// Like [`Hub::capture_publications`], but every publication, followed or not: for tests
    /// that compare everything two paths broadcast.
    #[cfg(feature = "test-support")]
    pub fn capture_every_publication(&self) -> PublicationCapture {
        let capture = self.capture_publications();
        self.state.lock().unwrap().capture_unfollowed = true;
        capture
    }

    fn release(&self, broadcasting: &str) {
        let mut state = self.state.lock().unwrap();
        if state
            .streams
            .get(broadcasting)
            .is_some_and(|sender| sender.receiver_count() == 0)
        {
            state.streams.remove(broadcasting);
        }
    }
}

pub(crate) struct Subscriber {
    hub: Arc<Hub>,
    broadcasting: String,
    receiver: Option<broadcast::Receiver<Delivery>>,
}

impl Subscriber {
    #[cfg(test)]
    pub async fn recv(&mut self) -> Result<Frame, RecvError> {
        self.recv_delivery().await.map(|delivery| delivery.frame)
    }

    async fn recv_delivery(&mut self) -> Result<Delivery, RecvError> {
        match self
            .receiver
            .as_mut()
            .expect("receiver is present until drop")
            .recv()
            .await
        {
            Ok(frame) => Ok(frame),
            Err(broadcast::error::RecvError::Lagged(_)) => Err(RecvError::Lagged),
            Err(broadcast::error::RecvError::Closed) => Err(RecvError::Closed),
        }
    }

    pub(crate) fn ordered_deliveries(self) -> BoxStream<'static, Result<Delivery, RecvError>> {
        futures_util::stream::unfold(self, |mut subscriber| async move {
            match subscriber.recv_delivery().await {
                Err(RecvError::Closed) => None,
                result => Some((result, subscriber)),
            }
        })
        .boxed()
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        drop(self.receiver.take());
        self.hub.release(&self.broadcasting);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn delivers_to_every_subscriber_and_cleans_up() {
        let hub = Hub::new(8);
        let mut a = hub.subscribe("room");
        let mut b = hub.subscribe("room");
        assert_eq!(hub.broadcast("room", "1"), 2);
        assert_eq!(a.recv().await.unwrap(), "1");
        assert_eq!(b.recv().await.unwrap(), "1");
        drop(a);
        assert_eq!(hub.stream_count(), 1);
        drop(b);
        assert_eq!(hub.stream_count(), 0);
        assert_eq!(hub.broadcast("room", "2"), 0);
    }

    #[tokio::test]
    async fn slow_subscribers_see_lag_instead_of_gaps() {
        let hub = Hub::new(2);
        let mut slow = hub.subscribe("room");
        for i in 0..5 {
            hub.broadcast("room", &i.to_string());
        }
        assert_eq!(slow.recv().await, Err(RecvError::Lagged));
    }
}
