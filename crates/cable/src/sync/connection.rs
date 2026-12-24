//! One `/api/v1/sync` socket: authenticate, wait for `hello`, then deliver ring events in
//! batches until the client goes, the person is disconnected (sign-out, ban) or the server
//! restarts.
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use campfire_api_types::{ClientFrame, ServerFrame};
use futures_util::StreamExt;
use tokio::io::WriteHalf;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use super::{Audience, Engine, Entry, Read, USER_TOPIC, Wake, Wire};
use crate::Server;
use crate::pubsub::{Delivery, RecvError};
use crate::server::{ConnectRequest, Identified, internal_channel};
use crate::socket::{Frame, Reader};
use crate::socket::{Incoming, Writer};
use futures_util::{
    FutureExt,
    stream::{BoxStream, SelectAll},
};
use tokio::{io::ReadHalf, task::JoinHandle};

type InternalMessages = SelectAll<BoxStream<'static, Result<Delivery, RecvError>>>;
type Io = hyper_util::rt::TokioIo<hyper::upgrade::Upgraded>;
const INCOMING_CAPACITY: usize = 16;

fn process_internal_reconnect(message: &str) -> Option<bool> {
    let message: serde_json::Value = serde_json::from_str(message).ok()?;
    (message.get("type")? == "disconnect").then(|| message["reconnect"] != false)
}

// Poll at most one ring and a lag notification. A cooperative yield must not
// hide a queued disconnect while the next batch is being prepared.
fn poll_remote_reconnect(internal: &mut InternalMessages, capacity: usize) -> Option<(u64, bool)> {
    for _ in 0..=capacity.next_power_of_two() {
        let message = tokio::task::unconstrained(internal.next())
            .now_or_never()
            .flatten()?;
        if let Ok(message) = message
            && let Some(remote) = process_internal_reconnect(message.frame.as_str())
        {
            return Some((message.sequence, remote));
        }
    }
    None
}

/// Reads the socket until it closes or errors, handing each message to the connection. It stops
/// after a close frame, as the connection does.
pub(crate) fn spawn_reader(
    mut reader: Reader<ReadHalf<Io>>,
) -> (JoinHandle<()>, mpsc::Receiver<Incoming>) {
    let (sender, receiver) = mpsc::channel(INCOMING_CAPACITY);
    let reader = tokio::spawn(async move {
        loop {
            let message = match reader.next().await {
                Ok(message) => message,
                Err(error) if error.kind() == std::io::ErrorKind::InvalidData => Incoming::Invalid,
                Err(_) => break,
            };
            let close = matches!(message, Incoming::Close(_) | Incoming::Invalid);
            if sender.send(message).await.is_err() || close {
                break;
            }
        }
    });
    (reader, receiver)
}

/// Sends a normal close (1000, no reason, as `ClientSocket#close` defaults) and waits briefly
/// for the client to finish the handshake.
pub(crate) async fn close_socket(
    sink: &mut Sink,
    incoming: &mut mpsc::Receiver<Incoming>,
    timeout: std::time::Duration,
) {
    if sink.close(1000).await.is_ok() {
        let _ = tokio::time::timeout(timeout, async {
            while let Some(message) = incoming.recv().await {
                if matches!(message, Incoming::Close(_) | Incoming::Invalid) {
                    break;
                }
            }
        })
        .await;
    }
}

type Sink = Writer<WriteHalf<Io>>;

/// What ends a connection, once decided.
struct Bye {
    reconnect: bool,
    reason: &'static str,
}

impl Bye {
    fn frame(&self) -> Frame {
        encode(&ServerFrame::Bye {
            reconnect: self.reconnect,
            reason: self.reason.to_string(),
        })
    }
}

