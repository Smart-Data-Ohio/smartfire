//! Integration tests for BYO-agent shared summaries and spin-off threads across SPA REST,
//! Agent REST, MCP, and live `/api/v1/sync` broadcasts.

use super::agent_http_tests::setup;
use super::presenters::test_support::{
    ALL_TALK, Browser, DAVID, JASON, KEVIN, Reply, Req, TestApp,
};
use campfire_api_types::{MessageDTO, RoomRead, ServerFrame, SyncPayload};
use campfire_app::cable::sync::{room_topic, thread_topic};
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
use std::sync::atomic::{AtomicI64, Ordering};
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

    /// What arrived so far on the socket, up to a marker sent on `topic` once all is delivered.
    async fn drain(&mut self, a: &TestApp, topic: String) -> Vec<SyncPayload> {
        static MARKERS: AtomicI64 = AtomicI64::new(0);
        let marker = MARKERS.fetch_sub(1, Ordering::Relaxed) - 1;
        a.booted.app.broadcasts.settle_sync().await;
        campfire_app::cable::sync::publish(
            &a.booted.app.cable,
            Audience::Topic(topic),
            &SyncPayload::RoomRead(RoomRead { room_id: marker }),
        );
        let mut seen = Vec::new();
        loop {
            let ServerFrame::Batch { events } = self.next().await else {
                continue;
            };
            for event in events {
                if matches!(&event.payload, SyncPayload::RoomRead(read) if read.room_id == marker) {
                    return seen;
                }
                seen.push(event.payload);
            }
        }
    }

    async fn drain_summary_updates(&mut self, a: &TestApp, thread_id: i64) -> usize {
        self.drain(a, thread_topic(thread_id))
            .await
            .iter()
            .filter(|payload| {
                matches!(payload, SyncPayload::ThreadSummariesUpdated(ev) if ev.thread_id == thread_id)
            })
            .count()
    }

    /// The copies of the message this viewer got, in order.
    async fn drain_message(&mut self, a: &TestApp, room_id: i64, id: i64) -> Vec<MessageDTO> {
        self.drain(a, room_topic(room_id))
            .await
            .into_iter()
            .filter_map(|payload| match payload {
                SyncPayload::MessageCreated(message) | SyncPayload::MessageUpdated(message)
                    if message.id == id =>
                {
                    Some(message)
                }
                _ => None,
            })
            .collect()
    }
}

/// The app behind a real socket, for its live sync.
async fn serve(a: &TestApp) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (addr, server)
}

async fn execute(a: &TestApp, sql: &'static str, params: impl rusqlite::Params + Send + 'static) {
    a.db()
        .write(move |tx| Ok(tx.conn().execute(sql, params)?))
        .await
        .unwrap();
}

/// A workspace agent everyone may ask for summaries, in both rooms and able to read its DMs.
async fn default_agent(a: &TestApp, david: &mut Browser<'_>, secret: &'static str) -> Bot {
    let bot = make_bot(
        a,
        secret,
        AgentKind::Workspace,
        DAVID,
        &[ALL_TALK, DESIGNERS],
        &[
            ("read_messages", None),
            ("post_messages", Some(ALL_TALK)),
            ("post_messages", Some(DESIGNERS)),
        ],
    )
    .await;
    let patched = spa_patch(
        david,
        "/api/v1/admin/workspace",
        json!({ "defaultSummaryAgentId": bot.agent }),
    )
    .await;
    assert_eq!(patched.status.as_u16(), 200, "{}", patched.text());
    assert_eq!(patched.json()["defaultSummaryAgentId"], bot.agent);
    bot
}

