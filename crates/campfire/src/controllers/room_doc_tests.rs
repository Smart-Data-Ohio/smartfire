//! Integration tests for shared versioned Channel Docs across SPA REST, Agent REST, MCP, and
//! live `/api/v1/sync` broadcasts.

use super::agent_http_tests::setup;
use super::presenters::test_support::{
    ALL_TALK, Browser, DAVID, DIRECT_DAVID_JASON, JASON, KEVIN, Reply, Req, TestApp,
};
use campfire_api_types::{RoomDocUpdated, ServerFrame, SyncPayload};
use campfire_cable::sync::Audience;
use campfire_db::{
    Agent, AgentCredential, AgentGrant, AgentKind, Membership, NewAgent, NewCredential, NewGrant,
    PostingMode, Room, RoomType, User,
};
use campfire_kit::Method;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::net::SocketAddr;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// Designers closed room (David, Jason, Kevin).
const DESIGNERS: i64 = 654632876;

#[derive(Clone, Copy)]
struct Bot {
    agent: i64,
    user: i64,
    secret: &'static str,
}

async fn make_bot(
    a: &TestApp,
    secret: &'static str,
    kind: AgentKind,
    owner: i64,
    rooms: &'static [i64],
    caps: &'static [(&'static str, Option<i64>)],
) -> Bot {
    let (agent, user) = a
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
                    name: "doc-test".into(),
                    token_last_four: digest[..4].into(),
                    token_digest: digest,
                    ..Default::default()
                },
            )?;
            Ok((agent.id, bot.id))
        })
        .await
        .unwrap();
    Bot {
        agent,
        user,
        secret,
    }
}