pub(crate) async fn run<U: Identified + Send + Sync + 'static>(
    server: Server<U>,
    engine: Arc<Engine<U>>,
    io: Io,
    deflate: bool,
    request: ConnectRequest,
) {
    let (read, write) = tokio::io::split(io);
    let mut sink = Writer::new(write, deflate);
    let config = engine.ring.config().clone();
    let close_timeout = server.config().close_timeout;
    let internal_capacity = server.config().stream_capacity;

    // Until the person is known, the socket isn't read, and doesn't count as open.
    let Some(user) = server.authenticator().connect(&request).await else {
        return turn_away(read, &mut sink, close_timeout).await;
    };
    let mut internal = InternalMessages::new();
    let identifier = user.connection_identifier();
    if !identifier.is_empty() {
        internal.push(
            server
                .hub()
                .subscribe(&internal_channel(&identifier))
                .ordered_deliveries(),
        );
        // A sign-out or ban between the check above and that subscription went unheard.
        if server.authenticator().connect(&request).await.is_none() {
            return turn_away(read, &mut sink, close_timeout).await;
        }
    }
    drop(request);
    let _open = SyncObserver::new(&engine);
    let (reader, mut incoming) = spawn_reader(Reader::new(read, deflate));

    // `hello` comes first; nothing else is accepted before it.
    let hello_deadline = Instant::now() + config.hello_timeout;
    let (resume, topics, device_class, active, active_age_secs) = loop {
        let message = tokio::select! {
            message = incoming.recv() => message,
            () = sleep_until(hello_deadline) => {
                let bye = Bye { reconnect: true, reason: "hello_timeout" };
                say_bye(&mut sink, &mut incoming, bye, close_timeout).await;
                return reader.abort();
            }
        };
        match message {
            Some(Incoming::Text(text)) => match serde_json::from_str::<ClientFrame>(&text) {
                Ok(ClientFrame::Hello {
                    v: 1,
                    resume,
                    topics,
                    device_class,
                    active,
                    active_age_secs,
                }) => break (resume, topics, device_class, active, active_age_secs),
                Ok(ClientFrame::Hello { .. }) => {
                    let bye = Bye {
                        reconnect: false,
                        reason: "unsupported_version",
                    };
                    say_bye(&mut sink, &mut incoming, bye, close_timeout).await;
                    return reader.abort();
                }
                _ => tracing::debug!("sync: frame before hello ignored"),
            },
            Some(Incoming::Ping(payload)) => {
                if sink.pong(&payload).await.is_err() {
                    return reader.abort();
                }
            }
            Some(Incoming::Binary | Incoming::Pong) => {}
            Some(Incoming::Close(code)) => {
                let _ = sink.close_reply(code).await;
                return reader.abort();
            }
            Some(Incoming::Invalid) => {
                let _ = sink.close(1002).await;
                return reader.abort();
            }
            None => return reader.abort(),
        }
    };

    let user = Arc::new(user);
    let user_id = engine.handler.user_id(&user);
    // Counted before the resume point is read, so a skip from here on is built instead, or its
    // gap marker lands past the point and is read.
    let _person = OpenPerson::new(&engine, user_id);
    // Read the resume point before opening the session so transitions
    // published while establishing it (such as this person coming online) arrive right after
    // `welcome` instead of being skipped past.
    let point = resume
        .as_ref()
        .map(|point| (point.epoch.as_str(), point.seq));
    let start = engine.ring.resume(point);
    let session = engine
        .handler
        .open(user.clone(), device_class, active, active_age_secs)
        .await;
    let wake = Wake::new(user_id);
    engine.ring.watch(Audience::User(user_id), &wake, start.0);
    engine.ring.watch(Audience::Everyone, &wake, start.0);
    let mut connection = Connection {
        wake,
        engine: engine.clone(),
        session,
        user_id,
        topics: BTreeMap::new(),
        pending: Vec::new(),
        keys: HashSet::new(),
        batch_len: 0,
        flush_at: None,
        flushed_at: None,
        cursor: 0,
        last_sent: Instant::now(),
        checks: TopicChecks::new(Instant::now()),
    };
    if let Some(bye) = connection.follow(topics, Some(start.0)).await {
        say_bye(&mut sink, &mut incoming, bye, close_timeout).await;
        reader.abort();
        return connection.session.close().await;
    }

    let welcome = connection.welcome(start);
    let mut bye = None;
    if connection
        .send(&mut sink, &[encode(&welcome)])
        .await
        .is_err()
    {
        connection.session.close().await;
        return reader.abort();
    }

    let mut restarts = server.restarts();
    let mut last_received = Instant::now();
    loop {
        let ping_at = connection.last_sent + config.ping_after;
        let flush_at = connection.flush_at;
        let mut disconnect = None;
        let mut resync = None;
        tokio::select! {
            biased;
            Some(message) = internal.next() => {
                if let Ok(message) = message
                    && let Some(reconnect) = process_internal_reconnect(message.frame.as_str())
                {
                    disconnect = Some((message.sequence, reconnect));
                }
            }
            Ok(()) = restarts.recv() => bye = Some(Bye { reconnect: true, reason: "server_restart" }),
            message = incoming.recv() => {
                last_received = Instant::now();
                match message {
                    Some(Incoming::Text(text)) => {
                        if let Some(ended) = connection.dispatch(&text).await {
                            bye = Some(ended);
                        }
                    }
                    Some(Incoming::Ping(payload)) => {
                        if sink.pong(&payload).await.is_err() {
                            break;
                        }
                    }
                    Some(Incoming::Binary | Incoming::Pong) => {}
                    Some(Incoming::Close(code)) => {
                        let _ = sink.close_reply(code).await;
                        break;
                    }
                    Some(Incoming::Invalid) => {
                        let _ = sink.close(1002).await;
                        break;
                    }
                    None => break,
                }
            }
            since = connection.wake.changed() => {
                connection.cursor = connection.cursor.max(since);
                resync = connection.catch_up(false);
            }
            () = sleep_until(flush_at.unwrap_or_else(Instant::now)), if flush_at.is_some() => {}
            () = sleep_until(ping_at) => {
                if connection.send(&mut sink, &[encode(&ServerFrame::Ping)]).await.is_err() {
                    break;
                }
            }
            () = sleep_until(last_received + config.client_timeout) => {
                bye = Some(Bye { reconnect: true, reason: "timeout" });
            }
        }

        let gapped = resync.is_some();
        if let Some(remote) =
            connection.disconnect(disconnect, gapped, &mut internal, internal_capacity)
        {
            // Once the person is disconnected, a refetch is moot.
            resync = None;
            bye.get_or_insert(remote);
        }
        if let Some(resync) = resync {
            // Write what came before the gap, then ask for the refetch.
            let frames = connection.take_batches().await;
            if connection.send(&mut sink, &frames).await.is_err()
                || connection
                    .send(&mut sink, &[encode(&resync)])
                    .await
                    .is_err()
            {
                break;
            }
        }
        let due = connection.flush_at.is_some_and(|at| at <= Instant::now());
        if due || connection.full() || bye.is_some() {
            let frames = connection.take_batches().await;
            if connection.send(&mut sink, &frames).await.is_err() {
                break;
            }
        }
        if let Some(bye) = bye.take() {
            say_bye(&mut sink, &mut incoming, bye, close_timeout).await;
            break;
        }
    }

    reader.abort();
    connection.session.close().await;
}

/// Sends `bye`, then closes the socket normally.
async fn say_bye(
    sink: &mut Sink,
    incoming: &mut mpsc::Receiver<Incoming>,
    bye: Bye,
    timeout: std::time::Duration,
) {
    let _ = sink.send(&[bye.frame()]).await;
    close_socket(sink, incoming, timeout).await;
}

/// Says `bye` to a client that isn't signed in and closes the socket. What the client sent is
/// taken off the socket without being decoded: closing with some of it unread would reset the
/// connection, and the client could lose the `bye`.
async fn turn_away(mut read: ReadHalf<Io>, sink: &mut Sink, timeout: std::time::Duration) {
    let bye = Bye {
        reconnect: false,
        reason: "unauthorized",
    };
    let farewell = async {
        sink.send(&[bye.frame()]).await?;
        sink.close(1000).await?;
        sink.shutdown().await?;
        tokio::io::copy(&mut read, &mut tokio::io::sink()).await
    };
    let _ = tokio::time::timeout(timeout, farewell).await;
}