async fn reply_in(a: &TestApp, thread_id: i64, creator_id: i64, text: &'static str) -> i64 {
    a.db()
        .write(move |tx| {
            let mut thread = ChannelThread::find(tx.conn(), thread_id)?;
            let room_id = thread.room_id;
            let reply = thread.post_message(
                tx,
                creator_id,
                NewMessage {
                    room_id,
                    creator_id,
                    markdown_source: Some(text.into()),
                    ..Default::default()
                },
            )?;
            Ok(reply.id)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn summary_lifecycle_isolation_auth_and_live_sync() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let bot_default = default_agent(&a, &mut david, "sum-default-token-1").await;
    let bot_other = make_bot(
        &a,
        "sum-other-token-2",
        AgentKind::Workspace,
        DAVID,
        &[ALL_TALK],
        &[("read_messages", Some(ALL_TALK))],
    )
    .await;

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

    let (addr, server) = serve(&a).await;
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

    // The DM that carries the request reaches its agent.
    let events = agent_req(
        &a,
        bot_default,
        Method::GET,
        "/agents/events?mode=joined&since=0&envelope=1",
        None,
    )
    .await;
    assert_eq!(events.status.as_u16(), 200, "{}", events.text());
    assert!(
        events
            .text()
            .contains(&format!("Summary request #{request_id}")),
        "{}",
        events.text()
    );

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

    // Sharing it again answers with the message already there.
    let again = spa_post(
        &mut david,
        &format!("/api/v1/spin_offs/{spin_off_id}/share_to_parent"),
        json!({ "messageId": child_reply_id }),
        None,
    )
    .await;
    assert_eq!(again.status.as_u16(), 200, "{}", again.text());
    assert_eq!(again.json()["messageId"], shared.json()["messageId"]);
}

#[tokio::test]
async fn summaries_hold_through_new_replies_until_a_source_changes() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let bot = default_agent(&a, &mut david, "sum-stale-token-1").await;
    let (root_id, thread_id, reply_id) = seed_thread(&a, DESIGNERS, DAVID, "Stale root").await;
    let summaries = format!("/api/v1/threads/{thread_id}/summaries");

    for (body, field) in [
        (json!({ "scope": "spin_off_draft" }), "scope"),
        (
            json!({ "scope": "thread", "throughMessageId": reply_id }),
            "throughMessageId",
        ),
    ] {
        let refused = spa_post(&mut david, &summaries, body, Some("refused")).await;
        assert_eq!(refused.status.as_u16(), 422, "{}", refused.text());
        assert!(refused.text().contains(field), "{}", refused.text());
    }

    let request = async |david: &mut Browser<'_>, key: &str| {
        let made = spa_post(
            david,
            &summaries,
            json!({ "scope": "thread", "refresh": true }),
            Some(key),
        )
        .await;
        assert_eq!(made.status.as_u16(), 201, "{}", made.text());
        made.json()["id"].as_i64().unwrap()
    };
    let fetch = async |id: i64| {
        let path = format!("/agents/summary_requests/{id}");
        agent_req(&a, bot, Method::GET, &path, None).await
    };
    let submit = async |id: i64, body: Value| {
        let path = format!("/agents/summary_requests/{id}/result");
        agent_req(&a, bot, Method::POST, &path, Some(body)).await
    };

    // A reply posted while the agent works leaves its request, and then its summary, standing.
    let ready = request(&mut david, "stale-1").await;
    reply_in(&a, thread_id, JASON, "Posted meanwhile").await;
    let fetched = fetch(ready).await;
    assert_eq!(fetched.status.as_u16(), 200, "{}", fetched.text());
    let fetched = fetched.json();
    assert_eq!(fetched["source_ids"], json!([root_id, reply_id]));
    assert_eq!(fetched["root_message"]["id"], root_id);
    assert_eq!(fetched["sources"].as_array().unwrap().len(), 1);
    assert_eq!(fetched["sources"][0]["author"], "David");
    let done = submit(ready, json!({ "body": "Covers one reply" })).await;
    assert_eq!(done.status.as_u16(), 200, "{}", done.text());
    let list = spa_get(&mut jason, &summaries).await.json();
    assert_eq!(list["hasEligibleAgent"], true);
    let shared = &list["summaries"][0];
    assert_eq!(shared["status"], "ready", "{shared}");
    assert_eq!(shared["body"], "Covers one reply");
    assert_eq!(shared["stale"], true);
    assert_eq!(shared["newerCount"], 1);

    // Only the person who asked reads why it failed.
    let failed = request(&mut david, "stale-2").await;
    let refused = submit(failed, json!({ "error": "SECRET_FAILURE" })).await;
    assert_eq!(refused.status.as_u16(), 200, "{}", refused.text());
    let own = spa_get(&mut david, &summaries).await;
    assert_eq!(own.json()["summaries"][0]["errorMessage"], "SECRET_FAILURE");
    let others = spa_get(&mut jason, &summaries).await;
    assert_eq!(others.json()["summaries"][0]["status"], "failed");
    assert!(!others.text().contains("SECRET_FAILURE"));

    // A request that is over tells its agent so.
    let cancelled = request(&mut david, "stale-3").await;
    let path = format!("/api/v1/summary_requests/{cancelled}");
    david.write(Req::new(Method::DELETE, &path)).await;
    let expired = request(&mut david, "stale-4").await;
    execute(
        &a,
        "UPDATE summary_requests SET expires_at = '2020-01-01 00:00:00' WHERE id = ?1",
        [expired],
    )
    .await;
    let invalidated = request(&mut david, "stale-5").await;
    a.db()
        .write(move |tx| Message::find(tx.conn(), reply_id)?.destroy(tx))
        .await
        .unwrap();
    for (id, status) in [
        (cancelled, "cancelled"),
        (expired, "expired"),
        (invalidated, "invalidated"),
    ] {
        let over = fetch(id).await;
        assert_eq!(over.status.as_u16(), 409, "{status}: {}", over.text());
        assert!(over.text().contains(status), "{}", over.text());
    }
    let list = spa_get(&mut jason, &summaries).await.json();
    let shared = &list["summaries"][0];
    assert_eq!(shared["status"], "invalidated", "{shared}");
    for gone in ["body", "bodyHtml", "modelLabel"] {
        assert_eq!(shared[gone], Value::Null, "{gone}");
    }

    // Someone who can't post in the room isn't offered an agent.
    execute(
        &a,
        "UPDATE rooms SET posting_mode = 'admin_only' WHERE id = ?1",
        [DESIGNERS],
    )
    .await;
    let mut kevin = a.sign_in(KEVIN).await;
    let list = spa_get(&mut kevin, &summaries).await.json();
    assert_eq!(list["hasEligibleAgent"], false);
    let list = spa_get(&mut jason, &summaries).await.json();
    assert_eq!(list["hasEligibleAgent"], true);
}

