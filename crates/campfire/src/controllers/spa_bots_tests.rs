//! `/api/v1/admin/bots` (S7) over the seeded app with `SPA_ENABLED`. As in the admin tests, each
//! write runs on two apps frozen at the same instant, once through the classic bot pages and once
//! through the API, and the whole database and every publication must come out the same.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use serde_json::{Value, json};

use super::admin_tests::{
    app, assert_parity, audits, classic, dump, error, get, json_body, nothing, parse, spa, write,
};
use crate::controllers::presenters::test_support::{
    ALL_TALK, Browser, DAVID, HQ, KEVIN, Req, TestApp,
};

/// Bender: a workspace agent David owns, with a webhook.
const BENDER: i64 = 394959859;
/// Deploy Bot: a legacy bot, no agent, no webhook.
const DEPLOY: i64 = 773523956;
/// Old Bot: deactivated.
const OLD: i64 = 773523957;

/// A classic write that answers a page (a new bot's key, a new credential's secret).
async fn classic_page(b: &mut Browser<'_>, method: Method, path: &str, fields: &[(&str, &str)]) {
    let reply = b.write(Req::new(method, path).form(fields)).await;
    assert!(
        reply.status.is_success(),
        "{path}: {}: {}",
        reply.status,
        reply.text()
    );
}

/// A classic page read that must succeed (the credential and grant pages give a legacy bot its
/// agent).
async fn classic_read(b: &mut Browser<'_>, path: &str) {
    let api_path = path.replacen("/account/bots/", "/api/v1/admin/bots/", 1);
    let reply = b.send(get(&api_path)).await;
    assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
}