async fn app() -> TestApp {
    setup().await.without_job_runner().await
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

async fn spa_get(browser: &mut Browser<'_>, path: &str) -> Reply {
    browser
        .send(Req::new(Method::GET, path).header("accept", "application/json"))
        .await
}

async fn spa_put(browser: &mut Browser<'_>, path: &str, body: Value) -> Reply {
    browser
        .write(Req::new(Method::PUT, path).json_body(&body))
        .await
}

struct RoomSync {
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl RoomSync {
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

    async fn drain_doc_updates(&mut self, a: &TestApp, room_id: i64) -> Vec<RoomDocUpdated> {
        a.booted.app.broadcasts.settle_sync().await;
        let marker = SyncPayload::RoomDocUpdated(RoomDocUpdated {
            room_id: 0,
            version: 0,
            body: String::new(),
            body_html: String::new(),
            updated_by: None,
            updated_at: None,
        });
        campfire_app::cable::sync::publish(&a.booted.app.cable, Audience::Everyone, &marker);
        let mut seen = Vec::new();
        loop {
            let ServerFrame::Batch { events } = self.next().await else {
                continue;
            };
            for event in events {
                if let SyncPayload::RoomDocUpdated(updated) = event.payload {
                    if updated.room_id == 0 {
                        return seen;
                    }
                    if updated.room_id == room_id {
                        seen.push(updated);
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn spa_read_write_sanitization_noop_conflict_and_history() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;

    // Default v0 doc before first save.
    let reply = spa_get(&mut david, &format!("/api/v1/rooms/{DESIGNERS}/doc")).await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    let v0 = reply.json();
    assert_eq!(v0["roomId"], DESIGNERS);
    assert_eq!(v0["version"], 0);
    assert_eq!(v0["body"], "");
    assert_eq!(v0["bodyHtml"], "");
    assert_eq!(v0["canEdit"], true);
    assert_eq!(v0["maxBytes"], 65_536);

    // Idempotent no-op onto v0 stays v0.
    let noop = spa_put(
        &mut david,
        &format!("/api/v1/rooms/{DESIGNERS}/doc"),
        json!({"body": "", "baseVersion": 0}),
    )
    .await;
    assert_eq!(noop.status.as_u16(), 200);
    assert_eq!(noop.json()["version"], 0);

    // First real save renders sanitized Markdown (no <script> injection, literal group mentions).
    let saved = spa_put(
        &mut david,
        &format!("/api/v1/rooms/{DESIGNERS}/doc"),
        json!({"body": "# Plan\r\n<script>alert(1)</script>\r\n@here @channel @agents **Ship**", "baseVersion": 0}),
    )
    .await;
    assert_eq!(saved.status.as_u16(), 200, "{}", saved.text());
    let v1 = saved.json();
    assert_eq!(v1["version"], 1);
    assert_eq!(
        v1["body"],
        "# Plan\n<script>alert(1)</script>\n@here @channel @agents **Ship**"
    );
    let html = v1["bodyHtml"].as_str().unwrap();
    assert!(html.contains("<h1>Plan</h1>"), "{html}");
    assert!(html.contains("<strong>Ship</strong>"), "{html}");
    assert!(html.contains("@here @channel @agents"), "{html}");
    assert!(!html.contains("data-group-mention"), "{html}");
    assert!(!html.contains("<script"), "{html}");
    assert_eq!(v1["updatedBy"]["id"], DAVID);

    // Identical normalized text is a no-op (version stays 1).
    let repeat = spa_put(
        &mut jason,
        &format!("/api/v1/rooms/{DESIGNERS}/doc"),
        json!({"body": "# Plan\n<script>alert(1)</script>\n@here @channel @agents **Ship**", "baseVersion": 1}),
    )
    .await;
    assert_eq!(repeat.status.as_u16(), 200);
    assert_eq!(repeat.json()["version"], 1);

    // Stale baseVersion returns 409 DocConflict carrying the latest doc.
    let conflict = spa_put(
        &mut jason,
        &format!("/api/v1/rooms/{DESIGNERS}/doc"),
        json!({"body": "stale edit", "baseVersion": 0}),
    )
    .await;
    assert_eq!(conflict.status.as_u16(), 409, "{}", conflict.text());
    let err = conflict.json();
    assert_eq!(err["error"]["_tag"], "DocConflict");
    assert_eq!(err["error"]["doc"]["version"], 1);
    assert_eq!(
        err["error"]["doc"]["body"],
        "# Plan\n<script>alert(1)</script>\n@here @channel @agents **Ship**"
    );

    // Second save + history pagination.
    let v2 = spa_put(
        &mut jason,
        &format!("/api/v1/rooms/{DESIGNERS}/doc"),
        json!({"body": "# Plan v2", "baseVersion": 1}),
    )
    .await;
    assert_eq!(v2.status.as_u16(), 200);
    assert_eq!(v2.json()["version"], 2);

    let page1 = spa_get(
        &mut david,
        &format!("/api/v1/rooms/{DESIGNERS}/doc/versions?limit=1"),
    )
    .await;
    assert_eq!(page1.status.as_u16(), 200, "{}", page1.text());
    let p1 = page1.json();
    assert_eq!(p1["versions"].as_array().unwrap().len(), 1);
    assert_eq!(p1["versions"][0]["version"], 2);
    assert_eq!(p1["hasMore"], true);
    assert_eq!(p1["nextBeforeVersion"], 2);

    let page2 = spa_get(
        &mut david,
        &format!("/api/v1/rooms/{DESIGNERS}/doc/versions?beforeVersion=2&limit=5"),
    )
    .await;
    assert_eq!(page2.status.as_u16(), 200);
    let p2 = page2.json();
    assert_eq!(p2["versions"].as_array().unwrap().len(), 1);
    assert_eq!(p2["versions"][0]["version"], 1);
    assert_eq!(p2["hasMore"], false);
    assert_eq!(p2["nextBeforeVersion"], Value::Null);

    // Invalid query params return 422.
    let bad = spa_get(
        &mut david,
        &format!("/api/v1/rooms/{DESIGNERS}/doc/versions?limit=0"),
    )
    .await;
    assert_eq!(bad.status.as_u16(), 422);
}

#[tokio::test]
async fn spa_permissions_open_preview_closed_room_and_posting_modes() {
    let a = app().await;

    // Create an unjoined open room and a closed room where Kevin is NOT a member.
    let (open_room, private_room) = a
        .db()
        .write(|tx| {
            let open = Room::create_with_icon(
                tx,
                campfire_db::CreateRoomOptions {
                    room_type: RoomType::Open,
                    name: Some("Open Preview Doc"),
                    icon_name: None,
                    creator_id: DAVID,
                    user_ids: &[DAVID],
                    open_grants: campfire_db::OpenRoomGrants::Explicit,
                },
                |_, _| Ok(true),
            )?;
            let closed = Room::create(tx, RoomType::Closed, Some("Secret"), DAVID)?;
            closed.grant_to(tx, &[DAVID])?;
            Ok((open.id, closed.id))
        })
        .await
        .unwrap();

    let mut kevin = a.sign_in(KEVIN).await;

    // Unjoined open room: GET succeeds with canEdit: false and does NOT auto-join Kevin.
    let preview = spa_get(&mut kevin, &format!("/api/v1/rooms/{open_room}/doc")).await;
    assert_eq!(preview.status.as_u16(), 200, "{}", preview.text());
    assert_eq!(preview.json()["canEdit"], false);
    let membership = a
        .db()
        .read(move |conn| Membership::find_by_room_and_user(conn, open_room, KEVIN))
        .await
        .unwrap();
    assert!(
        membership.is_none(),
        "reading an open room doc must not auto-join"
    );

    // Unjoined open room PUT -> 403 Forbidden.
    let denied = spa_put(
        &mut kevin,
        &format!("/api/v1/rooms/{open_room}/doc"),
        json!({"body": "nope", "baseVersion": 0}),
    )
    .await;
    assert_eq!(denied.status.as_u16(), 403, "{}", denied.text());

    // Private room Kevin isn't in -> 404 on GET, PUT, and versions.
    assert_eq!(
        spa_get(&mut kevin, &format!("/api/v1/rooms/{private_room}/doc"))
            .await
            .status
            .as_u16(),
        404
    );
    assert_eq!(
        spa_put(
            &mut kevin,
            &format!("/api/v1/rooms/{private_room}/doc"),
            json!({"body": "nope", "baseVersion": 0}),
        )
        .await
        .status
        .as_u16(),
        404
    );
    assert_eq!(
        spa_get(
            &mut kevin,
            &format!("/api/v1/rooms/{private_room}/doc/versions")
        )
        .await
        .status
        .as_u16(),
        404
    );

    // Posting mode (`agent_only`, `admin_only`) does NOT block human channel doc edits.
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE rooms SET posting_mode = ? WHERE id = ?",
                rusqlite::params![PostingMode::AgentOnly, DESIGNERS],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let allowed = spa_put(
        &mut kevin,
        &format!("/api/v1/rooms/{DESIGNERS}/doc"),
        json!({"body": "edited despite agent_only", "baseVersion": 0}),
    )
    .await;
    assert_eq!(allowed.status.as_u16(), 200, "{}", allowed.text());
    assert_eq!(allowed.json()["version"], 1);
}

#[tokio::test]
async fn agent_rest_mcp_permissions_conflicts_and_posting_modes() {
    let a = app().await;

    let reader_writer = make_bot(
        &a,
        "doc-rw-agent",
        AgentKind::Workspace,
        DAVID,
        &[DESIGNERS],
        &[
            ("read_messages", Some(DESIGNERS)),
            ("post_messages", Some(DESIGNERS)),
        ],
    )
    .await;
    let reader_only = make_bot(
        &a,
        "doc-ro-agent",
        AgentKind::Workspace,
        DAVID,
        &[DESIGNERS],
        &[("read_messages", Some(DESIGNERS))],
    )
    .await;
    let writer_only = make_bot(
        &a,
        "doc-wo-agent",
        AgentKind::Workspace,
        DAVID,
        &[DESIGNERS],
        &[("post_messages", Some(DESIGNERS))],
    )
    .await;

    // Put Designers into human_only posting mode: agents MUST still be allowed to edit its doc.
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE rooms SET posting_mode = ? WHERE id = ?",
                rusqlite::params![PostingMode::HumanOnly, DESIGNERS],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    // REST GET initial v0.
    let res = agent_req(
        &a,
        reader_writer,
        Method::GET,
        &format!("/rooms/{DESIGNERS}/agents/doc"),
        None,
    )
    .await;
    assert_eq!(res.status.as_u16(), 200, "{}", res.text());
    assert_eq!(res.json()["version"], 0);
    assert_eq!(res.json()["body"], "");

    // Writer-only lacks read_messages -> 403 on GET doc and versions.
    assert_eq!(
        agent_req(
            &a,
            writer_only,
            Method::GET,
            &format!("/rooms/{DESIGNERS}/agents/doc"),
            None,
        )
        .await
        .status
        .as_u16(),
        403
    );
    assert_eq!(
        agent_req(
            &a,
            writer_only,
            Method::GET,
            &format!("/rooms/{DESIGNERS}/agents/doc/versions"),
            None,
        )
        .await
        .status
        .as_u16(),
        403
    );

    // Reader-only lacks post_messages -> 403 on PUT.
    assert_eq!(
        agent_req(
            &a,
            reader_only,
            Method::PUT,
            &format!("/rooms/{DESIGNERS}/agents/doc"),
            Some(json!({"body": "blocked", "base_version": 0})),
        )
        .await
        .status
        .as_u16(),
        403
    );

    // Inaccessible room -> 404.
    assert_eq!(
        agent_req(
            &a,
            reader_writer,
            Method::GET,
            &format!("/rooms/{ALL_TALK}/agents/doc"),
            None,
        )
        .await
        .status
        .as_u16(),
        404
    );
    assert_eq!(
        agent_req(
            &a,
            reader_writer,
            Method::PUT,
            &format!("/rooms/{ALL_TALK}/agents/doc"),
            Some(json!({"body": "blocked", "base_version": 0})),
        )
        .await
        .status
        .as_u16(),
        404
    );

    // Agent REST PUT succeeds despite human_only posting_mode.
    let put_v1 = agent_req(
        &a,
        reader_writer,
        Method::PUT,
        &format!("/rooms/{DESIGNERS}/agents/doc"),
        Some(json!({"body": "# Agent Runbook", "base_version": 0})),
    )
    .await;
    assert_eq!(put_v1.status.as_u16(), 200, "{}", put_v1.text());
    assert_eq!(put_v1.json()["version"], 1);
    assert_eq!(put_v1.json()["updated_by"]["id"], reader_writer.user);
    assert_eq!(put_v1.json()["updated_by"]["bot"], true);

    // Human edits to v2, then agent tries stale base_version 1 -> 409 doc_conflict.
    let mut david = a.sign_in(DAVID).await;
    let human_v2 = spa_put(
        &mut david,
        &format!("/api/v1/rooms/{DESIGNERS}/doc"),
        json!({"body": "# Human Updated", "baseVersion": 1}),
    )
    .await;
    assert_eq!(human_v2.status.as_u16(), 200);
    assert_eq!(human_v2.json()["version"], 2);

    let conflict_rest = agent_req(
        &a,
        reader_writer,
        Method::PUT,
        &format!("/rooms/{DESIGNERS}/agents/doc"),
        Some(json!({"body": "stale agent write", "base_version": 1})),
    )
    .await;
    assert_eq!(
        conflict_rest.status.as_u16(),
        409,
        "{}",
        conflict_rest.text()
    );
    let body = conflict_rest.json();
    assert_eq!(body["error"], "doc_conflict");
    assert_eq!(body["doc"]["version"], 2);
    assert_eq!(body["doc"]["body"], "# Human Updated");

    // MCP read_channel_doc, conflict on update_channel_doc, clear with empty string, list versions.
    let (is_err, read_doc) = mcp_tool(
        &a,
        reader_writer,
        "read_channel_doc",
        json!({"room_id": DESIGNERS}),
    )
    .await;
    assert!(!is_err, "{read_doc}");
    assert_eq!(read_doc["version"], 2);
    assert_eq!(read_doc["body"], "# Human Updated");

    let (is_err, conflict_mcp) = mcp_tool(
        &a,
        reader_writer,
        "update_channel_doc",
        json!({"room_id": DESIGNERS, "body": "stale", "base_version": 1}),
    )
    .await;
    assert!(is_err);
    assert_eq!(conflict_mcp["error"], "doc_conflict");
    assert_eq!(conflict_mcp["doc"]["version"], 2);

    // Clearing the doc with empty string via MCP works (v3).
    let (is_err, cleared) = mcp_tool(
        &a,
        reader_writer,
        "update_channel_doc",
        json!({"room_id": DESIGNERS, "body": "", "base_version": 2}),
    )
    .await;
    assert!(!is_err, "{cleared}");
    assert_eq!(cleared["version"], 3);
    assert_eq!(cleared["body"], "");

    let (is_err, versions) = mcp_tool(
        &a,
        reader_writer,
        "list_channel_doc_versions",
        json!({"room_id": DESIGNERS, "limit": 2}),
    )
    .await;
    assert!(!is_err, "{versions}");
    assert_eq!(versions["versions"].as_array().unwrap().len(), 2);
    assert_eq!(versions["versions"][0]["version"], 3);
    assert_eq!(versions["versions"][1]["version"], 2);
    assert_eq!(versions["has_more"], true);
    assert_eq!(versions["next_before_version"], 2);

    // Paused agent gets 403 on REST & MCP.
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE agents SET paused_at = ? WHERE id = ?",
                rusqlite::params![tx.now(), reader_writer.agent],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        agent_req(
            &a,
            reader_writer,
            Method::GET,
            &format!("/rooms/{DESIGNERS}/agents/doc"),
            None,
        )
        .await
        .status
        .as_u16(),
        403
    );
    let (is_err, paused_mcp) = mcp_tool(
        &a,
        reader_writer,
        "read_channel_doc",
        json!({"room_id": DESIGNERS}),
    )
    .await;
    assert!(is_err);
    assert_eq!(paused_mcp["error"], "agent_paused");

    // Suspended agent gets 401 on REST.
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE agents SET paused_at = NULL, suspended_at = ? WHERE id = ?",
                rusqlite::params![tx.now(), reader_writer.agent],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        agent_req(
            &a,
            reader_writer,
            Method::GET,
            &format!("/rooms/{DESIGNERS}/agents/doc"),
            None,
        )
        .await
        .status
        .as_u16(),
        401
    );

    // Personal agent can read and edit its owner's DM doc.
    let personal = make_bot(
        &a,
        "personal-doc-agent",
        AgentKind::Personal,
        DAVID,
        &[],
        &[],
    )
    .await;
    let (is_err, dm_updated) = mcp_tool(
        &a,
        personal,
        "update_channel_doc",
        json!({"room_id": DIRECT_DAVID_JASON, "body": "DM scratchpad", "base_version": 0}),
    )
    .await;
    assert!(!is_err, "{dm_updated}");
    assert_eq!(dm_updated["version"], 1);
    assert_eq!(dm_updated["body"], "DM scratchpad");
}

#[tokio::test]
async fn broadcasts_room_doc_updated_to_room_subscribers_from_spa_and_agent() {
    let a = app().await;
    let bot = make_bot(
        &a,
        "sync-doc-agent",
        AgentKind::Workspace,
        DAVID,
        &[DESIGNERS],
        &[
            ("read_messages", Some(DESIGNERS)),
            ("post_messages", Some(DESIGNERS)),
        ],
    )
    .await;
    let mut david = a.sign_in(DAVID).await;
    let jason = a.sign_in(JASON).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let mut jason_tab =
        RoomSync::connect(addr, &jason.cookie_header(), &[format!("room:{DESIGNERS}")]).await;

    // SPA PUT emits room_doc.updated.
    let r1 = spa_put(
        &mut david,
        &format!("/api/v1/rooms/{DESIGNERS}/doc"),
        json!({"body": "from human", "baseVersion": 0}),
    )
    .await;
    assert_eq!(r1.status.as_u16(), 200);
    let updates = jason_tab.drain_doc_updates(&a, DESIGNERS).await;
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].version, 1);
    assert_eq!(updates[0].body, "from human");
    assert_eq!(updates[0].updated_by.as_ref().map(|u| u.id), Some(DAVID));

    // Idempotent no-op emits nothing.
    let noop = spa_put(
        &mut david,
        &format!("/api/v1/rooms/{DESIGNERS}/doc"),
        json!({"body": "from human", "baseVersion": 1}),
    )
    .await;
    assert_eq!(noop.status.as_u16(), 200);
    assert!(jason_tab.drain_doc_updates(&a, DESIGNERS).await.is_empty());

    // Agent PUT emits room_doc.updated.
    let r2 = agent_req(
        &a,
        bot,
        Method::PUT,
        &format!("/rooms/{DESIGNERS}/agents/doc"),
        Some(json!({"body": "from agent", "base_version": 1})),
    )
    .await;
    assert_eq!(r2.status.as_u16(), 200);
    let updates = jason_tab.drain_doc_updates(&a, DESIGNERS).await;
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].version, 2);
    assert_eq!(updates[0].body, "from agent");
    assert_eq!(updates[0].updated_by.as_ref().map(|u| u.id), Some(bot.user));

    // Conflict emits nothing.
    let conflict = agent_req(
        &a,
        bot,
        Method::PUT,
        &format!("/rooms/{DESIGNERS}/agents/doc"),
        Some(json!({"body": "stale", "base_version": 0})),
    )
    .await;
    assert_eq!(conflict.status.as_u16(), 409);
    assert!(jason_tab.drain_doc_updates(&a, DESIGNERS).await.is_empty());

    server.abort();
}
