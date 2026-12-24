use super::agent_http_tests::{AGENT, SECRET, setup};
use super::presenters::test_support::{
    ALL_TALK, BENDER, BENDER_KEY, DAVID, JASON, Reply, Req, TestApp,
};
use campfire_db::models::{
    agent_delivery::{self as delivery, AgentEvent, NewEvent},
    agent_event_access as events,
};
use campfire_db::{AgentGrant, ChannelThread, NewChannelThread, NewGrant, Room};
use campfire_kit::Method;
use rusqlite::params;
use serde_json::{Value, json};
const DESIGNERS: i64 = 654632876;

async fn personal() -> TestApp {
    let a = setup().await.without_job_runner().await;
    a.db()
        .write(|tx| {
            tx.conn()
                .execute("DELETE FROM agent_events WHERE agent_id=?", [AGENT])?;
            tx.conn().execute(
                "UPDATE agents SET kind='personal',owner_id=?,daily_message_cap=NULL WHERE id=?",
                params![DAVID, AGENT],
            )?;
            tx.conn().execute(
                "UPDATE users SET bot_token_digest=NULL WHERE id=?",
                [BENDER],
            )?;
            tx.conn()
                .execute("DELETE FROM webhooks WHERE user_id=?", [BENDER])?;
            for room in [ALL_TALK, DESIGNERS] {
                Room::find(tx.conn(), room)?.grant_to(tx, &[BENDER, DAVID])?;
                for cap in ["read_messages", "post_messages", "react", "manage_threads"] {
                    AgentGrant::create(
                        tx,
                        NewGrant {
                            agent_id: AGENT,
                            room_id: Some(room),
                            capability: cap.into(),
                            granted_by_id: DAVID,
                            ..Default::default()
                        },
                    )?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    a
}
async fn request(a: &TestApp, method: Method, path: &str, body: Value) -> Reply {
    a.anonymous()
        .send(
            Req::new(method, path)
                .header("authorization", &["Bearer", SECRET].join(" "))
                .header("accept", "application/json")
                .json_body(&body),
        )
        .await
}
async fn rpc(a: &TestApp, method: &str, params: Value) -> Value {
    let r = request(
        a,
        Method::POST,
        "/agents/mcp",
        json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
    )
    .await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text());
    serde_json::from_slice(&r.body).unwrap()
}
async fn tool(a: &TestApp, name: &str, args: Value) -> Value {
    rpc(a, "tools/call", json!({"name":name,"arguments":args})).await
}

#[tokio::test]
async fn personal_agent_mcp_inventory_and_every_denied_tool() {
    let a = personal().await;
    let listed = rpc(&a, "tools/list", json!({})).await;
    let names = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(
        names,
        campfire_controllers::controllers::agents::mcp::PERSONAL_TOOLS
            .into_iter()
            .collect()
    );
    for denied in campfire_controllers::controllers::agents::mcp::PERSONAL_DENIED_TOOLS {
        let response = tool(&a, denied, json!({})).await;
        assert_eq!(response["result"]["isError"], true, "{denied}: {response}");
        assert_eq!(
            response["result"]["structuredContent"]["status"], "forbidden",
            "{denied}: {response}"
        );
    }
}

#[tokio::test]
async fn personal_agent_room_departure_filters_rooms_and_chat_mutations() {
    let a = personal().await;
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "DELETE FROM memberships WHERE user_id=? AND room_id=?",
                params![DAVID, ALL_TALK],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let rooms = tool(&a, "list_rooms", json!({})).await;
    let rooms = rooms["result"]["structuredContent"].as_array().unwrap();
    assert!(!rooms.iter().any(|r| r["id"] == ALL_TALK));
    assert!(rooms.iter().any(|r| r["id"] == DESIGNERS));
    for (name, args) in [
        ("read_messages", json!({"room_id":ALL_TALK})),
        ("post_message", json!({"room_id":ALL_TALK,"body":"denied"})),
        ("react", json!({"message_id":136976342,"content":"👍"})),
    ] {
        let r = tool(&a, name, args).await;
        assert_eq!(r["result"]["isError"], true, "{name}: {r}");
    }
}

#[tokio::test]
async fn personal_agent_private_thread_removal_hides_mcp_context_work_events_and_media() {
    let a = personal().await;
    let mut owner = a.sign_in(DAVID).await;
    let uploaded=owner.write(Req::new(Method::POST,"/api/v1/uploads").json_body(&json!({"filename":"personal.txt","contentType":"text/plain","byteSize":4,"checksum":campfire_storage::key::checksum(b"test")}))).await;
    assert_eq!(uploaded.status.as_u16(), 201, "{}", uploaded.text());
    let upload: campfire_api_types::DirectUpload = serde_json::from_slice(&uploaded.body).unwrap();
    assert_eq!(
        owner
            .send(
                Req::new(Method::PUT, &upload.upload_url)
                    .header("content-type", "text/plain")
                    .header("content-length", "4")
                    .body(b"test".as_slice())
            )
            .await
            .status
            .as_u16(),
        204
    );
    let blob = campfire_storage::paths::verify_signed_blob_id(
        &*a.booted.app.storage.verifier,
        &upload.signed_id,
        a.booted.app.clock.now(),
    )
    .unwrap();
    let (thread, message) = a
        .db()
        .write(move |tx| {
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: DESIGNERS,
                    creator_id: JASON,
                    name: Some("Owner ceiling".into()),
                    visibility: campfire_db::channel_thread::ThreadVisibility::Private,
                    ..Default::default()
                },
            )?;
            thread.add_access_member(tx, JASON, BENDER)?;
            thread.add_access_member(tx, JASON, DAVID)?;
            tx.conn().execute(
                "UPDATE channel_threads SET work_status='in_progress',work_owner_id=? WHERE id=?",
                params![BENDER, thread.id],
            )?;
            let message = campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: DESIGNERS,
                    thread_id: Some(thread.id),
                    creator_id: JASON,
                    markdown_source: Some("Private work".into()),
                    attachment_blob_id: Some(blob),
                    ..Default::default()
                },
            )?;
            Ok((thread.id, message.id))
        })
        .await
        .unwrap();
    let record = a
        .db()
        .read(move |conn| {
            campfire_storage::Blob::find(conn, blob)
                .map_err(|e| campfire_db::Error::Other(e.to_string()))
        })
        .await
        .unwrap()
        .unwrap();
    let path =
        campfire_storage::paths::blob_proxy_path(&*a.booted.app.storage.verifier, &record, None);
    assert_eq!(
        request(&a, Method::GET, &path, json!({}))
            .await
            .status
            .as_u16(),
        200
    );
    let read = tool(&a, "read_messages", json!({"thread_id":thread})).await;
    assert_eq!(read["result"]["isError"], false, "{read}");
    let r = request(
        &a,
        Method::GET,
        &format!("/agents/work/{thread}"),
        json!({}),
    )
    .await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text());
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "DELETE FROM thread_access_memberships WHERE thread_id=? AND user_id=?",
                params![thread, DAVID],
            )?;
            tx.conn()
                .execute("UPDATE users SET role=0 WHERE id=?", [DAVID])?;
            Ok(())
        })
        .await
        .unwrap();
    let read = tool(&a, "read_messages", json!({"thread_id":thread})).await;
    assert_eq!(
        read["result"]["structuredContent"]["status"], "not_found",
        "{read}"
    );
    let context = tool(
        &a,
        "get_context",
        json!({"room_id":DESIGNERS,"thread_id":thread}),
    )
    .await;
    assert_eq!(context["result"]["isError"], true, "{context}");
    assert_eq!(
        context["result"]["structuredContent"]["status"], "forbidden",
        "{context}"
    );
    let r = request(
        &a,
        Method::GET,
        &format!("/agents/work/{thread}"),
        json!({}),
    )
    .await;
    assert_eq!(r.status.as_u16(), 404, "{}", r.text());
    assert_eq!(
        request(&a, Method::GET, &path, json!({}))
            .await
            .status
            .as_u16(),
        404
    );
    for (name, args) in [
        (
            "post_message",
            json!({"room_id":DESIGNERS,"thread_id":thread,"body":"denied"}),
        ),
        ("react", json!({"message_id":message,"content":"👍"})),
        ("update_work", json!({"work_id":thread,"status":"done"})),
    ] {
        assert_eq!(
            tool(&a, name, args).await["result"]["isError"],
            true,
            "{name}"
        );
    }
    let listed = tool(&a, "list_work", json!({})).await;
    assert!(!listed.to_string().contains("Owner ceiling"));
}

