use axum::http::Method;
use campfire_api_types as api;
use campfire_db::{
    Agent, AgentCredential, AgentGrant, ChannelThread, Message, NewAgent, NewChannelThread,
    NewCredential, NewGrant, NewMessage, Room, RoomType, User,
    models::agent_delivery::{AgentEvent, NewEvent},
    models::agent_event_polling,
    models::agent_payloads::{self, Payload, RepositoryAccess},
};
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::agent_attachments_tests::{row_counts, stored_files};
use super::agent_http_tests::{AGENT, SECRET, setup};
use super::presenters::test_support::{ALL_TALK, BENDER, DAVID, JASON, KEVIN, Reply, Req, TestApp};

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

async fn mcp_call(app: &TestApp, secret: &str, body: Value) -> Reply {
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

/// The `suggested_responder` a delivered event carries for one agent.
async fn check(
    app: &TestApp,
    agent_id: i64,
    msg_id: i64,
    room_id: i64,
    event_type: &'static str,
) -> bool {
    app.db()
        .write(move |tx| {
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
                tx.rich_text(),
                |m| Ok(json!({"id": m.id})),
            )?
            .expect("payload");
            Ok(payload["suggested_responder"].as_bool().unwrap())
        })
        .await
        .unwrap()
}

fn agent_req(path: &str, key: &str) -> Req {
    Req::new(Method::POST, path)
        .header("authorization", &format!("Bearer {SECRET}"))
        .header("Idempotency-Key", key)
}

async fn post_json(app: &TestApp, path: &str, key: &str, body: Value) -> Reply {
    app.anonymous()
        .send(agent_req(path, key).json_body(&body))
        .await
}

/// A create, or a replay of `original`.
fn assert_reply(reply: &Reply, status: u16, original: Option<&Reply>) {
    assert_eq!(reply.status.as_u16(), status, "{}", reply.text());
    match original {
        Some(original) => {
            assert_eq!(reply.header("idempotent-replayed"), Some("true"));
            assert_eq!(reply.json()["id"], original.json()["id"]);
        }
        None if status == 409 => assert_eq!(reply.json()["error"], "idempotency_conflict"),
        None => assert_eq!(reply.header("idempotent-replayed"), None),
    }
}