/// Gives Deploy Bot a workspace agent Kevin (a member) owns.
async fn kevin_owns_deploy(a: &TestApp) {
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "INSERT INTO agents(user_id,owner_id,kind,created_at,updated_at) VALUES(?,?,'workspace',?,?)",
                rusqlite::params![DEPLOY, KEVIN, tx.now(), tx.now()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// A room Bender is in, from its grants page (Bender has an agent, so reading it writes nothing).
async fn benders_room(_: &TestApp, b: &mut Browser<'_>) -> Value {
    let list: api::GrantList = parse(
        &b.send(get(&format!("/api/v1/admin/bots/{BENDER}/grants")))
            .await,
    );
    json!(list.rooms.first().expect("Bender is in a room").id)
}

async fn bender_has_a_credential(_: &TestApp, b: &mut Browser<'_>) -> Value {
    let created: api::CredentialCreated = spa(
        b,
        Method::POST,
        &format!("/api/v1/admin/bots/{BENDER}/credentials"),
        json!({"name": "ci", "expiresAt": null}),
    )
    .await;
    let newest = created
        .credentials
        .credentials
        .iter()
        .map(|each| each.id)
        .max();
    json!(newest.unwrap())
}

async fn bender_has_a_grant(_: &TestApp, b: &mut Browser<'_>) -> Value {
    let list: api::GrantList = spa(
        b,
        Method::POST,
        &format!("/api/v1/admin/bots/{BENDER}/grants"),
        json!({"capability": "react", "roomId": null}),
    )
    .await;
    json!(list.grants[0].id)
}

// --- Reads and gates ---------------------------------------------------------------------------

#[tokio::test]
async fn bot_key_support_distinguishes_personal_workspace_and_legacy_bots() {
    let a = app().await.expect("restored default frozen seed");
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let created = write(
        &mut david,
        Method::POST,
        "/api/v1/me/agents",
        json!({"name": "Personal helper", "roomIds": [ALL_TALK], "capabilities": ["read_messages"]}),
    ).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let created: Value = parse(&created);
    let personal = created["agent"]["userId"].as_i64().unwrap();
    let list: Value = parse(&david.send(get("/api/v1/admin/bots")).await);
    for (id, supported) in [(personal, false), (BENDER, true), (DEPLOY, true)] {
        let summary = list["bots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|bot| bot["id"] == id)
            .unwrap();
        assert_eq!(
            summary["supportsBotKey"], supported,
            "bot {id}: key capability on the list"
        );
        let detail: Value = parse(&david.send(get(&format!("/api/v1/admin/bots/{id}"))).await);
        assert_eq!(
            detail["supportsBotKey"], supported,
            "bot {id}: key capability on detail"
        );
    }
    for suffix in ["credentials", "grants"] {
        let reply = david
            .send(get(&format!("/api/v1/admin/bots/{personal}/{suffix}")))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::OK,
            "personal {suffix}: {}",
            reply.text()
        );
    }
    let refused = write(
        &mut david,
        Method::PUT,
        &format!("/api/v1/admin/bots/{personal}/key"),
        Value::Null,
    )
    .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        refused
            .text()
            .contains("Bot key is not available to personal agents")
    );
}

#[tokio::test]
async fn issued_bot_keys_post_as_the_bot_and_rotation_revokes_the_old_key() {
    let a = app().await.expect("restored default frozen seed");
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let key: api::BotKey = spa(
        &mut david,
        Method::POST,
        "/api/v1/admin/bots",
        json!({"name": "Key witness"}),
    )
    .await;
    assert!(key.key.starts_with(&format!("{}-", key.id)));
    let mut anonymous = a.anonymous();
    let post = anonymous
        .send(
            Req::new(Method::POST, &format!("/rooms/{HQ}/{}/messages", key.key))
                .header("accept", "application/json")
                .header("content-type", "text/plain")
                .body("Issued key witness"),
        )
        .await;
    assert_eq!(post.status, StatusCode::CREATED, "{}", post.text());
    let id: i64 = post
        .header("location")
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let rich_text = a.booted.app.db.env().rich_text.clone();
    let persisted = a
        .db()
        .read(move |conn| {
            let message = campfire_db::Message::find(conn, id)?;
            Ok((
                message.creator_id,
                message.room_id,
                message.plain_text_body(conn, &*rich_text)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(persisted, (key.id, HQ, "Issued key witness".into()));
    let rotated: api::BotKey = spa(
        &mut david,
        Method::PUT,
        &format!("/api/v1/admin/bots/{}/key", key.id),
        Value::Null,
    )
    .await;
    assert_ne!(rotated.key, key.key);
    for (token, expected) in [
        (&key.key, StatusCode::FOUND),
        (&rotated.key, StatusCode::CREATED),
    ] {
        let reply = anonymous
            .send(
                Req::new(Method::POST, &format!("/rooms/{HQ}/{token}/messages"))
                    .header("accept", "application/json")
                    .header("content-type", "text/plain")
                    .body("Rotated key witness"),
            )
            .await;
        assert_eq!(reply.status, expected, "{}", reply.text());
        if expected == StatusCode::FOUND {
            assert!(reply.header("location").unwrap().ends_with("/session/new"));
        }
    }
    let count = a
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE creator_id=? AND room_id=? AND system_note=0",
                rusqlite::params![key.id, HQ],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 2, "only the issued and rotated keys create messages");
    let forbidden = anonymous
        .send(get(&format!(
            "/api/v1/rooms/{HQ}/messages?bot_key={}",
            rotated.key
        )))
        .await;
    assert_eq!(forbidden.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_list_and_a_bot_read_as_the_classic_pages() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let list: api::BotList = parse(&david.send(get("/api/v1/admin/bots")).await);
    let names: Vec<_> = list.bots.iter().map(|bot| bot.name.as_str()).collect();
    assert_eq!(names, ["Bender Bot", "Deploy Bot"], "active bots, by name");
    let bender = &list.bots[0];
    assert_eq!(bender.ownership, "Workspace agent · Owned by David");
    assert!(!bender.rooms.is_empty());
    let room = &bender.rooms[0];
    assert_eq!(
        room.message_command,
        format!(
            "curl -d 'Hello!' http://campfire.test/rooms/{}/BOT_KEY/messages",
            room.id
        )
    );
    assert_eq!(list.bots[1].ownership, "no owner recorded");

    let bot: api::Bot = parse(
        &david
            .send(get(&format!("/api/v1/admin/bots/{BENDER}")))
            .await,
    );
    assert!(bot.can_administer);
    assert_eq!(
        bot.webhook_url.as_deref(),
        Some("http://example.com/bender")
    );
    let agent = bot.agent.expect("Bender has an agent");
    assert_eq!(agent.ledger_url, format!("/agents/{}/events", agent.id));
    assert!(!agent.suspended);

    let legacy: api::Bot = parse(
        &david
            .send(get(&format!("/api/v1/admin/bots/{DEPLOY}")))
            .await,
    );
    assert!(
        legacy.agent.is_none(),
        "reading a legacy bot gives it no agent"
    );
    let missing = david.send(get(&format!("/api/v1/admin/bots/{OLD}"))).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn members_see_only_the_bots_they_own() {
    let Some(a) = app().await else { return };
    kevin_owns_deploy(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;
    kevin.grant_sudo().await;
    let before = dump(&a).await;
    for (method, path, body) in [
        (Method::GET, "/api/v1/admin/bots".to_string(), Value::Null),
        (
            Method::POST,
            "/api/v1/admin/bots".to_string(),
            json!({"name": "Nope"}),
        ),
        (
            Method::GET,
            format!("/api/v1/admin/bots/{BENDER}"),
            Value::Null,
        ),
        (
            Method::PATCH,
            format!("/api/v1/admin/bots/{BENDER}"),
            json!({"name": "Mine"}),
        ),
        (
            Method::DELETE,
            format!("/api/v1/admin/bots/{DEPLOY}"),
            Value::Null,
        ),
        (
            Method::PUT,
            format!("/api/v1/admin/bots/{DEPLOY}/key"),
            Value::Null,
        ),
        (
            Method::PUT,
            format!("/api/v1/admin/bots/{DEPLOY}/github_connection"),
            json!({"accessToken": "x"}),
        ),
        (
            Method::POST,
            format!("/api/v1/admin/bots/{DEPLOY}/credentials"),
            json!({"name": "ci", "expiresAt": null}),
        ),
        (
            Method::POST,
            format!("/api/v1/admin/bots/{DEPLOY}/grants"),
            json!({"capability": "react", "roomId": null}),
        ),
        (
            Method::PATCH,
            format!("/api/v1/admin/bots/{DEPLOY}"),
            json!({"webhookUrl": "https://example.com/mine"}),
        ),
    ] {
        let reply = write(&mut kevin, method.clone(), &path, body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{method} {path}");
        assert!(!reply.body.is_empty(), "{method} {path}: an empty 403");
        assert_eq!(error(&reply)["_tag"], "Forbidden", "{method} {path}");
    }
    assert_eq!(dump(&a).await, before, "nothing changed");

    // The owner opens and edits their own bot, and reads its credentials and grants.
    let bot: api::Bot = parse(
        &kevin
            .send(get(&format!("/api/v1/admin/bots/{DEPLOY}")))
            .await,
    );
    assert!(!bot.can_administer);
    let change: api::BotChange = spa(
        &mut kevin,
        Method::PATCH,
        &format!("/api/v1/admin/bots/{DEPLOY}"),
        json!({"name": "Kevin's Deploy Bot"}),
    )
    .await;
    assert_eq!(change.bot.name, "Kevin's Deploy Bot");
    let credentials: api::CredentialList = parse(
        &kevin
            .send(get(&format!("/api/v1/admin/bots/{DEPLOY}/credentials")))
            .await,
    );
    assert!(!credentials.can_issue);
    let grants: api::GrantList = parse(
        &kevin
            .send(get(&format!("/api/v1/admin/bots/{DEPLOY}/grants")))
            .await,
    );
    assert!(!grants.can_grant);
}

#[tokio::test]
async fn guarded_writes_change_nothing_without_the_password() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let before = dump(&a).await;
    for (method, path, body) in [
        (
            Method::POST,
            "/api/v1/admin/bots".to_string(),
            json!({"name": "Robo"}),
        ),
        (
            Method::PUT,
            format!("/api/v1/admin/bots/{BENDER}/key"),
            Value::Null,
        ),
        (
            Method::PATCH,
            format!("/api/v1/admin/bots/{BENDER}"),
            json!({"webhookUrl": "https://example.com/elsewhere"}),
        ),
        (
            Method::POST,
            format!("/api/v1/admin/bots/{BENDER}/webhook_secret"),
            Value::Null,
        ),
        (
            Method::PUT,
            format!("/api/v1/admin/bots/{BENDER}/github_connection"),
            json!({"accessToken": "x"}),
        ),
        (
            Method::DELETE,
            format!("/api/v1/admin/bots/{BENDER}/github_connection"),
            Value::Null,
        ),
        (
            Method::POST,
            format!("/api/v1/admin/bots/{BENDER}/credentials"),
            json!({"name": "ci", "expiresAt": null}),
        ),
        (
            Method::POST,
            format!("/api/v1/admin/bots/{BENDER}/grants"),
            json!({"capability": "react", "roomId": null}),
        ),
    ] {
        let reply = write(&mut david, method.clone(), &path, body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(error(&reply)["_tag"], "SudoRequired", "{method} {path}");
    }
    assert_eq!(dump(&a).await, before, "nothing changed");

    // The same webhook URL isn't a change, so it needs no password.
    let change: api::BotChange = spa(
        &mut david,
        Method::PATCH,
        &format!("/api/v1/admin/bots/{BENDER}"),
        json!({"name": "Bender", "webhookUrl": "http://example.com/bender"}),
    )
    .await;
    assert_eq!(change.bot.name, "Bender");
}

// --- Writes, against the classic pages ---------------------------------------------------------

#[tokio::test]
async fn a_new_bot_matches_the_classic_form() {
    let outcome = assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic_page(
                b,
                Method::POST,
                "/account/bots",
                &[
                    ("user[name]", "Robo"),
                    ("user[icon_name]", "robot"),
                    ("user[webhook_url]", "https://example.com/robo"),
                ],
            )
            .await;
        },
        async |b: &mut Browser<'_>, _| {
            let key: api::BotKey = spa(
                b,
                Method::POST,
                "/api/v1/admin/bots",
                json!({
                    "name": "Robo",
                    "iconName": "robot",
                    "webhookUrl": "https://example.com/robo",
                    "avatar": null
                }),
            )
            .await;
            assert_eq!(key.name, "Robo");
            assert!(key.key.starts_with(&format!("{}-", key.id)), "{}", key.key);
            assert!(key.example_command.contains("/rooms/ROOM_ID/"));
        },
    )
    .await;
    let Some(outcome) = outcome else { return };
    assert!(audits(&outcome).contains("agent.create"));
}

#[tokio::test]
async fn a_new_bot_without_a_name_does_what_the_classic_form_does() {
    let statuses = std::sync::Mutex::new(Vec::new());
    assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            let reply = b
                .write(Req::new(Method::POST, "/account/bots").form(&[("user[name]", "")]))
                .await;
            statuses.lock().unwrap().push(reply.status.is_success());
        },
        async |b: &mut Browser<'_>, _| {
            let reply = write(
                b,
                Method::POST,
                "/api/v1/admin/bots",
                json!({"name": "", "iconName": null, "webhookUrl": null, "avatar": null}),
            )
            .await;
            statuses
                .lock()
                .unwrap()
                .push(reply.status == StatusCode::OK);
        },
    )
    .await;
    let statuses = statuses.into_inner().unwrap();
    if let [classic, spa] = statuses[..] {
        assert_eq!(classic, spa, "both save, or neither does");
    }
}

/// The bot, webhook, agent and audit rows a new bot writes.
async fn bot_rows(a: &TestApp) -> [i64; 4] {
    a.db()
        .read(|conn| {
            let count = |table: &str| {
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            };
            Ok([
                count("users")?,
                count("webhooks")?,
                count("agents")?,
                count("audit_logs")?,
            ])
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_bot_with_a_blank_name_is_refused_and_saves_nothing() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let before = bot_rows(&a).await;
    for name in ["", "   ", "\t\n "] {
        let reply = write(
            &mut david,
            Method::POST,
            "/api/v1/admin/bots",
            json!({"name": name, "iconName": null, "webhookUrl": "https://example.com/hook", "avatar": null}),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{name:?}: {}",
            reply.text()
        );
        assert_eq!(error(&reply)["_tag"], "Validation", "{}", reply.text());
        let reply = david
            .write(Req::new(Method::POST, "/account/bots").form(&[("user[name]", name)]))
            .await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY, "{name:?}");
    }
    assert_eq!(bot_rows(&a).await, before, "no half-made bot");
}

#[tokio::test]
async fn a_new_bot_that_fails_part_way_leaves_nothing_behind() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let before = bot_rows(&a).await;
    // The agent is written after the bot and its webhook: refuse it to fail mid-creation.
    a.db()
        .write(|tx| {
            tx.conn().execute_batch(
                "CREATE TRIGGER refuse_agents BEFORE INSERT ON agents BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let reply = write(
        &mut david,
        Method::POST,
        "/api/v1/admin/bots",
        json!({"name": "Robo", "iconName": null, "webhookUrl": "https://example.com/robo", "avatar": null}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", reply.text());
    a.db()
        .write(|tx| {
            tx.conn().execute_batch("DROP TRIGGER refuse_agents")?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(bot_rows(&a).await, before, "the bot and its webhook rolled back");
    let key: api::BotKey = spa(
        &mut david,
        Method::POST,
        "/api/v1/admin/bots",
        json!({"name": "Robo", "iconName": null, "webhookUrl": "https://example.com/robo", "avatar": null}),
    )
    .await;
    assert_eq!(key.name, "Robo");
}

#[tokio::test]
async fn an_edit_matches_the_classic_form() {
    let outcome = assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic(
                b,
                Method::PATCH,
                &format!("/account/bots/{BENDER}"),
                &[
                    ("user[name]", "Bender Bending Rodriguez"),
                    ("user[icon_name]", "robot"),
                    ("user[webhook_url]", "https://example.com/bender2"),
                    ("agent[provider]", "anthropic"),
                    ("agent[runtime]", "claude"),
                    ("agent[description]", "Bends things"),
                    ("agent[daily_message_cap]", "50"),
                    ("agent[daily_board_post_cap]", ""),
                    ("agent[daily_external_action_cap]", "5"),
                ],
            )
            .await;
        },
        async |b: &mut Browser<'_>, _| {
            let change: api::BotChange = spa(
                b,
                Method::PATCH,
                &format!("/api/v1/admin/bots/{BENDER}"),
                json!({
                    "name": "Bender Bending Rodriguez",
                    "iconName": "robot",
                    "webhookUrl": "https://example.com/bender2",
                    "avatar": null,
                    "agent": {
                        "provider": "anthropic",
                        "runtime": "claude",
                        "description": "Bends things",
                        "dailyMessageCap": "50",
                        "dailyBoardPostCap": "",
                        "dailyExternalActionCap": "5"
                    }
                }),
            )
            .await;
            let agent = change.bot.agent.unwrap();
            assert_eq!(agent.daily_message_cap, Some(50));
            assert_eq!(agent.daily_board_post_cap, None);
        },
    )
    .await;
    let Some(outcome) = outcome else { return };
    let audits = audits(&outcome);
    assert!(audits.contains("agent.webhook_url.change"), "{audits}");
    assert!(audits.contains("agent.update"), "{audits}");
}

#[tokio::test]
async fn a_bad_budget_is_refused_as_the_classic_form_refuses_it() {
    assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            let reply = b
                .write(
                    Req::new(Method::PATCH, &format!("/account/bots/{BENDER}")).form(&[
                        ("user[name]", "Bender Bot"),
                        ("agent[daily_message_cap]", "lots"),
                    ]),
                )
                .await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        },
        async |b: &mut Browser<'_>, _| {
            let reply = write(
                b,
                Method::PATCH,
                &format!("/api/v1/admin/bots/{BENDER}"),
                json!({"name": "Bender Bot", "agent": {"dailyMessageCap": "lots"}}),
            )
            .await;
            assert_eq!(
                reply.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{}",
                reply.text()
            );
            let fields = &error(&reply)["fields"];
            assert!(fields["dailyMessageCap"].is_array(), "{fields}");
        },
    )
    .await;
}

#[tokio::test]
async fn removing_a_bot_matches_the_classic_page() {
    assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic(b, Method::DELETE, &format!("/account/bots/{BENDER}"), &[]).await;
        },
        async |b: &mut Browser<'_>, _| {
            let removed: api::BotRemoved = spa(
                b,
                Method::DELETE,
                &format!("/api/v1/admin/bots/{BENDER}"),
                Value::Null,
            )
            .await;
            assert_eq!(removed.id, BENDER);
        },
    )
    .await;
}