#[tokio::test]
async fn personal_agent_owner_dm_and_spa_directory_rejections() {
    let a = personal().await;
    a.db()
        .write(|tx| {
            tx.conn()
                .execute("DELETE FROM agent_grants WHERE agent_id=?", [AGENT])?;
            Ok(())
        })
        .await
        .unwrap();
    for body in ["First message", "Follow-up"] {
        let r = tool(&a, "open_dm", json!({"user_id":DAVID,"body":body})).await;
        assert_eq!(r["result"]["isError"], false, "{r}");
    }
    assert_eq!(
        tool(&a, "open_dm", json!({"user_id":JASON,"body":"forbidden"})).await["result"]["structuredContent"]
            ["status"],
        "forbidden"
    );
    let mut owner = a.sign_in(DAVID).await;
    let mut other = a.sign_in(JASON).await;
    let r = owner
        .write(Req::new(Method::POST, "/api/v1/directs").json_body(&json!({"userIds":[BENDER]})))
        .await;
    assert_eq!(r.status.as_u16(), 200, "{}", r.text());
    for ids in [vec![BENDER], vec![BENDER, DAVID]] {
        let r = other
            .write(Req::new(Method::POST, "/api/v1/directs").json_body(&json!({"userIds":ids})))
            .await;
        assert_eq!(r.status.as_u16(), 422, "{}", r.text());
        assert!(r.text().contains("userIds"));
    }
    let group = a
        .db()
        .write(|tx| Room::find_or_create_direct_for(tx, &[DAVID, JASON, 712064548], DAVID))
        .await
        .unwrap();
    let r = owner
        .write(
            Req::new(
                Method::POST,
                &format!("/api/v1/directs/{}/members", group.id),
            )
            .json_body(&json!({"userIds":[BENDER]})),
        )
        .await;
    assert_eq!(r.status.as_u16(), 422, "{}", r.text());
}

#[tokio::test]
async fn personal_agent_token_preserves_existing_api_boundaries() {
    let a = personal().await;
    for path in [
        "/api/v1/search?q=test",
        "/api/v1/agents",
        "/api/v1/rooms/486777696/files",
        "/api/v1/drive/files",
        "/api/v1/scheduled_messages",
        &format!("/rooms/{ALL_TALK}/{BENDER_KEY}/messages"),
    ] {
        let r = request(&a, Method::GET, path, json!({})).await;
        assert!(!r.status.is_success(), "{path}: {}", r.text());
    }
}

#[tokio::test]
async fn personal_agent_poll_and_ack_filter_one_revoked_room_while_another_is_live() {
    let a = personal().await;
    let ids = a
        .db()
        .write(|tx| {
            let mut ids = Vec::new();
            for (room, message) in [(ALL_TALK, 136976342), (DESIGNERS, 130701110)] {
                let message = if room == DESIGNERS {
                    campfire_db::Message::create(
                        tx,
                        campfire_db::NewMessage {
                            room_id: room,
                            creator_id: DAVID,
                            markdown_source: Some("Visible elsewhere".into()),
                            ..Default::default()
                        },
                    )?
                    .id
                } else {
                    message
                };
                ids.push(
                    AgentEvent::create(
                        tx,
                        NewEvent {
                            agent_id: AGENT,
                            event_type: "mention".into(),
                            room_id: Some(room),
                            message_id: Some(message),
                            outcome: Some("pending".into()),
                            ..Default::default()
                        },
                    )?
                    .id,
                );
            }
            tx.conn().execute(
                "DELETE FROM memberships WHERE user_id=? AND room_id=?",
                params![DAVID, ALL_TALK],
            )?;
            Ok(ids)
        })
        .await
        .unwrap();
    let page = tool(&a, "poll_events", json!({})).await;
    let selected = page["result"]["structuredContent"]["events"]
        .as_array()
        .unwrap();
    assert!(!selected.iter().any(|e| e["id"] == ids[0]));
    assert!(selected.iter().any(|e| e["id"] == ids[1]));
    let denied = tool(&a, "ack_events", json!({"event_ids":[ids[0]]})).await;
    assert!(
        denied["result"]["structuredContent"]["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("Forbidden"),
        "{denied}"
    );
    let allowed = tool(&a, "ack_events", json!({"event_ids":[ids[1]]})).await;
    assert_eq!(allowed["result"]["isError"], false, "{allowed}");
}

async fn webhook_revocation(variant: &str) {
    use crate::integrations::test_support::{
        FakeResolver, FakeServer, MappingDialer, Route, network,
    };
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};
    let a = personal().await;
    let (app, _dir) = a.stop_jobs().await;
    let event=app.db.write(|tx| {
        tx.conn().execute("INSERT INTO webhooks(user_id,url,created_at,updated_at) VALUES(?,'http://bots.example:8080/hook',?,?)",params![BENDER,tx.now(),tx.now()])?;
        let event=AgentEvent::create(tx,NewEvent{agent_id:AGENT,event_type:"mention".into(),room_id:Some(ALL_TALK),message_id:Some(136976342),outcome:Some("pending".into()),..Default::default()})?;
        delivery::perform_delivery(tx,event.id)?;
        let event=AgentEvent::find(tx.conn(),event.id)?.unwrap();
        assert_eq!(event.webhook_status,"pending");
        Ok(event)
    }).await.unwrap();
    let server = FakeServer::start(vec![Route::new(
        "POST",
        "*",
        "/hook",
        if variant == "retry" { 500 } else { 200 },
    )])
    .await;
    let network = network(
        Arc::new(FakeResolver::new([("bots.example", vec!["93.184.216.34"])])),
        Arc::new(MappingDialer {
            public: HashSet::from(["93.184.216.34".parse().unwrap()]),
            to: server.addr,
            dialed: Mutex::new(vec![]),
        }),
    );
    if variant == "retry" {
        crate::jobs::agent_jobs::post_with_network(
            &app,
            delivery::EventWebhookJob {
                event_id: event.id,
                attempt: Some(0),
            },
            &network,
        )
        .await
        .unwrap();
        assert_eq!(server.received.lock().unwrap().len(), 1);
    }
    let recover = variant == "recovery";
    let variant = variant.to_owned();
    let id = event.id;
    let attempt = app
        .db
        .write(move |tx| {
            if variant == "ack" {
                assert!(matches!(
                    events::acknowledge(tx, AGENT, id)?,
                    events::Acknowledgment::Acknowledged { .. }
                ));
                tx.conn().execute(
                    "UPDATE agent_events SET webhook_status='none' WHERE id=?",
                    [id],
                )?;
                delivery::perform_delivery(tx, id)?;
            }
            tx.conn().execute(
                "DELETE FROM memberships WHERE user_id=? AND room_id=?",
                params![DAVID, ALL_TALK],
            )?;
            tx.conn().execute(
                "UPDATE agent_events SET webhook_next_attempt_at=?,created_at=? WHERE id=?",
                params![
                    tx.now().ago(jiff::SignedDuration::from_mins(10)),
                    tx.now().ago(jiff::SignedDuration::from_mins(10)),
                    id
                ],
            )?;
            Ok(AgentEvent::find(tx.conn(), id)?.unwrap().webhook_attempts)
        })
        .await
        .unwrap();
    if recover {
        crate::jobs::periodic::stranded_agent_webhooks(&app.db)
            .await
            .unwrap();
    }
    let before = server.received.lock().unwrap().len();
    crate::jobs::agent_jobs::post_with_network(
        &app,
        delivery::EventWebhookJob {
            event_id: event.id,
            attempt: Some(attempt),
        },
        &network,
    )
    .await
    .unwrap();
    assert_eq!(
        server.received.lock().unwrap().len(),
        before,
        "revoked delivery must make zero POSTs"
    );
    let event = app
        .db
        .read(move |conn| AgentEvent::find(conn, id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.webhook_status, "failed");
    server.replace_routes(vec![Route::new("POST", "*", "/hook", 200)]);
    let other = app
        .db
        .write(|tx| {
            let message = campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: DESIGNERS,
                    creator_id: DAVID,
                    markdown_source: Some("Still authorized".into()),
                    ..Default::default()
                },
            )?;
            let event = AgentEvent::create(
                tx,
                NewEvent {
                    agent_id: AGENT,
                    event_type: "mention".into(),
                    room_id: Some(DESIGNERS),
                    message_id: Some(message.id),
                    outcome: Some("pending".into()),
                    ..Default::default()
                },
            )?;
            delivery::perform_delivery(tx, event.id)?;
            Ok(event.id)
        })
        .await
        .unwrap();
    crate::jobs::agent_jobs::post_with_network(
        &app,
        delivery::EventWebhookJob {
            event_id: other,
            attempt: Some(0),
        },
        &network,
    )
    .await
    .unwrap();
    assert_eq!(server.received.lock().unwrap().len(), before + 1);
    assert_eq!(
        app.db
            .read(move |conn| AgentEvent::find(conn, other))
            .await
            .unwrap()
            .unwrap()
            .webhook_status,
        "delivered"
    );
}
#[tokio::test]
async fn personal_agent_webhook_revocation_after_enqueue() {
    webhook_revocation("queued").await;
}
#[tokio::test]
async fn personal_agent_webhook_revocation_before_retry() {
    webhook_revocation("retry").await;
}
#[tokio::test]
async fn personal_agent_webhook_revocation_after_ack_reenqueue() {
    webhook_revocation("ack").await;
}
#[tokio::test]
async fn personal_agent_webhook_revocation_before_recovery() {
    webhook_revocation("recovery").await;
}

