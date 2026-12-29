use axum::http::Method;
use campfire_api_types as api;
use campfire_db::{
    Agent, AgentCredential, AgentGrant, ChannelThread, Message, NewAgent, NewChannelThread,
    NewCredential, NewGrant, NewMessage, Role, Room, RoomType, User,
    models::agent_delivery::{AgentEvent, NewEvent},
    models::agent_event_polling,
    models::agent_payloads::RepositoryAccess,
};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::agent_http_tests::{AGENT, SECRET, setup};
use super::presenters::test_support::{ALL_TALK, BENDER, DAVID, JASON, KEVIN, Req, TestApp};

fn digest(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret))
}

async fn make_agent(
    app: &TestApp,
    name: &str,
    kind: campfire_db::AgentKind,
    owner_id: Option<i64>,
    room_id: i64,
    caps: &[&str],
    secret: &str,
) -> (i64, i64) {
    let name = name.to_owned();
    let caps: Vec<String> = caps.iter().map(|s| (*s).to_owned()).collect();
    let secret = secret.to_owned();
    app.db()
        .write(move |tx| {
            let bot = User::create_bot(tx, &name, None)?;
            let agent = Agent::create(
                tx,
                NewAgent {
                    user_id: bot.id,
                    owner_id,
                    kind,
                    ..Default::default()
                },
            )?;
            let room = Room::find(tx.conn(), room_id)?;
            room.grant_to(tx, &[bot.id])?;
            for cap in caps {
                AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id: agent.id,
                        granted_by_id: DAVID,
                        capability: cap,
                        room_id: if kind == campfire_db::AgentKind::Personal {
                            Some(room_id)
                        } else {
                            None
                        },
                        ..Default::default()
                    },
                )?;
            }
            let d = digest(&secret);
            AgentCredential::create(
                tx,
                NewCredential {
                    agent_id: agent.id,
                    created_by_id: owner_id.unwrap_or(DAVID),
                    name: "test".into(),
                    token_last_four: d[..4].into(),
                    token_digest: d,
                    ..Default::default()
                },
            )?;
            Ok((agent.id, bot.id))
        })
        .await
        .unwrap()
}