#[tokio::test]
async fn the_kill_switch_matches_the_classic_page() {
    assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic(
                b,
                Method::POST,
                &format!("/account/bots/{BENDER}/kill_switch"),
                &[],
            )
            .await;
        },
        async |b: &mut Browser<'_>, _| {
            let change: api::BotChange = spa(
                b,
                Method::POST,
                &format!("/api/v1/admin/bots/{BENDER}/kill_switch"),
                Value::Null,
            )
            .await;
            assert!(change.bot.agent.unwrap().suspended);
            let notice = change.notice.unwrap();
            assert!(notice.starts_with("Agent suspended; "), "{notice}");
        },
    )
    .await;

    // A legacy bot has no agent to suspend.
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let reply = write(
        &mut david,
        Method::POST,
        &format!("/api/v1/admin/bots/{DEPLOY}/kill_switch"),
        Value::Null,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_new_key_matches_the_classic_page() {
    assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic_page(b, Method::PUT, &format!("/account/bots/{BENDER}/key"), &[]).await;
        },
        async |b: &mut Browser<'_>, _| {
            let key: api::BotKey = spa(
                b,
                Method::PUT,
                &format!("/api/v1/admin/bots/{BENDER}/key"),
                Value::Null,
            )
            .await;
            assert_eq!(key.id, BENDER);
        },
    )
    .await;
}