fn encode(frame: &ServerFrame) -> Frame {
    serde_json::to_string(frame)
        .expect("frames serialize")
        .into()
}

/// Counts the socket in [`Engine::people`] as its person's until it's dropped, clearing their
/// gap marker: a skip from here on needs a new one.
struct OpenPerson<U: Send + Sync + 'static>(Arc<Engine<U>>, i64);

impl<U: Send + Sync + 'static> OpenPerson<U> {
    fn new(engine: &Arc<Engine<U>>, user_id: i64) -> Self {
        let mut people = engine.people.lock().unwrap();
        *people.open.entry(user_id).or_default() += 1;
        people.gapped.remove(&user_id);
        drop(people);
        Self(engine.clone(), user_id)
    }
}

impl<U: Send + Sync + 'static> Drop for OpenPerson<U> {
    fn drop(&mut self) {
        let mut people = self.0.people.lock().unwrap();
        if let Some(open) = people.open.get_mut(&self.1) {
            *open -= 1;
            if *open == 0 {
                people.open.remove(&self.1);
            }
        }
    }
}

struct SyncObserver<U: Send + Sync + 'static>(Arc<Engine<U>>);

impl<U: Send + Sync + 'static> SyncObserver<U> {
    fn new(engine: &Arc<Engine<U>>) -> Self {
        engine.presence.lock().unwrap().observers += 1;
        Self(engine.clone())
    }
}

impl<U: Send + Sync + 'static> Drop for SyncObserver<U> {
    fn drop(&mut self) {
        let mut state = self.0.presence.lock().unwrap();
        state.observers -= 1;
        if state.observers == 0 {
            state.last_by_user.clear();
        }
    }
}

/// How many topics a connection had checked in the current minute, allowed or not.
struct TopicChecks {
    since: Instant,
    count: usize,
}

impl TopicChecks {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            count: 0,
        }
    }

    /// Counts `count` more checks, unless that passes `limit` for the minute.
    fn take(&mut self, count: usize, limit: usize, now: Instant) -> bool {
        if now.duration_since(self.since) >= std::time::Duration::from_secs(60) {
            *self = Self::new(now);
        }
        let allowed = self.count + count <= limit;
        if allowed {
            self.count += count;
        }
        allowed
    }
}

struct Connection<U> {
    wake: Arc<Wake>,
    engine: Arc<Engine<U>>,
    session: Box<dyn super::SyncSession>,
    user_id: i64,
    /// The conversation topics followed, each with the ring's head when it was authorized: an
    /// unsubscribe published by then is older than the authorization, so it doesn't apply.
    topics: BTreeMap<String, u64>,
    /// Every event read since the last write, in sequence order, including those a later one
    /// coalesces away: that's settled at the write, after a disconnect's cutoff, so an event
    /// from before the disconnect is never replaced by one that won't go out.
    pending: Vec<Arc<Entry>>,
    keys: HashSet<Arc<str>>,
    batch_len: usize,
    /// When the pending events must go out, once there are any.
    flush_at: Option<Instant>,
    /// When the last batch went out.
    flushed_at: Option<Instant>,
    /// The latest sequence read from the ring.
    cursor: u64,
    last_sent: Instant,
    checks: TopicChecks,
}

impl<U> Drop for Connection<U> {
    fn drop(&mut self) {
        let ring = &self.engine.ring;
        ring.unwatch(Audience::User(self.wake.user), &self.wake);
        ring.unwatch(Audience::Everyone, &self.wake);
        for topic in std::mem::take(&mut self.topics).into_keys() {
            ring.unwatch(Audience::Topic(topic), &self.wake);
        }
    }
}

impl<U> Connection<U> {
    fn unfollow(&mut self, topic: &str) {
        if let Some((topic, _)) = self.topics.remove_entry(topic) {
            self.engine.ring.unwatch(Audience::Topic(topic), &self.wake);
        }
    }

    /// The `welcome` for a `hello` the ring answered with `start` ([`super::Ring::resume`]),
    /// reading what a resumed client missed into the pending batch to go out straight away. The
    /// ring can drop events past the resume point between the two: the client then starts afresh
    /// (`resumed: false`), as for a resume point the ring no longer covers.
    fn welcome(&mut self, (cursor, resumed): (u64, bool)) -> ServerFrame {
        self.cursor = cursor;
        let resumed = resumed && self.catch_up(true).is_none();
        if resumed {
            self.flush_at = self.flush_at.map(|_| Instant::now());
        } else {
            // A fresh start refetches everything, as a `resync` does.
            self.refetched();
        }
        let seq = if resumed { cursor } else { self.cursor };
        ServerFrame::Welcome {
            epoch: self.engine.ring.epoch().to_string(),
            seq: seq as i64,
            resumed,
            replay_through: self.cursor as i64,
            viewer_id: self.user_id,
        }
    }

    /// Reads the ring past the cursor into the pending batch (leaving out live-only events when
    /// `replay`ing for a resumed client). Returns the `resync` to send if the ring dropped events
    /// this connection hadn't read.
    fn catch_up(&mut self, replay: bool) -> Option<ServerFrame> {
        self.catch_up_before(u64::MAX, replay)
    }

    /// [`Connection::catch_up`], reading only events published before `before`.
    fn catch_up_before(&mut self, before: u64, replay: bool) -> Option<ServerFrame> {
        match self.engine.ring.read(self.cursor) {
            Read::Events(mut events, head) => {
                events.retain(|entry| entry.seq < before);
                let head = head.min(before - 1).max(self.cursor);
                // A gap marker for this person: events were skipped for them, as if lost.
                let skipped = events
                    .iter()
                    .any(|entry| entry.gap && entry.delivered_to(self.user_id, |_| false));
                if skipped {
                    return Some(self.lost(head, "skipped"));
                }
                self.cursor = head;
                for entry in events {
                    if !(replay && entry.ephemeral) {
                        self.add(entry);
                    }
                }
                None
            }
            Read::Lost(head) => Some(self.lost(head, "ring_rolled_over")),
        }
    }