#[tokio::test]
async fn live_spin_offs_show_their_origin_only_to_its_readers() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let kevin = a.sign_in(KEVIN).await;
    let (_root, thread_id, reply_id) = seed_thread(&a, DESIGNERS, DAVID, "Private roots").await;
    execute(
        &a,
        "UPDATE memberships SET room_id = ?1 WHERE room_id = ?2 AND user_id = ?3",
        [ALL_TALK, DESIGNERS, KEVIN],
    )
    .await;
    let (addr, server) = serve(&a).await;
    let topics = [room_topic(ALL_TALK), thread_topic(thread_id)];
    let mut david_tab = ThreadSync::connect(addr, &david.cookie_header(), &topics).await;
    let mut kevin_tab = ThreadSync::connect(addr, &kevin.cookie_header(), &topics[..1]).await;

    let created = spa_post(
        &mut david,
        &format!("/api/v1/rooms/{ALL_TALK}/spin_offs"),
        json!({ "sourceMessageId": reply_id, "title": "Live title" }),
        None,
    )
    .await;
    assert_eq!(created.status.as_u16(), 201, "{}", created.text());
    let child = created.json()["childMessageId"].as_i64().unwrap();
    let first = david_tab.drain_message(&a, ALL_TALK, child).await;
    let origin = first[0].spun_off_from.as_ref().expect("David's origin");
    assert_eq!(origin.source_message_id, reply_id);
    assert_eq!(origin.spin_off_title, "Live title");
    assert!(origin.can_rename);
    let hidden = kevin_tab.drain_message(&a, ALL_TALK, child).await;
    assert_eq!(hidden.len(), 1);
    assert!(hidden[0].spun_off_from.is_none());

    // A rename reaches both as a newer copy, and the source thread's open pane. (The clock stands
    // still here, so the message starts out older.)
    execute(
        &a,
        "UPDATE messages SET updated_at = '2020-01-01 00:00:00' WHERE id = ?1",
        [child],
    )
    .await;
    let renamed = spa_patch(
        &mut david,
        &format!("/api/v1/messages/{child}/spin_off"),
        json!({ "title": "Renamed live" }),
    )
    .await;
    assert_eq!(renamed.status.as_u16(), 200, "{}", renamed.text());
    let events = david_tab.drain(&a, room_topic(ALL_TALK)).await;
    assert!(
        events.iter().any(|payload| {
            matches!(payload, SyncPayload::ThreadSpinOffsUpdated(ev) if ev.thread_id == thread_id)
        }),
        "{events:?}"
    );
    let updated = events
        .iter()
        .find_map(|payload| match payload {
            SyncPayload::MessageUpdated(message) if message.id == child => Some(message),
            _ => None,
        })
        .expect("the renamed message");
    assert!(updated.updated_at >= first[0].updated_at);
    let origin = updated.spun_off_from.as_ref().unwrap();
    assert_eq!(origin.spin_off_title, "Renamed live");
    let hidden = kevin_tab.drain_message(&a, ALL_TALK, child).await;
    assert_eq!(hidden.len(), 1);
    assert!(hidden[0].spun_off_from.is_none());

    server.abort();
}

