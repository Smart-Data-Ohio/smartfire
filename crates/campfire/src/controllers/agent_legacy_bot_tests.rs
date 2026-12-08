//! Pinned legacy-bot HTTP bytes and actual after-commit webhook/ledger jobs.
use super::agent_http_tests::{AGENT, setup};
use super::presenters::test_support::Req;
use campfire_db::{Message, NewMessage, User};
use campfire_kit::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
const LEGACY: i64 = 1901100001;
const RECEIVER: i64 = 1901100002;
const BENDER: i64 = 394959859;
const ROOM: i64 = 486777696;
const BASE: i64 = 1901100100;
async fn fixture(case: &Value) -> super::presenters::test_support::TestApp {
    let app = setup().await.without_job_runner().await;
    let config = case["setup"].clone();
    app.db().write(move |tx| {
        tx.conn().execute("UPDATE sqlite_sequence SET seq=1901100000 WHERE name='users'", [])?;
        let legacy=User::create_bot(tx,"Legacy Poster",Some("https://example.test/legacy-poster"))?;
        let receiver=User::create_bot(tx,"Legacy Receiver",if config["no_webhook"]==true {None}else{Some("https://example.test/legacy-receiver")})?;
        assert_eq!((legacy.id,receiver.id),(LEGACY,RECEIVER));
        for (id,token) in [(LEGACY,"LegacyToken1"),(RECEIVER,"ReceiverToken1")] {
            tx.conn().execute("UPDATE users SET bot_token_digest=? WHERE id=?",rusqlite::params![format!("{:x}",Sha256::digest(token)),id])?;
        }
        tx.conn().execute("UPDATE agents SET owner_id=127326141,daily_message_cap=NULL WHERE id=?",[AGENT])?;
        tx.conn().execute("UPDATE rooms SET type=? WHERE id=?",rusqlite::params![if config["direct"]==true {"Rooms::Direct"} else{"Rooms::Closed"},ROOM])?;
        tx.conn().execute("UPDATE users SET status=? WHERE id=?",rusqlite::params![if config["inactive"]==true {1}else{0},RECEIVER])?;
        campfire_db::Room::find(tx.conn(),ROOM)?.grant_to(tx,&[LEGACY,RECEIVER])?;
        if config["remove_receiver"]==true {tx.conn().execute("DELETE FROM memberships WHERE room_id=? AND user_id=?",[ROOM,RECEIVER])?;}
        if config["remove_sender"]==true {tx.conn().execute("DELETE FROM memberships WHERE room_id=? AND user_id=?",[ROOM,LEGACY])?;}
        if config["revoke_receiver"]==true {campfire_db::AgentGrant::create(tx,campfire_db::NewGrant{agent_id:AGENT,capability:"react".into(),granted_by_id:127326141,..Default::default()})?;}
        tx.conn().execute("UPDATE sqlite_sequence SET seq=? WHERE name='messages'",[BASE-1])?;
        let mut starter=Message::create(tx,NewMessage{room_id:ROOM,creator_id:if config["other_creator"]==true || config["agent_sender"]==true {BENDER}else{LEGACY},markdown_source:Some("Starter".into()),client_message_id:Some("legacy-starter".into()),..Default::default()})?;
        assert_eq!(starter.id,BASE);
        if config["board"]==true {tx.conn().execute("UPDATE rooms SET type='Rooms::Board' WHERE id=?",[ROOM])?;}
        if let Some(id)=config["attachment_old"].as_i64(){starter.replace_attachment(tx,Some(id))?;}
        if config["system"]==true {tx.conn().execute("UPDATE messages SET system_note=1 WHERE id=?",[BASE])?;}
        tx.conn().execute("DELETE FROM agent_events WHERE agent_id=?",[AGENT])?;
        if let Some(hop)=config["hop"].as_i64() {
            tx.conn().execute("INSERT INTO agent_events(id,agent_id,event_type,outcome,actor_id,room_id,message_id,chain_id,metadata,hop,created_at) VALUES(1901100200,?,'mention','delivered',127326141,?,?,'legacy-http-chain',?,?,?)",rusqlite::params![AGENT,ROOM,BASE,json!({"hop":hop}),hop,tx.now()])?;
        }
        if let Some(cap)=config["budget_cap"].as_i64(){tx.conn().execute("UPDATE agents SET daily_message_cap=? WHERE id=?",[cap,AGENT])?;}
        tx.conn().execute("UPDATE sqlite_sequence SET seq=1901100200 WHERE name='agent_events'", [])?;
        Ok(())
    }).await.unwrap();
    // Clear fixture jobs only after their real after-commit handlers have completed.
    app.db()
        .write(|tx| {
            tx.conn().execute("DELETE FROM background_jobs", [])?;
            Ok(())
        })
        .await
        .unwrap();
    app
}
async fn check(case: &Value) {
    let app = fixture(case).await;
    let sender = if case["setup"]["agent_sender"] == true {
        BENDER
    } else {
        LEGACY
    };
    let key = if case["setup"]["reply"] == true {
        rails_compat::verifiers::bot_reply::token_for(
            &app.booted.app.secrets,
            sender,
            ROOM,
            app.booted.app.clock.now(),
        )
    } else {
        format!(
            "{sender}-{}",
            if sender == BENDER {
                "BenderToken1"
            } else {
                "LegacyToken1"
            }
        )
    };
    let path = case["path"].as_str().unwrap().replace("{key}", &key);
    let request = || {
        let req = Req::new(
            Method::from_bytes(case["method"].as_str().unwrap().to_uppercase().as_bytes()).unwrap(),
            &path,
        )
        .header("accept", "application/json")
        .header(
            "content-type",
            if case["setup"]["attachment_kind"].is_string()
                && case["setup"]["attachment_kind"] != "body"
            {
                "application/json"
            } else {
                "text/plain"
            },
        );
        if let Some(body) = case["body"].as_str() {
            req.body(body)
        } else {
            req
        }
    };
    let count = |conn: &campfire_db::Connection| {
        conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .map_err(Into::into)
    };
    let before = app.db().read(count).await.unwrap();
    for _ in 0..case["setup"]["repeat"].as_u64().unwrap_or(0) {
        app.anonymous().send(request()).await;
    }
    let reply = app.anonymous().send(request()).await;
    let name = case["name"].as_str().unwrap();
    assert_eq!(
        reply.status.as_u16(),
        case["status"].as_u64().unwrap() as u16,
        "{name}: {}",
        reply.text()
    );
    assert_eq!(
        reply.text(),
        case["response_body"].as_str().unwrap(),
        "{name}: raw response bytes"
    );
    for (header, expected) in case["response_headers"].as_object().unwrap() {
        assert_eq!(reply.header(header), expected.as_str(), "{name}: {header}");
    }
    let rich_text = app.db().env().rich_text.clone();
    let (after,state,events,jobs)=app.db().read(move|conn| {
        let mut state=vec![];
        let ids=conn.prepare("SELECT id FROM messages WHERE id>=? ORDER BY id")?.query_map([BASE],|r|r.get::<_,i64>(0))?.collect::<Result<Vec<_>,_>>()?;
        for id in ids {let m=Message::find(conn,id)?;state.push(json!({"id":m.id,"creator_id":m.creator_id,"markdown_source":m.markdown_source,"plain_text":m.plain_text_body(conn,&*rich_text)?,"attachment_blob_id":campfire_storage::Blob::attached(conn,"Message",m.id,"attachment").map_err(|e|campfire_db::Error::Other(e.to_string()))?.map(|b|b.id)}));}
        let events=campfire_db::models::agent_delivery::AgentEvent::for_agent(conn,AGENT)?.into_iter().filter(|e|e.id>1901100200).map(|e|json!({"id":e.id,"agent_id":e.agent_id,"room_id":e.room_id,"message_id":e.message_id,"actor_id":e.actor_id,"event_type":e.event_type,"outcome":e.outcome,"hop":e.hop(),"detail":e.detail})).collect::<Vec<_>>();
        let jobs=conn.prepare("SELECT job_class,arguments FROM background_jobs WHERE job_class IN ('Bot::WebhookJob','Agent::DeliveryJob','ActiveStorage::AnalyzeJob','ActiveStorage::PurgeJob') ORDER BY id")?.query_map([],|r| {
            let class:String=r.get(0)?;let args:Value=r.get(1)?;
            Ok(if class=="Bot::WebhookJob" {json!({"class":class,"bot_id":args["bot_id"],"message_id":args["message_id"]})}else if class=="Agent::DeliveryJob" {json!({"class":class,"event_id":args["event_id"]})}else{json!({"class":class,"blob_id":args["blob_id"]})})
        })?.collect::<Result<Vec<_>,_>>()?;
        Ok((count(conn)?,json!(state),json!(events),json!(jobs)))
    }).await.unwrap();
    assert_eq!(
        after - before,
        case["delta"].as_i64().unwrap(),
        "{name}: row delta"
    );
    assert_eq!(state, case["state"], "{name}: persisted messages");
    assert_eq!(events, case["events"], "{name}: ledger");
    assert_eq!(jobs, case["jobs"], "{name}: durable jobs");
    eprintln!("WS11-api legacy bot case {name}: 1 passed; 0 failed");
}
async fn group(fanout: bool) {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../vectors/agent_legacy_bot_http.json"
    ))
    .unwrap();
    for case in vectors["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["name"].as_str().unwrap().starts_with("fanout_") == fanout)
    {
        check(case).await;
    }
}
#[tokio::test]
async fn agent_legacy_bot_http_bytes() {
    group(false).await;
}
#[tokio::test]
async fn agent_legacy_bot_fanout_http() {
    group(true).await;
}