#[tokio::test]
async fn the_signing_secret_matches_the_classic_page() {
    assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic(
                b,
                Method::POST,
                &format!("/account/bots/{BENDER}/webhook_secret"),
                &[],
            )
            .await;
        },
        async |b: &mut Browser<'_>, _| {
            let change: api::BotChange = spa(
                b,
                Method::POST,
                &format!("/api/v1/admin/bots/{BENDER}/webhook_secret"),
                Value::Null,
            )
            .await;
            assert!(change.bot.signing_secret.is_some());
        },
    )
    .await;

    // A legacy bot with no webhook has nothing to sign: the classic alert, nothing written.
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let before = dump(&a).await;
    let reply = write(
        &mut david,
        Method::POST,
        &format!("/api/v1/admin/bots/{DEPLOY}/webhook_secret"),
        Value::Null,
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        error(&reply)["message"],
        "Set a webhook URL before generating a signing secret."
    );
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn a_blank_github_token_is_refused_and_a_disconnect_matches() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let before = dump(&a).await;
    let reply = write(
        &mut david,
        Method::PUT,
        &format!("/api/v1/admin/bots/{BENDER}/github_connection"),
        json!({"accessToken": "  "}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        error(&reply)["fields"]["accessToken"][0],
        "Paste a token to connect GitHub."
    );
    assert_eq!(dump(&a).await, before);

    // Nothing linked: both disconnect without a write.
    assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic(
                b,
                Method::DELETE,
                &format!("/account/bots/{BENDER}/github_connection"),
                &[],
            )
            .await;
        },
        async |b: &mut Browser<'_>, _| {
            let change: api::BotChange = spa(
                b,
                Method::DELETE,
                &format!("/api/v1/admin/bots/{BENDER}/github_connection"),
                Value::Null,
            )
            .await;
            assert_eq!(change.notice.as_deref(), Some("GitHub disconnected."));
        },
    )
    .await;
}

// --- Credentials and grants --------------------------------------------------------------------

#[tokio::test]
async fn opening_a_legacy_bots_credentials_gives_it_an_agent_as_classic_does() {
    let outcome = assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic_read(b, &format!("/account/bots/{DEPLOY}/credentials")).await;
        },
        async |b: &mut Browser<'_>, _| {
            let list: api::CredentialList = parse(
                &b.send(get(&format!("/api/v1/admin/bots/{DEPLOY}/credentials")))
                    .await,
            );
            assert!(list.credentials.is_empty() && list.can_issue);
        },
    )
    .await;
    let Some(outcome) = outcome else { return };
    assert!(audits(&outcome).contains("agent.create"));

    assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic_read(b, &format!("/account/bots/{DEPLOY}/grants")).await;
        },
        async |b: &mut Browser<'_>, _| {
            let list: api::GrantList = parse(
                &b.send(get(&format!("/api/v1/admin/bots/{DEPLOY}/grants")))
                    .await,
            );
            assert!(list.legacy);
            assert_eq!(list.capabilities.len(), 7);
        },
    )
    .await;
}

