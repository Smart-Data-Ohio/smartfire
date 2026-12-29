//! Integration tests for BYO-agent shared summaries and spin-off threads across SPA REST,
//! Agent REST, MCP, and live `/api/v1/sync` broadcasts.

use super::agent_http_tests::setup;
use super::presenters::test_support::{
    ALL_TALK, Browser, DAVID, JASON, KEVIN, Reply, Req, TestApp,
};
use campfire_api_types::{ServerFrame, SyncPayload, ThreadSummariesUpdated};
use campfire_cable::sync::Audience;
use campfire_db::{
    Agent, AgentCredential, AgentGrant, AgentKind, ChannelThread, Message, NewAgent,
    NewChannelThread, NewCredential, NewGrant, NewMessage, Room, User,
};
use campfire_kit::Method;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const DESIGNERS: i64 = 654632876;

#[derive(Clone, Copy)]
struct Bot {
    agent: i64,
    secret: &'static str,
}

async fn app() -> TestApp {
    setup().await.without_job_runner().await
}

async fn make_bot(
    a: &TestApp,
    secret: &'static str,
    kind: AgentKind,
    owner: i64,
    rooms: &'static [i64],
    caps: &'static [(&'static str, Option<i64>)],
) -> Bot {
    let agent = a
        .db()
        .write(move |tx| {
            let bot = User::create_bot(tx, secret, None)?;
            let agent = Agent::create(
                tx,
                NewAgent {
                    user_id: bot.id,
                    owner_id: Some(owner),
                    kind,
                    ..Default::default()
                },
            )?;
            for &room_id in rooms {
                Room::find(tx.conn(), room_id)?.grant_to(tx, &[bot.id])?;
            }
            for (capability, room_id) in caps {
                AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id: agent.id,
                        granted_by_id: owner,
                        capability: (*capability).into(),
                        room_id: *room_id,
                        ..Default::default()
                    },
                )?;
            }
            let digest = format!("{:x}", Sha256::digest(secret));
            AgentCredential::create(
                tx,
                NewCredential {
                    agent_id: agent.id,
                    created_by_id: owner,
                    name: "summary-test".into(),
                    token_last_four: digest[..4].into(),
                    token_digest: digest,
                    ..Default::default()
                },
            )?;
            Ok(agent.id)
        })
        .await
        .unwrap();
    Bot { agent, secret }
}

async fn seed_thread(a: &TestApp, room_id: i64, author_id: i64, text: &str) -> (i64, i64, i64) {
    let text = text.to_owned();
    a.db()
        .write(move |tx| {
            let root = Message::create(
                tx,
                NewMessage {
                    room_id,
                    creator_id: author_id,
                    markdown_source: Some(text),
                    ..Default::default()
                },
            )?;
            let mut thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id,
                    creator_id: author_id,
                    parent_message_id: Some(root.id),
                    name: Some("Integration summary thread".into()),
                    ..Default::default()
                },
            )?;
            let reply = thread.post_message(
                tx,
                author_id,
                NewMessage {
                    room_id,
                    creator_id: author_id,
                    thread_id: Some(thread.id),
                    markdown_source: Some("Detailed discussion reply".into()),
                    ..Default::default()
                },
            )?;
            Ok((root.id, thread.id, reply.id))
        })
        .await
        .unwrap()
}

async fn spa_get(browser: &mut Browser<'_>, path: &str) -> Reply {
    browser
        .send(Req::new(Method::GET, path).header("accept", "application/json"))
        .await
}

async fn spa_post(browser: &mut Browser<'_>, path: &str, body: Value, idem: Option<&str>) -> Reply {
    let mut req = Req::new(Method::POST, path).json_body(&body);
    if let Some(key) = idem {
        req = req.header("idempotency-key", key);
    }
    browser.write(req).await
}

async fn spa_patch(browser: &mut Browser<'_>, path: &str, body: Value) -> Reply {
    browser
        .write(Req::new(Method::PATCH, path).json_body(&body))
        .await
}