    /// The cursor moves to `head` past events this connection didn't get: the `resync` for it.
    /// The only place a `resync` is made, whatever was lost (a gap marker, the ring rolling
    /// over, or either while a resumed `welcome` replays).
    fn lost(&mut self, head: u64, reason: &str) -> ServerFrame {
        self.cursor = head;
        self.refetched();
        let topics = std::iter::once(USER_TOPIC.to_string())
            .chain(self.topics.keys().cloned())
            .collect();
        ServerFrame::Resync {
            topics,
            reason: reason.into(),
        }
    }

    /// The client is told to refetch everything up to the cursor (a `resync`, or a `welcome`
    /// that doesn't resume), which covers every skip so far: the person's gap marker is acted on,
    /// and a skip from here on needs one of its own. A marker past the cursor is still read and
    /// resyncs again. Called by every frame that makes the client refetch, and only by them.
    fn refetched(&self) {
        self.engine.refetched(self.user_id);
    }

    fn add(&mut self, entry: Arc<Entry>) {
        if !entry.delivered_to(self.user_id, |topic| self.topics.contains_key(topic)) {
            return;
        }
        if let Some(topic) = &entry.unsubscribe
            && self
                .topics
                .get(topic)
                .is_some_and(|&authorized_at| entry.seq > authorized_at)
        {
            self.unfollow(topic);
        }
        if entry
            .coalesce
            .as_ref()
            .is_none_or(|key| self.keys.insert(key.clone()))
        {
            self.batch_len += 1;
        }
        self.pending.push(entry);
        if self.flush_at.is_none() {
            let config = self.engine.ring.config();
            let settled = Instant::now() + config.flush_settle;
            self.flush_at = Some(match self.flushed_at {
                Some(at) => settled.max(at + config.flush_interval),
                None => settled,
            });
        }
    }

    /// The `bye` for a remote disconnect: the one `seen` this turn, else one published since.
    /// Like the classic connection, this looks again before anything pending goes out: a
    /// disconnect published after select chose the head's change can precede events
    /// `catch_up` then read. Exactly the events published before the disconnect still go out
    /// (the hub assigns ring and internal-channel sequences under one lock): those not yet
    /// read are read now, and any read past it are dropped. If this turn's catch-up found a gap
    /// (`gapped`), nothing more is read: the cursor stays at the gap and the client's resume
    /// point before it, so a resume starts afresh.
    fn disconnect(
        &mut self,
        seen: Option<(u64, bool)>,
        gapped: bool,
        internal: &mut InternalMessages,
        capacity: usize,
    ) -> Option<Bye> {
        let (sequence, reconnect) = seen.or_else(|| poll_remote_reconnect(internal, capacity))?;
        // A gap before the disconnect ends the reading there, without a `resync`: the person
        // can't refetch once disconnected, and a resume from their cursor starts afresh.
        if !gapped {
            let _ = self.catch_up_before(sequence, false);
        }
        self.pending.retain(|entry| entry.seq < sequence);
        Some(Bye {
            reconnect,
            reason: "remote",
        })
    }

    fn full(&self) -> bool {
        self.batch_len >= self.engine.ring.config().flush_max
    }