#[tokio::test]
async fn issuing_and_revoking_credentials_match_the_classic_pages() {
    let outcome = assert_parity(
        nothing,
        async |b: &mut Browser<'_>, _| {
            classic_page(
                b,
                Method::POST,
                &format!("/account/bots/{BENDER}/credentials"),
                &[
                    ("agent_credential[name]", "ci"),
                    ("agent_credential[expires_at]", "2030-01-02T03:04"),
                ],
            )
            .await;
        },
        async |b: &mut Browser<'_>, _| {
            let created: api::CredentialCreated = spa(
                b,
                Method::POST,
                &format!("/api/v1/admin/bots/{BENDER}/credentials"),
                json!({"name": "ci", "expiresAt": "2030-01-02T03:04"}),
            )
            .await;
            assert!(!created.secret.is_empty());
            let credential = &created.credentials.credentials[0];
            assert_eq!(credential.state, api::CredentialState::Active);
            assert_eq!(credential.last_four.len(), 4);
        },
    )
    .await;
    let Some(outcome) = outcome else { return };
    assert!(audits(&outcome).contains("agent.credential.create"));

    assert_parity(
        bender_has_a_credential,
        async |b: &mut Browser<'_>, id: Value| {
            classic(
                b,
                Method::DELETE,
                &format!("/account/bots/{BENDER}/credentials/{id}"),
                &[],
            )
            .await;
        },
        async |b: &mut Browser<'_>, id: Value| {
            let list: api::CredentialList = spa(
                b,
                Method::DELETE,
                &format!("/api/v1/admin/bots/{BENDER}/credentials/{id}"),
                Value::Null,
            )
            .await;
            let revoked = list.credentials.iter().find(|each| json!(each.id) == id);
            assert_eq!(revoked.unwrap().state, api::CredentialState::Revoked);
        },
    )
    .await;
}

#[tokio::test]
async fn a_credential_without_a_name_is_refused() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    // The page's first visit gives nothing here (Bender has an agent), so nothing may change.
    let before = dump(&a).await;
    let reply = write(
        &mut david,
        Method::POST,
        &format!("/api/v1/admin/bots/{BENDER}/credentials"),
        json!({"name": "", "expiresAt": null}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert!(error(&reply)["fields"]["name"].is_array());
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn granting_and_revoking_match_the_classic_pages() {
    assert_parity(
        benders_room,
        async |b: &mut Browser<'_>, room: Value| {
            classic(
                b,
                Method::POST,
                &format!("/account/bots/{BENDER}/grants"),
                &[
                    ("agent_grant[capability]", "post_messages"),
                    ("agent_grant[room_id]", &room.to_string()),
                ],
            )
            .await;
        },
        async |b: &mut Browser<'_>, room: Value| {
            let list: api::GrantList = spa(
                b,
                Method::POST,
                &format!("/api/v1/admin/bots/{BENDER}/grants"),
                json!({"capability": "post_messages", "roomId": room}),
            )
            .await;
            assert_eq!(list.grants.len(), 1);
            assert!(!list.legacy);
        },
    )
    .await;

    // Granting what's already granted changes nothing.
    assert_parity(
        bender_has_a_grant,
        async |b: &mut Browser<'_>, _| {
            classic(
                b,
                Method::POST,
                &format!("/account/bots/{BENDER}/grants"),
                &[
                    ("agent_grant[capability]", "react"),
                    ("agent_grant[room_id]", ""),
                ],
            )
            .await;
        },
        async |b: &mut Browser<'_>, _| {
            let list: api::GrantList = spa(
                b,
                Method::POST,
                &format!("/api/v1/admin/bots/{BENDER}/grants"),
                json!({"capability": "react", "roomId": null}),
            )
            .await;
            assert_eq!(list.grants.len(), 1);
        },
    )
    .await;

    assert_parity(
        bender_has_a_grant,
        async |b: &mut Browser<'_>, id: Value| {
            classic(
                b,
                Method::DELETE,
                &format!("/account/bots/{BENDER}/grants/{id}"),
                &[],
            )
            .await;
        },
        async |b: &mut Browser<'_>, id: Value| {
            let list: api::GrantList = spa(
                b,
                Method::DELETE,
                &format!("/api/v1/admin/bots/{BENDER}/grants/{id}"),
                Value::Null,
            )
            .await;
            assert!(list.grants[0].revoked);
        },
    )
    .await;
}

// --- Authentication and authorization -----------------------------------------------------------

/// A request carrying a bot credential, as an agent sends it.
fn bearer(method: Method, path: &str, secret: &str) -> Req {
    Req::new(method, path)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header("authorization", &format!("Bearer {secret}"))
}

/// David issues Bender a credential and answers its secret.
async fn issue_bender_credential(david: &mut Browser<'_>) -> (i64, String) {
    let created: api::CredentialCreated = spa(
        david,
        Method::POST,
        &format!("/api/v1/admin/bots/{BENDER}/credentials"),
        json!({"name": "agent", "expiresAt": null}),
    )
    .await;
    let id = created
        .credentials
        .credentials
        .iter()
        .map(|each| each.id)
        .max()
        .unwrap();
    (id, created.secret)
}

#[tokio::test]
async fn a_member_cannot_touch_a_bot_they_do_not_own() {
    let Some(a) = app().await else { return };
    kevin_owns_deploy(&a).await;
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let (credential, _) = issue_bender_credential(&mut david).await;
    let grants: api::GrantList = spa(
        &mut david,
        Method::POST,
        &format!("/api/v1/admin/bots/{BENDER}/grants"),
        json!({"capability": "react", "roomId": null}),
    )
    .await;
    let grant = grants.grants[0].id;

    let mut kevin = a.sign_in(KEVIN).await;
    kevin.grant_sudo().await;
    let before = dump(&a).await;
    for (method, path) in [
        (
            Method::POST,
            format!("/api/v1/admin/bots/{BENDER}/kill_switch"),
        ),
        (
            Method::POST,
            format!("/api/v1/admin/bots/{BENDER}/webhook_secret"),
        ),
        (
            Method::DELETE,
            format!("/api/v1/admin/bots/{BENDER}/github_connection"),
        ),
        (
            Method::DELETE,
            format!("/api/v1/admin/bots/{BENDER}/credentials/{credential}"),
        ),
        (
            Method::DELETE,
            format!("/api/v1/admin/bots/{BENDER}/grants/{grant}"),
        ),
        (
            Method::GET,
            format!("/api/v1/admin/bots/{BENDER}/credentials"),
        ),
        (Method::GET, format!("/api/v1/admin/bots/{BENDER}/grants")),
    ] {
        let reply = if method == Method::GET {
            kevin.send(get(&path)).await
        } else {
            write(&mut kevin, method.clone(), &path, Value::Null).await
        };
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(error(&reply)["_tag"], "Forbidden", "{method} {path}");
    }
    assert_eq!(dump(&a).await, before, "nothing changed");
}