async fn concurrent(replay: bool) {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../vectors/agent_legacy_bot_http.json"
    ))
    .unwrap();
    let case = |name: &str| {
        vectors["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()
    };
    let first = case(if replay {
        "race_replay"
    } else {
        "race_budget_first"
    });
    let app = fixture(first).await;
    let path = first["path"]
        .as_str()
        .unwrap()
        .replace("{key}", "394959859-BenderToken1");
    let request = || {
        Req::new(Method::POST, &path)
            .header("accept", "application/json")
            .header("content-type", "text/plain")
            .body("Race")
    };
    let mut left = app.anonymous();
    let mut right = app.anonymous();
    let (left, right) = tokio::join!(left.send(request()), right.send(request()));
    let mut responses = [left, right];
    responses.sort_by_key(|reply| reply.status.as_u16());
    for (i, reply) in responses.iter().enumerate() {
        let expected = if replay || i == 0 {
            first
        } else {
            case("race_budget_overflow")
        };
        assert_eq!(
            reply.status.as_u16(),
            expected["status"].as_u64().unwrap() as u16,
            "concurrent posting: {}",
            reply.text()
        );
        assert_eq!(
            reply.text(),
            expected["response_body"].as_str().unwrap(),
            "concurrent posting: raw Rails bytes"
        );
        for (header, value) in expected["response_headers"].as_object().unwrap() {
            assert_eq!(
                reply.header(header),
                value.as_str(),
                "concurrent posting: {header}"
            );
        }
    }
    let state = app
        .db()
        .read(|conn| {
            let messages: i64 =
                conn.query_row("SELECT COUNT(*) FROM messages WHERE id>?", [BASE], |r| {
                    r.get(0)
                })?;
            let posted: i64 = conn.query_row(
                "SELECT COUNT(*) FROM agent_events WHERE agent_id=? AND event_type='posted'",
                [AGENT],
                |r| r.get(0),
            )?;
            let pushes: i64 = conn.query_row(
                "SELECT COUNT(*) FROM background_jobs WHERE job_class='Room::PushMessageJob'",
                [],
                |r| r.get(0),
            )?;
            let notices: i64 = conn.query_row(
                "SELECT COUNT(*) FROM agent_budget_notices WHERE agent_id=? AND cap='messages'",
                [AGENT],
                |r| r.get(0),
            )?;
            Ok((messages, posted, pushes, notices))
        })
        .await
        .unwrap();
    assert_eq!(
        state,
        (1, 1, 1, if replay { 0 } else { 1 }),
        "concurrent posting must save/deliver once and atomically enforce the cap"
    );
}
#[tokio::test]
async fn agent_concurrent_bot_budget() {
    concurrent(false).await;
}
#[tokio::test]
async fn agent_concurrent_bot_replay() {
    concurrent(true).await;
}