async fn agent_req(
    a: &TestApp,
    bot: Bot,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Reply {
    let mut req = Req::new(method, path).header("authorization", &format!("Bearer {}", bot.secret));
    if let Some(body) = body {
        req = req.json_body(&body);
    }
    a.anonymous().send(req).await
}

async fn mcp_tool(a: &TestApp, bot: Bot, name: &str, arguments: Value) -> (bool, Value) {
    let call = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let reply = agent_req(a, bot, Method::POST, "/agents/mcp", Some(call)).await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    let result = &reply.json()["result"];
    (
        result["isError"].as_bool().unwrap(),
        result["structuredContent"].clone(),
    )
}

struct ThreadSync {
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl ThreadSync {
    async fn connect(addr: SocketAddr, cookie: &str, topics: &[String]) -> Self {
        let mut request = format!("ws://{addr}/api/v1/sync")
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert("cookie", cookie.parse().unwrap());
        headers.insert("host", "campfire.test".parse().unwrap());
        headers.insert("origin", "http://campfire.test".parse().unwrap());
        let (socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let mut sync = Self { socket };
        let hello = json!({"t": "hello", "v": 1, "resume": null, "topics": topics});
        sync.socket
            .send(WsMessage::Text(hello.to_string().into()))
            .await
            .unwrap();
        assert!(matches!(sync.next().await, ServerFrame::Welcome { .. }));
        sync
    }

    async fn next(&mut self) -> ServerFrame {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(10), self.socket.next())
                .await
                .expect("sync frame in time")
                .expect("open socket")
                .unwrap();
            if let WsMessage::Text(text) = msg {
                return serde_json::from_str(&text).unwrap_or_else(|err| panic!("{err}: {text}"));
            }
        }
    }

    async fn drain_summary_updates(&mut self, a: &TestApp, thread_id: i64) -> usize {
        a.booted.app.broadcasts.settle_sync().await;
        let marker = SyncPayload::ThreadSummariesUpdated(ThreadSummariesUpdated {
            room_id: 0,
            thread_id,
        });
        campfire_app::cable::sync::publish(
            &a.booted.app.cable,
            Audience::Topic(campfire_app::cable::sync::thread_topic(thread_id)),
            &marker,
        );
        let mut count = 0;
        loop {
            let ServerFrame::Batch { events } = self.next().await else {
                continue;
            };
            for event in events {
                if let SyncPayload::ThreadSummariesUpdated(ev) = event.payload {
                    if ev.room_id == 0 {
                        return count;
                    }
                    if ev.thread_id == thread_id {
                        count += 1;
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn summary_lifecycle_isolation_auth_and_live_sync() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let bot_default = make_bot(
        &a,
        "sum-default-token-1",
        AgentKind::Workspace,
        DAVID,
        &[ALL_TALK, DESIGNERS],
        &[
            ("read_messages", Some(ALL_TALK)),
            ("post_messages", Some(ALL_TALK)),
            ("read_messages", Some(DESIGNERS)),
            ("post_messages", Some(DESIGNERS)),
        ],
    )
    .await;
    let bot_other = make_bot(
        &a,
        "sum-other-token-2",
        AgentKind::Workspace,
        DAVID,
        &[ALL_TALK],
        &[("read_messages", Some(ALL_TALK))],
    )
    .await;

    // Admin configures workspace default summary agent.
    let patched = spa_patch(
        &mut david,
        "/api/v1/admin/workspace",
        json!({ "defaultSummaryAgentId": bot_default.agent }),
    )
    .await;
    assert_eq!(patched.status.as_u16(), 200, "{}", patched.text());
    assert_eq!(patched.json()["defaultSummaryAgentId"], bot_default.agent);

    // Personal summary settings save private instructions.
    let pref = spa_patch(
        &mut david,
        "/api/v1/settings/summary",
        json!({
            "summaryAgentId": bot_default.agent,
            "summaryPrompt": "SECRET_PRIVATE_PROMPT_123"
        }),
    )
    .await;
    assert_eq!(pref.status.as_u16(), 200, "{}", pref.text());
    assert_eq!(
        pref.json()["summary"]["summaryPrompt"],
        "SECRET_PRIVATE_PROMPT_123"
    );

    let (_root, thread_id, reply_id) = seed_thread(&a, DESIGNERS, DAVID, "Summary root").await;

    // Eligible agents for Jason in DESIGNERS includes workspace fallback.
    let agents = spa_get(
        &mut jason,
        &format!("/api/v1/summary_agents?roomId={DESIGNERS}&threadId={thread_id}"),
    )
    .await;
    assert_eq!(agents.status.as_u16(), 200, "{}", agents.text());
    let list = agents.json();
    assert_eq!(list["agents"][0]["id"], bot_default.agent);
    assert_eq!(list["agents"][0]["source"], "workspace_default");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut jason_tab = ThreadSync::connect(
        addr,
        &jason.cookie_header(),
        &[format!("thread:{thread_id}")],
    )
    .await;

    // David requests a thread summary with Idempotency-Key.
    let req = spa_post(
        &mut david,
        &format!("/api/v1/threads/{thread_id}/summaries"),
        json!({ "scope": "thread" }),
        Some("sum-key-1"),
    )
    .await;
    assert_eq!(req.status.as_u16(), 201, "{}", req.text());
    let request_id = req.json()["id"].as_i64().unwrap();

    // Private instructions never leak to Jason's shared summary list.
    let shared = spa_get(
        &mut jason,
        &format!("/api/v1/threads/{thread_id}/summaries"),
    )
    .await;
    assert_eq!(shared.status.as_u16(), 200, "{}", shared.text());
    assert!(!shared.text().contains("SECRET_PRIVATE_PROMPT_123"));

    // Unassigned agent gets 404.
    let wrong_get = agent_req(
        &a,
        bot_other,
        Method::GET,
        &format!("/agents/summary_requests/{request_id}"),
        None,
    )
    .await;
    assert_eq!(wrong_get.status.as_u16(), 404);

    // Assigned agent reads instructions and bounded source snapshot.
    let agent_get = agent_req(
        &a,
        bot_default,
        Method::GET,
        &format!("/agents/summary_requests/{request_id}"),
        None,
    )
    .await;
    assert_eq!(agent_get.status.as_u16(), 200, "{}", agent_get.text());
    let payload = agent_get.json();
    assert_eq!(payload["instructions"], "SECRET_PRIVATE_PROMPT_123");
    assert_eq!(payload["sources"][0]["id"], reply_id);

    // Assigned agent submits via REST and retries idempotently.
    let submit = agent_req(
        &a,
        bot_default,
        Method::POST,
        &format!("/agents/summary_requests/{request_id}/result"),
        Some(json!({ "body": "**TL;DR:** shipped", "model": "helium" })),
    )
    .await;
    assert_eq!(submit.status.as_u16(), 200, "{}", submit.text());
    let retry = agent_req(
        &a,
        bot_default,
        Method::POST,
        &format!("/agents/summary_requests/{request_id}/result"),
        Some(json!({ "body": "**TL;DR:** shipped", "model": "helium" })),
    )
    .await;
    assert_eq!(retry.status.as_u16(), 200, "{}", retry.text());

    // Live thread_summaries.updated arrived on thread:<id>.
    let seen = jason_tab.drain_summary_updates(&a, thread_id).await;
    assert!(
        seen >= 1,
        "expected at least 1 thread_summaries.updated event, got {seen}"
    );

    // MCP get_summary_request works for assigned agent.
    let (is_err, mcp_get) = mcp_tool(
        &a,
        bot_default,
        "get_summary_request",
        json!({ "request_id": request_id }),
    )
    .await;
    assert!(!is_err, "{mcp_get}");
    assert_eq!(mcp_get["id"], request_id);

    // Kevin cannot cancel David's request (404).
    let bad_cancel = kevin
        .write(Req::new(
            Method::DELETE,
            &format!("/api/v1/summary_requests/{request_id}"),
        ))
        .await;
    assert_eq!(bad_cancel.status.as_u16(), 404);

    // David cancelling an already-ready request returns 409.
    let ready_cancel = david
        .write(Req::new(
            Method::DELETE,
            &format!("/api/v1/summary_requests/{request_id}"),
        ))
        .await;
    assert_eq!(ready_cancel.status.as_u16(), 409);

    server.abort();
}

#[tokio::test]
async fn spin_off_api_privacy_and_share_to_parent() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;

    let (_root, thread_id, reply_id) =
        seed_thread(&a, DESIGNERS, DAVID, "Designers closed discussion").await;

    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE rooms SET type = 'Rooms::Closed' WHERE id = ?",
                [DESIGNERS],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // Cross-channel spin-off from closed room -> open room MUST NOT copy source content.
    let created = spa_post(
        &mut david,
        &format!("/api/v1/rooms/{ALL_TALK}/spin_offs"),
        json!({ "sourceMessageId": reply_id }),
        None,
    )
    .await;
    assert_eq!(created.status.as_u16(), 201, "{}", created.text());
    let created_json = created.json();
    assert_eq!(created_json["copiedSource"], false);
    assert_eq!(created_json["title"], "Spin-off");
    assert_eq!(
        created_json["message"]["markdownSource"],
        "Spun off from another conversation."
    );
    let child_message_id = created_json["childMessageId"].as_i64().unwrap();
    let spin_off_id = created_json["id"].as_i64().unwrap();

    // Rename spin-off.
    let renamed = spa_patch(
        &mut david,
        &format!("/api/v1/messages/{child_message_id}/spin_off"),
        json!({ "title": "Follow-up Roadmap" }),
    )
    .await;
    assert_eq!(renamed.status.as_u16(), 200, "{}", renamed.text());
    assert_eq!(renamed.json()["title"], "Follow-up Roadmap");

    // Thread spin-off listing shows it to David.
    let list = spa_get(
        &mut david,
        &format!("/api/v1/threads/{thread_id}/spin_offs"),
    )
    .await;
    assert_eq!(list.status.as_u16(), 200, "{}", list.text());
    assert_eq!(list.json()["spinOffs"].as_array().unwrap().len(), 1);

    // Post a reply in the child thread and share back to parent thread.
    let child_reply_id = a
        .db()
        .write(move |tx| {
            let mut th = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    parent_message_id: Some(child_message_id),
                    name: Some("Follow-up Roadmap".into()),
                    ..Default::default()
                },
            )?;
            let reply = th.post_message(
                tx,
                DAVID,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    thread_id: Some(th.id),
                    markdown_source: Some("Ship next Tuesday".into()),
                    ..Default::default()
                },
            )?;
            Ok(reply.id)
        })
        .await
        .unwrap();

    let shared = spa_post(
        &mut david,
        &format!("/api/v1/spin_offs/{spin_off_id}/share_to_parent"),
        json!({ "messageId": child_reply_id }),
        None,
    )
    .await;
    assert_eq!(shared.status.as_u16(), 201, "{}", shared.text());
}