#[tokio::test]
async fn signed_out_requests_are_unauthorized() {
    let Some(a) = app().await else { return };
    let mut nobody = a.anonymous();
    let before = dump(&a).await;
    for path in [
        "/api/v1/admin/bots".to_string(),
        format!("/api/v1/admin/bots/{BENDER}"),
        format!("/api/v1/admin/bots/{BENDER}/credentials"),
        format!("/api/v1/admin/bots/{BENDER}/grants"),
    ] {
        let reply = nobody.send(get(&path)).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{path}");
    }
    let reply = nobody
        .send(json_body(
            Method::POST,
            "/api/v1/admin/bots",
            &json!({"name": "Robo"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());
    assert_eq!(dump(&a).await, before, "nothing changed");
}

#[tokio::test]
async fn a_bots_credential_is_not_a_way_into_the_admin_api() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let (_, secret) = issue_bender_credential(&mut david).await;
    // The credential works where agents use it ...
    let events = a
        .anonymous()
        .send(bearer(Method::GET, "/agents/events", &secret))
        .await;
    assert_eq!(events.status, StatusCode::OK, "{}", events.text());

    // ... and nowhere in the admin API, for reads or writes: it authenticates as the bot, and
    // the shared `deny_agent_tokens` before-action refuses it (403, as on every classic page).
    let before = dump(&a).await;
    for (method, path) in [
        (Method::GET, "/api/v1/admin/bots".to_string()),
        (Method::GET, format!("/api/v1/admin/bots/{BENDER}")),
        (
            Method::GET,
            format!("/api/v1/admin/bots/{BENDER}/credentials"),
        ),
        (Method::GET, "/api/v1/admin/people".to_string()),
        (Method::GET, "/api/v1/admin/workspace".to_string()),
        (
            Method::POST,
            format!("/api/v1/admin/bots/{BENDER}/kill_switch"),
        ),
        (Method::PUT, format!("/api/v1/admin/bots/{BENDER}/key")),
    ] {
        let reply = a
            .anonymous()
            .send(bearer(method.clone(), &path, &secret))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::FORBIDDEN,
            "{method} {path}: {}",
            reply.text()
        );
        assert_eq!(error(&reply)["_tag"], "Forbidden", "{method} {path}");
    }
    assert_eq!(dump(&a).await, before, "nothing changed");
}

#[tokio::test]
async fn a_revoked_credential_no_longer_authenticates() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let (id, secret) = issue_bender_credential(&mut david).await;
    let events = a
        .anonymous()
        .send(bearer(Method::GET, "/agents/events", &secret))
        .await;
    assert_eq!(events.status, StatusCode::OK, "{}", events.text());

    let _: api::CredentialList = spa(
        &mut david,
        Method::DELETE,
        &format!("/api/v1/admin/bots/{BENDER}/credentials/{id}"),
        Value::Null,
    )
    .await;
    let events = a
        .anonymous()
        .send(bearer(Method::GET, "/agents/events", &secret))
        .await;
    assert_eq!(events.status, StatusCode::UNAUTHORIZED, "{}", events.text());
}

#[tokio::test]
async fn reads_never_carry_a_key_or_a_credential_secret() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let key: api::BotKey = spa(
        &mut david,
        Method::PUT,
        &format!("/api/v1/admin/bots/{BENDER}/key"),
        Value::Null,
    )
    .await;
    let (_, secret) = issue_bender_credential(&mut david).await;
    let change: api::BotChange = spa(
        &mut david,
        Method::POST,
        &format!("/api/v1/admin/bots/{BENDER}/webhook_secret"),
        Value::Null,
    )
    .await;
    let signing = change.bot.signing_secret.expect("a signing secret");
    let digests: Vec<String> = a
        .db()
        .read(|conn| {
            let mut digests: Vec<String> = conn
                .prepare("SELECT token_digest FROM agent_credentials")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            digests.extend(
                conn.prepare(
                    "SELECT bot_token_digest FROM users WHERE bot_token_digest IS NOT NULL",
                )?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?,
            );
            Ok(digests)
        })
        .await
        .unwrap();
    assert!(!digests.is_empty());

    let reads = [
        "/api/v1/admin/bots".to_string(),
        format!("/api/v1/admin/bots/{BENDER}"),
        format!("/api/v1/admin/bots/{BENDER}/credentials"),
        format!("/api/v1/admin/bots/{BENDER}/grants"),
    ];
    for path in &reads {
        let reply = david.send(get(path)).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
        let raw = reply.text();
        assert!(!raw.contains(&key.key), "{path} carries the bot key");
        assert!(!raw.contains(&secret), "{path} carries a credential secret");
        for digest in &digests {
            assert!(!raw.contains(digest.as_str()), "{path} carries a digest");
        }
        // The edit page shows the signing secret, as the classic one does; nothing else may.
        if !path.ends_with(&format!("/bots/{BENDER}")) {
            assert!(!raw.contains(&signing), "{path} carries the signing secret");
        }
    }
}

#[tokio::test]
async fn a_grant_for_a_room_the_bot_is_not_in_is_refused() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let before = dump(&a).await;
    for room in [0, 999_999_999] {
        let reply = write(
            &mut david,
            Method::POST,
            &format!("/api/v1/admin/bots/{BENDER}/grants"),
            json!({"capability": "react", "roomId": room}),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{room}: {}",
            reply.text()
        );
        assert!(error(&reply)["fields"]["room_id"].is_array());
    }
    assert_eq!(dump(&a).await, before, "nothing changed");
}

const WORKSPACE_AGENTS: &str = "/api/v1/admin/agents";