#[tokio::test]
async fn paused_agent_tokens_never_see_workspace_guidelines() {
    let app = setup().await.without_job_runner().await;
    let mut david = app.sign_in(DAVID).await;
    let saved = david
        .write(
            Req::new(Method::PATCH, "/api/v1/admin/workspace")
                .json_body(&json!({"agentGuidelines": "# Private team rules"})),
        )
        .await;
    assert_eq!(saved.status.as_u16(), 200, "{}", saved.text());

    for paused in [false, true] {
        app.db()
            .write(move |tx| {
                tx.conn().execute(
                    "UPDATE agents SET paused_at=? WHERE id=?",
                    params![paused.then(|| tx.now()), AGENT],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        for path in ["/agents/guide", "/agents/guide.md"] {
            let guide = app
                .anonymous()
                .send(
                    Req::new(Method::GET, path)
                        .header("authorization", &format!("Bearer {SECRET}")),
                )
                .await;
            assert_eq!(guide.status.as_u16(), 200);
            assert!(guide.text().contains("# Smartfire for agents"));
            assert_eq!(guide.text().contains("## Workspace guidelines"), !paused);
            assert_eq!(guide.text().contains("Private team rules"), !paused);
        }
        for (method, params) in [
            ("initialize", json!({"protocolVersion":"2025-03-26"})),
            ("server/discover", json!({})),
        ] {
            let reply = mcp_call(
                &app,
                SECRET,
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
            )
            .await;
            assert_eq!(reply.status.as_u16(), 200, "{method}: {}", reply.text());
            let reply = reply.json();
            let instructions = reply["result"]["instructions"].as_str().unwrap();
            assert!(
                instructions.contains("get_guide"),
                "{method}: {instructions}"
            );
            assert_eq!(
                instructions.contains("Private team rules"),
                !paused,
                "{method}: {instructions}"
            );
        }
    }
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
    assert!(
        authed_empty
            .text()
            .contains("This workspace has no guidelines yet.")
    );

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
                .body(
                    json!({"agentGuidelines": "  # Team Rules\n- Always reply in thread.  "})
                        .to_string(),
                ),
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
    assert!(
        audit_has_guidelines,
        "audit log must record agent_guidelines change"
    );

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
    assert!(
        agent_guide
            .text()
            .contains("# Team Rules\n- Always reply in thread.")
    );

    let human_guide = david.send(Req::new(Method::GET, "/agents/guide")).await;
    assert_eq!(human_guide.status.as_u16(), 200);
    assert_eq!(
        human_guide.header("cache-control"),
        Some("private, no-store")
    );
    assert!(
        human_guide
            .text()
            .contains("# Team Rules\n- Always reply in thread.")
    );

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
    assert_eq!(
        oauth_guide.header("cache-control"),
        Some("private, no-store")
    );
    assert!(
        oauth_guide
            .text()
            .contains("# Team Rules\n- Always reply in thread.")
    );
    for secret in [SECRET, "personal-guide-secret"] {
        let init = mcp_call(
            &app,
            secret,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}),
        )
        .await;
        let init_instructions = init.json()["result"]["instructions"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            init_instructions.contains("get_guide"),
            "{init_instructions}"
        );
        assert!(
            init_instructions.contains("# Team Rules"),
            "{init_instructions}"
        );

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
        assert!(
            discover_instructions.contains("get_guide"),
            "{discover_instructions}"
        );
        assert!(
            discover_instructions.contains("# Team Rules"),
            "{discover_instructions}"
        );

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
    assert!(
        after_clear
            .text()
            .contains("This workspace has no guidelines yet.")
    );
    assert!(!after_clear.text().contains("Team Rules"));
}

#[tokio::test]
async fn strict_idempotency_key_rest_dm_mcp_and_legacy_client_id() {
    let app = setup().await.without_job_runner().await;
    grant_all_caps(
        &app,
        AGENT,
        &["read_messages", "post_messages", "dm_anyone"],
    )
    .await;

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
        (
            &"k".repeat(1001),
            json!({"message":{"markdown_source":"hi"}}),
        ),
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
            tx.conn()
                .execute("UPDATE agents SET daily_message_cap=1 WHERE id=?", [AGENT])?;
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
            tx.conn().execute(
                "UPDATE agents SET daily_message_cap=NULL WHERE id=?",
                [AGENT],
            )?;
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
    assert_eq!(
        mcp_first.json()["result"]["isError"],
        false,
        "{}",
        mcp_first.text()
    );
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
async fn strict_idempotency_compares_the_whole_message() {
    let app = setup().await.without_job_runner().await;
    grant_all_caps(&app, AGENT, &["read_messages", "post_messages"]).await;
    let path = format!("/rooms/{ALL_TALK}/agents/messages");

    // Null and empty attachments mean none, on the first request and on its retry.
    for (key, attachment) in [("null-file", Value::Null), ("empty-file", json!(""))] {
        let body = json!({"message":{"markdown_source":"No file","attachment":attachment}});
        let first = post_json(&app, &path, key, body.clone()).await;
        assert_reply(&first, 201, None);
        assert_reply(&post_json(&app, &path, key, body).await, 200, Some(&first));
        let without = json!({"message":{"markdown_source":"No file"}});
        assert_reply(
            &post_json(&app, &path, key, without).await,
            200,
            Some(&first),
        );
    }

    // An omitted `reply_notify_author` is the default, true.
    let root = post_json(
        &app,
        &path,
        "root",
        json!({"message":{"markdown_source":"Root"}}),
    )
    .await;
    let reply = |notify: Option<bool>| {
        let mut message =
            json!({"markdown_source":"Reply","reply_to_message_id":root.json()["id"]});
        if let Some(notify) = notify {
            message["reply_notify_author"] = json!(notify);
        }
        json!({"message": message})
    };
    let first = post_json(&app, &path, "notify", reply(None)).await;
    assert_reply(&first, 201, None);
    assert_reply(
        &post_json(&app, &path, "notify", reply(Some(true))).await,
        200,
        Some(&first),
    );
    assert_reply(
        &post_json(&app, &path, "notify", reply(Some(false))).await,
        409,
        None,
    );

    // Saving an HTML body turns group mention chips into words.
    let html = |word: &str| json!({"message":{"body":format!("<div>Hi <span data-group-mention=\"{word}\">@{word}</span></div>")}});
    let first = post_json(&app, &path, "html", html("everyone")).await;
    assert_reply(&first, 201, None);
    assert_reply(
        &post_json(&app, &path, "html", html("everyone")).await,
        200,
        Some(&first),
    );
    assert_reply(
        &post_json(&app, &path, "html", html("channel")).await,
        409,
        None,
    );

    let before = row_counts(&app).await;
    let bytes = post_json(
        &app,
        &path,
        "clé",
        json!({"message":{"markdown_source":"Key"}}),
    )
    .await;
    assert_reply(&bytes, 422, None);
    assert_eq!(row_counts(&app).await, before);
}

#[tokio::test]
async fn strict_idempotency_compares_attachments_without_leaving_files() {
    let app = setup().await.without_job_runner().await;
    grant_all_caps(&app, AGENT, &["read_messages", "post_messages"]).await;
    let path = format!("/rooms/{ALL_TALK}/agents/messages");
    let files = || stored_files(app.booted.app.storage.service.root());
    let upload = |key: &str, name: &str, data: &[u8]| {
        agent_req(&path, key)
            .header("accept", "application/json")
            .multipart(
                &[("message[markdown_source]", "See file")],
                ("message[attachment]", name, "text/plain", data),
            )
    };

    let first = app.anonymous().send(upload("file", "a.txt", b"one")).await;
    assert_reply(&first, 201, None);
    let (rows, stored) = (row_counts(&app).await, files());
    let same = app.anonymous().send(upload("file", "a.txt", b"one")).await;
    assert_reply(&same, 200, Some(&first));
    for (name, data) in [
        ("a.txt", &b"two"[..]),
        ("b.txt", b"one"),
        ("a.txt", b"longer"),
    ] {
        let changed = app.anonymous().send(upload("file", name, data)).await;
        assert_reply(&changed, 409, None);
    }
    let text = json!({"message":{"markdown_source":"See file"}});
    assert_reply(&post_json(&app, &path, "file", text).await, 409, None);
    // Something that can't be attached is refused, as it is without a key, not replayed.
    let invalid = json!({"message":{"markdown_source":"See file","attachment":5}});
    assert_reply(&post_json(&app, &path, "file", invalid).await, 500, None);
    assert_eq!((row_counts(&app).await, files()), (rows, stored));

    // Signed ids name the blob itself.
    let second = app
        .anonymous()
        .send(upload("other", "c.txt", b"three"))
        .await;
    assert_reply(&second, 201, None);
    let ids = [&first, &second].map(|reply| reply.json()["id"].as_i64().unwrap());
    let signed = app
        .db()
        .read(move |conn| {
            ids.iter()
                .map(|id| {
                    Ok(conn.query_row(
                        "SELECT blob_id FROM active_storage_attachments WHERE record_type='Message' AND record_id=?",
                        [id],
                        |r| r.get::<_, i64>(0),
                    )?)
                })
                .collect::<campfire_db::Result<Vec<_>>>()
        })
        .await
        .unwrap()
        .into_iter()
        .map(|blob| {
            campfire_storage::paths::signed_blob_id(
                &*app.booted.app.storage.verifier,
                blob,
                None,
            )
        })
        .collect::<Vec<_>>();
    let body = |signed: &str| json!({"message":{"markdown_source":"Signed","attachment":signed}});
    let first = post_json(&app, &path, "signed", body(&signed[0])).await;
    assert_reply(&first, 201, None);
    assert_reply(
        &post_json(&app, &path, "signed", body(&signed[0])).await,
        200,
        Some(&first),
    );
    assert_reply(
        &post_json(&app, &path, "signed", body(&signed[1])).await,
        409,
        None,
    );

    // Identical uploads racing each other: the loser replays the winner and drops its own file.
    let (rows, stored) = (row_counts(&app).await, files());
    let (mut one, mut two) = (app.anonymous(), app.anonymous());
    let (one, two) = tokio::join!(
        one.send(upload("race", "r.txt", b"race")),
        two.send(upload("race", "r.txt", b"race")),
    );
    let (created, replayed) = if one.status.as_u16() == 201 {
        (one, two)
    } else {
        (two, one)
    };
    assert_reply(&created, 201, None);
    assert_reply(&replayed, 200, Some(&created));
    let after = row_counts(&app).await;
    assert_eq!(after[..3], [rows[0] + 1, rows[1] + 1, rows[2] + 1]);
    assert_eq!(files().len(), stored.len() + 1);
}

#[tokio::test]
async fn strict_idempotency_key_names_one_message_in_any_room_or_dm() {
    let app = setup().await.without_job_runner().await;
    grant_all_caps(
        &app,
        AGENT,
        &["read_messages", "post_messages", "dm_anyone"],
    )
    .await;
    let other_room = app
        .db()
        .write(|tx| {
            Ok(Room::create_for(
                tx,
                RoomType::Closed,
                Some("Second room"),
                DAVID,
                &[DAVID, BENDER],
            )?
            .id)
        })
        .await
        .unwrap();
    let [first_path, other_path] =
        [ALL_TALK, other_room].map(|room| format!("/rooms/{room}/agents/messages"));
    let message = json!({"message":{"markdown_source":"Once"}});
    let dm = |user: i64| json!({"user_id":user,"markdown_source":"Once"});
    let dm_state = || {
        app.db().read(|conn| {
            Ok(conn.query_row(
                "SELECT (SELECT COUNT(*) FROM rooms),(SELECT COUNT(*) FROM memberships),(SELECT COUNT(*) FROM audit_logs),(SELECT COUNT(*) FROM messages)",
                [],
                |r| Ok([r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?, r.get(3)?]),
            )?)
        })
    };

    let posted = post_json(&app, &first_path, "room-key", message.clone()).await;
    assert_reply(&posted, 201, None);
    let opened = post_json(&app, "/agents/dms", "dm-key", dm(DAVID)).await;
    assert_reply(&opened, 201, None);

    let before = dm_state().await.unwrap();
    for (path, key, body) in [
        (other_path.as_str(), "room-key", message.clone()),
        ("/agents/dms", "room-key", dm(JASON)),
        ("/agents/dms", "room-key", dm(DAVID)),
        ("/agents/dms", "dm-key", dm(JASON)),
        (first_path.as_str(), "dm-key", message.clone()),
    ] {
        assert_reply(&post_json(&app, path, key, body).await, 409, None);
    }
    assert_eq!(dm_state().await.unwrap(), before, "a conflict opens no DM");
    let replay = post_json(&app, "/agents/dms", "dm-key", dm(DAVID)).await;
    assert_eq!(replay.status.as_u16(), 200, "{}", replay.text());
    assert_eq!(
        replay.json()["message"]["id"],
        opened.json()["message"]["id"]
    );

    // `client_message_id` alone still names a message per room, and a strict retry finds the one
    // in its own room.
    let legacy = json!({"message":{"markdown_source":"Once","client_message_id":"room-key"}});
    let request = |path: &str| {
        Req::new(Method::POST, path)
            .header("authorization", &format!("Bearer {SECRET}"))
            .json_body(&legacy)
    };
    let second = app.anonymous().send(request(&other_path)).await;
    assert_reply(&second, 201, None);
    assert_ne!(second.json()["id"], posted.json()["id"]);
    for (path, original) in [(&first_path, &posted), (&other_path, &second)] {
        let replay = post_json(&app, path, "room-key", message.clone()).await;
        assert_reply(&replay, 200, Some(original));
    }
}

fn say(
    tx: &mut campfire_db::Tx<'_>,
    thread_id: Option<i64>,
    creator_id: i64,
    text: &str,
    reply_to_message_id: Option<i64>,
) -> campfire_db::Result<i64> {
    Ok(Message::create(
        tx,
        NewMessage {
            room_id: ALL_TALK,
            thread_id,
            creator_id,
            reply_to_message_id,
            markdown_source: Some(text.into()),
            ..Default::default()
        },
    )?
    .id)
}

#[tokio::test]
async fn suggested_responder_follows_replies_and_the_thread_root() {
    let app = setup().await.without_job_runner().await;
    grant_all_caps(&app, AGENT, &["read_messages", "post_messages"]).await;
    let caps = ["read_messages", "post_messages"];
    let workspace = campfire_db::AgentKind::Workspace;
    let (agent_b, bot_b) = make_agent(
        &app,
        "BetaBot",
        workspace,
        Some(DAVID),
        ALL_TALK,
        &caps,
        "beta",
    )
    .await;
    let (agent_paused, bot_paused) = make_agent(
        &app,
        "PausedBot",
        workspace,
        Some(DAVID),
        ALL_TALK,
        &caps,
        "paused",
    )
    .await;
    let (agent_susp, bot_susp) = make_agent(
        &app,
        "SuspendedBot",
        workspace,
        Some(DAVID),
        ALL_TALK,
        &caps,
        "susp",
    )
    .await;

    let cases = app
        .db()
        .write(move |tx| {
            let root = say(tx, None, BENDER, "Agent A opens", None)?;
            let thread = Some(
                ChannelThread::create(
                    tx,
                    NewChannelThread {
                        room_id: ALL_TALK,
                        creator_id: DAVID,
                        parent_message_id: Some(root),
                        name: Some("On A's post".into()),
                        ..Default::default()
                    },
                )?
                .id,
            );
            let mut cases = vec![
                ("nobody answered yet", say(tx, thread, DAVID, "And?", None)?, Some(AGENT)),
                ("reply to root", say(tx, thread, DAVID, "Why?", Some(root))?, Some(AGENT)),
            ];
            let human = say(tx, thread, JASON, "Human", None)?;
            let doomed = say(tx, thread, BENDER, "Agent A again", None)?;
            say(tx, thread, bot_b, "Agent B", None)?;
            let paused_post = say(tx, thread, bot_paused, "Paused later", None)?;
            let susp_post = say(tx, thread, bot_susp, "Suspended later", None)?;
            tx.conn().execute(
                "UPDATE agents SET paused_at=? WHERE id=?",
                params![tx.now(), agent_paused],
            )?;
            tx.conn().execute(
                "UPDATE agents SET suspended_at=? WHERE id=?",
                params![tx.now(), agent_susp],
            )?;
            let orphan = say(tx, thread, DAVID, "Reply to a deleted post", Some(doomed))?;
            Message::find(tx.conn(), doomed)?.destroy(tx)?;
            assert!(Message::find(tx.conn(), orphan)?.reply_target_deleted_at.is_some());
            let left = say(tx, thread, DAVID, "Group that left", None)?;
            tx.conn().execute(
                "DELETE FROM memberships WHERE room_id=? AND user_id=?",
                [ALL_TALK, KEVIN],
            )?;
            tx.conn().execute(
                "INSERT INTO message_group_mentions(message_id,kind,user_id,added_by_edit) VALUES (?,'everyone',?,0)",
                [left, KEVIN],
            )?;
            let here = say(tx, thread, DAVID, "@here anyone?", None)?;
            let audience: i64 = tx.conn().query_row(
                "SELECT COUNT(*) FROM message_group_mentions WHERE message_id=?",
                [here],
                |r| r.get(0),
            )?;
            assert_eq!(audience, 0);
            cases.extend([
                ("last agent able to post", say(tx, thread, DAVID, "Next?", None)?, Some(agent_b)),
                ("reply to a human", say(tx, thread, DAVID, "Hm", Some(human))?, Some(agent_b)),
                ("root after another agent", say(tx, thread, DAVID, "A?", Some(root))?, Some(AGENT)),
                ("reply to a paused agent", say(tx, thread, DAVID, "P?", Some(paused_post))?, None),
                ("reply to a suspended agent", say(tx, thread, DAVID, "S?", Some(susp_post))?, None),
                ("reply to a deleted post", orphan, None),
                ("group whose audience left", left, None),
                ("group with nobody in it", here, None),
            ]);
            // Agent A is still writing, so B spoke last.
            Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: thread,
                    creator_id: BENDER,
                    markdown_source: Some("Typing".into()),
                    streaming: true,
                    ..Default::default()
                },
            )?;
            cases.push(("unfinished stream", say(tx, thread, DAVID, "Now?", None)?, Some(agent_b)));
            Ok(cases)
        })
        .await
        .unwrap();
    for (name, message, responder) in cases {
        for agent in [AGENT, agent_b, agent_paused, agent_susp] {
            assert_eq!(
                check(&app, agent, message, ALL_TALK, "reply").await,
                Some(agent) == responder,
                "{name}: agent {agent}"
            );
        }
    }
}

#[tokio::test]
async fn agent_webhook_payloads_carry_suggested_responder() {
    let app = setup().await.without_job_runner().await;
    grant_all_caps(&app, AGENT, &["read_messages", "post_messages"]).await;
    app.db()
        .write(|tx| {
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    name: Some("Webhook".into()),
                    ..Default::default()
                },
            )?;
            let mention = format!("<@{BENDER}> please");
            for (thread_id, text, expected) in [
                (Some(thread.id), mention.as_str(), true),
                (None, mention.as_str(), false),
            ] {
                let message = say(tx, thread_id, DAVID, text, None)?;
                for event_type in ["mention", "reply", "direct_message"] {
                    let event = AgentEvent::create(
                        tx,
                        NewEvent {
                            agent_id: AGENT,
                            room_id: Some(ALL_TALK),
                            message_id: Some(message),
                            actor_id: Some(DAVID),
                            event_type: event_type.into(),
                            outcome: Some("delivered".into()),
                            ..Default::default()
                        },
                    )?;
                    let Payload::Ready { body, .. } = agent_payloads::build(
                        tx.conn(),
                        tx.rich_text(),
                        &event,
                        &RepositoryAccess::default(),
                    )?
                    else {
                        panic!("{event_type}: missing payload");
                    };
                    let body: Value = serde_json::from_str(&body).unwrap();
                    assert_eq!(
                        body["suggested_responder"], expected,
                        "{event_type}: {body}"
                    );
                }
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn suggested_responder_includes_group_mentions_alongside_people_and_rechecks_posting_mode() {
    use campfire_db::PostingMode;
    let app = setup().await.without_job_runner().await;
    grant_all_caps(&app, AGENT, &["read_messages", "post_messages"]).await;
    let message = app
        .db()
        .write(|tx| {
            Room::find(tx.conn(), ALL_TALK)?.grant_to(tx, &[KEVIN, BENDER])?;
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    name: Some("Mixed mentions".into()),
                    ..Default::default()
                },
            )?;
            Ok(Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: DAVID,
                    markdown_source: Some(format!("<@{KEVIN}> @agents check this")),
                    ..Default::default()
                },
            )?
            .id)
        })
        .await
        .unwrap();
    assert!(check(&app, AGENT, message, ALL_TALK, "mention").await);
    for mode in [PostingMode::HumanOnly, PostingMode::AdminOnly] {
        app.db()
            .write(move |tx| Room::find(tx.conn(), ALL_TALK)?.update_posting_mode(tx, mode))
            .await
            .unwrap();
        assert!(!check(&app, AGENT, message, ALL_TALK, "mention").await);
    }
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

    let (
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
            Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    thread_id: Some(thread.id),
                    creator_id: bot_b,
                    markdown_source: Some("Agent B answer".into()),
                    ..Default::default()
                },
            )?;
            Message::create(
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
            Ok((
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
}

#[tokio::test]
async fn agent_ping_trust_gates_message_events_and_suggested_responder_by_sender_identity() {
    let app = setup().await.without_job_runner().await;
    app.db()
        .write(|tx| Room::find(tx.conn(), ALL_TALK)?.grant_to(tx, &[KEVIN, JASON]))
        .await
        .unwrap();
    let kind = campfire_db::AgentKind::Personal;
    let caps = ["read_messages", "post_messages"];
    let (id, bot) = make_agent(
        &app,
        "Listener",
        kind,
        Some(KEVIN),
        ALL_TALK,
        &caps,
        "listener",
    )
    .await;
    let (_, sibling) = make_agent(
        &app,
        "Sibling",
        kind,
        Some(KEVIN),
        ALL_TALK,
        &caps,
        "sibling",
    )
    .await;
    let (_, other) = make_agent(
        &app,
        "Other",
        kind,
        Some(JASON),
        ALL_TALK,
        &caps,
        "other-agent",
    )
    .await;
    let (blocked, allowed) = app
        .db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE users SET agent_ping_trust_mode='trusted' WHERE id=?",
                [KEVIN],
            )?;
            tx.conn().execute(
                "INSERT INTO user_agent_ping_trust VALUES (?,?,?)",
                params![KEVIN, JASON, tx.now()],
            )?;
            let legacy = User::create_bot(tx, "Classic", None)?;
            let mut listener = Agent::find(tx.conn(), id)?.unwrap();
            listener.listen_to_everyone = true;
            assert!(!listener.message_can_wake(tx.conn(), sibling)?);
            assert!(listener.message_can_wake(tx.conn(), KEVIN)?);
            listener.wake_policy = campfire_db::WakePolicy::Anyone;
            assert!(listener.message_can_wake(tx.conn(), legacy.id)?);
            listener.listen_to_everyone = false;
            listener.save(tx)?;
            for sender in [KEVIN, sibling, JASON, other] {
                assert!(listener.message_can_wake(tx.conn(), sender)?, "{sender}");
            }
            for sender in [DAVID, legacy.id, BENDER] {
                assert!(!listener.message_can_wake(tx.conn(), sender)?, "{sender}");
            }
            let mention = format!("<@{bot}> help");
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    name: Some("Trust".into()),
                    ..Default::default()
                },
            )?;
            let root = say(tx, Some(thread.id), bot, "Start", None)?;
            let blocked = say(tx, Some(thread.id), DAVID, &mention, None)?;
            say(tx, Some(thread.id), DAVID, "Again?", Some(root))?;
            let dm = Room::find_or_create_direct_for(tx, &[KEVIN, DAVID], DAVID)?;
            let owner = User::find(tx.conn(), KEVIN)?;
            assert_eq!(
                campfire_db::direct_room_agent::add(tx, &dm, id, &owner)?,
                Ok(true)
            );
            Message::create(
                tx,
                NewMessage {
                    room_id: dm.id,
                    creator_id: DAVID,
                    markdown_source: Some(mention.clone()),
                    ..Default::default()
                },
            )?;
            let count: i64 = tx.conn().query_row(
                "SELECT count(*) FROM agent_events WHERE agent_id=?
                 AND event_type IN ('mention','reply','direct_message')",
                [id],
                |r| r.get(0),
            )?;
            assert_eq!(count, 0);
            let allowed = say(tx, Some(thread.id), JASON, &mention, None)?;
            let delivered: i64 = tx.conn().query_row(
                "SELECT count(*) FROM agent_events WHERE message_id=? AND agent_id=?",
                params![allowed, id],
                |r| r.get(0),
            )?;
            assert_eq!(delivered, 1);
            Ok((blocked, allowed))
        })
        .await
        .unwrap();
    assert!(!check(&app, id, blocked, ALL_TALK, "mention").await);
    assert!(check(&app, id, allowed, ALL_TALK, "mention").await);
}
