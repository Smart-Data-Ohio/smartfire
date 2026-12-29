use campfire_db::{
    Clock, Database, Event, EventSink, Message, RecordingSink, Room, TestClock, Timestamp, Tx,
    User, fixtures,
};
use campfire_jobs::{JobQueue, Outcome, QueueConfig, Registry, RunnerConfig};
use campfire_mail::{
    config::Config,
    inbound::{self, RAW_BUDGET, Received, Routed, Status, Throttle},
    jobs::{DeliveryJob, IncinerationJob, MessageCreated, RoutingJob},
    parse::{Email, MAX_ATTACHMENT_BYTES, Verdict, attachment_verdict},
};
use campfire_storage::{DiskService, Storage, Verifier};
use std::{sync::Arc, time::Duration};

fn reference_corpus() -> &'static serde_json::Value {
    static CORPUS: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    CORPUS.get_or_init(|| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../vectors/mail/reference.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        serde_json::from_str(&text).unwrap()
    })
}

fn review_fixture(key: &str) -> String {
    reference_corpus()["review"][key]
        .as_str()
        .unwrap()
        .to_owned()
}

fn busy(_: &campfire_db::Connection, _: &Room, _: &str) -> campfire_db::Result<String> {
    Err(campfire_db::Error::Sqlite(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        None,
    )))
}