async fn grant_all_caps(app: &TestApp, agent_id: i64, caps: &[&str]) {
    let caps: Vec<String> = caps.iter().map(|s| (*s).to_owned()).collect();
    app.db()
        .write(move |tx| {
            for cap in caps {
                AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id,
                        granted_by_id: DAVID,
                        capability: cap,
                        ..Default::default()
                    },
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

async fn mcp_call(app: &TestApp, secret: &str, body: Value) -> super::presenters::test_support::Reply {
    app.anonymous()
        .send(
            Req::new(Method::POST, "/agents/mcp")
                .header("authorization", &format!("Bearer {secret}"))
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .body(body.to_string()),
        )
        .await
}

#[tokio::test]
async fn agent_guide_visibility_admin_validation_audit_and_mcp_instructions() {
    let app = setup().await.without_job_runner().await;
    grant_all_caps(&app, AGENT, &["read_messages", "post_messages"]).await;
    let mut david = app.sign_in(DAVID).await;
    let mut kevin = app.sign_in(KEVIN).await;

    // Empty guidelines: public hides section, authenticated shows empty note.
    let public = app
        .anonymous()
        .send(Req::new(Method::GET, "/agents/guide"))
        .await;
    assert_eq!(public.status.as_u16(), 200);
    assert_eq!(
        public.header("content-type"),
        Some("text/markdown; charset=utf-8")
    );
    assert_eq!(public.header("cache-control"), Some("no-store"));
    let vary = public.header("vary").unwrap_or("");
    assert!(
        vary.contains("Authorization") && vary.contains("Cookie"),
        "unexpected Vary header: {vary}"
    );
    assert!(public.text().contains("http://campfire.test/agents/mcp"));
    assert!(!public.text().contains("## Workspace guidelines"));

    let authed_empty = app
        .anonymous()
        .send(
            Req::new(Method::GET, "/agents/guide.md")
                .header("authorization", &format!("Bearer {SECRET}")),
        )
        .await;
    assert_eq!(authed_empty.status.as_u16(), 200);
    assert_eq!(
        authed_empty.header("cache-control"),
        Some("private, no-store")
    );
    assert!(authed_empty.text().contains("This workspace has no guidelines yet."));

    // Admin validation: >16,000 chars and control chars rejected.
    for bad in ["x".repeat(16_001), "bad\u{0000}guideline".into()] {
        let reply = david
            .write(
                Req::new(Method::PATCH, "/api/v1/admin/workspace")
                    .header("accept", "application/json")
                    .header("content-type", "application/json")
                    .body(json!({"agentGuidelines": bad}).to_string()),
            )
            .await;
        assert_eq!(reply.status.as_u16(), 422, "{}", reply.text());
        assert_eq!(
            reply.json()["error"]["fields"]["agentGuidelines"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
    }

    // Member cannot edit workspace agent guidelines.
    let forbidden = kevin
        .write(
            Req::new(Method::PATCH, "/api/v1/admin/workspace")
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .body(json!({"agentGuidelines": "Sneaky"}).to_string()),
        )
        .await;
    assert_eq!(forbidden.status.as_u16(), 403);

    // Admin saves Markdown guidelines (trimmed + audited).
    let saved = david
        .write(
            Req::new(Method::PATCH, "/api/v1/admin/workspace")
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .body(json!({"agentGuidelines": "  # Team Rules\n- Always reply in thread.  "}).to_string()),
        )
        .await;
    assert_eq!(saved.status.as_u16(), 200, "{}", saved.text());
    assert_eq!(
        saved.json()["agentGuidelines"],
        "# Team Rules\n- Always reply in thread."
    );
    let audit_has_guidelines = app
        .db()
        .read(|conn| {
            let details: String = conn.query_row(
                "SELECT details FROM audit_logs WHERE action='account.settings.change' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )?;
            Ok(details.contains("agent_guidelines"))
        })
        .await
        .unwrap();
    assert!(audit_has_guidelines, "audit log must record agent_guidelines change");

    // Public guide (and invalid Bearer token, even alongside a human session cookie) never leaks guidelines.
    for req in [
        Req::new(Method::GET, "/agents/guide"),
        Req::new(Method::GET, "/agents/guide").header("authorization", "Bearer bogus-token"),
    ] {
        let reply = app.anonymous().send(req).await;
        assert_eq!(reply.status.as_u16(), 200);
        assert!(!reply.text().contains("Team Rules"));
        assert!(!reply.text().contains("## Workspace guidelines"));
    }
    let invalid_over_cookie = david
        .send(Req::new(Method::GET, "/agents/guide").header("authorization", "Bearer bogus-token"))
        .await;
    assert_eq!(invalid_over_cookie.status.as_u16(), 200);
    assert!(!invalid_over_cookie.text().contains("Team Rules"));

    // Valid agent Bearer token and valid human session both receive guidelines.
    let agent_guide = app
        .anonymous()
        .send(
            Req::new(Method::GET, "/agents/guide")
                .header("authorization", &format!("Bearer {SECRET}")),
        )
        .await;
    assert_eq!(agent_guide.status.as_u16(), 200);
    assert!(agent_guide.text().contains("# Team Rules\n- Always reply in thread."));

    let human_guide = david.send(Req::new(Method::GET, "/agents/guide")).await;
    assert_eq!(human_guide.status.as_u16(), 200);
    assert_eq!(human_guide.header("cache-control"), Some("private, no-store"));
    assert!(human_guide.text().contains("# Team Rules\n- Always reply in thread."));

    // MCP initialize, server/discover, and get_guide (for both workspace and personal agents).
    let (personal_agent_id, _) = make_agent(
        &app,
        "PersonalGuideBot",
        campfire_db::AgentKind::Personal,
        Some(DAVID),
        ALL_TALK,
        &["read_messages", "post_messages"],
        "personal-guide-secret",
    )
    .await;
    // Valid OAuth 2.1 access token also receives workspace guidelines on /agents/guide.
    app.db()
        .write(move |tx| {
            let client: i64 = tx.conn().query_row(
                "INSERT INTO oauth_clients(client_id,registration,client_name,redirect_uris,created_at,updated_at) VALUES('https://client.example/guide-meta','cimd','Guide client','[]',?,?) RETURNING id",
                params![tx.now(), tx.now()],
                |r| r.get(0),
            )?;
            let conn = campfire_db::models::oauth::OAuthConnection::create(
                tx,
                personal_agent_id,
                DAVID,
                client,
            )?;
            tx.conn()
                .execute("UPDATE oauth_connections SET auth_method='none' WHERE id=?", [conn.id])?;
            tx.conn().execute(
                "INSERT INTO oauth_tokens(oauth_connection_id,kind,token_digest,expires_at,created_at) VALUES(?,?,?,?,?)",
                params![
                    conn.id,
                    "access",
                    campfire_db::user::digest_bot_token("oauth-guide-token"),
                    tx.now().since(jiff::SignedDuration::from_hours(1)),
                    tx.now()
                ],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let oauth_guide = app
        .anonymous()
        .send(
            Req::new(Method::GET, "/agents/guide")
                .header("authorization", "Bearer oauth-guide-token"),
        )
        .await;
    assert_eq!(oauth_guide.status.as_u16(), 200);
    assert_eq!(oauth_guide.header("cache-control"), Some("private, no-store"));
    assert!(oauth_guide.text().contains("# Team Rules\n- Always reply in thread."));
    for secret in [SECRET, "personal-guide-secret"] {
        let init = mcp_call(
            &app,
            secret,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
        )
        .await;
        let init_instructions = init.json()["result"]["instructions"].as_str().unwrap().to_owned();
        assert!(init_instructions.contains("get_guide"), "{init_instructions}");
        assert!(init_instructions.contains("# Team Rules"), "{init_instructions}");

        let discover = mcp_call(
            &app,
            secret,
            json!({"jsonrpc":"2.0","id":2,"method":"server/discover","params":{}}),
        )
        .await;
        let discover_instructions = discover.json()["result"]["instructions"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(discover_instructions.contains("get_guide"), "{discover_instructions}");
        assert!(discover_instructions.contains("# Team Rules"), "{discover_instructions}");

        let guide = mcp_call(
            &app,
            secret,
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_guide","arguments":{}}}),
        )
        .await;
        assert_eq!(guide.json()["result"]["isError"], false, "{}", guide.text());
        assert!(
            guide.json()["result"]["structuredContent"]["guide"]
                .as_str()
                .unwrap()
                .contains("# Team Rules")
        );
    }

    // Clearing guidelines with empty string removes them.
    let cleared = david
        .write(
            Req::new(Method::PATCH, "/api/v1/admin/workspace")
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .body(json!({"agentGuidelines": ""}).to_string()),
        )
        .await;
    assert_eq!(cleared.status.as_u16(), 200);
    assert_eq!(cleared.json()["agentGuidelines"], "");
    let after_clear = david.send(Req::new(Method::GET, "/agents/guide")).await;
    assert!(after_clear.text().contains("This workspace has no guidelines yet."));
    assert!(!after_clear.text().contains("Team Rules"));
}

#[tokio::test]
async fn strict_idempotency_key_rest_dm_mcp_and_legacy_client_id() {
    let app = setup().await.without_job_runner().await;
    grant_all_caps(&app, AGENT, &["read_messages", "post_messages", "dm_anyone"]).await;

    let post_rest = |key: Option<&str>, body: Value| {
        let mut req = Req::new(Method::POST, &format!("/rooms/{ALL_TALK}/agents/messages"))
            .header("authorization", &format!("Bearer {SECRET}"))
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(key) = key {
            req = req.header("Idempotency-Key", key);
        }
        req
    };

    // Validation errors: blank, too long, mismatched client_message_id.
    for (key, body) in [
        ("   ", json!({"message":{"markdown_source":"hi"}})),
        (&"k".repeat(1001), json!({"message":{"markdown_source":"hi"}})),
        (
            "key-a",
            json!({"message":{"markdown_source":"hi","client_message_id":"key-b"}}),
        ),
    ] {
        let reply = app.anonymous().send(post_rest(Some(key), body)).await;
        assert_eq!(reply.status.as_u16(), 422, "{key}: {}", reply.text());
    }

    // Create message with Idempotency-Key.
    let first = app
        .anonymous()
        .send(post_rest(
            Some("idem-1"),
            json!({"message":{"markdown_source":"Hello once"}}),
        ))
        .await;
    assert_eq!(first.status.as_u16(), 201, "{}", first.text());
    assert_eq!(first.header("idempotent-replayed"), None);
    let first_id = first.json()["id"].as_i64().unwrap();

    // Exhaust daily message cap to prove identical replay never consumes budget.
    app.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE agents SET daily_message_cap=1 WHERE id=?",
                [AGENT],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let replay = app
        .anonymous()
        .send(post_rest(
            Some("idem-1"),
            json!({"message":{"markdown_source":"Hello once"}}),
        ))
        .await;
    assert_eq!(replay.status.as_u16(), 200, "{}", replay.text());
    assert_eq!(replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(replay.json()["id"], first_id);

    // Different payload returns 409 idempotency_conflict without mutating or posting.
    let conflict = app
        .anonymous()
        .send(post_rest(
            Some("idem-1"),
            json!({"message":{"markdown_source":"Hello twice"}}),
        ))
        .await;
    assert_eq!(conflict.status.as_u16(), 409, "{}", conflict.text());
    assert_eq!(conflict.json()["error"], "idempotency_conflict");

    // Legacy client_message_id without Idempotency-Key preserves historic 201 replay.
    let legacy = app
        .anonymous()
        .send(post_rest(
            None,
            json!({"message":{"client_message_id":"idem-1","markdown_source":"Ignored change"}}),
        ))
        .await;
    assert_eq!(legacy.status.as_u16(), 201, "{}", legacy.text());
    assert_eq!(legacy.header("idempotent-replayed"), None);
    assert_eq!(legacy.json()["id"], first_id);

    // Restore budget and verify DM + MCP strict idempotency.
    app.db()
        .write(|tx| {
            tx.conn()
                .execute("UPDATE agents SET daily_message_cap=NULL WHERE id=?", [AGENT])?;
            Ok(())
        })
        .await
        .unwrap();

    let dm_first = app
        .anonymous()
        .send(
            Req::new(Method::POST, "/agents/dms")
                .header("authorization", &format!("Bearer {SECRET}"))
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .header("Idempotency-Key", "dm-idem-1")
                .body(json!({"user_id": DAVID, "markdown_source": "DM once"}).to_string()),
        )
        .await;
    assert_eq!(dm_first.status.as_u16(), 201, "{}", dm_first.text());
    let dm_id = dm_first.json()["message"]["id"].as_i64().unwrap();

    let dm_replay = app
        .anonymous()
        .send(
            Req::new(Method::POST, "/agents/dms")
                .header("authorization", &format!("Bearer {SECRET}"))
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .header("Idempotency-Key", "dm-idem-1")
                .body(json!({"user_id": DAVID, "markdown_source": "DM once"}).to_string()),
        )
        .await;
    assert_eq!(dm_replay.status.as_u16(), 200, "{}", dm_replay.text());
    assert_eq!(dm_replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(dm_replay.json()["message"]["id"], dm_id);

    let dm_conflict = app
        .anonymous()
        .send(
            Req::new(Method::POST, "/agents/dms")
                .header("authorization", &format!("Bearer {SECRET}"))
                .header("accept", "application/json")
                .header("content-type", "application/json")
                .header("Idempotency-Key", "dm-idem-1")
                .body(json!({"user_id": DAVID, "markdown_source": "DM changed"}).to_string()),
        )
        .await;
    assert_eq!(dm_conflict.status.as_u16(), 409, "{}", dm_conflict.text());
    assert_eq!(dm_conflict.json()["error"], "idempotency_conflict");

    // MCP post_message with idempotency_key.
    let mcp_first = mcp_call(
        &app,
        SECRET,
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"post_message","arguments":{"room_id":ALL_TALK,"markdown_source":"MCP once","idempotency_key":"mcp-idem-1"}}}),
    )
    .await;
    assert_eq!(mcp_first.json()["result"]["isError"], false, "{}", mcp_first.text());
    let mcp_id = mcp_first.json()["result"]["structuredContent"]["id"]
        .as_i64()
        .unwrap();

    let mcp_replay = mcp_call(
        &app,
        SECRET,
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"post_message","arguments":{"room_id":ALL_TALK,"markdown_source":"MCP once","idempotency_key":"mcp-idem-1"}}}),
    )
    .await;
    assert_eq!(mcp_replay.header("idempotent-replayed"), Some("true"));
    assert_eq!(
        mcp_replay.json()["result"]["structuredContent"]["id"],
        mcp_id
    );

    let mcp_conflict = mcp_call(
        &app,
        SECRET,
        json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"post_message","arguments":{"room_id":ALL_TALK,"markdown_source":"MCP changed","idempotency_key":"mcp-idem-1"}}}),
    )
    .await;
    assert_eq!(mcp_conflict.json()["result"]["isError"], true);
    assert_eq!(
        mcp_conflict.json()["result"]["structuredContent"]["status"],
        "conflict"
    );
    assert_eq!(
        mcp_conflict.json()["result"]["structuredContent"]["error"],
        "idempotency_conflict"
    );

    let mcp_mismatch = mcp_call(
        &app,
        SECRET,
        json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"post_message","arguments":{"room_id":ALL_TALK,"markdown_source":"MCP","idempotency_key":"mcp-a","client_message_id":"mcp-b"}}}),
    )
    .await;
    assert_eq!(mcp_mismatch.json()["result"]["isError"], true);
    assert_eq!(
        mcp_mismatch.json()["result"]["structuredContent"]["status"],
        "unprocessable_entity"
    );
}