    /// Coalesce only after applying any disconnect cutoff. The last entry for each key
    /// consumes it, so the count used by full() doubles as the set used at flush.
    async fn take_batches(&mut self) -> Vec<Frame> {
        if !self.pending.is_empty() {
            self.flushed_at = Some(Instant::now());
        }
        self.flush_at = None;
        let max = self.engine.ring.config().flush_max.max(1);
        let mut outgoing = Vec::with_capacity(self.batch_len);
        for entry in self.pending.drain(..).rev() {
            if entry
                .coalesce
                .as_ref()
                .is_none_or(|key| self.keys.remove(key))
            {
                outgoing.push(entry);
            }
        }
        self.keys.clear();
        self.batch_len = 0;
        outgoing.reverse();
        let wires: Vec<_> = outgoing
            .iter()
            .map(|entry| Wire {
                json: entry.json_for(self.user_id),
                delivery: entry.delivery,
            })
            .collect();
        let events = self.session.events_for_viewer(&wires).await;
        if let ([entry], [event]) = (outgoing.as_slice(), events.as_slice())
            && !matches!(entry.audience, Audience::User(_))
            && std::ptr::eq(event.as_ref(), entry.json.as_ref())
        {
            let frame = entry
                .frame
                .get_or_init(|| Frame::from(format!(r#"{{"t":"batch","events":[{event}]}}"#)));
            return vec![frame.clone()];
        }
        events
            .chunks(max)
            .map(|events| {
                let mut frame = String::from(r#"{"t":"batch","events":["#);
                for (i, event) in events.iter().enumerate() {
                    if i > 0 {
                        frame.push(',');
                    }
                    frame.push_str(event);
                }
                frame.push_str("]}");
                Frame::from(frame)
            })
            .collect()
    }

    async fn send(&mut self, sink: &mut Sink, frames: &[Frame]) -> std::io::Result<()> {
        if frames.is_empty() {
            return Ok(());
        }
        self.last_sent = Instant::now();
        sink.send(frames).await
    }

    /// Adds the topics this connection may follow; the rest are dropped. When a limit or a failed
    /// read would leave the client without a topic it asked for, the connection ends with the
    /// returned `bye` instead: the client's next `hello` names every topic it still wants.
    async fn follow(&mut self, topics: Vec<String>, hello: Option<u64>) -> Option<Bye> {
        let reconnect = |reason| {
            Some(Bye {
                reconnect: true,
                reason,
            })
        };
        let mut topics = self.new_topics(topics);
        if topics.is_empty() {
            return None;
        }
        let config = self.engine.ring.config();
        let (max_topics, max_checks) = (config.max_topics, config.topic_checks_per_minute);
        if self.topics.len() + topics.len() > max_topics {
            tracing::warn!(user_id = self.user_id, "sync: topic limit reached");
            if hello.is_none() {
                return reconnect("too_many_topics");
            }
            // Reconnecting would only repeat this `hello`, so it keeps the first ones.
            topics.truncate(max_topics);
        }
        if !self.checks.take(topics.len(), max_checks, Instant::now()) {
            tracing::warn!(user_id = self.user_id, "sync: too many topics checked");
            return reconnect("too_many_topics");
        }
        let authorized_at = self.engine.ring.head();
        let Some(allowed) = self.session.authorize(&topics).await else {
            return reconnect("unavailable");
        };
        let asked = topics.len();
        topics.retain(|topic| allowed.contains(topic));
        if topics.len() < asked {
            let refused = asked - topics.len();
            tracing::info!(refused, "sync: subscriptions refused");
        }
        for topic in topics {
            self.engine.ring.watch(
                Audience::Topic(topic.clone()),
                &self.wake,
                hello.unwrap_or(authorized_at),
            );
            self.topics.insert(topic, authorized_at);
        }
        None
    }

    /// The conversation topics in a frame that aren't followed yet, each once.
    fn new_topics(&self, topics: Vec<String>) -> Vec<String> {
        let mut seen = HashSet::new();
        topics
            .into_iter()
            .filter(|topic| conversation_topic(topic) && !self.topics.contains_key(topic))
            .filter(|topic| seen.insert(topic.clone()))
            .collect()
    }

    /// Handles a client frame; the `bye` to end with if the connection must close.
    async fn dispatch(&mut self, text: &str) -> Option<Bye> {
        let frame = match serde_json::from_str::<ClientFrame>(text) {
            Ok(frame) => frame,
            Err(error) => {
                tracing::debug!(%error, "sync: unreadable frame");
                return None;
            }
        };
        match frame {
            ClientFrame::Hello { .. } => tracing::debug!("sync: repeated hello ignored"),
            ClientFrame::Sub { topics } => return self.follow(topics, None).await,
            ClientFrame::Unsub { topics } => {
                for topic in topics {
                    self.unfollow(&topic);
                }
            }
            ClientFrame::Typing { conv, on } => {
                if self.topics.contains_key(&conv) {
                    self.session.typing(&conv, on).await;
                }
            }
            ClientFrame::Present { room } => self.session.present(room).await,
            ClientFrame::Absent { room } => self.session.absent(room).await,
            ClientFrame::Hb { active } => {
                if !self.session.heartbeat(active).await {
                    return Some(Bye {
                        reconnect: false,
                        reason: "session_expired",
                    });
                }
            }
        }
        None
    }
}

/// `room:<id>` or `thread:<id>`.
fn conversation_topic(topic: &str) -> bool {
    let id = topic
        .strip_prefix("room:")
        .or_else(|| topic.strip_prefix("thread:"));
    id.is_some_and(|id| !id.is_empty() && id.len() <= 18 && id.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use crate::sync::{Audience, Ring, SyncConfig, SyncHandler, SyncPublication, SyncSession};

    struct Nobody;

    #[async_trait::async_trait]
    impl SyncSession for Nobody {
        async fn authorize(&mut self, topics: &[String]) -> Option<HashSet<String>> {
            Some(topics.iter().cloned().collect())
        }
        async fn typing(&mut self, _: &str, _: bool) {}
        async fn present(&mut self, _: i64) {}
        async fn absent(&mut self, _: i64) {}
        async fn heartbeat(&mut self, _: bool) -> bool {
            true
        }
        async fn close(&mut self) {}
    }

    #[async_trait::async_trait]
    impl SyncHandler<()> for Nobody {
        fn user_id(&self, _: &()) -> i64 {
            1
        }
        async fn open(
            &self,
            _: Arc<()>,
            _: Option<campfire_api_types::DeviceClass>,
            _: Option<bool>,
            _: Option<u32>,
        ) -> Box<dyn SyncSession> {
            Box::new(Nobody)
        }
    }

    fn connection(config: SyncConfig) -> Connection<()> {
        Connection {
            wake: Wake::new(1),
            engine: Arc::new(Engine {
                ring: Ring::new(config),
                handler: Arc::new(Nobody),
                presence: Default::default(),
                people: Default::default(),
                fences: Default::default(),
            }),
            session: Box::new(Nobody),
            user_id: 1,
            topics: [("room:1".to_string(), 0)].into(),
            pending: Vec::new(),
            keys: HashSet::new(),
            batch_len: 0,
            flush_at: None,
            flushed_at: None,
            cursor: 0,
            last_sent: Instant::now(),
            checks: TopicChecks::new(Instant::now()),
        }
    }

    fn publish(connection: &Connection<()>, seq: u64, audience: Audience) {
        let payload = format!(r#"{{"type":"room.read","data":{{"roomId":{seq}}}}}"#);
        connection
            .engine
            .ring
            .push(seq, SyncPublication::new(audience, payload));
    }

    #[test]
    fn topic_checks_are_counted_by_the_minute() {
        let start = Instant::now();
        let mut checks = TopicChecks::new(start);
        assert!(checks.take(3, 4, start));
        assert!(!checks.take(2, 4, start));
        assert!(checks.take(1, 4, start + Duration::from_secs(59)));
        assert!(!checks.take(1, 4, start + Duration::from_secs(59)));
        assert!(checks.take(4, 4, start + Duration::from_secs(60)));
    }

    #[tokio::test]
    async fn only_followers_wake_and_unrelated_rollover_does_not_lose_a_live_event() {
        use futures_util::FutureExt;
        let ring = Ring::new(SyncConfig {
            ring_capacity: 1,
            ..Default::default()
        });
        let a = Wake::new(1);
        let b = Wake::new(2);
        for wake in [&a, &b] {
            ring.watch(Audience::User(wake.user), wake, 0);
            ring.watch(Audience::Everyone, wake, 0);
            ring.watch(Audience::Topic(format!("room:{}", wake.user)), wake, 0);
        }
        let push = |seq, audience| ring.push(seq, SyncPublication::new(audience, "{}".into()));
        push(1, Audience::Topic("room:1".into()));
        assert_eq!(a.changed().now_or_never(), Some(0));
        assert!(b.changed().now_or_never().is_none());
        push(2, Audience::User(1));
        assert_eq!(a.changed().now_or_never(), Some(1));
        assert!(b.changed().now_or_never().is_none());
        push(3, Audience::User(2));
        assert!(a.changed().now_or_never().is_none());
        assert!(matches!(ring.read(b.changed().await), Read::Events(events, 3) if events.len()==1));
        ring.unwatch(Audience::Topic("room:1".into()), &a);
        push(4, Audience::Topic("room:1".into()));
        assert!(a.changed().now_or_never().is_none());
        push(5, Audience::Everyone);
        assert_eq!(a.changed().now_or_never(), Some(4));
        assert_eq!(b.changed().now_or_never(), Some(4));
        ring.skip(6);
        assert!(matches!(ring.read(a.changed().await), Read::Lost(6)));
    }

    #[tokio::test]
    async fn unchanged_single_event_batches_share_the_frame_but_personalized_ones_do_not() {
        let mut c = connection(SyncConfig::default());
        let mut publication =
            SyncPublication::new(Audience::Topic("room:1".into()), r#"{"type":"x"}"#.into());
        publication.personalized = Some(([2].into(), r#"{"type":"y"}"#.into()));
        c.engine.ring.push(1, publication);
        let mut frames = Vec::new();
        for user in [1, 3, 2] {
            c.user_id = user;
            c.cursor = 0;
            c.catch_up(false);
            frames.extend(c.take_batches().await);
        }
        assert!(std::ptr::eq(frames[0].as_str(), frames[1].as_str()));
        assert!(frames[2].as_str().contains(r#""type":"y""#));
    }

    #[test]
    fn a_connection_the_ring_rolled_past_is_told_to_resync() {
        let mut connection = connection(SyncConfig {
            ring_capacity: 2,
            ..SyncConfig::default()
        });
        publish(&connection, 1, Audience::User(1));
        assert!(connection.catch_up(false).is_none());
        assert_eq!(connection.pending.len(), 1);
        for seq in 2..=4 {
            publish(&connection, seq, Audience::Topic("room:1".into()));
        }
        // Seq 2 fell out before this connection read it.
        assert_eq!(
            connection.catch_up(false),
            Some(ServerFrame::Resync {
                topics: vec!["user".into(), "room:1".into()],
                reason: "ring_rolled_over".into()
            }),
        );
        assert_eq!(connection.cursor, 4);
        publish(&connection, 5, Audience::User(1));
        assert!(connection.catch_up(false).is_none());
        assert_eq!(
            connection
                .pending
                .iter()
                .map(|entry| entry.seq)
                .collect::<Vec<_>>(),
            [1, 5]
        );
    }

    /// A skip as [`crate::Server::sync_skipped_for`] records it: a marker unless one is pending.
    fn skip(connection: &Connection<()>, seq: u64) -> bool {
        let needed = connection.engine.gap_needed_for(1);
        if needed {
            connection.engine.ring.push_gap(seq, 1);
        }
        needed
    }

    #[test]
    fn a_rollover_resync_acts_on_a_pending_gap_marker() {
        let mut connection = connection(SyncConfig {
            ring_capacity: 2,
            ..SyncConfig::default()
        });
        assert!(skip(&connection, 1));
        assert!(
            !skip(&connection, 2),
            "pending: the marker stands for this skip too"
        );
        for seq in 3..=5 {
            publish(&connection, seq, Audience::Topic("room:1".into()));
        }
        // The ring rolled past the marker before this connection read it.
        assert_eq!(
            connection.catch_up(false),
            Some(ServerFrame::Resync {
                topics: vec!["user".into(), "room:1".into()],
                reason: "ring_rolled_over".into()
            }),
        );
        // That resync refetched everything: the next skip (a row out of tries, say) is a resync
        // of its own on the same connection.
        assert!(
            skip(&connection, 6),
            "a skip after the resync gets a marker"
        );
        assert_eq!(
            connection.catch_up(false),
            Some(ServerFrame::Resync {
                topics: vec!["user".into(), "room:1".into()],
                reason: "skipped".into()
            }),
        );
        assert!(skip(&connection, 7));
    }

    #[test]
    fn a_fresh_welcome_acts_on_a_pending_gap_marker() {
        let mut connection = connection(SyncConfig::default());
        assert!(skip(&connection, 1));
        // A resume point the ring doesn't cover: the welcome starts afresh, past the marker.
        let start = connection.engine.ring.resume(Some(("another epoch", 0)));
        assert!(matches!(
            connection.welcome(start),
            ServerFrame::Welcome { resumed: false, .. }
        ));
        assert!(
            skip(&connection, 2),
            "a skip after the fresh start gets a marker"
        );
        assert!(connection.catch_up(false).is_some());
    }

    #[test]
    fn a_gap_marker_for_the_person_is_a_resync_and_anyone_elses_is_ignored() {
        let mut connection = connection(SyncConfig::default());
        publish(&connection, 1, Audience::User(1));
        connection.engine.ring.push_gap(2, 7);
        assert!(connection.catch_up(false).is_none());
        assert_eq!(
            connection.pending.len(),
            1,
            "someone else's marker isn't delivered"
        );
        assert_eq!(connection.cursor, 2);

        publish(&connection, 3, Audience::User(1));
        connection.engine.ring.push_gap(4, 1);
        publish(&connection, 5, Audience::User(1));
        assert_eq!(
            connection.catch_up(false),
            Some(ServerFrame::Resync {
                topics: vec!["user".into(), "room:1".into()],
                reason: "skipped".into(),
            })
        );
        assert_eq!(connection.cursor, 5);
        assert_eq!(connection.pending.len(), 1, "nothing read past the marker");

        // A resume from before a marker starts afresh, as for a lost one.
        let start = connection
            .engine
            .ring
            .resume(Some((connection.engine.ring.epoch(), 3)));
        assert_eq!(start, (3, true));
        let welcome = connection.welcome(start);
        assert_eq!(
            welcome,
            ServerFrame::Welcome {
                epoch: connection.engine.ring.epoch().to_string(),
                seq: 5,
                resumed: false,
                replay_through: 5,
                viewer_id: 1,
            }
        );
        // From past it, the resume goes on.
        let start = connection
            .engine
            .ring
            .resume(Some((connection.engine.ring.epoch(), 4)));
        assert!(matches!(
            connection.welcome(start),
            ServerFrame::Welcome { resumed: true, .. }
        ));
    }

    fn unsubscribe(connection: &Connection<()>, seq: u64) {
        let payload = r#"{"type":"sidebar.row.removed","data":{"roomId":1}}"#.to_string();
        let publication = SyncPublication {
            unsubscribe: Some("room:1".into()),
            ..SyncPublication::new(Audience::User(1), payload)
        };
        connection.engine.ring.push(seq, publication);
    }

    #[test]
    fn a_resume_the_ring_rolls_past_before_the_read_starts_afresh() {
        let mut connection = connection(SyncConfig {
            ring_capacity: 2,
            ..SyncConfig::default()
        });
        publish(&connection, 1, Audience::User(1));
        let start = connection
            .engine
            .ring
            .resume(Some((connection.engine.ring.epoch(), 1)));
        assert_eq!(start, (1, true));
        // Between `resume` and the first read, seq 2 comes and goes.
        for seq in 2..=4 {
            publish(&connection, seq, Audience::User(1));
        }
        let welcome = connection.welcome(start);
        assert_eq!(
            welcome,
            ServerFrame::Welcome {
                epoch: connection.engine.ring.epoch().to_string(),
                seq: 4,
                resumed: false,
                replay_through: 4,
                viewer_id: 1,
            }
        );
        assert!(
            connection.pending.is_empty(),
            "nothing replayed after the gap"
        );
        assert_eq!(connection.cursor, 4);

        // Within the ring, the resumed client gets what it missed at once.
        let start = connection
            .engine
            .ring
            .resume(Some((connection.engine.ring.epoch(), 3)));
        let welcome = connection.welcome(start);
        assert_eq!(
            welcome,
            ServerFrame::Welcome {
                epoch: connection.engine.ring.epoch().to_string(),
                seq: 3,
                resumed: true,
                replay_through: 4,
                viewer_id: 1,
            }
        );
        assert_eq!(
            connection
                .pending
                .iter()
                .map(|entry| entry.seq)
                .collect::<Vec<_>>(),
            [4]
        );
        assert!(connection.flush_at.is_some_and(|at| at <= Instant::now()));
    }

    #[test]
    fn every_welcome_names_the_viewer_it_answers_for() {
        let mut connection = connection(SyncConfig::default());
        connection.user_id = 42;
        publish(&connection, 1, Audience::User(42));
        let fresh = connection.engine.ring.resume(None);
        assert!(matches!(
            connection.welcome(fresh),
            ServerFrame::Welcome {
                resumed: false,
                viewer_id: 42,
                ..
            }
        ));
        // A resume is accepted on epoch and sequence alone, so it names the viewer too.
        let start = connection
            .engine
            .ring
            .resume(Some((connection.engine.ring.epoch(), 0)));
        assert!(matches!(
            connection.welcome(start),
            ServerFrame::Welcome {
                resumed: true,
                viewer_id: 42,
                ..
            }
        ));
    }

    #[test]
    fn a_replayed_unsubscribe_older_than_the_authorization_keeps_the_topic() {
        let mut connection = connection(SyncConfig::default());
        // Removed from room 1 while away (seq 1), then added back: this hello authorized the
        // room again at head 1, so replaying the old removal must not drop it.
        unsubscribe(&connection, 1);
        connection.topics = [("room:1".to_string(), 1)].into();
        let welcome = connection.welcome((0, true));
        assert_eq!(
            welcome,
            ServerFrame::Welcome {
                epoch: connection.engine.ring.epoch().to_string(),
                seq: 0,
                resumed: true,
                replay_through: 1,
                viewer_id: 1,
            }
        );
        assert_eq!(
            connection.pending.len(),
            1,
            "the sidebar event still arrives"
        );
        assert!(connection.topics.contains_key("room:1"));
        // A removal after the authorization applies.
        unsubscribe(&connection, 2);
        assert!(connection.catch_up(false).is_none());
        assert!(!connection.topics.contains_key("room:1"));
    }

    /// A hub whose internal channel for user 1 the connection follows, as [`run`] does.
    fn internal_channel_for_user_1() -> (Arc<crate::pubsub::Hub>, InternalMessages) {
        let hub = crate::pubsub::Hub::new(16);
        let mut internal = InternalMessages::new();
        internal.push(hub.subscribe(&internal_channel("1")).ordered_deliveries());
        (hub, internal)
    }

    fn pending_seqs(connection: &Connection<()>) -> Vec<u64> {
        connection.pending.iter().map(|entry| entry.seq).collect()
    }

    /// Seq 1 moves the head, a revocation's disconnect is seq 2 and a later post seq 3, both
    /// committed before `catch_up` reads the ring.
    fn head_change_then_disconnect_and_post(hub: &crate::pubsub::Hub, connection: &Connection<()>) {
        hub.sequenced(|seq| publish(connection, seq, Audience::User(1)));
        hub.broadcast(
            &internal_channel("1"),
            r#"{"type":"disconnect","reconnect":false}"#,
        );
        hub.sequenced(|seq| publish(connection, seq, Audience::User(1)));
    }

    #[tokio::test]
    async fn a_post_after_a_disconnect_read_before_it_is_seen_never_goes_out() {
        let (hub, mut internal) = internal_channel_for_user_1();
        let mut connection = connection(SyncConfig::default());
        // The select chose the head's change while no disconnect was waiting.
        head_change_then_disconnect_and_post(&hub, &connection);
        assert!(connection.catch_up(false).is_none());
        assert_eq!(pending_seqs(&connection), [1, 3]);
        // Before anything pending is written, the disconnect is looked for again.
        let bye = connection
            .disconnect(None, false, &mut internal, 16)
            .expect("the disconnect is seen before the write");
        assert!(!bye.reconnect);
        assert_eq!(bye.reason, "remote");
        assert_eq!(
            pending_seqs(&connection),
            [1],
            "what came before the disconnect still goes out; the later post never does"
        );
    }

    #[tokio::test]
    async fn a_disconnect_seen_on_a_later_turn_drops_what_was_read_past_it() {
        let (hub, mut internal) = internal_channel_for_user_1();
        let mut connection = connection(SyncConfig::default());
        head_change_then_disconnect_and_post(&hub, &connection);
        assert!(connection.catch_up(false).is_none());
        // The next turn's select takes the disconnect itself.
        let message = internal.next().await.unwrap().unwrap();
        let reconnect = process_internal_reconnect(message.frame.as_str());
        let seen = reconnect.map(|reconnect| (message.sequence, reconnect));
        assert_eq!(seen, Some((2, false)));
        let bye = connection
            .disconnect(seen, false, &mut internal, 16)
            .unwrap();
        assert_eq!((bye.reconnect, bye.reason), (false, "remote"));
        assert_eq!(pending_seqs(&connection), [1]);
    }

    #[tokio::test]
    async fn a_gap_found_on_the_turn_a_disconnect_follows_is_not_read_past() {
        let (hub, mut internal) = internal_channel_for_user_1();
        let mut connection = connection(SyncConfig::default());
        // The head's change shows a gap through seq 2.
        hub.sequenced(|seq| publish(&connection, seq, Audience::User(1)));
        hub.sequenced(|seq| connection.engine.ring.push_gap(seq, 1));
        let resync = connection.catch_up(false);
        assert!(matches!(resync, Some(ServerFrame::Resync { .. })));
        // Before the write, event 3 and the disconnect (seq 4) commit.
        hub.sequenced(|seq| publish(&connection, seq, Audience::User(1)));
        hub.broadcast(
            &internal_channel("1"),
            r#"{"type":"disconnect","reconnect":true}"#,
        );
        let bye = connection
            .disconnect(None, resync.is_some(), &mut internal, 16)
            .expect("the disconnect is seen before the write");
        assert_eq!((bye.reconnect, bye.reason), (true, "remote"));
        assert_eq!(pending_seqs(&connection), [0u64; 0], "nothing past the gap");
        assert_eq!(connection.cursor, 2);
        // The client's cursor stays at its welcome (seq 0), so its resume starts afresh.
        let start = connection
            .engine
            .ring
            .resume(Some((connection.engine.ring.epoch(), 0)));
        assert!(matches!(
            connection.welcome(start),
            ServerFrame::Welcome { resumed: false, .. }
        ));
    }

    #[tokio::test]
    async fn an_update_before_a_disconnect_is_not_coalesced_into_one_after_it() {
        let (hub, mut internal) = internal_channel_for_user_1();
        let mut connection = connection(SyncConfig::default());
        let update = |seq| SyncPublication {
            coalesce: Some("workspace".into()),
            ..SyncPublication::new(
                Audience::User(1),
                format!(r#"{{"type":"workspace.updated","data":{{"n":{seq}}}}}"#),
            )
        };
        // The select chose the head's change; then update 1, the disconnect (seq 2) and update
        // 3, which replaces update 1 in a batch, all commit before `catch_up` reads the ring.
        hub.sequenced(|seq| connection.engine.ring.push(seq, update(seq)));
        hub.broadcast(
            &internal_channel("1"),
            r#"{"type":"disconnect","reconnect":false}"#,
        );
        hub.sequenced(|seq| connection.engine.ring.push(seq, update(seq)));
        assert!(connection.catch_up(false).is_none());
        connection
            .disconnect(None, false, &mut internal, 16)
            .expect("the disconnect is seen before the write");
        let frames = connection.take_batches().await;
        assert_eq!(
            frames.iter().map(Frame::as_str).collect::<Vec<_>>(),
            [
                r#"{"t":"batch","events":[{"seq":1,"topic":"user","type":"workspace.updated","data":{"n":1}}]}"#
            ],
            "update 1 goes out before the bye, update 3 never does"
        );
    }

    #[tokio::test]
    async fn batches_split_at_the_flush_size_and_keep_sequence_order() {
        let mut connection = connection(SyncConfig {
            flush_max: 2,
            ..SyncConfig::default()
        });
        for seq in 1..=5 {
            publish(&connection, seq, Audience::Everyone);
        }
        connection.catch_up(false);
        assert!(connection.flush_at.is_some());
        let frames = connection.take_batches().await;
        assert_eq!(frames.len(), 3);
        assert_eq!(
            frames[0].as_str(),
            concat!(
                r#"{"t":"batch","events":[{"seq":1,"topic":"user","type":"room.read","data":{"roomId":1}},"#,
                r#"{"seq":2,"topic":"user","type":"room.read","data":{"roomId":2}}]}"#,
            ),
        );
        assert!(connection.pending.is_empty() && connection.flush_at.is_none());
        for frame in &frames {
            serde_json::from_str::<ServerFrame>(frame.as_str()).expect("a contract frame");
        }
    }

    #[tokio::test]
    async fn a_quiet_connection_sends_soon_and_a_busy_one_once_an_interval() {
        let mut connection = connection(SyncConfig {
            flush_interval: Duration::from_secs(60),
            ..SyncConfig::default()
        });
        publish(&connection, 1, Audience::Everyone);
        connection.catch_up(false);
        let settle = SyncConfig::default().flush_settle;
        assert!(connection.flush_at.unwrap() <= Instant::now() + settle);
        assert_eq!(connection.take_batches().await.len(), 1);

        let sent = connection.flushed_at.unwrap();
        for seq in [2, 3] {
            publish(&connection, seq, Audience::Everyone);
            connection.catch_up(false);
            assert_eq!(connection.flush_at, Some(sent + Duration::from_secs(60)));
        }
        assert_eq!(connection.take_batches().await.len(), 1);
        assert!(connection.flush_at.is_none() && connection.flushed_at > Some(sent));
    }

    #[test]
    fn only_conversation_topics_can_be_followed() {
        assert!(conversation_topic("room:12"));
        assert!(conversation_topic("thread:3"));
        assert!(!conversation_topic("user"));
        assert!(!conversation_topic("room:"));
        assert!(!conversation_topic("room:1x"));
        assert!(!conversation_topic("room:-1"));
        assert!(!conversation_topic("chat:1"));
    }
}