#[tokio::test]
async fn personal_agent_sync_reply_checks_revocation_inside_writer() {
    let a = personal().await;
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "DELETE FROM memberships WHERE user_id=? AND room_id=?",
                params![DAVID, ALL_TALK],
            )?;
            let trigger = campfire_db::Message::find(tx.conn(), 136976342)?;
            let before: i64 = tx
                .conn()
                .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
            assert!(
                crate::jobs::integrations::create_reply(
                    tx,
                    Some(&trigger),
                    campfire_db::NewMessage {
                        room_id: ALL_TALK,
                        creator_id: BENDER,
                        markdown_source: Some("revoked reply".into()),
                        ..Default::default()
                    }
                )
                .is_err()
            );
            assert_eq!(
                tx.conn()
                    .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))?,
                before
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn personal_agent_admin_grant_api_returns_422_for_forbidden_capability() {
    let a = personal().await;
    let mut owner = a.sign_in(DAVID).await;
    owner.grant_sudo().await;
    let r = owner
        .write(
            Req::new(Method::POST, &format!("/api/v1/admin/bots/{BENDER}/grants"))
                .json_body(&json!({"capability":"external_action","roomId":ALL_TALK})),
        )
        .await;
    assert_eq!(r.status.as_u16(), 422, "{}", r.text());
}

#[tokio::test]
async fn personal_agent_rest_denials_survive_planted_forbidden_grants() {
    let a = personal().await;
    let approval=a.db().write(|tx| {
        tx.conn().execute_batch("DROP TRIGGER personal_agent_grant_insert;DROP TRIGGER personal_agent_grant_update;")?;
        for cap in ["external_action","fizzy","dm_anyone"] {
            tx.conn().execute("INSERT INTO agent_grants(agent_id,capability,granted_by_id,created_at,updated_at) VALUES(?,?,?,?,?)",params![AGENT,cap,DAVID,tx.now(),tx.now()])?;
        }
        Ok(campfire_db::AgentApproval::create(tx,campfire_db::NewApproval{agent_id:AGENT,room_id:Some(ALL_TALK),action:"deploy".into(),summary:"Blocked approval".into(),..Default::default()})?.id)
    }).await.unwrap();
    for (method, path, body) in [
        (Method::GET, "/agents/approvals".to_owned(), json!({})),
        (
            Method::POST,
            "/agents/approvals".to_owned(),
            json!({"room_id":ALL_TALK,"action":"deploy","summary":"blocked"}),
        ),
        (
            Method::GET,
            format!("/agents/approvals/{approval}"),
            json!({}),
        ),
        (
            Method::DELETE,
            format!("/agents/approvals/{approval}"),
            json!({}),
        ),
        (
            Method::POST,
            format!("/rooms/{ALL_TALK}/agents/slash_commands"),
            json!({"name":"blocked"}),
        ),
        (
            Method::DELETE,
            format!("/rooms/{ALL_TALK}/agents/slash_commands/blocked"),
            json!({}),
        ),
        (
            Method::POST,
            "/agents/work/1/handoff".to_owned(),
            json!({"receiver_agent_id":AGENT,"summary":"blocked"}),
        ),
        (Method::GET, "/agents/fizzy/boards".to_owned(), json!({})),
        (Method::GET, "/agents/fizzy/boards/1".to_owned(), json!({})),
        (
            Method::GET,
            "/agents/fizzy/cards/search".to_owned(),
            json!({}),
        ),
        (
            Method::GET,
            "/agents/fizzy/cards/account/1".to_owned(),
            json!({}),
        ),
        (
            Method::POST,
            "/agents/fizzy/card_actions".to_owned(),
            json!({"action":"fizzy.card.create","summary":"blocked"}),
        ),
    ] {
        let r = request(&a, method, &path, body).await;
        assert_eq!(r.status.as_u16(), 403, "{path}: {}", r.text());
    }
}