#[tokio::test]
async fn suggested_responder_covers_every_turn_taking_branch() {
    let app = setup().await.without_job_runner().await;
    grant_all_caps(&app, AGENT, &["read_messages", "post_messages"]).await;
    let (agent_b, bot_b) = make_agent(
        &app,
        "BetaBot",
        campfire_db::AgentKind::Workspace,
        Some(DAVID),
        ALL_TALK,
        &["read_messages", "post_messages"],
        "beta-secret",
    )
    .await;
    let (agent_ro, bot_ro) = make_agent(
        &app,
        "ReaderBot",
        campfire_db::AgentKind::Workspace,
        Some(DAVID),
        ALL_TALK,
        &["read_messages"],
        "reader-secret",
    )
    .await;
    let (agent_susp, bot_susp) = make_agent(
        &app,
        "PausedBot",
        campfire_db::AgentKind::Workspace,
        Some(DAVID),
        ALL_TALK,
        &["read_messages", "post_messages"],
        "paused-secret",
    )
    .await;

    let check = |app: &TestApp, agent_id: i64, msg_id: i64, room_id: i64, event_type: &'static str| {
        let rich_text = app.booted.app.db.env().rich_text.clone();
        let db = app.db().clone();
        async move {
            db.write(move |tx| {
                let ev = AgentEvent::create(
                    tx,
                    NewEvent {
                        agent_id,
                        room_id: Some(room_id),
                        message_id: Some(msg_id),
                        actor_id: Some(DAVID),
                        event_type: event_type.into(),
                        outcome: Some("delivered".into()),
                        ..Default::default()
                    },
                )?;
                let payload = agent_event_polling::event_payload_with_rich_text(
                    tx.conn(),
                    &ev,
                    tx.now(),
                    &RepositoryAccess::default(),
                    rich_text.as_ref(),
                    |m| Ok(json!({"id": m.id})),
                )?
                .expect("payload");
                Ok(payload["suggested_responder"].as_bool().unwrap())
            })
            .await
            .unwrap()
        }
    };

    let (
        thread_id,
        dm_room_id,
        top_mention_id,
        dm_msg_id,
        agent_msg_id,
        named_a_id,
        named_human_id,
        named_susp_id,
        named_ro_id,
        group_a_id,
        reply_to_a_id,
        reply_to_human_id,
        fallback_skip_susp_id,
        locked_msg_id,
    ) = app
        .db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE agents SET suspended_at=? WHERE id=?",
                params![tx.now(), agent_susp],
            )?;
            let room = Room::find(tx.conn(), ALL_TALK)?;
            room.grant_to(tx, &[JASON])?;
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    name: Some("Turn taking".into()),
                    ..Default::default()
                },
            )?;
            let dm = Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, BENDER])?;

            let top_mention = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    markdown_source: Some(format!("<@{BENDER}> top level")),
                    ..Default::default()
                },
            )?;
            let dm_msg = Message::create(
                tx,
                NewMessage {
                    room_id: dm.id,
                    creator_id: DAVID,
                    markdown_source: Some("dm hi".into()),
                    ..Default::default()
                },
            )?;
            let a_post = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: BENDER,
                    markdown_source: Some("Agent A answer".into()),
                    ..Default::default()
                },
            )?;
            let b_post = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: bot_b,
                    markdown_source: Some("Agent B answer".into()),
                    ..Default::default()
                },
            )?;
            let _susp_post = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: bot_susp,
                    markdown_source: Some("Suspended agent earlier".into()),
                    ..Default::default()
                },
            )?;
            let human_post = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: JASON,
                    markdown_source: Some("Human comment".into()),
                    ..Default::default()
                },
            )?;
            let agent_reply = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: bot_b,
                    markdown_source: Some(format!("<@{BENDER}> bot ping")),
                    ..Default::default()
                },
            )?;
            let named_a = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: DAVID,
                    markdown_source: Some(format!("<@{BENDER}> please take this")),
                    ..Default::default()
                },
            )?;
            let named_human = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: DAVID,
                    markdown_source: Some(format!("<@{JASON}> your call")),
                    ..Default::default()
                },
            )?;
            let named_susp = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: DAVID,
                    markdown_source: Some(format!("<@{bot_susp}> redirected")),
                    ..Default::default()
                },
            )?;
            let named_ro = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: DAVID,
                    markdown_source: Some(format!("<@{bot_ro}> read only")),
                    ..Default::default()
                },
            )?;
            let group_a = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: DAVID,
                    markdown_source: Some("group ping".into()),
                    ..Default::default()
                },
            )?;
            tx.conn().execute(
                "INSERT INTO message_group_mentions(message_id,kind,user_id,added_by_edit) VALUES (?,'everyone',?,0)",
                params![group_a.id, BENDER],
            )?;
            let reply_to_a = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: DAVID,
                    reply_to_message_id: Some(a_post.id),
                    markdown_source: Some("follow up to A".into()),
                    ..Default::default()
                },
            )?;
            let reply_to_human = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: DAVID,
                    reply_to_message_id: Some(human_post.id),
                    markdown_source: Some("follow up to human".into()),
                    ..Default::default()
                },
            )?;
            let fallback_skip_susp = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: DAVID,
                    markdown_source: Some("unaddressed follow up".into()),
                    ..Default::default()
                },
            )?;
            let locked_thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    name: Some("Locked".into()),
                    ..Default::default()
                },
            )?;
            let locked_msg = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(locked_thread.id),
                    creator_id: DAVID,
                    markdown_source: Some(format!("<@{BENDER}> in locked thread")),
                    ..Default::default()
                },
            )?;
            tx.conn().execute(
                "UPDATE channel_threads SET locked_at=? WHERE id=?",
                params![tx.now(), locked_thread.id],
            )?;
            let _ = b_post;
            Ok((
                thread.id,
                dm.id,
                top_mention.id,
                dm_msg.id,
                agent_reply.id,
                named_a.id,
                named_human.id,
                named_susp.id,
                named_ro.id,
                group_a.id,
                reply_to_a.id,
                reply_to_human.id,
                fallback_skip_susp.id,
                locked_msg.id,
            ))
        })
        .await
        .unwrap();

    let _ = thread_id;
    assert!(!check(&app, AGENT, top_mention_id, ALL_TALK, "mention").await);
    assert!(!check(&app, AGENT, dm_msg_id, dm_room_id, "direct_message").await);
    assert!(!check(&app, AGENT, agent_msg_id, ALL_TALK, "mention").await);
    assert!(check(&app, AGENT, named_a_id, ALL_TALK, "mention").await);
    assert!(!check(&app, agent_b, named_a_id, ALL_TALK, "reply").await);
    assert!(!check(&app, AGENT, named_human_id, ALL_TALK, "reply").await);
    assert!(!check(&app, agent_b, named_human_id, ALL_TALK, "reply").await);
    assert!(!check(&app, agent_b, named_susp_id, ALL_TALK, "reply").await);
    assert!(!check(&app, agent_ro, named_ro_id, ALL_TALK, "mention").await);
    assert!(check(&app, AGENT, group_a_id, ALL_TALK, "mention").await);
    assert!(!check(&app, agent_b, group_a_id, ALL_TALK, "reply").await);
    assert!(check(&app, AGENT, reply_to_a_id, ALL_TALK, "reply").await);
    assert!(!check(&app, agent_b, reply_to_a_id, ALL_TALK, "reply").await);
    // Reply to human message and unaddressed reply fall back to last active writable agent (BetaBot, skipping suspended PausedBot).
    assert!(check(&app, agent_b, reply_to_human_id, ALL_TALK, "reply").await);
    assert!(!check(&app, AGENT, reply_to_human_id, ALL_TALK, "reply").await);
    assert!(check(&app, agent_b, fallback_skip_susp_id, ALL_TALK, "reply").await);
    assert!(!check(&app, AGENT, fallback_skip_susp_id, ALL_TALK, "reply").await);
    assert!(!check(&app, AGENT, locked_msg_id, ALL_TALK, "mention").await);
}