#[tokio::test]
async fn swarm_legacy_bot_guards_sync_replies_and_agent_webhooks_on_managed_boards() {
    use super::presenters::test_support::{ALL_TALK, DAVID};
    use crate::integrations::test_support::{
        FakeResolver, FakeServer, MappingDialer, Route, network,
    };
    use campfire_db::models::{
        agent_delivery as delivery,
        swarm::{SwarmError, boards},
    };
    use campfire_db::{
        AgentGrant, Boost, ChannelThread, NewChannelThread, NewGrant, Room, RoomType,
    };
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};

    let app = setup().await.without_job_runner().await;
    let server = FakeServer::start(vec![
        Route::new("POST", "*", "/hook", 200)
            .header("Content-Type", "text/plain")
            .body("Unmonitored sync reply"),
    ])
    .await;
    let net = network(
        Arc::new(FakeResolver::new([("bots.example", vec!["93.184.216.34"])])),
        Arc::new(MappingDialer {
            public: HashSet::from(["93.184.216.34".parse().unwrap()]),
            to: server.addr,
            dialed: Mutex::new(vec![]),
        }),
    );

    let (legacy_bot_id, board, root_msg_id, existing_boost, post_id, trigger_msg, managed_event_1) =
        app.db()
            .write_durable(|tx| {
                let legacy =
                    User::create_bot(tx, "Swarm Legacy Bot", Some("http://bots.example:8080/hook"))?;
                tx.conn().execute(
                    "UPDATE users SET bot_token_digest=? WHERE id=?",
                    rusqlite::params![format!("{:x}", Sha256::digest("SwarmLegacyToken1")), legacy.id],
                )?;
                tx.conn().execute(
                    "DELETE FROM webhooks WHERE user_id=?",
                    [BENDER],
                )?;
                tx.conn().execute(
                    "INSERT INTO webhooks(user_id,url,created_at,updated_at) VALUES(?,'http://bots.example:8080/hook',?,?)",
                    rusqlite::params![BENDER, tx.now(), tx.now()],
                )?;
                let board = Room::create_for(
                    tx,
                    RoomType::Closed,
                    Some("Managed Legacy Guard Board"),
                    DAVID,
                    &[DAVID, BENDER, legacy.id],
                )?
                .id;
                let root_msg_id = Message::create(
                    tx,
                    NewMessage {
                        room_id: board,
                        creator_id: legacy.id,
                        markdown_source: Some("Pre-managed bot message".into()),
                        ..Default::default()
                    },
                )?
                .id;
                let existing_boost = Boost::create(tx, root_msg_id, legacy.id, "👍")?.id;
                tx.conn()
                    .execute("UPDATE rooms SET type='Rooms::Board' WHERE id=?", [board])?;
                for capability in ["read_messages", "post_messages", "react"] {
                    AgentGrant::create(
                        tx,
                        NewGrant {
                            agent_id: AGENT,
                            room_id: None,
                            capability: capability.into(),
                            granted_by_id: DAVID,
                            ..Default::default()
                        },
                    )?;
                }
                boards::set_enabled(tx, board, DAVID, true)?;
                boards::set_enrolled(tx, board, AGENT, DAVID, true)?;
                let post_id = ChannelThread::create_board_post(
                    tx,
                    NewChannelThread {
                        room_id: board,
                        creator_id: DAVID,
                        name: Some("Managed webhook post".into()),
                        work_status: Some("planned".into()),
                        ..Default::default()
                    },
                    Some("Initial post".into()),
                )?
                .id;
                tx.conn()
                    .execute("DELETE FROM agent_events WHERE agent_id=?", [AGENT])?;
                let trigger_msg = Message::create(
                    tx,
                    NewMessage {
                        room_id: board,
                        thread_id: Some(post_id),
                        creator_id: DAVID,
                        markdown_source: Some("Ping @[Bender Bot] webhook 1".into()),
                        ..Default::default()
                    },
                )?;
                let managed_event_1: i64 = tx.conn().query_row(
                    "SELECT id FROM agent_events WHERE agent_id=? AND message_id=? AND event_type='mention'",
                    rusqlite::params![AGENT, trigger_msg.id],
                    |r| r.get(0),
                )?;
                delivery::perform_delivery(tx, managed_event_1)?;
                Ok((
                    legacy.id,
                    board,
                    root_msg_id,
                    existing_boost,
                    post_id,
                    trigger_msg,
                    managed_event_1,
                ))
            })
            .await
            .unwrap();

    let legacy_key = format!("{legacy_bot_id}-SwarmLegacyToken1");
    let reply_token = rails_compat::verifiers::bot_reply::token_for(
        &app.booted.app.secrets,
        legacy_bot_id,
        board,
        app.booted.app.clock.now(),
    );

    // All four messages/by_bots methods reject managed boards with 403 and zero mutations.
    for (method, path, body) in [
        (
            Method::GET,
            format!("/rooms/{board}/{legacy_key}/messages"),
            None,
        ),
        (
            Method::POST,
            format!("/rooms/{board}/{legacy_key}/messages"),
            Some("Disallowed bot create"),
        ),
        (
            Method::POST,
            format!("/rooms/{board}/{reply_token}/messages"),
            Some("Disallowed bot reply token create"),
        ),
        (
            Method::PATCH,
            format!("/rooms/{board}/{legacy_key}/messages/{root_msg_id}"),
            Some("Disallowed bot edit"),
        ),
        (
            Method::DELETE,
            format!("/rooms/{board}/{legacy_key}/messages/{root_msg_id}"),
            None,
        ),
    ] {
        let mut req = Req::new(method, &path)
            .header("accept", "application/json")
            .header("content-type", "text/plain");
        if let Some(text) = body {
            req = req.body(text);
        }
        let reply = app.anonymous().send(req).await;
        assert_eq!(reply.status.as_u16(), 403, "{path}: {}", reply.text());
        assert_eq!(reply.json()["error"], "forbidden", "{path}");
    }

    // Both messages/boosts/by_bots methods reject managed boards with 403 and zero mutations.
    let boost_create = app
        .anonymous()
        .send(
            Req::new(
                Method::POST,
                &format!("/rooms/{board}/{legacy_key}/messages/{root_msg_id}/boosts"),
            )
            .header("accept", "application/json")
            .header("content-type", "text/plain")
            .body("🔥"),
        )
        .await;
    assert_eq!(boost_create.status.as_u16(), 403, "{}", boost_create.text());
    assert_eq!(boost_create.json()["error"], "forbidden");
    let boost_destroy = app
        .anonymous()
        .send(
            Req::new(
                Method::DELETE,
                &format!(
                    "/rooms/{board}/{legacy_key}/messages/{root_msg_id}/boosts/{existing_boost}"
                ),
            )
            .header("accept", "application/json"),
        )
        .await;
    assert_eq!(
        boost_destroy.status.as_u16(),
        403,
        "{}",
        boost_destroy.text()
    );
    assert_eq!(boost_destroy.json()["error"], "forbidden");

    let (root_exists, boost_count): (bool, i64) = app
        .db()
        .read(move |conn| {
            Ok((
                Message::find_by_id(conn, root_msg_id)?.is_some(),
                conn.query_row(
                    "SELECT COUNT(*) FROM boosts WHERE message_id=?",
                    [root_msg_id],
                    |r| r.get(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert!(root_exists, "rejected destroy must keep the message");
    assert_eq!(
        boost_count, 1,
        "rejected boost writes must keep only the original boost"
    );

    // create_reply_for_event rejects managed boards inside the write transaction.
    let sync_result = app
        .db()
        .write(move |tx| {
            let reply = crate::jobs::integrations::create_reply(
                tx,
                Some(&trigger_msg),
                NewMessage {
                    room_id: board,
                    creator_id: BENDER,
                    body: Some("Disallowed sync reply".into()),
                    ..Default::default()
                },
            );
            assert!(matches!(
                reply,
                Err(campfire_db::Error::Swarm(SwarmError::Forbidden))
            ));
            Ok(())
        })
        .await;
    assert!(sync_result.is_ok());

    // Legacy Bot::WebhookJob never delivers managed board messages.
    crate::jobs::integrations::deliver_webhook_with_network(
        &app.booted.app,
        crate::queue::WebhookJob {
            bot_id: legacy_bot_id,
            message_id: root_msg_id,
        },
        &net,
    )
    .await
    .unwrap();
    assert!(
        server.received().is_empty(),
        "legacy Bot::WebhookJob must not post managed board content"
    );

    // Enrolled Agent::EventWebhookJob admits exact outbound body before HTTP POST,
    // delivers once, and blocks the synchronous reply on the managed board.
    let before_messages: i64 = app
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE room_id=?",
                [board],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    crate::jobs::agent_jobs::post_with_network(
        &app.booted.app,
        delivery::EventWebhookJob {
            event_id: managed_event_1,
            attempt: Some(0),
        },
        &net,
    )
    .await
    .unwrap();
    let received = server.received();
    assert_eq!(received.len(), 1);
    let sent_body = String::from_utf8(received[0].body.clone()).unwrap();
    let stored: (String, String) = app
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT e.source_kind, p.body
                 FROM agent_exposures e
                 JOIN swarm_items i ON i.id = e.source_id
                 JOIN swarm_item_payloads p ON p.item_id = i.id
                 WHERE e.agent_id = ?1 AND i.source_kind = 'event' AND i.source_id = ?2
                 ORDER BY e.seq DESC LIMIT 1",
                rusqlite::params![AGENT, format!("webhook:event:{managed_event_1}")],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(stored, ("webhook".into(), sent_body));
    let after_messages: i64 = app
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE room_id=?",
                [board],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(
        after_messages, before_messages,
        "synchronous webhook reply must be rejected on managed boards"
    );

    // Admission failure fails closed before outbound HTTP POST.
    let managed_event_2 = app
        .db()
        .write(move |tx| {
            let msg = Message::create(
                tx,
                NewMessage {
                    room_id: board,
                    thread_id: Some(post_id),
                    creator_id: DAVID,
                    markdown_source: Some("Ping @[Bender Bot] webhook 2".into()),
                    ..Default::default()
                },
            )?;
            let id: i64 = tx.conn().query_row(
                "SELECT id FROM agent_events WHERE agent_id=? AND message_id=? AND event_type='mention'",
                rusqlite::params![AGENT, msg.id],
                |r| r.get(0),
            )?;
            delivery::perform_delivery(tx, id)?;
            tx.conn().execute_batch(
                "CREATE TRIGGER fail_webhook_exposure BEFORE INSERT ON agent_exposures
                 BEGIN SELECT RAISE(ABORT, 'webhook admission failed'); END;",
            )?;
            Ok(id)
        })
        .await
        .unwrap();
    crate::jobs::agent_jobs::post_with_network(
        &app.booted.app,
        delivery::EventWebhookJob {
            event_id: managed_event_2,
            attempt: Some(0),
        },
        &net,
    )
    .await
    .unwrap();
    assert_eq!(
        server.received().len(),
        1,
        "admission error must prevent outbound webhook POST"
    );
    let after_fail = app
        .db()
        .read(move |conn| delivery::AgentEvent::find(conn, managed_event_2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_fail.webhook_status, "pending");

    // Revoking enrollment fails closed permanently with zero outbound HTTP POSTs.
    app.db()
        .write_durable(move |tx| {
            tx.conn()
                .execute_batch("DROP TRIGGER fail_webhook_exposure;")?;
            boards::set_enrolled(tx, board, AGENT, DAVID, false)
        })
        .await
        .unwrap();
    crate::jobs::agent_jobs::post_with_network(
        &app.booted.app,
        delivery::EventWebhookJob {
            event_id: managed_event_2,
            attempt: Some(after_fail.webhook_attempts),
        },
        &net,
    )
    .await
    .unwrap();
    assert_eq!(
        server.received().len(),
        1,
        "non-enrolled agent must never receive managed board webhook POST"
    );
    let after_revoke = app
        .db()
        .read(move |conn| delivery::AgentEvent::find(conn, managed_event_2))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_revoke.webhook_status, "failed");

    // Unmanaged room webhooks keep working with zero swarm exposures.
    let unmanaged_event = app
        .db()
        .write(|tx| {
            Room::find(tx.conn(), ALL_TALK)?.grant_to(tx, &[BENDER])?;
            let msg = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    markdown_source: Some("Ping @[Bender Bot] unmanaged".into()),
                    ..Default::default()
                },
            )?;
            let id: i64 = tx.conn().query_row(
                "SELECT id FROM agent_events WHERE agent_id=? AND message_id=? AND event_type='mention'",
                rusqlite::params![AGENT, msg.id],
                |r| r.get(0),
            )?;
            delivery::perform_delivery(tx, id)?;
            Ok(id)
        })
        .await
        .unwrap();
    crate::jobs::agent_jobs::post_with_network(
        &app.booted.app,
        delivery::EventWebhookJob {
            event_id: unmanaged_event,
            attempt: Some(0),
        },
        &net,
    )
    .await
    .unwrap();
    assert_eq!(server.received().len(), 2);
    let unmanaged_items: i64 = app
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM swarm_items WHERE room_id=?",
                [ALL_TALK],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(unmanaged_items, 0);
}