#[tokio::test]
async fn an_administrator_renames_a_spin_off_its_starter_left() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let (root_id, _thread, _reply) = seed_thread(&a, DESIGNERS, DAVID, "Jason spins this").await;
    let path = format!("/api/v1/rooms/{ALL_TALK}/spin_offs");
    let body = json!({ "sourceMessageId": root_id, "clientMessageId": "jason-1" });
    let created = spa_post(&mut jason, &path, body.clone(), None).await;
    assert_eq!(created.status.as_u16(), 201, "{}", created.text());
    let again = spa_post(&mut jason, &path, body, None).await;
    assert_eq!(again.status.as_u16(), 200, "{}", again.text());
    assert_eq!(again.json()["id"], created.json()["id"]);

    let child = created.json()["childMessageId"].as_i64().unwrap();
    execute(
        &a,
        "DELETE FROM memberships WHERE room_id = ?1 AND user_id = ?2",
        [ALL_TALK, JASON],
    )
    .await;
    let renamed = spa_patch(
        &mut david,
        &format!("/api/v1/messages/{child}/spin_off"),
        json!({ "title": "Taken over" }),
    )
    .await;
    assert_eq!(renamed.status.as_u16(), 200, "{}", renamed.text());
    assert_eq!(renamed.json()["title"], "Taken over");
    assert_eq!(renamed.json()["creator"]["id"], JASON);
}

#[tokio::test]
async fn agent_spin_offs_count_as_posts_and_are_made_once() {
    let a = app().await;
    let bot = make_bot(
        &a,
        "spin-agent-token-1",
        AgentKind::Workspace,
        DAVID,
        &[ALL_TALK],
        &[("read_messages", None), ("post_messages", None)],
    )
    .await;
    let (root_id, _thread, _reply) = seed_thread(&a, ALL_TALK, DAVID, "Agent source").await;
    let spin = async |room_id: i64, key: &str| {
        let path = format!("/rooms/{room_id}/agents/spin_offs");
        let body = json!({ "source_message_id": root_id, "client_message_id": key });
        agent_req(&a, bot, Method::POST, &path, Some(body)).await
    };

    // A room it isn't in doesn't exist for it.
    let hidden = spin(DESIGNERS, "hidden").await;
    assert_eq!(hidden.status.as_u16(), 404, "{}", hidden.text());

    let agent = bot.agent;
    execute(
        &a,
        "UPDATE agents SET daily_message_cap = 1 WHERE id = ?1",
        [agent],
    )
    .await;
    let created = spin(ALL_TALK, "once").await;
    assert_eq!(created.status.as_u16(), 201, "{}", created.text());
    let again = spin(ALL_TALK, "once").await;
    assert_eq!(again.status.as_u16(), 200, "{}", again.text());
    assert_eq!(again.json()["id"], created.json()["id"]);
    let capped = spin(ALL_TALK, "twice").await;
    assert_eq!(capped.status.as_u16(), 429, "{}", capped.text());
}