#[tokio::test]
async fn workspace_agent_setup_and_creation_require_an_admin_and_only_creation_needs_sudo() {
    let Some(a) = app().await else { return };
    let mut member = a.sign_in(KEVIN).await;
    let setup = "/api/v1/admin/agents/new";
    member.grant_sudo().await;
    assert_eq!(member.send(get(setup)).await.status, StatusCode::FORBIDDEN);
    assert_eq!(
        write(
            &mut member,
            Method::POST,
            WORKSPACE_AGENTS,
            json!({"name":"Robot"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    let mut admin = a.sign_in(DAVID).await;
    let response = admin
        .send(get(setup).header("x-forwarded-host", "untrusted.example"))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let choices: api::WorkspaceAgentSetup = parse(&response);
    assert!(choices.mcp_url.is_none());
    let reply = write(
        &mut admin,
        Method::POST,
        WORKSPACE_AGENTS,
        json!({"name":"Robot"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(error(&reply)["_tag"], "SudoRequired");
}

#[tokio::test]
async fn workspace_agent_validation_rolls_back_the_whole_create() {
    let Some(a) = app().await else { return };
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    let before = dump(&a).await;
    for (field, value) in [
        (
            "avatar",
            json!({"name":"Robot","avatar":"invalid-signed-id"}),
        ),
        (
            "botAvatar",
            json!({"name":"Robot","botAvatar":{"type":"cat","color":"#ff8a5c","face":"mouth"}}),
        ),
        (
            "webhookUrl",
            json!({"name":"Robot","webhookUrl":"https://user@example.test/hook"}),
        ),
        ("name", json!({"name":"  "})),
        (
            "capabilities",
            json!({"name":"Robot", "grantScope":"rooms", "roomIds":[HQ], "capabilities":[]}),
        ),
        (
            "capabilities",
            json!({"name":"Robot", "grantScope":"rooms", "roomIds":[HQ], "capabilities":["react","fizzy"]}),
        ),
        ("roomIds", json!({"name":"Robot","roomIds":[-1]})),
        ("roomIds", json!({"name":"Robot","roomIds":[186869642]})),
        (
            "roomIds",
            json!({"name":"Robot","capabilities":["react"],"grantScope":"rooms"}),
        ),
        (
            "capabilities",
            json!({"name":"Robot","capabilities":["unknown"]}),
        ),
        (
            "description",
            json!({"name":"Robot","description":"a".repeat(501)}),
        ),
        ("webhookUrl", json!({"name":"Robot","webhookUrl":"invalid"})),
        (
            "iconName",
            json!({"name":"Robot","iconName":"bogus-icon-000"}),
        ),
        ("expiresAt", json!({"name":"Robot","expiresAt":"yesterday"})),
    ] {
        let reply = write(&mut admin, Method::POST, WORKSPACE_AGENTS, value).await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field}: {}",
            reply.text()
        );
        assert!(
            error(&reply)["fields"][field].is_array(),
            "{field}: {}",
            reply.text()
        );
        assert_eq!(dump(&a).await, before, "rollback for {field}");
    }
}

#[tokio::test]
async fn workspace_agent_room_choices_follow_the_administrators_memberships() {
    let Some(a) = app().await else { return };
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    let private = [ALL_TALK, 699448330, 699448331, 699448332];
    let path = "/api/v1/admin/agents/new";
    let joined: api::WorkspaceAgentSetup = parse(&admin.send(get(path)).await);
    for id in private {
        assert!(
            joined
                .rooms
                .iter()
                .any(|room| room.id == id && room.private && !room.open)
        );
    }
    a.db()
        .write(move |tx| {
            for id in private.into_iter().chain([HQ]) {
                tx.conn().execute(
                    "DELETE FROM memberships WHERE room_id=? AND user_id=?",
                    (id, DAVID),
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let choices: api::WorkspaceAgentSetup = parse(&admin.send(get(path)).await);
    assert!(choices.rooms.iter().any(|room| room.id == HQ && room.open));
    let before = dump(&a).await;
    for id in private.into_iter().chain([-1]) {
        assert!(!choices.rooms.iter().any(|room| room.id == id));
        let reply = write(
            &mut admin,
            Method::POST,
            WORKSPACE_AGENTS,
            json!({"name":"Helper","roomIds":[id], "capabilities":["react"]}),
        )
        .await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            error(&reply)["fields"]["roomIds"],
            json!(["select an available room"])
        );
        assert_eq!(dump(&a).await, before);
    }
}

#[tokio::test]
async fn workspace_agent_demotion_during_body_read_refuses_the_write() {
    use axum::body::Body;
    use campfire_db::models::user::Role;
    use tower::ServiceExt;

    let Some(a) = app().await else { return };
    let a = std::sync::Arc::new(a);
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    let csrf = admin.authenticity_token().await;
    let pending = a.clone();
    let (snapshot, after_demotion) = tokio::sync::oneshot::channel();
    let body = Body::from_stream(futures_util::stream::once(async move {
        pending
            .db()
            .write(|tx| {
                tx.conn()
                    .execute("UPDATE users SET role=? WHERE id=?", (Role::Member, DAVID))?;
                Ok(())
            })
            .await
            .unwrap();
        snapshot.send(dump(&pending).await).unwrap();
        Ok::<_, std::io::Error>(bytes::Bytes::from_static(
            br#"{"name":"Robot","capabilities":["react"]}"#,
        ))
    }));
    let request = axum::http::Request::post(WORKSPACE_AGENTS)
        .header("host", "campfire.test")
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header("cookie", admin.cookie_header())
        .header(campfire_kit::csrf::HEADER, csrf)
        .body(body)
        .unwrap();
    let response = a.booted.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let before = after_demotion.await.unwrap();
    let after = dump(&a).await;
    for (table, rows) in before.as_object().unwrap() {
        assert!(&after[table] == rows, "{table} changed after demotion");
    }
}

#[tokio::test]
async fn workspace_agent_default_membership_failure_rolls_back_creation() {
    let Some(a) = app().await else { return };
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    a.db()
        .write(|tx| {
            tx.conn().execute_batch(
                "CREATE TEMP TRIGGER fail_membership BEFORE INSERT ON memberships
                 BEGIN SELECT RAISE(ABORT, 'forced membership failure'); END",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let before = dump(&a).await;
    let reply = write(
        &mut admin,
        Method::POST,
        WORKSPACE_AGENTS,
        json!({"name":"Robot","capabilities":["react"]}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn workspace_agent_creation_grants_selected_rooms_and_issues_secrets_once() {
    use crate::controllers::presenters::test_support::SEED_NOW;
    let clock = std::sync::Arc::new(campfire_kit::clock::FrozenClock::new(
        SEED_NOW.parse().unwrap(),
    ));
    let Some(a) = TestApp::boot_seed_with_env(
        "default",
        clock,
        &[("APP_URL", "https://agents.example.test")],
    )
    .await
    else {
        return;
    };
    let a = a.without_job_runner().await;
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    const BOARD: i64 = 699448332;
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE rooms SET deleted_at=? WHERE id=699448328",
                [tx.now()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let setup: api::WorkspaceAgentSetup = parse(&admin.send(get("/api/v1/admin/agents/new")).await);
    assert_eq!(
        setup.mcp_url.as_deref(),
        Some("https://agents.example.test/agents/mcp")
    );
    assert!(
        setup
            .rooms
            .iter()
            .any(|r| r.id == BOARD && r.private && !r.open)
    );
    assert!(
        setup
            .rooms
            .iter()
            .all(|r| r.id != 699448328 && r.id != 186869642)
    );
    assert!(
        setup
            .rooms
            .windows(2)
            .all(|r| (r[0].name.to_lowercase(), r[0].id) < (r[1].name.to_lowercase(), r[1].id))
    );
    let before = dump(&a).await;
    let refused = write(
        &mut admin,
        Method::POST,
        WORKSPACE_AGENTS,
        json!({"name":"Deleted room","roomIds":[699448328]}),
    )
    .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(error(&refused)["fields"]["roomIds"].is_array());
    assert_eq!(dump(&a).await, before);

    let render = super::admin_tests::owned_upload(&a, "agent.png", DAVID).await;
    let input = json!({
        "avatar": render,
        "botAvatar": {"type":"cat","color":"#ff8a5c","face":"mouth","accessory":null},
        "webhookUrl":"https://example.test/hook",
        "name": "Robot",
        "provider": "  vendor ",
        "description":"  Room assistant  ",
        "runtime": " ",
        "roomIds": [BOARD, ALL_TALK, BOARD],
        "capabilities": ["read_messages", "dm_anyone", "read_messages"],
        "grantScope": "rooms",
        "tokenName": " ",
        "expiresAt": "never"
    });
    let reply = write(&mut admin, Method::POST, WORKSPACE_AGENTS, input).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    let created: api::WorkspaceAgentCreated = parse(&reply);
    assert!(created.bot_key.is_none());
    assert_eq!(created.mcp_url, setup.mcp_url);
    let token = created.secret.unwrap();
    let credential = created.credential.unwrap();
    assert_eq!(credential.name, "Primary token");
    assert!(credential.expires_at.is_none());
    let bot_id = created.bot_id;
    let agent_id = created.agent_id;
    let bot: api::Bot = parse(
        &admin
            .send(get(&format!("/api/v1/admin/bots/{bot_id}")))
            .await,
    );
    assert!(bot.avatar_attached);
    assert_eq!(bot.bot_avatar.unwrap().kind, api::BotAvatarType::Cat);
    assert_eq!(
        bot.webhook_url.as_deref(),
        Some("https://example.test/hook")
    );
    a.db()
        .read(move |conn| {
            let agent = campfire_db::Agent::find(conn, agent_id)?.unwrap();
            assert_eq!(agent.provider.as_deref(), Some("vendor"));
            assert_eq!(agent.description.as_deref(), Some("Room assistant"));
            assert!(!campfire_db::models::agent_access::capability_for_agent(conn,agent_id,"read_messages",Some(HQ))?);
            assert!(agent.runtime.is_none());
            assert_eq!(agent.owner_id, Some(DAVID));

            let grants = campfire_db::AgentGrant::effective_for_agent(conn, agent_id)?;
            assert_eq!(grants.len(), 3);
            assert!(grants.iter().any(|g| g.capability == "dm_anyone" && g.room_id.is_none()));
            let memberships = campfire_db::Membership::for_user(conn, bot_id)?;
            for room in [BOARD, ALL_TALK] {
                assert!(grants.iter().any(|g| g.room_id == Some(room) && g.capability == "read_messages"));
                assert!(memberships.iter().any(|m| m.room_id == room));
            }
            let mut expected = vec![
                ("agent.create", "Agent", agent.id),
                ("agent.credential.create", "AgentCredential", credential.id),
            ];
            expected.extend(grants.iter().map(|g| ("agent.grant.create", "AgentGrant", g.id)));
            for (action, kind, id) in expected {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM audit_logs WHERE action=? AND target_type=? AND target_id=? AND actor_id=?",
                    (action, kind, id, DAVID),
                    |row| row.get(0),
                )?;
                assert_eq!(count, 1, "{action}");
            }
            let last_four: String = conn.query_row(
                "SELECT json_extract(details, '$.last_four') FROM audit_logs WHERE action='agent.credential.create' AND target_type='AgentCredential' AND target_id=?",
                [credential.id], |row| row.get(0),
            )?;
            assert_eq!(last_four, credential.last_four);
            Ok(())
        })
        .await
        .unwrap();
    let mcp = a
        .anonymous()
        .send(
            Req::new(Method::POST, "/agents/mcp")
                .header("authorization", &format!("Bearer {token}"))
                .json_body(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})),
        )
        .await;
    assert_eq!(mcp.status, StatusCode::OK, "{}", mcp.text());
    assert!(parse::<Value>(&mcp)["result"]["tools"].is_array());
    for path in [
        "/api/v1/agents".into(),
        format!("/api/v1/agents/{agent_id}"),
        format!("/api/v1/admin/bots/{bot_id}/credentials"),
        "/api/v1/admin/agents/new".into(),
    ] {
        let reply = admin.send(get(&path)).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(
            !reply.text().contains(&token),
            "credential leaked by {path}"
        );
    }
    let reply = write(
        &mut admin,
        Method::POST,
        WORKSPACE_AGENTS,
        json!({"name":"Legacy","issueToken":false,"includeBotKey":true}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED);
    let legacy: api::WorkspaceAgentCreated = parse(&reply);
    assert!(legacy.credential.is_none() && legacy.secret.is_none());
    let key = legacy.bot_key.unwrap().key;
    let list = admin
        .send(get(&format!("/api/v1/admin/bots/{}/grants", legacy.bot_id)))
        .await;
    assert!(parse::<api::GrantList>(&list).legacy);
    assert!(
        !admin
            .send(get(&format!("/api/v1/admin/bots/{}", legacy.bot_id)))
            .await
            .text()
            .contains(&key)
    );
}

#[tokio::test]
async fn workspace_agent_global_grants_need_no_selected_room() {
    let Some(a) = app().await else { return };
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    for (scope, capability) in [("rooms", "dm_anyone"), ("workspace", "react")] {
        let reply = write(
            &mut admin, Method::POST, WORKSPACE_AGENTS,
            json!({"name":"Helper","grantScope":scope,"capabilities":[capability],"issueToken":false}),
        ).await;
        assert_eq!(reply.status, StatusCode::CREATED);
        let agent = parse::<api::WorkspaceAgentCreated>(&reply).agent_id;
        a.db()
            .read(move |conn| {
                let grants = campfire_db::AgentGrant::effective_for_agent(conn, agent)?;
                assert_eq!(grants.len(), 1);
                assert_eq!(grants[0].capability, capability);
                assert_eq!(grants[0].room_id, None);
                Ok(())
            })
            .await
            .unwrap();
    }
}