#[tokio::test]
async fn unicode_parity_inbound_author_lookup_uses_ruby_downcase() {
    let h = Harness::new().await;
    let oracle: serde_json::Value =
        serde_json::from_str(include_str!("../../../vectors/unicode_casing_parity.json")).unwrap();
    let case = oracle["casing"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["input"] == "ΟΣ@example.com")
        .unwrap();
    let email = case["downcase"].as_str().unwrap().to_owned();
    let author = fixtures::identify("david");
    h.db.write(move |tx| {
        tx.conn().execute(
            "UPDATE users SET email_address=? WHERE id=?",
            rusqlite::params![email, author],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let message = h
        .message(
            h.deliver(h.raw(
                case["input"].as_str().unwrap(),
                &["mx.mail.test; dkim=pass header.d=example.com"],
                "Casing",
                "Hello",
            ))
            .await,
        )
        .await;
    assert_eq!(message.creator_id, author);
}

#[tokio::test]
async fn review_transient_failure_remains_retryable() {
    let h = Harness::new().await;
    let raw = review_fixture("retry_raw").replace(
        "room-token@mail.test",
        &format!("room-{}@mail.test", h.token),
    );
    let id = inbound::accept(&h.db, h.storage.clone(), raw.into_bytes())
        .await
        .unwrap()
        .unwrap();
    let error = inbound::route(
        &h.db,
        h.storage.clone(),
        h.config.clone(),
        Some(Arc::new(busy)),
        id,
    )
    .await
    .unwrap_err();
    assert!(campfire_jobs::is_transient(&error));
    let (status, incinerations) = h.db.read(move |c| Ok((
        c.query_row("SELECT status FROM action_mailbox_inbound_emails WHERE id = ?", [id], |r| r.get::<_, i64>(0))?,
        c.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class = 'ActionMailbox::IncinerationJob'", [], |r| r.get::<_, i64>(0))?,
    ))).await.unwrap();
    assert_eq!((status, incinerations), (Status::Pending as i64, 0));
    let retry = inbound::route(
        &h.db,
        h.storage.clone(),
        h.config.clone(),
        Some(Arc::new(render)),
        id,
    )
    .await
    .unwrap();
    println!("retry result: {retry:?}");
    assert!(
        matches!(retry, Routed::Posted(_)),
        "transient retry returned {retry:?}"
    );
    let count =
        h.db.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM messages WHERE markdown_source LIKE '%Retry body%'",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[derive(Clone)]
struct RoutingContext {
    db: Database,
    storage: Arc<Storage>,
    config: Config,
}

#[tokio::test]
async fn durable_routing_retries_sqlite_busy_then_posts_once() {
    let h = Harness::new().await;
    let raw = review_fixture("retry_raw").replace(
        "room-token@mail.test",
        &format!("room-{}@mail.test", h.token),
    );
    let id = inbound::accept(&h.db, h.storage.clone(), raw.into_bytes())
        .await
        .unwrap()
        .unwrap();
    let mut registry = Registry::<RoutingContext>::new();
    registry.register::<RoutingJob, _, _>(|context, job, execution| async move {
        let renderer: Arc<dyn inbound::Renderer> = if execution.executions == 1 {
            Arc::new(busy)
        } else {
            Arc::new(render)
        };
        inbound::route(
            &context.db,
            context.storage,
            context.config,
            Some(renderer),
            job.inbound_email_id,
        )
        .await?;
        Ok(Outcome::Done)
    });
    registry.register::<IncinerationJob, _, _>(|_, _, _| async { Ok(Outcome::Done) });
    registry.register::<MessageCreated, _, _>(|_, _, _| async { Ok(Outcome::Done) });
    let mut config = RunnerConfig::new(vec![QueueConfig::new("default", 1)]);
    config.poll = Duration::from_millis(10);
    let runner = campfire_jobs::start(
        h.db.clone(),
        h.sink.queue.clone(),
        registry,
        RoutingContext {
            db: h.db.clone(),
            storage: h.storage.clone(),
            config: h.config.clone(),
        },
        config,
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let retry_ready = h.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class = 'ActionMailbox::RoutingJob' AND status = 'ready' AND attempts = 1", [], |r| r.get::<_, i64>(0))?)).await.unwrap();
            if retry_ready == 1 { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    let status =
        h.db.read(move |c| {
            Ok(c.query_row(
                "SELECT status FROM action_mailbox_inbound_emails WHERE id = ?",
                [id],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(status, Status::Pending as i64);
    h.clock.travel(jiff::SignedDuration::from_secs(4));
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let routes = h.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class = 'ActionMailbox::RoutingJob'", [], |r| r.get::<_, i64>(0))?)).await.unwrap();
            if routes == 0 { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    runner.shutdown(Duration::from_secs(1)).await;
    let (status, posts, failed_jobs) =
        h.db.read(move |c| {
            Ok((
                c.query_row(
                    "SELECT status FROM action_mailbox_inbound_emails WHERE id = ?",
                    [id],
                    |r| r.get::<_, i64>(0),
                )?,
                c.query_row(
                    "SELECT COUNT(*) FROM messages WHERE markdown_source LIKE '%Retry body%'",
                    [],
                    |r| r.get::<_, i64>(0),
                )?,
                c.query_row(
                    "SELECT COUNT(*) FROM background_jobs WHERE status = 'failed'",
                    [],
                    |r| r.get::<_, i64>(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(
        (status, posts, failed_jobs),
        (Status::Delivered as i64, 1, 0)
    );
    assert_eq!(
        inbound::route(
            &h.db,
            h.storage.clone(),
            h.config.clone(),
            Some(Arc::new(render)),
            id
        )
        .await
        .unwrap(),
        Routed::AlreadyRouted
    );
}

#[tokio::test]
async fn review_deep_mime_parses_without_abort() {
    let raw = review_fixture("deep_mime_raw");
    assert_eq!(raw.len(), 134754);
    println!("fixture bytes: {}", raw.len());
    let result = tokio::task::spawn_blocking(move || Email::parse(raw.as_bytes()))
        .await
        .unwrap();
    assert_eq!(result.unwrap().body, "Hello");
}

#[tokio::test]
async fn review_multipart_matches_pinned_rails() {
    use base64::Engine as _;
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("../../../vectors/mail/multipart.json")).unwrap();
    assert_eq!(cases.as_array().unwrap().len(), 6);
    for case in cases.as_array().unwrap() {
        let h = Harness::new().await;
        let raw = case["raw"].as_str().unwrap().replace(
            "room-token@mail.test",
            &format!("room-{}@mail.test", h.token),
        );
        let parsed = Email::parse_for_routing(raw.as_bytes()).unwrap();
        let message = h.message(h.deliver(raw.into_bytes()).await).await;
        assert_eq!(
            message.markdown_source.as_deref(),
            case["source"].as_str(),
            "fixture {}",
            case["label"]
        );
        let attached =
            h.db.read(move |c| {
                campfire_db::Attachment::find_for(c, "Message", message.id, "attachment")
            })
            .await
            .unwrap();
        if let Some(filename) = case["filename"].as_str() {
            let blob = h.db.read(move |c| attached.unwrap().blob(c)).await.unwrap();
            assert_eq!(blob.filename, filename);
            assert_eq!(
                std::fs::read(h.storage.service.path_for(&blob.key)).unwrap(),
                base64::engine::general_purpose::STANDARD
                    .decode(case["bytes"].as_str().unwrap())
                    .unwrap()
            );
        } else {
            assert!(attached.is_none());
        }
        assert_eq!(parsed.source(false).as_deref(), case["source"].as_str());
    }
}

#[tokio::test]
async fn review_routing_replay_does_not_duplicate_message() {
    let h = Harness::new().await;
    let raw = review_fixture("replay_raw").replace(
        "room-token@mail.test",
        &format!("room-{}@mail.test", h.token),
    );
    let id = inbound::accept(&h.db, h.storage.clone(), raw.into_bytes())
        .await
        .unwrap()
        .unwrap();
    for _ in 0..2 {
        let routed = inbound::route(
            &h.db,
            h.storage.clone(),
            h.config.clone(),
            Some(Arc::new(render)),
            id,
        )
        .await
        .unwrap();
        println!("routing result: {routed:?}");
    }
    let count =
        h.db.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM messages WHERE markdown_source LIKE '%Once only%'",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 1, "routing replay duplicated the email");
}

#[tokio::test]
async fn review_deep_mime_bounces_without_posting() {
    let h = Harness::new().await;
    let id = inbound::accept(
        &h.db,
        h.storage.clone(),
        review_fixture("deep_mime_raw").into_bytes(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        inbound::route(
            &h.db,
            h.storage.clone(),
            h.config.clone(),
            Some(Arc::new(render)),
            id
        )
        .await
        .unwrap(),
        Routed::Bounced
    );
    let (status, count) =
        h.db.read(move |c| {
            Ok((
                c.query_row(
                    "SELECT status FROM action_mailbox_inbound_emails WHERE id = ?",
                    [id],
                    |r| r.get::<_, i64>(0),
                )?,
                c.query_row(
                    "SELECT COUNT(*) FROM messages WHERE markdown_source IS NOT NULL",
                    [],
                    |r| r.get::<_, i64>(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((status, count), (Status::Bounced as i64, 0));
}

#[tokio::test]
async fn review_deep_room_bounces_without_posting() {
    let h = Harness::new().await;
    let raw = review_fixture("deep_fixed_width_raw")
        .replace("nobody@mail.test", &format!("room-{}@mail.test", h.token));
    let id = inbound::accept(&h.db, h.storage.clone(), raw.into_bytes())
        .await
        .unwrap()
        .unwrap();
    let routed = inbound::route(
        &h.db,
        h.storage.clone(),
        h.config.clone(),
        Some(Arc::new(render)),
        id,
    )
    .await
    .unwrap();
    let (status, posts, incinerations) = h.db.read(move |c| Ok((
        c.query_row("SELECT status FROM action_mailbox_inbound_emails WHERE id = ?", [id], |r| r.get::<_, i64>(0))?,
        c.query_row("SELECT COUNT(*) FROM messages WHERE markdown_source IS NOT NULL", [], |r| r.get::<_, i64>(0))?,
        c.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class = 'ActionMailbox::IncinerationJob'", [], |r| r.get::<_, i64>(0))?,
    ))).await.unwrap();
    println!(
        "deep room route={routed:?} status={status} posts={posts} incinerations={incinerations}"
    );
    assert_eq!(routed, Routed::Bounced);
    assert_eq!(
        (status, posts, incinerations),
        (Status::Bounced as i64, 0, 1)
    );
    assert!(Status::Bounced.processed());
    assert_eq!(
        inbound::route(
            &h.db,
            h.storage.clone(),
            h.config.clone(),
            Some(Arc::new(render)),
            id,
        )
        .await
        .unwrap(),
        Routed::AlreadyRouted
    );
}

#[tokio::test]
async fn measured_mime_depth_boundary_matches_rails_with_terminal_bounce() {
    static PROFILE: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    let profile = PROFILE.get_or_init(|| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../vectors/mail/mime-depth.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        serde_json::from_str(&text).unwrap()
    });
    assert_eq!(
        profile["runtime"]["worker_command"],
        "FORK_PER_JOB=false INTERVAL=0.1 bundle exec resque-pool"
    );
    let cutoff = profile["maximum_mime_depth"].as_u64().unwrap();
    let production_maximum = profile["production_maximum_mime_depth"].as_u64().unwrap();
    let fixtures = profile["fixtures"].as_array().unwrap();
    for depth in [
        cutoff,
        cutoff + 1,
        production_maximum,
        production_maximum + 1,
        1_751,
    ] {
        assert!(
            fixtures
                .iter()
                .any(|case| case["depth"].as_u64() == Some(depth)),
            "missing depth {depth}"
        );
    }
    for case in fixtures {
        assert_eq!(case["ingress_status"], 204);
        let h = Harness::new().await;
        let raw = case["raw"].as_str().unwrap().replace(
            "room-token@mail.test",
            &format!("room-{}@mail.test", h.token),
        );
        let id = inbound::accept(&h.db, h.storage.clone(), raw.into_bytes())
            .await
            .unwrap()
            .unwrap();
        let bounces = case["depth"].as_u64().unwrap() > cutoff;
        // The conservative-margin fixture must bounce even without a renderer.
        let renderer: Option<Arc<dyn inbound::Renderer>> = if bounces && case["error"].is_null() {
            None
        } else {
            Some(Arc::new(render))
        };
        let routed = inbound::route(&h.db, h.storage.clone(), h.config.clone(), renderer, id)
            .await
            .unwrap();
        let (status, posts) =
            h.db.read(move |c| {
                Ok((
                    c.query_row(
                        "SELECT status FROM action_mailbox_inbound_emails WHERE id = ?",
                        [id],
                        |r| r.get::<_, i64>(0),
                    )?,
                    c.query_row(
                        "SELECT COUNT(*) FROM messages WHERE markdown_source IS NOT NULL",
                        [],
                        |r| r.get::<_, i64>(0),
                    )?,
                ))
            })
            .await
            .unwrap();
        println!(
            "measured depth={} route={routed:?} status={status} posts={posts}",
            case["depth"]
        );
        if bounces {
            assert_eq!(routed, Routed::Bounced);
            assert_eq!((status, posts), (Status::Bounced as i64, 0));
        } else {
            assert!(
                matches!(routed, Routed::Posted(_)),
                "legitimate depth was not posted: {routed:?}"
            );
            assert_eq!((status, posts), (Status::Delivered as i64, 1));
            assert_eq!(
                h.message(routed).await.markdown_source.as_deref(),
                case["source"].as_str()
            );
        }
    }
    assert_eq!(
        campfire_mail::parse::MAX_MIME_DEPTH as u64,
        profile["maximum_mime_depth"].as_u64().unwrap()
    );
    assert_eq!(
        profile["first_bounce_depth"].as_u64().unwrap(),
        campfire_mail::parse::MAX_MIME_DEPTH as u64 + 1
    );
    assert_eq!(
        profile["maximum_mime_depth"].as_u64().unwrap(),
        production_maximum * 9 / 10
    );
    assert_eq!(
        profile["first_overflow_depth"].as_u64().unwrap(),
        production_maximum + 1
    );
}

#[tokio::test]
async fn concurrent_routing_replays_post_and_enqueue_once() {
    let h = Harness::new().await;
    let id = inbound::accept(
        &h.db,
        h.storage.clone(),
        h.raw("outside@example.com", &[], "Replay", "Once only"),
    )
    .await
    .unwrap()
    .unwrap();
    let route = || {
        inbound::route(
            &h.db,
            h.storage.clone(),
            h.config.clone(),
            Some(Arc::new(render)),
            id,
        )
    };
    let (first, second) = tokio::join!(route(), route());
    let results = [first.unwrap(), second.unwrap()];
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Routed::Posted(_)))
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| **r == Routed::AlreadyRouted)
            .count(),
        1
    );
    let counts =
        h.db.read(|c| {
            [
                "Smartfire::EmailMessageCreatedJob",
                "ActionMailbox::IncinerationJob",
            ]
            .map(|class| {
                c.query_row(
                    "SELECT COUNT(*) FROM background_jobs WHERE job_class = ?",
                    [class],
                    |r| r.get::<_, i64>(0),
                )
            })
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
        })
        .await
        .unwrap();
    assert_eq!(counts, [1, 1]);
}

struct Sink {
    queue: JobQueue,
    record: RecordingSink,
}
impl EventSink for Sink {
    fn persist(&self, tx: &Tx<'_>, event: &Event) -> campfire_db::Result<()> {
        if let Event::Job(request) = event {
            self.queue.enqueue(tx, request)?;
        }
        Ok(())
    }
    fn emit(&self, event: Event) {
        if let Event::Job(request) = &event {
            self.queue.wake(request.class);
        }
        self.record.emit(event);
    }
}
struct UnusedVerifier;
impl Verifier for UnusedVerifier {
    fn generate(&self, _: &str, _: &str, _: Option<jiff::Timestamp>) -> String {
        panic!("these tests never mint URLs")
    }
    fn verified(&self, _: &str, _: &str, _: jiff::Timestamp) -> Option<String> {
        None
    }
}
fn files(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    // Nothing was ever stored.
    if !root.exists() {
        return paths;
    }
    for entry in std::fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            paths.extend(files(&entry.path()));
        } else {
            paths.push(entry.path());
        }
    }
    paths.sort();
    paths
}
struct Harness {
    db: Database,
    storage: Arc<Storage>,
    config: Config,
    throttle: Throttle,
    clock: TestClock,
    sink: Arc<Sink>,
    token: String,
    room_id: i64,
    _dir: tempfile::TempDir,
}
impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = TestClock::frozen_at(Timestamp::from_second(1_790_685_000));
        let mut registry = Registry::<()>::new();
        registry.register::<RoutingJob, _, _>(|_, _, _| async { Ok(Outcome::Done) });
        registry.register::<IncinerationJob, _, _>(|_, _, _| async { Ok(Outcome::Done) });
        registry.register::<MessageCreated, _, _>(|_, _, _| async { Ok(Outcome::Done) });
        registry.register::<DeliveryJob, _, _>(|_, _, _| async { Ok(Outcome::Done) });
        let queue = JobQueue::new(
            &registry,
            &RunnerConfig::new(vec![QueueConfig::new("default", 1)]),
        )
        .unwrap();
        let sink = Arc::new(Sink {
            queue,
            record: RecordingSink::default(),
        });
        let db = Database::open(
            campfire_db::Config::new(dir.path().join("test.sqlite3")),
            campfire_db::Env {
                clock: Arc::new(clock.clone()),
                sink: sink.clone(),
                bcrypt_cost: 4,
                ..Default::default()
            },
        )
        .unwrap();
        db.write(|tx| {
            fixtures::load(
                tx.conn(),
                &fixtures::reference_dir(),
                &fixtures::Options {
                    now: tx.now(),
                    bcrypt_cost: 4,
                },
            )
            .map(|_| ())
        })
        .await
        .unwrap();
        let room_id = fixtures::identify("designers");
        let token = db
            .write(move |tx| Room::find(tx.conn(), room_id)?.regenerate_inbound_email_token(tx))
            .await
            .unwrap();
        let storage = Arc::new(Storage::new(
            DiskService::new(dir.path().join("files"), "local"),
            Arc::new(UnusedVerifier),
        ));
        Self {
            db,
            storage,
            config: Config {
                domain: Some("mail.test".into()),
                authserv_id: Some("mx.mail.test".into()),
                ..Default::default()
            },
            throttle: Throttle::default(),
            clock,
            sink,
            token,
            room_id,
            _dir: dir,
        }
    }
    fn raw(&self, from: &str, results: &[&str], subject: &str, body: &str) -> Vec<u8> {
        let mut lines = vec![
            format!("From: {from}"),
            format!("To: room-{}@mail.test", self.token),
            format!("Subject: {subject}"),
        ];
        lines.extend(
            results
                .iter()
                .map(|h| format!("Authentication-Results: {h}")),
        );
        lines.extend([
            "Content-Type: text/plain; charset=utf-8".into(),
            "".into(),
            body.into(),
        ]);
        lines.join("\r\n").into_bytes()
    }
    async fn deliver(&self, raw: Vec<u8>) -> Routed {
        let id = inbound::accept(&self.db, self.storage.clone(), raw)
            .await
            .unwrap()
            .unwrap();
        inbound::route(
            &self.db,
            self.storage.clone(),
            self.config.clone(),
            Some(Arc::new(render)),
            id,
        )
        .await
        .unwrap()
    }
    async fn receive(&self, raw: Vec<u8>) -> Received {
        inbound::receive(
            &self.db,
            self.storage.clone(),
            &self.config,
            &self.throttle,
            raw,
        )
        .await
        .unwrap()
    }
    async fn route(&self, id: i64) -> Routed {
        inbound::route(
            &self.db,
            self.storage.clone(),
            self.config.clone(),
            Some(Arc::new(render)),
            id,
        )
        .await
        .unwrap()
    }
    /// Stored emails, raw copies and files on disk.
    async fn stored(&self) -> (i64, i64, usize) {
        let (emails, copies) = self
            .db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT (SELECT count(*) FROM action_mailbox_inbound_emails),
                            (SELECT count(*) FROM active_storage_attachments WHERE name = 'raw_email')",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .await
            .unwrap();
        (emails, copies, files(self.storage.service.root()).len())
    }
    async fn has_raw(&self, id: i64) -> bool {
        self.db
            .read(move |c| {
                Ok(
                    campfire_db::Attachment::find_for(c, inbound::RECORD_TYPE, id, "raw_email")?
                        .is_some(),
                )
            })
            .await
            .unwrap()
    }
    async fn message(&self, routed: Routed) -> Message {
        let Routed::Posted(id) = routed else {
            panic!("{routed:?}")
        };
        self.db.read(move |c| Message::find(c, id)).await.unwrap()
    }
}
// The shared Markdown renderer is injected, not under test here. Posting still runs the real
// WS2 Message API, callbacks, queue transactions and disk storage. Renderer parity is WS5's gate.
fn render(_: &campfire_db::Connection, _: &Room, source: &str) -> campfire_db::Result<String> {
    Ok(format!(
        "<p>{}</p>",
        source
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    ))
}

macro_rules! forwarded_mail_test {
    ($name:ident, $to:expr, $headers:expr) => {
        #[tokio::test]
        async fn $name() {
            let h = Harness::new().await;
            let raw = format!(
                "From: Customer <customer@example.org>\r\n\
                 To: {}\r\n\
                 {}\r\n\
                 Subject: Shared inbox request\r\n\
                 Content-Type: text/plain; charset=utf-8\r\n\r\n\
                 Please help with our invoice.",
                $to,
                $headers.replace("ROOM", &format!("room-{}@mail.test", h.token)),
            );
            let message = h.message(h.deliver(raw.into_bytes()).await).await;
            assert_eq!(message.room_id, h.room_id);
            assert!(
                message
                    .markdown_source
                    .unwrap()
                    .contains("Please help with our invoice.")
            );
            let creator =
                h.db.read(move |c| User::find(c, message.creator_id))
                    .await
                    .unwrap();
            assert_eq!(creator.name, "Email");
            assert!(creator.is_bot());
        }
    };
}
forwarded_mail_test!(
    forwarded_mail_delivered_to,
    "Support <support@example.com>",
    "Delivered-To: support@example.com\r\nDelivered-To: ROOM"
);
forwarded_mail_test!(
    forwarded_mail_x_forwarded_to,
    "Support <support@example.com>",
    "X-Forwarded-To: archive@example.com,\r\n ROOM"
);
forwarded_mail_test!(
    forwarded_mail_x_original_to,
    "Support <support@example.com>",
    "X-Original-To: ROOM"
);
forwarded_mail_test!(
    forwarded_mail_google_group,
    "Support group <support-group@googlegroups.com>",
    "List-ID: <support-group.googlegroups.com>\r\nX-BeenThere: support-group@googlegroups.com\r\nDelivered-To: ROOM"
);

macro_rules! forwarded_member_test {
    ($name:ident, $recipients:expr, $auth:expr, $member:expr) => {
        #[tokio::test]
        async fn $name() {
            let h = Harness::new().await;
            let raw = format!(
                "From: David <david@37signals.com>\r\n\
                 {}\r\n\
                 Authentication-Results: mx.mail.test; {}\r\n\
                 Subject: Forwarded request\r\n\r\nPlease help.",
                $recipients, $auth,
            )
            .replace("ROOM", &format!("room-{}@mail.test", h.token))
            .replace("TOKEN", &h.token);
            let message = h.message(h.deliver(raw.into_bytes()).await).await;
            assert_eq!(message.room_id, h.room_id);
            let creator =
                h.db.read(move |c| User::find(c, message.creator_id))
                    .await
                    .unwrap();
            if $member {
                assert_eq!(creator.id, fixtures::identify("david"));
                assert_eq!(
                    message.markdown_source.as_deref(),
                    Some("**Forwarded request**\n\nPlease help.")
                );
            } else {
                assert!(
                    creator.is_bot(),
                    "forwarded mail posted as {:?}",
                    creator.email_address
                );
                assert_eq!(creator.name, "Email");
                assert_eq!(
                    message.markdown_source.as_deref(),
                    Some(
                        "From David <david@37signals.com>\n\n**Forwarded request**\n\nPlease help."
                    )
                );
            }
        }
    };
}
forwarded_member_test!(
    forwarded_member_x_forwarded_to_is_bot,
    "To: support@37signals.com\r\nX-Forwarded-To: ROOM",
    "spf=pass smtp.mailfrom=support+caf_=room-TOKEN=mail.test@37signals.com; dmarc=pass header.from=37signals.com",
    false
);
forwarded_member_test!(
    forwarded_member_x_original_to_is_bot,
    "To: support@37signals.com\r\nX-Original-To: ROOM",
    "spf=pass smtp.mailfrom=support+caf_=room-TOKEN=mail.test@37signals.com; dmarc=pass header.from=37signals.com",
    false
);
forwarded_member_test!(
    forwarded_member_delivered_to_is_bot,
    "To: support@37signals.com\r\nDelivered-To: ROOM",
    "spf=pass smtp.mailfrom=support+caf_=room-TOKEN=mail.test@37signals.com; dmarc=pass header.from=37signals.com",
    false
);
forwarded_member_test!(
    dkim_only_forwarded_spoof_with_room_cc_is_bot,
    "To: support@37signals.com\r\nCc: ROOM\r\nX-Forwarded-To: ROOM",
    "spf=pass smtp.mailfrom=support+caf_=room-TOKEN=mail.test@37signals.com; dmarc=pass header.from=37signals.com",
    false
);
forwarded_member_test!(
    dkim_only_group_spoof_with_room_cc_is_bot,
    "To: support-group@37signals.com\r\nCc: ROOM\r\nDelivered-To: ROOM",
    "spf=pass smtp.mailfrom=support-group+bnc123@37signals.com; dmarc=pass header.from=37signals.com",
    false
);
forwarded_member_test!(
    dkim_only_caf_spf_with_room_to_is_bot,
    "To: ROOM\r\nX-Forwarded-To: ROOM",
    "spf=pass smtp.mailfrom=support+caf_=room-TOKEN=mail.test@37signals.com",
    false
);
forwarded_member_test!(
    dkim_only_forwarded_member_with_domain_signature,
    "To: support@37signals.com\r\nX-Forwarded-To: ROOM",
    "dkim=pass header.d=37signals.com",
    true
);

macro_rules! recipient_routing_test {
    ($name:ident, $headers:expr) => {
        #[tokio::test]
        async fn $name() {
            let h = Harness::new().await;
            let other_room = fixtures::identify("hq");
            let other_token = h.db.write(move |tx| {
                Room::find(tx.conn(), other_room)?.regenerate_inbound_email_token(tx)
            }).await.unwrap();
            let headers = $headers
                .replace("OTHER", &format!("room-{other_token}@mail.test"))
                .replace("ROOM", &format!("room-{}@mail.test", h.token));
            let raw = format!(
                "From: customer@example.org\r\n{headers}\r\nSubject: Routing conflict\r\n\r\nPlease help."
            );
            let message = h.message(h.deliver(raw.into_bytes()).await).await;
            assert_eq!(message.room_id, h.room_id);
        }
    };
}
recipient_routing_test!(
    recipient_foreign_to_does_not_shadow_delivery,
    "To: room-support@example.com\r\nX-Original-To: ROOM"
);
recipient_routing_test!(
    recipient_stale_original_to_does_not_shadow_delivered_to,
    "To: support@example.com\r\nX-Original-To: room-stale@mail.test\r\nDelivered-To: ROOM"
);
recipient_routing_test!(
    recipient_stale_delivered_to_does_not_shadow_later_delivered_to,
    "To: support@example.com\r\nDelivered-To: room-stale@mail.test\r\nDelivered-To: ROOM"
);
recipient_routing_test!(
    recipient_delivery_header_wins_over_to,
    "To: OTHER\r\nX-Original-To: ROOM"
);
recipient_routing_test!(
    recipient_forwarded_copy_wins_over_cc,
    "To: support@example.com\r\nCc: OTHER\r\nX-Forwarded-To: ROOM"
);
recipient_routing_test!(
    recipient_topmost_delivered_to_wins_over_forwarded_to,
    "To: support@example.com\r\nX-Forwarded-To: OTHER\r\nDelivered-To: ROOM\r\nDelivered-To: OTHER"
);

#[tokio::test]
async fn recipient_foreign_room_address_bounces() {
    let h = Harness::new().await;
    let raw = String::from_utf8(h.raw("customer@example.org", &[], "Foreign room", "Hello"))
        .unwrap()
        .replace("@mail.test", "@foreign.test");
    assert_eq!(h.deliver(raw.into_bytes()).await, Routed::Bounced);
}

#[tokio::test]
async fn gmail_forwarding_confirmation_keeps_code_and_url() {
    let h = Harness::new().await;
    for html in [false, true] {
        let code = "987654321";
        let url = "https://mail-settings.google.com/mail/vf-test-confirmation";
        let body = if html {
            format!(
                "<style>hidden-style</style><script>hidden-script</script><p>Confirmation code: <b>{code}</b></p><p><a href=\"{url}\">{url}</a></p>"
            )
        } else {
            format!("Confirmation code: {code}\nConfirm forwarding: {url}")
        };
        let raw = String::from_utf8(h.raw(
            "Gmail Team <forwarding-noreply@google.com>",
            &[],
            "Gmail Forwarding Confirmation - Receive Mail from support@example.com",
            &body,
        ))
        .unwrap()
        .replace("text/plain", if html { "text/html" } else { "text/plain" });
        let message = h.message(h.deliver(raw.into_bytes()).await).await;
        let source = message.markdown_source.unwrap();
        assert!(source.contains(code));
        assert!(source.contains(url));
        assert!(!source.contains("hidden-script"));
        assert!(!source.contains("hidden-style"));
        let creator =
            h.db.read(move |c| User::find(c, message.creator_id))
                .await
                .unwrap();
        assert!(creator.is_bot());
    }
}

macro_rules! member_test {
    ($name:ident, $from:expr, $headers:expr, $member:expr) => {
        #[tokio::test]
        async fn $name() {
            let h = Harness::new().await;
            let message = h
                .message(
                    h.deliver(h.raw($from, $headers, "Launch update", "We ship Friday."))
                        .await,
                )
                .await;
            let creator =
                h.db.read(move |c| campfire_db::User::find(c, message.creator_id))
                    .await
                    .unwrap();
            if $member {
                assert_eq!(creator.id, fixtures::identify("david"));
            } else {
                assert!(creator.is_bot());
                assert_eq!(creator.name, "Email");
                let sender = $from
                    .split("\r\n")
                    .next()
                    .unwrap()
                    .split(',')
                    .next()
                    .unwrap();
                assert!(
                    message
                        .markdown_source
                        .unwrap()
                        .starts_with(&format!("From {}\n\n", sender))
                );
            }
        }
    };
}
member_test!(
    member_posts_as_member,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass header.d=37signals.com"],
    true
);
member_test!(
    member_address_is_case_insensitive,
    "David@37Signals.com",
    &["mx.mail.test; dkim=pass header.d=37signals.com"],
    true
);
member_test!(
    dkim_syntax_duplicate_from_is_bot,
    "david@37signals.com\r\nFrom: attacker@37signals.com",
    &["mx.mail.test; dkim=pass header.d=37signals.com"],
    false
);
member_test!(
    dkim_syntax_space_before_from_colon_is_bot,
    "david@37signals.com\r\nFrom : attacker@37signals.com",
    &["mx.mail.test; dkim=pass header.d=37signals.com"],
    false
);
member_test!(
    dkim_syntax_tab_before_from_colon_is_bot,
    "david@37signals.com\r\nFrom\t: attacker@37signals.com",
    &["mx.mail.test; dkim=pass header.d=37signals.com"],
    false
);
member_test!(
    dkim_syntax_multiple_from_mailboxes_is_bot,
    "david@37signals.com, attacker@37signals.com",
    &["mx.mail.test; dkim=pass header.d=37signals.com"],
    false
);
member_test!(
    dkim_syntax_quoted_identity_property_is_bot,
    "david@37signals.com",
    &[
        "mx.mail.test; dkim=pass header.i=\"header.d=37signals.com x\"@attacker.test header.d=attacker.test"
    ],
    false
);
member_test!(
    dkim_syntax_property_prefix_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass xheader.d=37signals.com"],
    false
);
member_test!(
    dkim_syntax_duplicate_domain_property_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass header.d=attacker.test header.d=37signals.com"],
    false
);
member_test!(
    dkim_syntax_comment_property_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass (header.d=37signals.com) header.d=attacker.test"],
    false
);
member_test!(
    dkim_syntax_reason_property_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass reason=\"header.d=37signals.com test\" header.d=attacker.test"],
    false
);
member_test!(
    dkim_syntax_comment_semicolon_is_member,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass (1024-bit key; unprotected) header.d=37signals.com"],
    true
);
member_test!(
    dkim_syntax_nested_escaped_comment_is_member,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass (outer (nested\\) key; unprotected)) header.d=37signals.com"],
    true
);
member_test!(
    dkim_syntax_escaped_open_comment_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass (key \\( hidden header.d=37signals.com) header.d=attacker.test"],
    false
);
member_test!(
    dkim_syntax_quoted_semicolon_is_bot,
    "david@37signals.com",
    &[
        "mx.mail.test; dkim=fail reason=\"ignored; dkim=pass header.d=37signals.com x\" header.d=attacker.test"
    ],
    false
);
member_test!(
    dkim_syntax_escaped_quote_is_bot,
    "david@37signals.com",
    &[
        "mx.mail.test; dkim=pass reason=\"escaped\\\" header.d=37signals.com x\" header.d=attacker.test"
    ],
    false
);
member_test!(
    dkim_syntax_quoted_domain_is_member,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass header.d=\"37SIGNALS.COM\""],
    true
);
member_test!(
    dkim_syntax_subdomain_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass header.d=mail.37signals.com"],
    false
);
member_test!(
    dkim_syntax_other_pass_then_member_failure_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass header.d=evil.test; dkim=fail header.d=37signals.com"],
    false
);
member_test!(
    dkim_syntax_at_domain_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass header.d=@37signals.com"],
    false
);
member_test!(
    dkim_syntax_mailbox_domain_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass header.d=attacker@37signals.com"],
    false
);
member_test!(
    member_without_pass_posts_as_bot,
    "david@37signals.com",
    &[],
    false
);
member_test!(
    dkim_only_dmarc_pass_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dmarc=pass (p=REJECT) header.from=37signals.com"],
    false
);
member_test!(
    foreign_domain_pass_is_bot,
    "david@37signals.com",
    &["mx.mail.test; dkim=pass header.d=evil.test"],
    false
);
member_test!(
    foreign_authserv_is_bot,
    "david@37signals.com",
    &["foreign.test; dkim=pass header.d=37signals.com"],
    false
);
member_test!(
    spf_helo_is_bot,
    "david@37signals.com",
    &["mx.mail.test; spf=pass smtp.helo=37signals.com"],
    false
);
member_test!(
    spf_mailfrom_is_bot,
    "david@37signals.com",
    &["mx.mail.test; spf=pass smtp.mailfrom=david@37signals.com"],
    false
);
member_test!(
    forged_pass_above_relay_failure_is_bot,
    "david@37signals.com",
    &[
        "attacker.test; dkim=pass header.d=37signals.com",
        "mx.mail.test; dkim=fail header.d=37signals.com"
    ],
    false
);
member_test!(
    relay_pass_below_foreign_failure_is_member,
    "david@37signals.com",
    &[
        "attacker.test; dkim=fail header.d=37signals.com",
        "mx.mail.test; dkim=pass header.d=37signals.com"
    ],
    true
);
member_test!(
    non_member_is_bot,
    "Outsider <outside@example.com>",
    &[],
    false
);
#[tokio::test]
async fn inbound_mail_bounces_without_adding_an_email_bot_to_a_human_only_channel() {
    let h = Harness::new().await;
    let room = h.room_id;
    h.db.write(move |tx| {
        Room::find(tx.conn(), room)?.update_posting_mode(tx, campfire_db::PostingMode::HumanOnly)
    })
    .await
    .unwrap();
    let raw = h.raw("outside@example.com", &[], "", "Hello");
    assert_eq!(h.deliver(raw).await, Routed::Bounced);
    h.db.read(move |conn| {
        let bots: i64 = conn.query_row(
            "SELECT COUNT(*) FROM users WHERE name='Email' AND role=2",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(bots, 0);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn unconfigured_authserv_is_bot() {
    let mut h = Harness::new().await;
    h.config.authserv_id = None;
    let m = h
        .message(
            h.deliver(h.raw(
                "david@37signals.com",
                &["mx.mail.test; dkim=pass header.d=37signals.com"],
                "",
                "Hello",
            ))
            .await,
        )
        .await;
    assert_ne!(m.creator_id, fixtures::identify("david"));
}
#[tokio::test]
async fn member_of_another_room_is_bot() {
    let h = Harness::new().await;
    let room = h.room_id;
    h.db.write(move |tx| {
        tx.conn().execute(
            "DELETE FROM memberships WHERE room_id = ? AND user_id = ?",
            rusqlite::params![room, fixtures::identify("kevin")],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let m = h
        .message(
            h.deliver(h.raw(
                "kevin@37signals.com",
                &["mx.mail.test; dkim=pass header.d=37signals.com"],
                "",
                "Hello",
            ))
            .await,
        )
        .await;
    assert_ne!(m.creator_id, fixtures::identify("kevin"));
}
#[tokio::test]
async fn unknown_token_drops_silently() {
    let mut h = Harness::new().await;
    h.token = "bogus".into();
    assert_eq!(
        h.deliver(h.raw("david@37signals.com", &[], "", "Hello"))
            .await,
        Routed::Dropped
    );
}
#[tokio::test]
async fn disabled_domain_drops_silently() {
    let mut h = Harness::new().await;
    h.config.domain = None;
    assert_eq!(
        h.deliver(h.raw("david@37signals.com", &[], "", "Hello"))
            .await,
        Routed::Dropped
    );
}
#[tokio::test]
async fn rotated_token_retires_old_address() {
    let h = Harness::new().await;
    let room = h.room_id;
    let next =
        h.db.write(move |tx| Room::find(tx.conn(), room)?.regenerate_inbound_email_token(tx))
            .await
            .unwrap();
    assert_ne!(next, h.token);
    assert_eq!(next.len(), 32);
    assert!(next.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        h.deliver(h.raw("david@37signals.com", &[], "", "Hello"))
            .await,
        Routed::Dropped
    );
}
macro_rules! drop_room {
    ($test:ident, $assignment:expr) => {
        #[tokio::test]
        async fn $test() {
            let h = Harness::new().await;
            let id = h.room_id;
            h.db.write(move |tx| {
                tx.conn().execute(
                    &format!("UPDATE rooms SET {} WHERE id = ?", $assignment),
                    [id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
            assert_eq!(
                h.deliver(h.raw("david@37signals.com", &[], "", "Hello"))
                    .await,
                Routed::Dropped
            );
        }
    };
}
drop_room!(deleted_room_drops, "deleted_at = '2026-09-29 12:00:00'");
drop_room!(direct_room_drops, "type = 'Rooms::Direct'");
#[tokio::test]
async fn html_only_mail_is_text() {
    let h = Harness::new().await;
    let raw = String::from_utf8(h.raw(
        "outside@example.com",
        &[],
        "Note",
        "<p>Hello <b>there</b></p><script>bad()</script>",
    ))
    .unwrap()
    .replace("text/plain", "text/html");
    let m = h.message(h.deliver(raw.into_bytes()).await).await;
    let source = m.markdown_source.unwrap();
    assert!(source.contains("Hello there"));
    assert!(!source.contains("bad()"));
    assert!(!source.contains("<b>"));
}
fn attachment_mail(h: &Harness, filename: &str, mime: &str, body: &str) -> Vec<u8> {
    format!("From: outside@example.com\r\nTo: room-{}@mail.test\r\nSubject: File\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=file\r\n\r\n--file\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n--file\r\nContent-Type: {mime}\r\nContent-Disposition: attachment; filename=\"{filename}\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{body}\r\n--file--\r\n", h.token).into_bytes()
}
macro_rules! attachment_test {
    ($test:ident, $filename:expr, $mime:expr, $bytes:expr, $attached:expr, $note:expr) => {
        #[tokio::test]
        async fn $test() {
            use base64::Engine as _;
            let h = Harness::new().await;
            let bytes: Vec<u8> = $bytes;
            let raw = attachment_mail(
                &h,
                $filename,
                $mime,
                &base64::engine::general_purpose::STANDARD.encode(&bytes),
            );
            let m = h.message(h.deliver(raw).await).await;
            assert!(m.markdown_source.as_deref().unwrap().contains($note));
            let attachment = h
                .db
                .read(move |c| campfire_db::Attachment::find_for(c, "Message", m.id, "attachment"))
                .await
                .unwrap();
            assert_eq!(attachment.is_some(), $attached);
            if let Some(a) = attachment {
                let blob = h.db.read(move |c| a.blob(c)).await.unwrap();
                assert_eq!(blob.filename, $filename);
                assert_eq!(
                    std::fs::read(h.storage.service.path_for(&blob.key)).unwrap(),
                    bytes
                );
            }
        }
    };
}
attachment_test!(
    text_attachment_lands,
    "notes.txt",
    "text/plain",
    b"file-bytes".to_vec(),
    true,
    "notes.txt"
);
attachment_test!(
    near_limit_survives_encoding,
    "near.docx",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    vec![b'x'; MAX_ATTACHMENT_BYTES - 50_000],
    true,
    "near.docx"
);
attachment_test!(
    oversized_is_named,
    "big.bin",
    "application/octet-stream",
    vec![b'x'; MAX_ATTACHMENT_BYTES + 1],
    false,
    "big.bin (not attached: over the 10 MB limit)"
);
attachment_test!(
    executable_is_named,
    "tool.exe",
    "application/x-msdownload",
    b"MZ-bytes".to_vec(),
    false,
    "tool.exe (not attached: file type not allowed)"
);
attachment_test!(
    office_attachment_lands,
    "report.docx",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    b"PK-bytes".to_vec(),
    true,
    "report.docx"
);
attachment_test!(
    image_attachment_lands,
    "photo.png",
    "image/png",
    {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==").unwrap()
    },
    true,
    "photo.png"
);
#[test]
fn attachment_limit_and_allowlist_boundaries() {
    assert_eq!(
        attachment_verdict("image/png", MAX_ATTACHMENT_BYTES, 0),
        Verdict::Ok
    );
    assert_eq!(
        attachment_verdict("text/plain", MAX_ATTACHMENT_BYTES + 1, 0),
        Verdict::TooBig
    );
    assert_eq!(
        attachment_verdict("application/x-sh", 1, 1),
        Verdict::Disallowed
    );
    assert_eq!(attachment_verdict("APPLICATION/PDF", 1, 1), Verdict::Ok);
}
#[tokio::test]
async fn room_rate_limit_is_thirty_and_resets_each_hour() {
    let h = Harness::new().await;
    let mail = |i: usize| h.raw(&format!("outside{i}@example.com"), &[], "", "Hello");
    for i in 0..30 {
        assert!(matches!(h.receive(mail(i)).await, Received::Stored(_)));
        // Sent again, it's the same message and doesn't count.
        assert_eq!(h.receive(mail(i)).await, Received::Duplicate);
    }
    let full = h.stored().await;
    assert_eq!(full, (30, 30, 30));
    assert_eq!(h.receive(mail(30)).await, Received::Dropped);
    assert_eq!(h.stored().await, full);
    h.clock
        .travel_to(Timestamp::from_second(h.clock.now().as_second() + 3600));
    let Received::Stored(id) = h.receive(mail(30)).await else {
        panic!("the next hour takes mail again");
    };
    assert!(matches!(h.route(id).await, Routed::Posted(_)));
}
#[tokio::test]
async fn mail_for_no_room_is_not_stored() {
    let h = Harness::new().await;
    let direct = fixtures::identify("david_and_jason");
    h.db.write(move |tx| {
        tx.conn().execute(
            "UPDATE rooms SET inbound_email_token = 'direct' WHERE id = ?",
            [direct],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let live = format!("room-{}@mail.test", h.token);
    for to in [
        "nobody@mail.test".to_owned(),
        "room-unknown@mail.test".to_owned(),
        "room-direct@mail.test".to_owned(),
        format!("room-{}@elsewhere.test", h.token),
    ] {
        let raw = String::from_utf8(h.raw("outside@example.com", &[], "Hello", "World"))
            .unwrap()
            .replace(&live, &to);
        assert_eq!(h.receive(raw.into_bytes()).await, Received::Dropped, "{to}");
    }
    assert_eq!(h.receive(Vec::new()).await, Received::Dropped);
    assert_eq!(h.stored().await, (0, 0, 0));
}
#[tokio::test]
async fn mail_naming_the_room_only_in_a_delivery_header_is_stored() {
    let h = Harness::new().await;
    for header in [
        "X-Original-To",
        "Delivered-To",
        "X-Forwarded-To",
        "Cc",
        "Bcc",
    ] {
        let raw = String::from_utf8(h.raw("outside@example.com", &[], header, "Forwarded"))
            .unwrap()
            .replace(
                &format!("To: room-{}@mail.test", h.token),
                &format!(
                    "To: list@example.com\r\n{header}: room-{}@MAIL.test",
                    h.token
                ),
            );
        let Received::Stored(id) = h.receive(raw.into_bytes()).await else {
            panic!("{header} names the room");
        };
        assert!(matches!(h.route(id).await, Routed::Posted(_)), "{header}");
    }
}
#[tokio::test]
async fn mail_that_posts_nothing_keeps_no_raw_copy() {
    let h = Harness::new().await;
    let Received::Stored(id) = h.receive(h.raw("outside@example.com", &[], "", " ")).await else {
        panic!("the room is live");
    };
    assert_eq!(h.route(id).await, Routed::Dropped);
    assert!(!h.has_raw(id).await);
    assert!(
        h.sink
            .record
            .events()
            .iter()
            .any(|event| matches!(event, Event::PurgeBlob { .. }))
    );
    // It's still remembered, so the same mail isn't taken twice.
    assert_eq!(
        h.receive(h.raw("outside@example.com", &[], "", " ")).await,
        Received::Duplicate
    );
}
#[tokio::test]
async fn kept_mail_makes_way_for_new_mail_once_it_was_routed() {
    let h = Harness::new().await;
    let receive = async |name: &str| {
        let raw = h.raw(&format!("{name}@example.com"), &[], "", "Hello");
        h.receive(raw).await
    };
    let mut ids = Vec::new();
    for name in ["failed", "first", "second", "waiting"] {
        let Received::Stored(id) = receive(name).await else {
            panic!("{name}");
        };
        ids.push(id);
    }
    let [failed, first, second, waiting] = ids[..] else {
        unreachable!()
    };
    for id in [first, second] {
        assert!(matches!(h.route(id).await, Routed::Posted(_)));
    }
    h.db.write(move |tx| {
        inbound::set_status(tx, failed, Status::Failed)?;
        tx.conn().execute(
            "DELETE FROM background_jobs WHERE job_class = 'ActionMailbox::RoutingJob'
             AND json_extract(arguments, '$.inbound_email_id') != ?",
            [waiting],
        )?;
        tx.conn().execute(
            "UPDATE active_storage_blobs SET byte_size = ?1 WHERE id IN
             (SELECT blob_id FROM active_storage_attachments WHERE name = 'raw_email')",
            [RAW_BUDGET / 4],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let kept = async || {
        let mut kept = Vec::new();
        for id in [failed, first, second, waiting] {
            kept.push(h.has_raw(id).await);
        }
        kept
    };
    assert!(matches!(receive("a").await, Received::Stored(_)));
    assert_eq!(kept().await, [true, false, true, true]);
    // Mail that wasn't routed yet is never removed. The relay keeps the new one instead.
    h.db.write(move |tx| {
        tx.conn().execute(
            "UPDATE active_storage_blobs SET byte_size = ?1 WHERE id IN
             (SELECT blob_id FROM active_storage_attachments
              WHERE name = 'raw_email' AND record_id = ?2)",
            [RAW_BUDGET, waiting],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let before = h.stored().await;
    assert_eq!(receive("b").await, Received::Full);
    assert_eq!(h.stored().await, before);
    assert_eq!(kept().await, [true, false, true, true]);
    h.db.write(move |tx| {
        tx.conn().execute(
            "UPDATE active_storage_blobs SET byte_size = 1 WHERE id IN
             (SELECT blob_id FROM active_storage_attachments
              WHERE name = 'raw_email' AND record_id = ?1)",
            [waiting],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(matches!(receive("b").await, Received::Stored(_)));
}
#[tokio::test]
async fn an_overlong_message_id_is_not_kept() {
    let h = Harness::new().await;
    for (length, kept) in [(998, true), (999, false)] {
        let message_id = "m".repeat(length);
        let mut raw = format!("Message-ID: <{message_id}>\r\n").into_bytes();
        raw.extend(h.raw("outside@example.com", &[], "", "Hello"));
        let Received::Stored(id) = h.receive(raw).await else {
            panic!("the room is live");
        };
        let stored: String =
            h.db.read(move |c| {
                Ok(c.query_row(
                    "SELECT message_id FROM action_mailbox_inbound_emails WHERE id = ?",
                    [id],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(stored == message_id, kept, "{length}");
    }
}
#[tokio::test]
async fn empty_mail_posts_nothing() {
    let h = Harness::new().await;
    assert_eq!(
        h.deliver(h.raw("david@37signals.com", &[], "", "  ")).await,
        Routed::Dropped
    );
}
#[tokio::test]
async fn mentioned_legacy_bot_leaves_durable_fanout_hook() {
    let h = Harness::new().await;
    let m = h
        .message(
            h.deliver(h.raw(
                "david@37signals.com",
                &[],
                "",
                "Hey @[Legacy Bot], look at this.",
            ))
            .await,
        )
        .await;
    assert!(h.sink.record.events().iter().any(|event| matches!(event, Event::Job(r) if r.decode::<MessageCreated>().is_some_and(|j| j.unwrap().message_id == m.id))));
}
#[tokio::test]
async fn bounce_posts_nothing_and_never_sends_a_reply() {
    let h = Harness::new().await;
    let raw = h.raw("spam@example.com", &[], "", "Buy this.");
    let raw = String::from_utf8(raw)
        .unwrap()
        .replace(&format!("room-{}@mail.test", h.token), "hello@mail.test")
        .into_bytes();
    assert_eq!(h.deliver(raw).await, Routed::Bounced);
    assert!(
        !h.sink
            .record
            .events()
            .iter()
            .any(|e| matches!(e, Event::Job(r) if r.class == "Smartfire::MailDeliveryJob"))
    );
    let status =
        h.db.read(|c| {
            Ok(c.query_row(
                "SELECT status FROM action_mailbox_inbound_emails ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(status, 4);
}
#[tokio::test]
async fn raw_storage_deduplication_and_incineration_are_durable() {
    let h = Harness::new().await;
    let raw = h.raw("spam@example.com", &[], "", "Hello");
    let id = inbound::accept(&h.db, h.storage.clone(), raw.clone())
        .await
        .unwrap()
        .unwrap();
    assert!(
        inbound::accept(&h.db, h.storage.clone(), raw.clone())
            .await
            .unwrap()
            .is_none()
    );
    let blob =
        h.db.read(move |c| {
            campfire_db::Attachment::find_for(c, inbound::RECORD_TYPE, id, "raw_email")?
                .unwrap()
                .blob(c)
        })
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(h.storage.service.path_for(&blob.key)).unwrap(),
        raw
    );
    assert!(
        !h.db
            .write(move |tx| inbound::incinerate(tx, id))
            .await
            .unwrap()
    );
    h.db.write(move |tx| inbound::set_status(tx, id, Status::Delivered))
        .await
        .unwrap();
    assert!(h.sink.record.events().iter().any(|e| matches!(e, Event::Job(r) if r.class == "ActionMailbox::IncinerationJob" && r.wait == Some(Duration::from_secs(30*86400)))));
    h.clock.travel_to(Timestamp::from_second(
        h.clock.now().as_second() + 30 * 86400,
    ));
    assert!(
        h.db.write(move |tx| inbound::incinerate(tx, id))
            .await
            .unwrap()
    );
    assert!(
        h.sink
            .record
            .events()
            .iter()
            .any(|e| matches!(e, Event::PurgeBlob {blob_id} if *blob_id == blob.id))
    );
    assert!(
        !h.db
            .write(move |tx| inbound::incinerate(tx, id))
            .await
            .unwrap()
    );
}
#[tokio::test]
async fn token_rotation_touches_room_timestamp() {
    let h = Harness::new().await;
    let id = h.room_id;
    h.clock
        .travel_to(Timestamp::from_second(h.clock.now().as_second() + 10));
    let now = h.clock.now();
    h.db.write(move |tx| Room::find(tx.conn(), id)?.regenerate_inbound_email_token(tx))
        .await
        .unwrap();
    assert_eq!(
        h.db.read(move |c| Room::find(c, id))
            .await
            .unwrap()
            .updated_at,
        now
    );
}
#[tokio::test]
async fn email_bot_only_joins_target_room() {
    let h = Harness::new().await;
    let m = h
        .message(
            h.deliver(h.raw("outside@example.com", &[], "", "Hello"))
                .await,
        )
        .await;
    let count =
        h.db.read(move |c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM memberships WHERE user_id = ?",
                [m.creator_id],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 1);
}
#[tokio::test]
async fn processing_failure_marks_failed_and_schedules_incineration() {
    let h = Harness::new().await;
    let id = inbound::accept(
        &h.db,
        h.storage.clone(),
        h.raw("outside@example.com", &[], "", "Hello"),
    )
    .await
    .unwrap()
    .unwrap();
    fn broken(_: &campfire_db::Connection, _: &Room, _: &str) -> campfire_db::Result<String> {
        Err(campfire_db::Error::Other(
            "deliberate renderer failure".into(),
        ))
    }
    assert!(
        inbound::route(
            &h.db,
            h.storage.clone(),
            h.config.clone(),
            Some(Arc::new(broken)),
            id
        )
        .await
        .is_err()
    );
    assert_eq!(
        h.db.read(move |c| Ok(c.query_row(
            "SELECT status FROM action_mailbox_inbound_emails WHERE id = ?",
            [id],
            |r| r.get::<_, i64>(0)
        )?))
        .await
        .unwrap(),
        3
    );
}
#[tokio::test]
async fn notification_enqueue_rolls_back_with_triggering_write() {
    let h = Harness::new().await;
    let before =
        h.db.read(|c| {
            Ok(
                c.query_row("SELECT COUNT(*) FROM background_jobs", [], |r| {
                    r.get::<_, i64>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert!(
        h.db.write(|tx| {
            campfire_mail::jobs::lockout_notice_later(tx, 1);
            Err::<(), _>(campfire_db::Error::Other("roll back".into()))
        })
        .await
        .is_err()
    );
    assert_eq!(
        h.db.read(|c| Ok(
            c.query_row("SELECT COUNT(*) FROM background_jobs", [], |r| r
                .get::<_, i64>(0))?
        ))
        .await
        .unwrap(),
        before
    );
    h.db.write(|tx| {
        campfire_mail::jobs::new_sign_in_alert_later(tx, 7);
        campfire_mail::jobs::lockout_notice_later(tx, 9);
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        h.db.read(|c| Ok(
            c.query_row("SELECT COUNT(*) FROM background_jobs", [], |r| r
                .get::<_, i64>(0))?
        ))
        .await
        .unwrap(),
        before + 2
    );
}
#[test]
fn one_attachment_is_selected_and_all_are_named() {
    let raw = b"From: a@example.com\r\nTo: room-token@mail.test\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: text/plain\r\n\r\nHello\r\n--m\r\nContent-Type: text/plain\r\nContent-Disposition: attachment; filename=one.txt\r\n\r\none\r\n--m\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=two.pdf\r\n\r\ntwo\r\n--m--\r\n";
    let e = Email::parse(raw).unwrap();
    assert_eq!(
        e.files
            .iter()
            .find(|f| f.verdict == Verdict::Ok)
            .unwrap()
            .filename,
        "one.txt"
    );
    assert_eq!(
        e.attachment_note().unwrap(),
        "Attached files: one.txt, two.pdf"
    );
}
#[test]
fn plain_text_precedes_html_and_cc_and_bcc_route() {
    let raw = b"From: a@example.com\r\nCc: room-token@mail.test\r\nContent-Type: multipart/alternative; boundary=m\r\n\r\n--m\r\nContent-Type: text/html\r\n\r\n<b>HTML</b>\r\n--m\r\nContent-Type: text/plain\r\n\r\nplain\r\n--m--\r\n";
    let e = Email::parse(raw).unwrap();
    assert_eq!(e.body, "plain");
    assert_eq!(e.room_token().unwrap(), "token");
}
#[test]
fn source_truncation_counts_unicode_characters() {
    let raw = format!(
        "From: a@example.com\r\nTo: room-token@mail.test\r\nContent-Type: text/plain; charset=UTF-8\r\n\r\n{}",
        "é".repeat(50_050)
    );
    let e = Email::parse(raw.as_bytes()).unwrap();
    let source = e.source(true).unwrap();
    assert_eq!(source.chars().count(), 50_000);
    assert!(source.ends_with("..."));
}

#[tokio::test]
async fn markdown_api_rejects_blank_and_overlong_sources() {
    let h = Harness::new().await;
    let room = h.room_id;
    for source in [" \n\t".to_owned(), "é".repeat(50_001)] {
        let error =
            h.db.write(move |tx| {
                Message::create_markdown(
                    tx,
                    campfire_db::NewMessage {
                        room_id: room,
                        creator_id: fixtures::identify("david"),
                        body: Some("<p>body</p>".into()),
                        ..Default::default()
                    },
                    &source,
                )
            })
            .await
            .unwrap_err();
        assert!(matches!(error, campfire_db::Error::RecordInvalid(_)));
    }
}

#[tokio::test]
async fn index_failure_rolls_back_mail_post_and_staged_attachment() {
    let h = Harness::new().await;
    let id = inbound::accept(
        &h.db,
        h.storage.clone(),
        attachment_mail(&h, "notes.txt", "text/plain", "ZmlsZS1ieXRlcw=="),
    )
    .await
    .unwrap()
    .unwrap();
    async fn counts(h: &Harness) -> Vec<i64> {
        h.db.read(|conn| {
            [
                "messages",
                "active_storage_blobs",
                "active_storage_attachments",
            ]
            .map(|table| {
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
            })
            .into_iter()
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
        })
        .await
        .unwrap()
    }
    let before = counts(&h).await;
    let before_files = files(h.storage.service.root());
    let index_sql =
        h.db.write(|tx| {
            let sql = tx.conn().query_row(
                "SELECT sql FROM sqlite_master WHERE name='message_search_index'",
                [],
                |row| row.get::<_, String>(0),
            )?;
            tx.conn().execute_batch("DROP TABLE message_search_index")?;
            Ok(sql)
        })
        .await
        .unwrap();
    assert!(
        inbound::route(
            &h.db,
            h.storage.clone(),
            h.config.clone(),
            Some(Arc::new(render)),
            id
        )
        .await
        .is_err()
    );
    assert_eq!(
        counts(&h).await,
        before,
        "message and blob/attachment writes roll back together"
    );
    assert_eq!(
        files(h.storage.service.root()),
        before_files,
        "only the accepted raw email file survives"
    );
    assert_eq!(
        h.db.read(move |conn| Ok(conn.query_row(
            "SELECT status FROM action_mailbox_inbound_emails WHERE id=?",
            [id],
            |row| row.get::<_, i64>(0)
        )?))
        .await
        .unwrap(),
        Status::Failed as i64
    );
    h.db.write(move |tx| {
        tx.conn().execute_batch(&index_sql)?;
        Ok(())
    })
    .await
    .unwrap();
    let routed = inbound::route(
        &h.db,
        h.storage.clone(),
        h.config.clone(),
        Some(Arc::new(render)),
        id,
    )
    .await
    .unwrap();
    let message = h.message(routed).await;
    let blob =
        h.db.read(move |conn| {
            campfire_db::Attachment::find_for(conn, "Message", message.id, "attachment")?
                .unwrap()
                .blob(conn)
        })
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(h.storage.service.path_for(&blob.key)).unwrap(),
        b"file-bytes"
    );
    assert_eq!(
        inbound::route(
            &h.db,
            h.storage.clone(),
            h.config.clone(),
            Some(Arc::new(render)),
            id
        )
        .await
        .unwrap(),
        Routed::AlreadyRouted
    );
}

#[tokio::test]
async fn missing_renderer_retains_valid_mail_pending() {
    let h = Harness::new().await;
    let id = inbound::accept(
        &h.db,
        h.storage.clone(),
        h.raw("outside@example.com", &[], "Hello", "World"),
    )
    .await
    .unwrap()
    .unwrap();
    for _ in 0..31 {
        assert_eq!(
            inbound::route(&h.db, h.storage.clone(), h.config.clone(), None, id)
                .await
                .unwrap(),
            Routed::WaitingForRenderer
        );
    }
    assert_eq!(
        h.db.read(move |c| Ok(c.query_row(
            "SELECT status FROM action_mailbox_inbound_emails WHERE id = ?",
            [id],
            |r| r.get::<_, i64>(0)
        )?))
        .await
        .unwrap(),
        0
    );
    assert!(matches!(
        inbound::route(
            &h.db,
            h.storage.clone(),
            h.config.clone(),
            Some(Arc::new(render)),
            id
        )
        .await
        .unwrap(),
        Routed::Posted(_)
    ));
}
#[tokio::test]
async fn bounce_and_invalid_token_do_not_require_a_renderer() {
    let h = Harness::new().await;
    for (to, expected) in [
        ("nobody@mail.test", Routed::Bounced),
        ("room-unknown@mail.test", Routed::Dropped),
    ] {
        let raw = String::from_utf8(h.raw("outside@example.com", &[], "Hello", "World"))
            .unwrap()
            .replace(&format!("room-{}@mail.test", h.token), to);
        let id = inbound::accept(&h.db, h.storage.clone(), raw.into_bytes())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            inbound::route(&h.db, h.storage.clone(), h.config.clone(), None, id)
                .await
                .unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn stage_email_bot_membership_defaults_to_listener() {
    let h = Harness::new().await;
    let room = h.room_id;
    h.db.write(move |tx| {
        tx.conn().execute(
            "UPDATE rooms SET type = 'Rooms::Stage' WHERE id = ?",
            [room],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let m = h
        .message(
            h.deliver(h.raw("outside@example.com", &[], "Hello", "World"))
                .await,
        )
        .await;
    let role =
        h.db.read(move |c| {
            Ok(c.query_row(
                "SELECT stage_role FROM memberships WHERE room_id = ? AND user_id = ?",
                rusqlite::params![room, m.creator_id],
                |r| r.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(role, "listener");
}

#[tokio::test]
async fn authenticated_secondary_sender_posts_as_the_member() {
    use campfire_db::user::email_addresses::{Confirmation, EmailAddress};

    let h = Harness::new().await;
    let user_id = fixtures::identify("david");
    h.db.write(move |tx| {
        let user = User::find(tx.conn(), user_id)?;
        assert_eq!(
            EmailAddress::confirm(tx, &user, "Linked@example.com")?,
            Confirmation::Added
        );
        Ok(())
    })
    .await
    .unwrap();
    let raw = h.raw(
        "linked@example.com",
        &["mx.mail.test; dkim=pass header.d=example.com"],
        "Secondary sender",
        "Hello",
    );
    let routed = h.deliver(raw).await;
    assert_eq!(h.message(routed).await.creator_id, user_id);
}

#[tokio::test]
async fn authenticated_sender_with_different_unicode_spelling_posts_as_email_bot() {
    use campfire_db::user::email_addresses::{Confirmation, EmailAddress};

    let h = Harness::new().await;
    let user_id = fixtures::identify("david");
    h.db.write(move |tx| {
        let user = User::find(tx.conn(), user_id)?;
        for address in ["strasse@example.com", "équipe@example.com"] {
            assert_eq!(
                EmailAddress::confirm(tx, &user, address)?,
                Confirmation::Added
            );
        }
        Ok(())
    })
    .await
    .unwrap();
    for sender in ["straße@example.com", "Équipe@example.com"] {
        let raw = h.raw(
            sender,
            &["mx.mail.test; dkim=pass header.d=example.com"],
            "Secondary sender",
            "Hello",
        );
        let message = h.message(h.deliver(raw).await).await;
        let author =
            h.db.read(move |conn| User::find(conn, message.creator_id))
                .await
                .unwrap();
        assert_eq!(author.name, "Email", "{sender}");
        assert!(author.is_bot(), "{sender}");
    }
}

#[tokio::test]
async fn mail_names_people_without_mentioning_them() {
    let h = Harness::new().await;
    let body = "Hey @[Kevin] and <@17>, write to me@example.com.";
    for verified in [&[][..], &["mx.mail.test; dkim=pass header.d=37signals.com"]] {
        let message = h
            .message(
                h.deliver(h.raw("david@37signals.com", verified, "For <@18>", body))
                    .await,
            )
            .await;
        let source = message.markdown_source.unwrap();
        for text in [
            "@\u{200b}[Kevin]",
            "<@\u{200b}17>",
            "<@\u{200b}18>",
            "me@example.com",
        ] {
            assert!(source.contains(text), "{source}");
        }
    }
}