#[tokio::test]
async fn personal_agent_integration_execution_and_requests_deny_planted_grants_without_network() {
    use crate::integrations::{
        fizzy, github,
        test_support::{FakeResolver, MappingDialer, network},
    };
    use std::sync::Arc;
    let a = personal().await;
    let crypto = Arc::new(rails_compat::ar_encryption::ArEncryption::new(
        &a.booted.app.secrets,
    ));
    let saved_crypto = crypto.clone();
    let (github_id,fizzy_id)=a.db().write(move|tx| {
        tx.conn().execute_batch("DROP TRIGGER personal_agent_grant_insert;DROP TRIGGER personal_agent_grant_update;")?;
        for (cap,room) in [("external_action",Some(ALL_TALK)),("external_action",None),("fizzy",None)] {
            tx.conn().execute("INSERT INTO agent_grants(agent_id,capability,room_id,granted_by_id,created_at,updated_at) VALUES(?,?,?,?,?,?)",params![AGENT,cap,room,DAVID,tx.now(),tx.now()])?;
        }
        let thread=ChannelThread::create(tx,NewChannelThread{room_id:ALL_TALK,creator_id:DAVID,name:Some("Blocked PR".into()),..Default::default()})?;
        tx.conn().execute("INSERT INTO github_pull_requests(owner,repo,number,created_at,updated_at) VALUES('s1','policy',1,?,?)",[tx.now(),tx.now()])?;
        let pr=tx.conn().last_insert_rowid();
        tx.conn().execute("INSERT INTO github_pull_request_threads(github_pull_request_id,room_id,channel_thread_id,created_at,updated_at) VALUES(?,?,?,?,?)",params![pr,ALL_TALK,thread.id,tx.now(),tx.now()])?;
        match github::approval_requests::scope(tx.conn(),BENDER,ALL_TALK,Some(pr))? {
            Err(reply)=>assert_eq!(reply.status,403),Ok(_)=>panic!("personal GitHub scope was authorized"),
        }
        let account=github::accounts::Account::relink(tx,&saved_crypto,&github::accounts::AccountInput{user_id:DAVID,github_login:"policy",access_token:"fixture-policy-token",refresh_token:None,token_expires_at:None,token_source:"pat"})?;
        let reply=github::approval_requests::create(tx,github::approval_requests::Request{user_id:BENDER,room_id:ALL_TALK,pr_id:Some(pr),secret:SECRET.into(),account,submitted:json!({})})?;
        assert!(matches!(reply, Err(denial) if denial.status == 403));
        let reply=fizzy::agent_requests::create(tx,&saved_crypto,AGENT,json!({}),None,&jiff::tz::TimeZone::UTC)?;
        assert!(matches!(reply, Err(denial) if denial.status == 403));
        let mut ids=Vec::new();
        for (action,room) in [("github.comment",Some(ALL_TALK)),("fizzy.comment",None)] {
            ids.push(campfire_db::AgentApproval::create(tx,campfire_db::NewApproval{agent_id:AGENT,action:action.into(),summary:"Policy witness".into(),status:"approved".into(),room_id:room,..Default::default()})?.id);
        }
        Ok((ids[0],ids[1]))
    }).await.unwrap();
    let resolver = Arc::new(FakeResolver::default());
    let dialer = Arc::new(MappingDialer {
        public: Default::default(),
        to: "127.0.0.1:9".parse().unwrap(),
        dialed: Default::default(),
    });
    let net = network(resolver.clone(), dialer.clone());
    let result = fizzy::agent_reads::read(
        &a.booted.app,
        &net,
        "http://app.fizzy.do",
        AGENT,
        fizzy::agent_reads::Read::Boards {
            account: Value::Null,
        },
    )
    .await
    .unwrap();
    assert_eq!(result.status, 403);
    let accounts = github::accounts::Accounts::with_network(
        a.db().clone(),
        crypto,
        github::client::AppClient::new(None, None),
        net.clone(),
    );
    github::agent_actions::perform(a.db(), &accounts, github_id)
        .await
        .unwrap();
    fizzy::agent_job::execute(&a.booted.app, &net, "http://app.fizzy.do", fizzy_id)
        .await
        .unwrap();
    a.db()
        .read(move |conn| {
            for (approval, kind) in [
                (github_id, "github_action_completed"),
                (fizzy_id, "fizzy_action_completed"),
            ] {
                let metadata: Value = conn.query_row(
                    "SELECT metadata FROM agent_events WHERE agent_approval_id=? AND event_type=?",
                    params![approval, kind],
                    |r| r.get(0),
                )?;
                assert_eq!(metadata["status"], "failed");
                assert_eq!(
                    metadata["message"],
                    "Agent no longer has the external_action capability"
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    assert!(resolver.lookups().is_empty());
    assert!(dialer.dialed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn personal_agent_rejects_legacy_keys_and_reply_tokens_even_with_planted_digest() {
    use sha2::{Digest, Sha256};
    let a = personal().await;
    let secrets = a.booted.app.secrets.clone();
    let now = a.booted.app.clock.now();
    let token = rails_compat::verifiers::bot_reply::token_for(&secrets, BENDER, ALL_TALK, now);
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE users SET bot_token_digest=? WHERE id=?",
                params![format!("{:x}", Sha256::digest("BenderToken1")), BENDER],
            )?;
            assert!(campfire_db::User::authenticate_bot(tx.conn(), BENDER_KEY)?.is_none());
            assert!(
                campfire_runtime::concerns::authenticate_bot_reply_token(
                    tx.conn(),
                    &secrets,
                    &token,
                    &ALL_TALK.to_string(),
                    now
                )?
                .is_none()
            );
            tx.conn()
                .execute("UPDATE agents SET kind='workspace' WHERE id=?", [AGENT])?;
            assert!(campfire_db::User::authenticate_bot(tx.conn(), BENDER_KEY)?.is_some());
            assert!(
                campfire_runtime::concerns::authenticate_bot_reply_token(
                    tx.conn(),
                    &secrets,
                    &token,
                    &ALL_TALK.to_string(),
                    now
                )?
                .is_some()
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn personal_agent_post_only_reply_and_replay_do_not_disclose_source_body() {
    let a = personal().await;
    let source=a.db().write(|tx| {
        let source=campfire_db::Message::create(tx,campfire_db::NewMessage{room_id:ALL_TALK,creator_id:DAVID,markdown_source:Some("Confidential source body".into()),..Default::default()})?;
        tx.conn().execute("UPDATE agent_grants SET revoked_at=? WHERE agent_id=? AND capability='read_messages' AND room_id=?",params![tx.now(),AGENT,ALL_TALK])?;
        Ok(source.id)
    }).await.unwrap();
    for _ in 0..2 {
        let reply=tool(&a,"post_message",json!({"room_id":ALL_TALK,"body":"My reply","reply_to_message_id":source,"client_message_id":"s1-post-only-reply"})).await;
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        assert!(
            !reply.to_string().contains("Confidential source body"),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn personal_agent_member_owner_thread_removal_filters_board_work_and_events() {
    const KEVIN: i64 = 712064548;
    let a = personal().await;
    let (board, thread, event) = a
        .db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE agents SET owner_id=? WHERE id=?",
                params![KEVIN, AGENT],
            )?;
            tx.conn().execute(
                "UPDATE agent_credentials SET created_by_id=? WHERE agent_id=?",
                params![KEVIN, AGENT],
            )?;
            let board = Room::create_for(
                tx,
                campfire_db::RoomType::Board,
                Some("Personal board"),
                DAVID,
                &[DAVID, KEVIN, BENDER],
            )?;
            for cap in ["read_messages", "post_messages", "react", "manage_threads"] {
                AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id: AGENT,
                        room_id: Some(board.id),
                        capability: cap.into(),
                        granted_by_id: DAVID,
                        ..Default::default()
                    },
                )?;
            }
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: board.id,
                    creator_id: DAVID,
                    name: Some("Private board work".into()),
                    work_status: Some("in_progress".into()),
                    visibility: campfire_db::channel_thread::ThreadVisibility::Private,
                    ..Default::default()
                },
            )?;
            thread.add_access_member(tx, DAVID, KEVIN)?;
            thread.add_access_member(tx, DAVID, BENDER)?;

            tx.conn().execute(
                "UPDATE channel_threads SET work_owner_id=? WHERE id=?",
                params![BENDER, thread.id],
            )?;
            let event = AgentEvent::create(
                tx,
                NewEvent {
                    agent_id: AGENT,
                    room_id: Some(board.id),
                    event_type: "work_assigned".into(),
                    outcome: Some("delivered".into()),
                    metadata: json!({"thread_id":thread.id,"thread_visibility":"private"}),
                    ..Default::default()
                },
            )?;
            Ok((board.id, thread.id, event.id))
        })
        .await
        .unwrap();
    let before = tool(&a, "list_board_posts", json!({"room_id":board})).await;
    assert!(
        before.to_string().contains("Private board work"),
        "{before}"
    );
    a.db()
        .write(move |tx| {
            ChannelThread::find(tx.conn(), thread)?.remove_access_member(tx, DAVID, KEVIN)
        })
        .await
        .unwrap();
    for (name, args) in [
        ("list_board_posts", json!({"room_id":board})),
        ("list_work", json!({})),
        ("poll_events", json!({})),
    ] {
        let after = tool(&a, name, args).await;
        assert_eq!(after["result"]["isError"], false, "{name}: {after}");
        assert!(
            !after.to_string().contains("Private board work"),
            "{name}: {after}"
        );
    }
    assert_eq!(
        request(
            &a,
            Method::GET,
            &format!("/agents/work/{thread}"),
            json!({})
        )
        .await
        .status
        .as_u16(),
        404
    );
    a.db()
        .write(move |tx| {
            assert!(!events::delivery_authorized(tx.conn(), event)?);
            assert!(!matches!(
                events::acknowledge(tx, AGENT, event)?,
                events::Acknowledgment::Acknowledged { .. }
            ));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn mcp_advertises_and_delivers_member_mentions() {
    let a = personal().await;
    let listed = rpc(&a, "tools/list", json!({})).await;
    for (tool_name, field) in [
        ("post_message", "markdown_source"),
        ("create_board_post", "body"),
        ("start_stream", "markdown_source"),
        ("append_stream", "markdown_source"),
    ] {
        let tool = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == tool_name)
            .unwrap();
        let instructions = tool["inputSchema"]["properties"][field]["description"]
            .as_str()
            .unwrap();
        assert!(
            instructions.contains("<@123>") && instructions.contains("@[Full Name]"),
            "{tool_name}: {instructions}"
        );
    }

    let name = a
        .db()
        .read(|conn| {
            Ok(campfire_db::User::find(conn, JASON)?
                .display_name()
                .to_owned())
        })
        .await
        .unwrap();
    for (source, should_notify) in [
        (format!("Hello <@{JASON}>"), true),
        (format!("Hello @[{name}]"), true),
        (format!("Hello @{name} or `<@{JASON}>`"), false),
    ] {
        let reply = tool(
            &a,
            "post_message",
            json!({"room_id":DESIGNERS, "markdown_source":source}),
        )
        .await;
        let message = &reply["result"]["structuredContent"];
        let id = message["id"].as_i64().unwrap_or_else(|| panic!("{reply}"));
        let mention = a
            .db()
            .read(move |conn| {
                campfire_db::ActivityItem::find_by_user_and_source(conn, JASON, "Message", id)
            })
            .await
            .unwrap();
        assert_eq!(
            mention.as_ref().map(|item| item.event_type.as_str()),
            should_notify.then_some("mention"),
            "{source}"
        );
        assert_eq!(
            message["body"]["html"]
                .as_str()
                .unwrap()
                .contains(&format!("mention--user-{JASON}")),
            should_notify,
            "{source}"
        );
    }
}

#[tokio::test]
async fn mcp_stream_notifies_mentioned_members_only_on_finalize() {
    let a = personal().await;
    let start = tool(
        &a,
        "start_stream",
        json!({"room_id":DESIGNERS,"markdown_source":format!("Hello <@{DAVID}>")}),
    )
    .await;
    let id = start["result"]["structuredContent"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("{start}"));
    let append = tool(
        &a,
        "append_stream",
        json!({"message_id":id,"append":format!(" and <@{JASON}>")}),
    )
    .await;
    assert_eq!(append["result"]["isError"], false, "{append}");
    for finalized in [false, true] {
        if finalized {
            let end = tool(&a, "finalize_stream", json!({"message_id":id})).await;
            assert_eq!(end["result"]["isError"], false, "{end}");
        }
        for user in [DAVID, JASON] {
            let item = a
                .db()
                .read(move |conn| {
                    campfire_db::ActivityItem::find_by_user_and_source(conn, user, "Message", id)
                })
                .await
                .unwrap();
            assert_eq!(
                item.as_ref().map(|item| item.event_type.as_str()),
                finalized.then_some("mention"),
                "user {user}"
            );
        }
    }
}

#[tokio::test]
async fn owner_dms_allow_chat_as_the_agent_without_joining() {
    use super::presenters::test_support::{DIRECT_DAVID_JASON as DM, KEVIN};
    let a = personal().await;
    let group = a
        .db()
        .write(|tx| {
            Ok(Room::create_named_direct_for(tx, "Lunch", DAVID, &[DAVID, JASON, KEVIN])?.id)
        })
        .await
        .unwrap();
    let (addr, server) = super::spa::api_tests::serve(&a).await;
    for room in [DM, group] {
        a.db()
            .write(move |tx| {
                campfire_db::Membership::find_by_room_and_user(tx.conn(), room, JASON)?
                    .unwrap()
                    .close_direct(tx)?;
                Ok(())
            })
            .await
            .unwrap();
        let rooms = tool(&a, "list_rooms", json!({})).await;
        let entry = rooms["result"]["structuredContent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == room)
            .unwrap();
        assert_eq!(entry["owner_dm"], true);
        assert_eq!(entry["direct"], true);
        assert_eq!(entry["board"], false);
        assert_eq!(entry["type"], "direct");
        let mut participant = a.sign_in(JASON).await;
        let mut sync = super::spa::api_tests::Sync::connect(
            addr,
            &participant.cookie_header(),
            &[format!("room:{room}")],
        )
        .await;
        sync.welcome().await;
        let posted = request(&a, Method::POST, &format!("/rooms/{room}/agents/messages"), json!({"message":{"markdown_source":format!("Hello <@{JASON}>"),"client_message_id":format!("owner-dm-{room}")}})).await;
        assert_eq!(posted.status.as_u16(), 201, "{}", posted.text());
        let id = posted.json()["id"].as_i64().unwrap();
        assert_eq!(posted.json()["creator"]["id"], BENDER);
        let event = sync.until(|event| matches!(&event.payload, campfire_api_types::SyncPayload::MessageCreated(message) if message.id == id), |_| false).await;
        let campfire_api_types::SyncPayload::MessageCreated(message) = event.payload else {
            unreachable!()
        };
        assert_eq!(message.creator_id, BENDER);
        assert!(message.body_html.contains("Hello"));
        let reaction = tool(&a, "react", json!({"message_id":id,"content":"👍"})).await;
        assert_eq!(reaction["result"]["isError"], false, "{reaction}");
        let context = tool(&a, "get_context", json!({"message_id":id})).await;
        assert_eq!(context["result"]["isError"], false, "{context}");
        let started = request(
            &a,
            Method::POST,
            &format!("/rooms/{room}/agents/streaming_messages"),
            json!({"message":{"markdown_source":"REST stream"}}),
        )
        .await;
        assert_eq!(started.status.as_u16(), 201, "{}", started.text());
        let stream = started.json()["id"].as_i64().unwrap();
        for (method, path, args) in [
            (
                Method::PATCH,
                format!("/agents/streaming_messages/{stream}"),
                json!({"append":" complete"}),
            ),
            (
                Method::POST,
                format!("/agents/streaming_messages/{stream}/finalize"),
                json!({}),
            ),
        ] {
            let result = request(&a, method, &path, args).await;
            assert_eq!(result.status.as_u16(), 200, "{}", result.text());
            assert_eq!(result.json()["creator"]["id"], BENDER);
        }
        let thread = a
            .db()
            .write(move |tx| {
                Ok(ChannelThread::create(
                    tx,
                    NewChannelThread {
                        room_id: room,
                        creator_id: DAVID,
                        parent_message_id: Some(id),
                        ..Default::default()
                    },
                )?
                .id)
            })
            .await
            .unwrap();
        for args in [
            json!({"room_id":[room],"thread_id":[thread],"body":"Public reply"}),
            json!({"room_id":room,"body":"Main conversation"}),
        ] {
            let reply = tool(&a, "post_message", args).await;
            assert_eq!(reply["result"]["isError"], false, "{reply}");
            assert_eq!(
                reply["result"]["structuredContent"]["creator"]["id"],
                BENDER
            );
        }
        let read = tool(&a, "read_messages", json!({"thread_id":thread})).await;
        assert!(read.to_string().contains("Public reply"), "{read}");
        let started = tool(
            &a,
            "start_stream",
            json!({"room_id":[room],"thread_id":[thread],"markdown_source":"Streaming"}),
        )
        .await;
        let stream = started["result"]["structuredContent"]["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("{started}"));
        for (op, args) in [
            (
                "append_stream",
                json!({"message_id":stream,"append":" reply"}),
            ),
            ("finalize_stream", json!({"message_id":stream})),
        ] {
            let result = tool(&a, op, args).await;
            assert_eq!(result["result"]["isError"], false, "{result}");
        }
        let later = participant.write(Req::new(Method::POST, &format!("/api/v1/threads/{thread}/messages")).json_body(&json!({"markdownSource":"Later participant reply","clientMessageId":format!("later-{room}")}))).await;
        assert_eq!(later.status.as_u16(), 201, "{}", later.text());
        let rich_text = a.db().env().rich_text.clone();
        a.db()
            .read(move |conn| {
                let m = campfire_db::Message::find(conn, id)?;
                assert_eq!(m.creator_id, BENDER);
                assert_eq!(m.mentionees(conn, &*rich_text)?.len(), 1);
                let member =
                    campfire_db::Membership::find_by_room_and_user(conn, room, JASON)?.unwrap();
                assert!(member.closed_at.is_none());
                assert!(member.unread_at.is_some());
                assert!(
                    campfire_db::ActivityItem::find_by_user_and_source(conn, JASON, "Message", id)?
                        .is_some()
                );
                assert!(
                    campfire_db::Membership::find_by_room_and_user(conn, room, BENDER)?.is_none()
                );
                assert_eq!(
                    conn.query_row(
                        "SELECT COUNT(*) FROM thread_memberships WHERE thread_id=? AND user_id=?",
                        params![thread, BENDER],
                        |r| r.get::<_, i64>(0)
                    )?,
                    0
                );
                assert_eq!(
                    conn.query_row(
                        "SELECT COUNT(*) FROM agent_events WHERE agent_id=? AND room_id=? AND event_type IN ('mention','reply','direct_message')",
                        params![AGENT, room],
                        |r| r.get::<_, i64>(0)
                    )?,
                    0
                );
                Ok(())
            })
            .await
            .unwrap();
        for (op, args) in [
            (
                "create_poll",
                json!({"room_id":room,"question":"Lunch?","options":["Yes","No"]}),
            ),
            ("pin_message", json!({"message_id":id})),
        ] {
            let denied = tool(&a, op, args).await;
            assert_eq!(denied["result"]["isError"], true, "{op}: {denied}");
        }
        let human = a
            .sign_in(JASON)
            .await
            .get(&format!("/api/v1/rooms/{room}/messages"))
            .await;
        assert_eq!(human.status.as_u16(), 200, "{}", human.text());
        assert!(
            human.text().contains("Main conversation"),
            "{}",
            human.text()
        );
    }
    a.db()
        .write(|tx| {
            tx.conn()
                .execute("UPDATE agents SET daily_message_cap=0 WHERE id=?", [AGENT])?;
            Ok(())
        })
        .await
        .unwrap();
    server.abort();
    let capped = tool(
        &a,
        "post_message",
        json!({"room_id":DM,"body":"Over budget"}),
    )
    .await;
    assert_eq!(capped["result"]["isError"], true, "{capped}");
}

#[tokio::test]
async fn owner_dm_authority_is_live_and_abilities_apply() {
    use super::presenters::test_support::{DIRECT_DAVID_JASON as DM, KEVIN};
    let a = personal().await;
    let (room, hidden, message) = a
        .db()
        .write(|tx| {
            let room = Room::create_named_direct_for(tx, "Group", DAVID, &[DAVID, JASON, KEVIN])?;
            // Simulate a legacy private row; new DM threads must be public.
            tx.conn().execute("INSERT INTO channel_threads (room_id,creator_id,name,visibility,created_at,updated_at,last_activity_at) VALUES (?,?,'Legacy private','private',?,?,?)",params![room.id,DAVID,tx.now(),tx.now(),tx.now()])?;
            let hidden=tx.conn().last_insert_rowid();
            let m = campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: room.id,
                    creator_id: JASON,
                    markdown_source: Some("Private conversation".into()),
                    ..Default::default()
                },
            )?;
            Ok((room.id, hidden, m.id))
        })
        .await
        .unwrap();
    let private = tool(&a, "read_messages", json!({"thread_id":hidden})).await;
    assert_eq!(private["result"]["isError"], true, "{private}");
    let private = tool(&a, "get_context", json!({"thread_id":hidden})).await;
    assert_eq!(
        private["result"]["structuredContent"]["status"], "not_found",
        "{private}"
    );
    let started = tool(
        &a,
        "start_stream",
        json!({"room_id":room,"markdown_source":"Partial"}),
    )
    .await;
    let stream = started["result"]["structuredContent"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("{started}"));
    a.db()
        .write(move |tx| Room::find(tx.conn(), room)?.leave_direct(tx, DAVID))
        .await
        .unwrap();
    for (op, args) in [
        ("read_messages", json!({"room_id":room})),
        ("get_context", json!({"message_id":message})),
        ("post_message", json!({"room_id":room,"body":"No access"})),
        ("react", json!({"message_id":message,"content":"👍"})),
        (
            "start_stream",
            json!({"room_id":room,"markdown_source":"No access"}),
        ),
        (
            "append_stream",
            json!({"message_id":stream,"append":"No access"}),
        ),
        ("finalize_stream", json!({"message_id":stream})),
    ] {
        let result = tool(&a, op, args).await;
        assert_eq!(
            result["result"]["structuredContent"]["status"], "not_found",
            "{op}: {result}"
        );
    }
    a.db()
        .write(|tx| {
            let agent = campfire_db::Agent::find(tx.conn(), AGENT)?.unwrap();
            campfire_db::models::personal_agents::replace_access(
                tx,
                &agent,
                DAVID,
                &campfire_db::models::personal_agents::Access::new(
                    vec![ALL_TALK],
                    vec!["read_messages".into()],
                )?,
            )
        })
        .await
        .unwrap();
    let read = tool(&a, "read_messages", json!({"room_id":DM})).await;
    assert_eq!(read["result"]["isError"], false, "{read}");
    let post = tool(&a, "post_message", json!({"room_id":DM,"body":"Read only"})).await;
    assert_eq!(
        post["result"]["structuredContent"]["status"], "forbidden",
        "{post}"
    );
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE agent_grants SET revoked_at=? WHERE agent_id=?",
                params![tx.now(), AGENT],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let post = tool(
        &a,
        "post_message",
        json!({"room_id":DM,"body":"Still read only"}),
    )
    .await;
    assert_eq!(
        post["result"]["structuredContent"]["status"], "forbidden",
        "losing its last room must not widen its DM access: {post}"
    );
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE agents SET owner_id=? WHERE id=?",
                params![KEVIN, AGENT],
            )?;
            tx.conn().execute(
                "UPDATE agent_credentials SET created_by_id=? WHERE agent_id=?",
                params![KEVIN, AGENT],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let other = tool(&a, "read_messages", json!({"room_id":DM})).await;
    assert_eq!(
        other["result"]["structuredContent"]["status"], "not_found",
        "{other}"
    );
}

#[tokio::test]
async fn ignoring_the_owner_silences_their_agent_without_telling_them() {
    use super::presenters::test_support::DIRECT_DAVID_JASON as DM;
    use campfire_db::models::{ignore_policy, user_block::UserBlock};
    let a = personal().await;
    a.db()
        .write(|tx| {
            UserBlock::set(tx, JASON, DAVID, true)?;
            tx.conn().execute(
                "UPDATE memberships SET unread_at=NULL WHERE room_id=? AND user_id=?",
                params![DM, JASON],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let post = tool(
        &a,
        "post_message",
        json!({"room_id":DM,"markdown_source":format!("Hello <@{JASON}>")}),
    )
    .await;
    assert_eq!(post["result"]["isError"], false, "{post}");
    let message = post["result"]["structuredContent"]["id"].as_i64().unwrap();
    // Un-ignoring the agent alone changes nothing while its owner is ignored.
    let mut jason = a.sign_in(JASON).await;
    let unblock = jason
        .write(
            Req::new(Method::DELETE, &format!("/api/v1/people/{BENDER}/block"))
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(unblock.status.as_u16(), 200, "{}", unblock.text());
    assert_eq!(
        serde_json::from_slice::<Value>(&unblock.body).unwrap()["ignoredByMe"],
        true
    );
    a.db()
        .read(move |conn| {
            assert!(ignore_policy::ignored(conn, JASON, BENDER)?);
            assert!(ignore_policy::ignored_authors(conn, JASON)?.contains(&BENDER));
            assert_eq!(ignore_policy::blockers_of(conn, BENDER)?, [JASON]);
            assert_eq!(
                ignore_policy::blockers_for_authors(conn, [BENDER, DAVID])?,
                [(BENDER, vec![JASON]), (DAVID, vec![JASON])].into()
            );
            let unread: i64 = conn.query_row(
                &format!(
                    "SELECT COUNT(*) FROM memberships WHERE room_id=? AND user_id=? AND {}",
                    ignore_policy::room_unread_sql()
                ),
                params![DM, JASON],
                |r| r.get(0),
            )?;
            let mentions: i64 = conn.query_row(
                "SELECT COUNT(*) FROM activity_items WHERE user_id=? AND source_type='Message' AND source_id=?",
                params![JASON, message],
                |r| r.get(0),
            )?;
            assert_eq!((unread, mentions), (0, 0));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_unfinished_stream_ends_quietly_once_the_agent_loses_the_dm() {
    use super::presenters::test_support::KEVIN;
    let a = personal().await;
    let room = a
        .db()
        .write(|tx| {
            Ok(Room::create_named_direct_for(tx, "Group", DAVID, &[DAVID, JASON, KEVIN])?.id)
        })
        .await
        .unwrap();
    let started = tool(
        &a,
        "start_stream",
        json!({"room_id":room,"markdown_source":format!("Hello <@{JASON}>")}),
    )
    .await;
    let stream = started["result"]["structuredContent"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("{started}"));
    a.db()
        .write(move |tx| {
            Room::find(tx.conn(), room)?.leave_direct(tx, DAVID)?;
            assert!(campfire_db::Message::find(tx.conn(), stream)?.finalize_stream(tx)?);
            Ok(())
        })
        .await
        .unwrap();
    a.db()
        .read(move |conn| {
            assert!(!campfire_db::Message::find(conn, stream)?.streaming);
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM activity_items WHERE source_type='Message' AND source_id=?",
                    [stream],
                    |r| r.get::<_, i64>(0)
                )?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_paused_agents_unfinished_stream_ends_quietly() {
    use super::presenters::test_support::DIRECT_DAVID_JASON as DM;
    let a = personal().await;
    let started = tool(
        &a,
        "start_stream",
        json!({"room_id":DM,"markdown_source":format!("Hello <@{JASON}>")}),
    )
    .await;
    let stream = started["result"]["structuredContent"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("{started}"));
    let notified = a
        .db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE agents SET paused_at=? WHERE id=?",
                params![tx.now(), AGENT],
            )?;
            assert!(campfire_db::Message::find(tx.conn(), stream)?.finalize_stream(tx)?);
            Ok(tx.conn().query_row(
                "SELECT COUNT(*) FROM activity_items WHERE source_type='Message' AND source_id=?",
                [stream],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(notified, 0);
}

#[tokio::test]
async fn an_agent_that_only_posts_is_not_shown_the_threads_name() {
    use super::presenters::test_support::DIRECT_DAVID_JASON as DM;
    let a = personal().await;
    let thread = a
        .db()
        .write(|tx| {
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: DM,
                    creator_id: JASON,
                    name: Some("Salary review".into()),
                    ..Default::default()
                },
            )?;
            Ok(thread.id)
        })
        .await
        .unwrap();
    for (chosen, named) in [
        (r#"["post_messages"]"#, false),
        (r#"["post_messages","read_messages"]"#, true),
    ] {
        a.db()
            .write(move |tx| {
                tx.conn().execute(
                    "UPDATE agents SET chosen_capabilities=? WHERE id=?",
                    params![chosen, AGENT],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let post = tool(
            &a,
            "post_message",
            json!({"room_id":DM,"thread_id":thread,"body":chosen}),
        )
        .await;
        assert_eq!(post["result"]["isError"], false, "{post}");
        assert_eq!(post.to_string().contains("Salary review"), named, "{post}");
    }
}

#[tokio::test]
async fn owner_dm_history_has_normal_payloads_and_scoped_quotes() {
    use super::presenters::test_support::{DIRECT_DAVID_JASON as DM, KEVIN};
    use campfire_db::{Message, NewMessage};
    let a = personal().await;
    let mut owner = a.sign_in(DAVID).await;
    let uploaded=owner.write(Req::new(Method::POST,"/api/v1/uploads").json_body(&json!({"filename":"personal.txt","contentType":"text/plain","byteSize":4,"checksum":campfire_storage::key::checksum(b"test")}))).await;
    assert_eq!(uploaded.status.as_u16(), 201, "{}", uploaded.text());
    let upload: campfire_api_types::DirectUpload = serde_json::from_slice(&uploaded.body).unwrap();
    assert_eq!(
        owner
            .send(
                Req::new(Method::PUT, &upload.upload_url)
                    .header("content-type", "text/plain")
                    .header("content-length", "4")
                    .body(b"test".as_slice())
            )
            .await
            .status
            .as_u16(),
        204
    );
    let blob = campfire_storage::paths::verify_signed_blob_id(
        &*a.booted.app.storage.verifier,
        &upload.signed_id,
        a.booted.app.clock.now(),
    )
    .unwrap();
    let (history, file, forward, note, reply, inaccessible) = a
        .db()
        .write(move |tx| {
            let post = |tx: &mut campfire_db::Tx<'_>, room_id, text: &str| {
                Message::create(
                    tx,
                    NewMessage {
                        room_id,
                        creator_id: JASON,
                        markdown_source: Some(text.into()),
                        ..Default::default()
                    },
                )
            };
            let history = post(tx, DM, "Earlier history")?;
            let file = Message::create(
                tx,
                NewMessage {
                    room_id: DM,
                    creator_id: DAVID,
                    attachment_blob_id: Some(blob),
                    attachment_spoilers: vec![true],
                    ..Default::default()
                },
            )?;
            let forward = Message::create(
                tx,
                NewMessage {
                    room_id: DM,
                    creator_id: JASON,
                    body: Some("<p>Forwarded text</p>".into()),
                    forwarded_from_message_id: Some(history.id),
                    forwarded_at: Some(tx.now()),
                    ..Default::default()
                },
            )?;
            let note = Message::create(
                tx,
                NewMessage {
                    room_id: DM,
                    creator_id: JASON,
                    body: Some("<p>System note</p>".into()),
                    system_note: true,
                    ..Default::default()
                },
            )?;
            let reply = Message::create(
                tx,
                NewMessage {
                    room_id: DM,
                    creator_id: DAVID,
                    markdown_source: Some("Same room quote".into()),
                    reply_to_message_id: Some(history.id),
                    ..Default::default()
                },
            )?;
            let elsewhere =
                Room::create_named_direct_for(tx, "Other people", JASON, &[JASON, KEVIN])?;
            let secret = post(tx, elsewhere.id, "Other room secret")?;
            let inaccessible = post(tx, DM, "Hidden quote")?;
            tx.conn().execute(
                "UPDATE messages SET reply_to_message_id=? WHERE id=?",
                params![secret.id, inaccessible.id],
            )?;
            tx.conn().execute("UPDATE active_storage_blobs SET metadata=json_set(COALESCE(metadata,'{}'),'$.poll_media',json('true')) WHERE id=?",[blob])?;
            Ok((
                history.id,
                file.id,
                forward.id,
                note.id,
                reply.id,
                inaccessible.id,
            ))
        })
        .await
        .unwrap();
    let read = tool(&a, "read_messages", json!({"room_id":DM})).await;
    let rows = read["result"]["structuredContent"]["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("{read}"));
    for id in [history, file, forward, note, reply, inaccessible] {
        let row = rows
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("missing {id}: {read}"));
        assert!(row["body"]["html"].is_string(), "{row}");
    }
    assert_eq!(
        rows.iter().find(|r| r["id"] == reply).unwrap()["reply_to"]["body"]["plain_text"],
        "Earlier history"
    );
    assert_eq!(
        rows.iter().find(|r| r["id"] == inaccessible).unwrap()["reply_to"]["deleted"],
        true
    );
    assert!(!read.to_string().contains("Other room secret"));
    assert!(rows.iter().find(|r| r["id"] == forward).unwrap()["forwarded"].is_object());
    assert_eq!(
        rows.iter().find(|r| r["id"] == file).unwrap()["attachments"][0]["filename"],
        "personal.txt"
    );
    let blob = a.db().read(move |conn| {
        let blob:i64=conn.query_row("SELECT blob_id FROM active_storage_attachments WHERE record_type='Message' AND record_id=? LIMIT 1",[file],|r|r.get(0))?;
        campfire_storage::Blob::find(conn,blob).map_err(|e|campfire_db::Error::Other(e.to_string()))
    }).await.unwrap().unwrap();
    let path =
        campfire_storage::paths::blob_proxy_path(&*a.booted.app.storage.verifier, &blob, None);
    let download = request(&a, Method::GET, &path, json!({})).await;
    assert_eq!(download.status.as_u16(), 200, "{}", download.text());
    for (chosen, paused, status) in [
        (r#"["read_messages"]"#, false, 200),
        (r#"["post_messages"]"#, false, 404),
        (r#"["read_messages"]"#, true, 404),
        (r#"["read_messages"]"#, false, 200),
    ] {
        a.db()
            .write(move |tx| {
                tx.conn().execute(
                    "UPDATE agents SET chosen_capabilities=?,paused_at=? WHERE id=?",
                    params![chosen, paused.then(|| tx.now()), AGENT],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            request(&a, Method::GET, &path, json!({}))
                .await
                .status
                .as_u16(),
            status,
            "{chosen} paused={paused}"
        );
    }
    let page = tool(
        &a,
        "read_messages",
        json!({"room_id":DM,"before":file,"limit":1}),
    )
    .await;
    assert_eq!(
        page["result"]["structuredContent"]["messages"][0]["id"], history,
        "{page}"
    );
    for sql in [
        "UPDATE agents SET paused_at=CURRENT_TIMESTAMP WHERE id=?",
        "UPDATE agents SET paused_at=NULL,suspended_at=CURRENT_TIMESTAMP WHERE id=?",
        "UPDATE agents SET suspended_at=NULL WHERE id=?",
    ] {
        a.db().write(move |tx|{tx.conn().execute(sql,[AGENT])?; if sql.ends_with("suspended_at=NULL WHERE id=?") {tx.conn().execute("UPDATE accounts SET settings=json_set(COALESCE(settings,'{}'),'$.member_agents_enabled',json('false'))",[])?;} Ok(())}).await.unwrap();
        let response=request(&a,Method::POST,"/agents/mcp",json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read_messages","arguments":{"room_id":DM}}})).await;
        assert!(
            matches!(response.status.as_u16(), 401 | 403)
                || response.json()["result"]["isError"] == true,
            "{}",
            response.text()
        );
    }
}
