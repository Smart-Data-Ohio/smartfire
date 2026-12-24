//! Requests that have nothing to save finish while another write holds the database.
use super::agent_http_tests::{AGENT, SECRET, setup};
use super::presenters::test_support::{DAVID, Reply, Req, TestApp};
use campfire_kit::{Method, StatusCode};
use std::sync::mpsc;
use tokio::sync::oneshot;

/// The app without its job workers: each looks for due jobs with a write of its own, at boot and
/// then every few seconds, which would count as one of the request's.
async fn quiet_setup() -> TestApp {
    setup().await.without_job_runner().await
}

/// A write that holds the database from when it starts until it's released.
struct Held {
    started: oneshot::Receiver<()>,
    release: mpsc::Sender<()>,
    write: tokio::task::JoinHandle<()>,
}
impl Held {
    /// Holds the database once this returns.
    async fn start(app: &TestApp) -> Self {
        let mut held = Self::queue(app);
        (&mut held.started).await.unwrap();
        held
    }
    /// Holds the database once the writes before it are done.
    fn queue(app: &TestApp) -> Self {
        let (entered, started) = oneshot::channel();
        let (release, released) = mpsc::channel();
        let db = app.db().clone();
        let write = tokio::spawn(async move {
            db.write(move |_| {
                entered.send(()).unwrap();
                let _ = released.recv();
                Ok(())
            })
            .await
            .unwrap();
        });
        Self {
            started,
            release,
            write,
        }
    }
    async fn finish(self) {
        self.release.send(()).unwrap();
        self.write.await.unwrap();
    }
}

/// The reply, unless the request waits for a write first.
async fn without_writing(app: &TestApp, request: impl Future<Output = Reply>) -> Option<Reply> {
    let mut request = std::pin::pin!(request);
    loop {
        tokio::select! {
            biased;
            reply = &mut request => return Some(reply),
            () = tokio::task::yield_now() => {
                if app.db().queued_writes() > 0 {
                    return None;
                }
            }
        }
    }
}

fn bearer(path: &str, token: &str) -> Req {
    Req::new(Method::GET, path)
        .header("accept", "application/json")
        .header("authorization", &["Bearer", token].join(" "))
}

#[tokio::test]
async fn an_unknown_bearer_token_is_refused_without_a_write() {
    let app = quiet_setup().await;
    let held = Held::start(&app).await;
    for path in ["/agents/me", "/agents/mcp", "/agents/approvals"] {
        let mut browser = app.anonymous();
        let reply = without_writing(&app, browser.send(bearer(path, "no-such-token")))
            .await
            .unwrap_or_else(|| panic!("{path} queued a write"));
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{path}");
    }
    held.finish().await;
}

#[tokio::test]
async fn a_known_bearer_token_still_records_its_use() {
    let app = quiet_setup().await;
    let reply = app.anonymous().send(bearer("/agents/me", SECRET)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let stamped: bool = app
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT c.last_used_at IS NOT NULL AND a.last_seen_at IS NOT NULL
                 FROM agent_credentials c JOIN agents a ON a.id=c.agent_id WHERE a.id=?",
                [AGENT],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert!(stamped);
}

/// Signing in is one write. The list itself then answers from a reader.
#[tokio::test]
async fn an_agents_approval_list_needs_no_write_of_its_own() {
    let app = quiet_setup().await;
    let approval = app
        .db()
        .write(|tx| {
            campfire_db::AgentGrant::create(
                tx,
                campfire_db::NewGrant {
                    agent_id: AGENT,
                    capability: "external_action".into(),
                    granted_by_id: DAVID,
                    ..Default::default()
                },
            )?;
            Ok(campfire_db::AgentApproval::create(
                tx,
                campfire_db::NewApproval {
                    agent_id: AGENT,
                    action: "deploy".into(),
                    summary: "Ship".into(),
                    ..Default::default()
                },
            )?
            .id)
        })
        .await
        .unwrap();
    for path in [
        "/agents/approvals".to_owned(),
        format!("/agents/approvals/{approval}"),
    ] {
        let first = Held::start(&app).await;
        let mut browser = app.anonymous();
        let mut request = std::pin::pin!(browser.send(bearer(&path, SECRET)));
        while app.db().queued_writes() == 0 {
            tokio::select! {
                biased;
                _ = &mut request => panic!("{path} answered before recording the credential's use"),
                () = tokio::task::yield_now() => {}
            }
        }
        // Queued behind the credential's write, so it holds the database once that is done.
        let mut second = Held::queue(&app);
        while app.db().queued_writes() < 2 {
            tokio::task::yield_now().await;
        }
        first.finish().await;
        (&mut second.started).await.unwrap();
        let reply = without_writing(&app, request)
            .await
            .unwrap_or_else(|| panic!("{path} queued a second write"));
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert!(reply.text().contains("\"status\":\"pending\""));
        second.finish().await;
    }
}

#[tokio::test]
async fn an_inbox_with_nothing_overdue_is_listed_without_a_write() {
    let app = quiet_setup().await;
    let mut browser = app.sign_in(DAVID).await;
    for path in ["/activity.json", "/api/v1/activity"] {
        let get = || Req::new(Method::GET, path).header("accept", "application/json");
        // The first visit settles whatever the seed left overdue.
        let reply = browser.send(get()).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
        let held = Held::start(&app).await;
        let reply = without_writing(&app, browser.send(get()))
            .await
            .unwrap_or_else(|| panic!("{path} queued a write"));
        assert_eq!(reply.status, StatusCode::OK, "{path}");
        held.finish().await;
    }
}