#[tokio::test]
async fn agent_badge_includes_owner_name_only_for_personal_agents() {
    let app = setup().await.without_job_runner().await;
    let (_, personal_bot_id) = make_agent(
        &app,
        "PersonalBadgeBot",
        campfire_db::AgentKind::Personal,
        Some(DAVID),
        ALL_TALK,
        &["read_messages"],
        "badge-personal-secret",
    )
    .await;
    let (_, workspace_bot_id) = make_agent(
        &app,
        "WorkspaceBadgeBot",
        campfire_db::AgentKind::Workspace,
        Some(DAVID),
        ALL_TALK,
        &["read_messages"],
        "badge-workspace-secret",
    )
    .await;
    let mut david = app.sign_in(DAVID).await;
    let reply = david
        .send(Req::new(Method::GET, "/api/v1/agents").header("accept", "application/json"))
        .await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    let directory: api::AgentDirectory = serde_json::from_slice(&reply.body).unwrap();
    let personal_user = directory
        .users
        .iter()
        .find(|u| u.id == personal_bot_id)
        .unwrap();
    let workspace_user = directory
        .users
        .iter()
        .find(|u| u.id == workspace_bot_id)
        .unwrap();
    let owner_name = directory
        .users
        .iter()
        .find(|u| u.id == DAVID)
        .unwrap()
        .name
        .clone();
    assert_eq!(
        personal_user.agent.as_ref().unwrap().owner_name.as_deref(),
        Some(owner_name.as_str())
    );
    assert_eq!(workspace_user.agent.as_ref().unwrap().owner_name, None);
    let _ = Role::Member;
}
