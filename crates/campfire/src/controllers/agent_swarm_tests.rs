use std::{sync::Arc, time::Duration};

use campfire_db::{
    AgentGrant, ChannelThread, NewChannelThread, NewGrant, Room, RoomType,
    models::swarm::{boards, domain::Stakes, now_ms, tasks},
};
use campfire_kit::{FrozenClock, Method};
use rusqlite::params;
use serde_json::{Value, json};

use super::agent_http_tests::{AGENT, SECRET, initialize, setup};
use super::presenters::test_support::{BENDER, DAVID, Reply, Req, SEED_NOW, TestApp};

const REQUEST: &str = "Review the attachment and summarize the findings.";

async fn managed_board() -> (TestApp, i64) {
    let app = setup().await.without_job_runner().await;
    let board = enroll(&app).await;
    (app, board)
}

pub(super) async fn enroll(app: &TestApp) -> i64 {
    enroll_named(app, "Managed board").await
}

async fn enroll_named(app: &TestApp, name: &'static str) -> i64 {
    app.db()
        .write_durable(move |tx| {
            let board = Room::create_for(
                tx,
                RoomType::Board,
                Some(name),
                DAVID,
                &[DAVID, BENDER],
            )?
            .id;
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: AGENT,
                    room_id: Some(board),
                    capability: "read_messages".into(),
                    granted_by_id: DAVID,
                    ..Default::default()
                },
            )?;
            boards::set_enabled(tx, board, DAVID, true)?;
            boards::set_enrolled(tx, board, AGENT, DAVID, true)?;
            Ok(board)
        })
        .await
        .unwrap()
}

async fn add_task(app: &TestApp, board: i64) -> i64 {
    add_task_as(app, board, DAVID, None).await
}

async fn add_task_as(app: &TestApp, board: i64, manager: i64, stakes: Option<Stakes>) -> i64 {
    app.db()
        .write_durable(move |tx| {
            let task = ChannelThread::create_board_post(
                tx,
                NewChannelThread {
                    room_id: board,
                    creator_id: manager,
                    name: Some("Managed post".into()),
                    work_status: Some("planned".into()),
                    ..Default::default()
                },
                Some(REQUEST.into()),
            )?
            .id;
            let deadline = now_ms(tx.now()) + 120_000;
            tasks::create(tx, task, manager, stakes, Some(deadline))?;
            Ok(task)
        })
        .await
        .unwrap()
}

fn request(method: Method, path: &str, body: Value) -> Req {
    let req = Req::new(method, path).header("authorization", &format!("Bearer {SECRET}"));
    if body.is_null() {
        req.header("accept", "application/json")
    } else {
        req.json_body(&body)
    }
}

async fn post(app: &TestApp, path: &str, body: Value) -> Reply {
    app.anonymous()
        .send(request(Method::POST, path, body))
        .await
}

async fn rpc(app: &TestApp, method: &str, params: Value) -> Value {
    let reply = post(
        app,
        "/agents/mcp",
        json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
    )
    .await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    reply.json()["result"].clone()
}

async fn tool(app: &TestApp, name: &str, args: Value) -> Value {
    rpc(app, "tools/call", json!({"name":name,"arguments":args})).await
}

async fn claim(app: &TestApp, board: i64) -> Value {
    let reply = post(
        app,
        &format!("/agents/boards/{board}/tasks/claim"),
        json!({}),
    )
    .await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    reply.json()["claim"].clone()
}

#[tokio::test]
async fn swarm_rest_and_mcp_share_lease_authority_and_fences() {
    let (app, board) = managed_board().await;
    assert!(claim(&app, board).await.is_null());
    let task = add_task(&app, board).await;
    let listed = app
        .anonymous()
        .send(request(
            Method::GET,
            &format!("/agents/boards/{board}/tasks"),
            Value::Null,
        ))
        .await;
    assert_eq!(listed.status.as_u16(), 200, "{}", listed.text());
    assert_eq!(listed.json()["tasks"][0]["task_id"], task);
    assert!(!listed.text().contains(REQUEST));
    let payload = listed.json()["tasks"][0].clone();
    app.db()
        .read(move |conn| {
            let body: String = conn.query_row(
                "SELECT p.body FROM agent_exposures e JOIN swarm_items i ON i.id=e.source_id
             JOIN swarm_item_payloads p ON p.item_id=i.id WHERE e.agent_id=? AND i.source_id=?",
                params![AGENT, format!("managed:task:{task}")],
                |row| row.get(0),
            )?;
            assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), payload);
            Ok(())
        })
        .await
        .unwrap();

    let first = claim(&app, board).await;
    assert_eq!(first["task_id"], task);
    assert!(first["request"].as_str().unwrap().contains(REQUEST));
    let fence = json!({"fence": first["fence"]});
    let renewed = tool(
        &app,
        "swarm_renew",
        json!({"task_id":task,"fence":first["fence"]}),
    )
    .await;
    assert_eq!(renewed["isError"], false, "{renewed}");
    assert_eq!(
        renewed["structuredContent"]["generation"],
        first["generation"]
    );
    let released = post(
        &app,
        &format!("/agents/tasks/{task}/lease/release"),
        fence.clone(),
    )
    .await;
    assert_eq!(released.status.as_u16(), 200, "{}", released.text());
    let second = tool(&app, "swarm_claim", json!({"board_id":board})).await;
    assert_eq!(second["isError"], false, "{second}");
    let second = &second["structuredContent"]["claim"];
    assert_eq!(second["task_id"], task);
    assert_eq!(
        second["generation"],
        first["generation"].as_i64().unwrap() + 1
    );
    assert_ne!(second["fence"], first["fence"]);

    let stale = post(&app, &format!("/agents/tasks/{task}/lease/renew"), fence).await;
    assert_eq!(stale.status.as_u16(), 409, "{}", stale.text());
    assert_eq!(stale.json()["error"], "lease_lost");
    let stale = tool(
        &app,
        "swarm_release",
        json!({"task_id":task,"fence":first["fence"]}),
    )
    .await;
    assert_eq!(stale["isError"], true);
    assert_eq!(stale["structuredContent"]["error"], "lease_lost");
    assert_eq!(stale["structuredContent"]["status"], "conflict");
}

#[tokio::test]
async fn swarm_report_replays_across_transports_and_rejects_conflicting_retry() {
    let (app, board) = managed_board().await;
    let task = add_task(&app, board).await;
    let first = claim(&app, board).await;
    let path = format!("/agents/tasks/{task}/report");
    let mut report = json!({"fence":first["fence"],"kind":"done","body":"Summarized."});
    let missing_key = post(&app, &path, report.clone()).await;
    assert_eq!(missing_key.status.as_u16(), 422, "{}", missing_key.text());
    let accepted = app
        .anonymous()
        .send(request(Method::POST, &path, report.clone()).header("idempotency-key", "report-1"))
        .await;
    assert_eq!(accepted.status.as_u16(), 200, "{}", accepted.text());
    let receipt = accepted.json();
    assert!(receipt["report_id"].as_i64().unwrap() > 0);

    report["idempotency_key"] = json!("report-1");
    let retry = post(&app, &path, report.clone()).await;
    assert_eq!(retry.status.as_u16(), 200, "{}", retry.text());
    assert_eq!(retry.json(), receipt);
    report["task_id"] = json!(task);
    let retry = tool(&app, "swarm_report", report.clone()).await;
    assert_eq!(retry["isError"], false, "{retry}");
    assert_eq!(retry["structuredContent"], receipt);

    report["body"] = json!("Different text.");
    let conflict = post(&app, &path, report).await;
    assert_eq!(conflict.status.as_u16(), 409, "{}", conflict.text());
    assert_eq!(conflict.json()["error"], "conflict");
}

async fn wait_for_subscriber(app: &TestApp) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while app.booted.app.work_wake.waiter_count() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("claim wait subscribed to work notifications");
}

#[tokio::test]
async fn swarm_claim_rechecks_pause_and_credential_revocation_during_wait() {
    let (app, board) = managed_board().await;
    let path = format!("/agents/boards/{board}/tasks/claim");
    for (statement, expected) in [
        ("UPDATE agents SET paused_at=? WHERE id=?", "agent_paused"),
        (
            "UPDATE agent_credentials SET revoked_at=? WHERE agent_id=?",
            "forbidden",
        ),
    ] {
        let waiting = post(&app, &path, json!({"wait_seconds":5}));
        tokio::pin!(waiting);
        tokio::select! {
            reply = &mut waiting => panic!("claim ended before policy changed: {}", reply.text()),
            () = wait_for_subscriber(&app) => {},
        }
        app.db()
            .write(move |tx| {
                tx.conn().execute(statement, params![tx.now(), AGENT])?;
                Ok(())
            })
            .await
            .unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("a waiting claim noticed the policy change within one second");
        assert_eq!(reply.status.as_u16(), 403, "{}", reply.text());
        assert_eq!(reply.json()["error"], expected);
        app.db()
            .write(|tx| {
                tx.conn()
                    .execute("UPDATE agents SET paused_at=NULL WHERE id=?", [AGENT])?;
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn swarm_claim_wakes_for_new_work_and_lists_only_to_enrolled_workers() {
    let (app, board) = managed_board().await;
    let path = format!("/agents/boards/{board}/tasks");
    let claim_path = format!("{path}/claim");
    let inventory = rpc(&app, "tools/list", json!({})).await;
    let tools = inventory["tools"].as_array().unwrap();
    for name in [
        "swarm_claim",
        "swarm_renew",
        "swarm_release",
        "swarm_report",
    ] {
        assert!(tools.iter().any(|tool| tool["name"] == name), "{name}");
    }
    let oversize_wait = post(&app, &claim_path, json!({"wait_seconds":26})).await;
    assert_eq!(oversize_wait.status.as_u16(), 422);

    let waiting = post(&app, &claim_path, json!({"wait_seconds":5}));
    tokio::pin!(waiting);
    tokio::select! {
        reply = &mut waiting => panic!("claim ended before work arrived: {}", reply.text()),
        () = wait_for_subscriber(&app) => {},
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut waiting)
            .await
            .is_err(),
        "an empty board must leave the long poll pending"
    );
    let task = add_task(&app, board).await;
    app.booted.app.work_wake.wake(board);
    let reply = tokio::time::timeout(Duration::from_millis(500), waiting)
        .await
        .expect("the same-process notification woke the waiter");
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    assert_eq!(reply.json()["claim"]["task_id"], task);

    app.db()
        .write_durable(move |tx| boards::set_enrolled(tx, board, AGENT, DAVID, false))
        .await
        .unwrap();
    let denied = app
        .anonymous()
        .send(request(Method::GET, &path, Value::Null))
        .await;
    assert_eq!(denied.status.as_u16(), 403, "{}", denied.text());
    assert_eq!(denied.json()["error"], "forbidden");
}

#[tokio::test]
async fn swarm_periodic_sweep_releases_expired_lease_and_fences_late_report() {
    use crate::jobs::periodic::{PeriodicIntervals, periodic};

    let clock = Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap()));
    let app = TestApp::boot_with_clock(clock.clone())
        .await
        .expect("the frozen default seed")
        .without_job_runner()
        .await;
    initialize(&app).await;
    let board = enroll(&app).await;
    let task = add_task(&app, board).await;
    let first = claim(&app, board).await;
    let mut periodic = periodic(PeriodicIntervals {
        reminders: Duration::from_secs(30),
        retention: Duration::from_secs(3600),
    });
    periodic.retain_tasks(&["swarm expiry sweep"]);
    let generation = app.db().write_generation();
    periodic
        .tick(app.booted.app.clone(), app.db().env().now())
        .await;
    assert_eq!(app.db().write_generation(), generation);
    clock.advance(jiff::SignedDuration::from_secs(65));
    let wake = app.booted.app.work_wake.subscribe(board);
    let ran = periodic
        .tick(app.booted.app.clone(), app.db().env().now())
        .await;
    assert_eq!(ran, ["swarm expiry sweep"]);
    assert!(wake.has_changed());
    let reason = app
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT end_reason FROM swarm_leases WHERE task_id=? AND generation=1",
                [task],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(reason, "expired");

    let second = claim(&app, board).await;
    assert_eq!(second["task_id"], task);
    assert_eq!(
        second["generation"],
        first["generation"].as_i64().unwrap() + 1
    );
    let stale = post(
        &app,
        &format!("/agents/tasks/{task}/report"),
        json!({"fence":first["fence"],"kind":"done","body":"Late.","idempotency_key":"late"}),
    )
    .await;
    assert_eq!(stale.status.as_u16(), 409, "{}", stale.text());
    assert_eq!(stale.json()["error"], "lease_lost");
}

#[tokio::test]
async fn swarm_board_creator_can_review_in_activity_and_both_human_endpoints() {
    let app = setup().await.without_job_runner().await;
    use super::presenters::test_support::KEVIN;
    let board = app
        .db()
        .write(|tx| {
            let viewer = campfire_db::User::find(tx.conn(), KEVIN)?;
            assert!(!viewer.is_administrator());
            tx.conn().execute(
                "UPDATE agents SET owner_id=? WHERE id=?",
                params![DAVID, AGENT],
            )?;
            let board = Room::create_for(
                tx,
                RoomType::Board,
                Some("Manager review"),
                KEVIN,
                &[KEVIN, DAVID, BENDER],
            )?;
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: AGENT,
                    room_id: Some(board.id),
                    capability: "read_messages".into(),
                    granted_by_id: DAVID,
                    ..Default::default()
                },
            )?;
            Ok(board.id)
        })
        .await
        .unwrap();

    let mut manager = app.sign_in(KEVIN).await;
    let settings = manager
        .write(
            Req::new(Method::PUT, &format!("/api/v1/rooms/{board}/swarm"))
                .json_body(&json!({"enabled":true})),
        )
        .await;
    assert_eq!(settings.status.as_u16(), 200, "{}", settings.text());
    let enrolled = manager
        .write(Req::new(
            Method::POST,
            &format!("/api/v1/rooms/{board}/swarm/agents/{AGENT}"),
        ))
        .await;
    assert_eq!(enrolled.status.as_u16(), 200, "{}", enrolled.text());

    let forged = post(
        &app,
        "/agents/approvals",
        json!({
            "action":"swarm.review_report","summary":"Forged review","room_id":board,
            "external_id":"forged-review"
        }),
    )
    .await;
    assert_eq!(forged.status.as_u16(), 422, "{}", forged.text());

    for (classic, decision) in [(true, "approved"), (false, "denied")] {
        let task = app
            .db()
            .write(move |tx| {
                Ok(ChannelThread::create_board_post(
                    tx,
                    NewChannelThread {
                        room_id: board,
                        creator_id: KEVIN,
                        name: Some("Task for review".into()),
                        work_status: Some("planned".into()),
                        ..Default::default()
                    },
                    Some(REQUEST.into()),
                )?
                .id)
            })
            .await
            .unwrap();
        let opted = manager
            .write(
                Req::new(Method::POST, &format!("/api/v1/work/{task}/swarm"))
                    .json_body(&json!({"stakes":"high"})),
            )
            .await;
        assert_eq!(opted.status.as_u16(), 201, "{}", opted.text());
        let lease = claim(&app, board).await;
        assert_eq!(lease["task_id"], task);
        let report = post(&app, &format!("/agents/tasks/{task}/report"), json!({
            "idempotency_key":format!("review-{task}"),"fence":lease["fence"],
            "kind":"infeasible","body":"I could not verify the data.",
            "evidence":{"obstacle":"Data absent","attempted":"Looked in the thread","alternatives":"Ask the owner"}
        })).await;
        assert_eq!(report.status.as_u16(), 200, "{}", report.text());
        let detail = manager.get(&format!("/api/v1/work/{task}/swarm")).await;
        assert_eq!(detail.status.as_u16(), 200, "{}", detail.text());
        let detail = detail.json();
        assert_eq!(detail["task"]["phase"], "review");
        assert_eq!(detail["reports"][0]["evidence"]["obstacle"], "Data absent");
        let approval = detail["task"]["approvalId"].as_i64().unwrap();
        let inbox = manager.get("/api/v1/activity?type=agents").await;
        assert_eq!(inbox.status.as_u16(), 200, "{}", inbox.text());
        assert!(
            inbox.json()["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["source"]["sourceId"] == approval
                    && item["source"]["threadId"] == task),
            "{}",
            inbox.text()
        );

        let forbidden_cancel = app
            .anonymous()
            .send(request(
                Method::DELETE,
                &format!("/agents/approvals/{approval}"),
                Value::Null,
            ))
            .await;
        assert_eq!(
            forbidden_cancel.status.as_u16(),
            403,
            "{}",
            forbidden_cancel.text()
        );
        let grant_id = app
            .db()
            .write(move |tx| {
                let grant = AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id: AGENT,
                        room_id: Some(board),
                        capability: "external_action".into(),
                        granted_by_id: DAVID,
                        ..Default::default()
                    },
                )?;
                Ok(grant.id)
            })
            .await
            .unwrap();
        let cancelled = app
            .anonymous()
            .send(request(
                Method::DELETE,
                &format!("/agents/approvals/{approval}"),
                Value::Null,
            ))
            .await;
        assert_eq!(cancelled.status.as_u16(), 422, "{}", cancelled.text());
        app.db()
            .write(move |tx| {
                let mut grant = AgentGrant::find(tx.conn(), grant_id)?.unwrap();
                grant.revoke(tx)?;
                Ok(())
            })
            .await
            .unwrap();
        let req = if classic {
            Req::new(Method::PATCH, &format!("/agent_approvals/{approval}.json"))
                .json_body(&json!({"decision":decision}))
        } else {
            Req::new(
                Method::PATCH,
                &format!("/api/v1/agent_approvals/{approval}"),
            )
            .json_body(&json!({"decision":decision}))
        };
        let decided = manager.write(req).await;
        assert_eq!(decided.status.as_u16(), 200, "{}", decided.text());
        assert_eq!(decided.json()["status"], decision);
        let after = manager
            .get(&format!("/api/v1/work/{task}/swarm"))
            .await
            .json();
        let (phase, attempt) = if classic { ("closed", 1) } else { ("open", 2) };
        assert_eq!(after["task"]["phase"], phase);
        assert_eq!(after["task"]["attempt"], attempt);
        assert!(after["task"]["approvalId"].is_null());
    }
}

pub(super) async fn pending_review(app: &TestApp, board: i64, manager: i64) -> (i64, i64) {
    let task = add_task_as(app, board, manager, Some(Stakes::High)).await;
    let lease = claim(app, board).await;
    assert_eq!(lease["task_id"], task);
    let report = post(
        app,
        &format!("/agents/tasks/{task}/report"),
        json!({"fence":lease["fence"],"kind":"done","body":"Board-only report", "idempotency_key":format!("test-{task}")}),
    )
    .await;
    assert_eq!(report.status.as_u16(), 200, "{}", report.text());
    let id = app
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT active_approval_id FROM swarm_tasks WHERE thread_id=?",
                [task],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
    (task, id)
}

#[tokio::test]
async fn swarm_removed_managers_cannot_access_board_work_reviews_or_inbox() {
    use super::presenters::test_support::KEVIN;
    let app = setup().await.without_job_runner().await;
    let board = app
        .db()
        .write_durable(|tx| {
            assert!(campfire_db::User::find(tx.conn(), DAVID)?.is_administrator());
            let board = Room::create_for(
                tx,
                RoomType::Board,
                Some("Private review board"),
                KEVIN,
                &[KEVIN, DAVID, BENDER],
            )?
            .id;
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: AGENT,
                    room_id: Some(board),
                    capability: "read_messages".into(),
                    granted_by_id: DAVID,
                    ..Default::default()
                },
            )?;
            boards::set_enabled(tx, board, KEVIN, true)?;
            boards::set_enrolled(tx, board, AGENT, KEVIN, true)?;
            Ok(board)
        })
        .await
        .unwrap();
    let (task, approval) = pending_review(&app, board, KEVIN).await;
    let mut creator = app.sign_in(KEVIN).await;
    let mut admin = app.sign_in(DAVID).await;
    let activity = "/api/v1/activity?type=agents";
    for viewer in [&mut creator, &mut admin] {
        let inbox = viewer.get(activity).await.json();
        assert!(
            inbox["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["source"]["sourceId"] == approval)
        );
    }
    let history = format!("/api/v1/agents/{AGENT}/approvals");
    let before = admin.get(&history).await;
    assert_eq!(before.status.as_u16(), 200, "{}", before.text());
    assert!(before.text().contains("Private review board"));
    let hold =
        campfire_api::test_hooks::hold_before_approval_page_snapshot(app.db().path(), AGENT);
    let (during_revocation, ()) = tokio::join!(admin.get(&history), async {
        hold.reached.wait().await;
        app.db()
            .write(move |tx| {
                tx.conn().execute(
                    "DELETE FROM memberships WHERE room_id=? AND user_id IN (?,?)",
                    params![board, KEVIN, DAVID],
                )?;
                for user in [KEVIN, DAVID] {
                    assert!(!boards::can_manage(tx.conn(), board, user)?);
                    assert!(!campfire_db::AgentApproval::has_reviews_for_manager(
                        tx.conn(),
                        AGENT,
                        user
                    )?);
                    let history = campfire_db::AgentApproval::history_page_for_viewer(
                        tx.conn(),
                        AGENT,
                        None,
                        tx.now(),
                        None,
                        user,
                    )?;
                    assert!(history.iter().all(|row| row.id != approval));
                }
                Ok(())
            })
            .await
            .unwrap();
        hold.release.wait().await;
    });
    for page in [
        during_revocation,
        admin.get(&history).await,
        creator.get(&history).await,
    ] {
        assert!(
            !page.text().contains("Private review board"),
            "{}",
            page.text()
        );
        if page.status.as_u16() == 200 {
            assert!(
                page.json()["approvals"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|card| card["id"] != approval)
            );
        } else {
            assert_eq!(page.status.as_u16(), 404, "{}", page.text());
        }
    }

    for viewer in [&mut creator, &mut admin] {
        let settings = format!("/api/v1/rooms/{board}/swarm");
        let enroll = format!("{settings}/agents/{AGENT}");
        let work = format!("/api/v1/work/{task}/swarm");
        let decision = format!("/api/v1/agent_approvals/{approval}");
        for path in [&settings, &work] {
            assert_eq!(viewer.get(path).await.status.as_u16(), 404, "{path}");
        }
        for (method, path, input) in [
            (Method::PUT, settings, json!({"enabled":false})),
            (Method::POST, enroll.clone(), Value::Null),
            (Method::DELETE, enroll, Value::Null),
            (Method::POST, work.clone(), json!({})),
            (
                Method::POST,
                format!("{work}/reopen"),
                json!({"expectedAttempt":1}),
            ),
            (Method::PATCH, decision, json!({"decision":"approved"})),
        ] {
            let req = Req::new(method, &path);
            let req = if input.is_null() {
                req
            } else {
                req.json_body(&input)
            };
            let response = viewer.write(req).await;
            assert!(
                matches!(response.status.as_u16(), 403 | 404),
                "{path}: {}",
                response.text()
            );
        }
        let inbox = viewer.get(activity).await.json();
        assert!(
            inbox["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["source"]["sourceId"] != approval)
        );
    }
}

#[tokio::test]
async fn swarm_reopen_retry_preserves_the_next_claim_and_needs_expected_attempt() {
    let (app, board) = managed_board().await;
    let task = add_task(&app, board).await;
    let first = claim(&app, board).await;
    let mut manager = app.sign_in(DAVID).await;
    let path = format!("/api/v1/work/{task}/swarm/reopen");
    let missing = manager
        .write(Req::new(Method::POST, &path).json_body(&json!({})))
        .await;
    assert_eq!(missing.status.as_u16(), 422, "{}", missing.text());

    let reopen = || Req::new(Method::POST, &path).json_body(&json!({"expectedAttempt":1}));
    let accepted = manager.write(reopen()).await;
    assert_eq!(accepted.status.as_u16(), 200, "{}", accepted.text());
    assert_eq!(accepted.json()["task"]["attempt"], 2);
    let second = claim(&app, board).await;
    assert_ne!(first["fence"], second["fence"]);
    assert_eq!(second["attempt"], 2);
    let stale = manager.write(reopen()).await;
    assert_eq!(stale.status.as_u16(), 409, "{}", stale.text());

    let renew = post(
        &app,
        &format!("/agents/tasks/{task}/lease/renew"),
        json!({"fence":second["fence"]}),
    )
    .await;
    assert_eq!(renew.status.as_u16(), 200, "{}", renew.text());
    assert_eq!(renew.json()["attempt"], 2);
}

#[tokio::test]
async fn swarm_review_of_a_locked_post_returns_validation_and_leaves_approval_pending() {
    let (app, board) = managed_board().await;
    let (task, approval) = pending_review(&app, board, DAVID).await;
    app.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE channel_threads SET locked_at=? WHERE id=?",
                params![tx.now(), task],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let mut viewer = app.sign_in(DAVID).await;
    for path in [
        format!("/api/v1/agent_approvals/{approval}"),
        format!("/agent_approvals/{approval}.json"),
    ] {
        let reply = viewer
            .write(Req::new(Method::PATCH, &path).json_body(&json!({"decision":"denied"})))
            .await;
        assert_eq!(reply.status.as_u16(), 422, "{path}: {}", reply.text());
    }
    app.db()
        .read(move |conn| {
            let status = campfire_db::AgentApproval::find(conn, approval)?
                .unwrap()
                .status;
            assert_eq!(status, "pending");
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn swarm_ban_and_bulk_grant_revocation_fence_even_after_access_returns() {
    let (app, board) = managed_board().await;
    let task = add_task(&app, board).await;
    for revoke in 0..4 {
        let lease = claim(&app, board).await;
        assert_eq!(lease["task_id"], task);
        app.db()
            .write(move |tx| {
                if revoke == 0 {
                    for status in [2, 0] {
                        tx.conn().execute(
                            "UPDATE users SET status=? WHERE id=?",
                            params![status, BENDER],
                        )?;
                    }
                    return Ok(());
                }
                let count = match revoke {
                    1 => AgentGrant::revoke_for_user(tx, BENDER)?,
                    2 => AgentGrant::revoke_for_membership(tx, BENDER, board)?,
                    _ => AgentGrant::revoke_for_room(tx, board)?,
                };
                assert!(count > 0);
                AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id: AGENT,
                        room_id: Some(board),
                        capability: "read_messages".into(),
                        granted_by_id: DAVID,
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let stale = post(
            &app,
            &format!("/agents/tasks/{task}/lease/renew"),
            json!({"fence":lease["fence"]}),
        )
        .await;
        assert_eq!(
            stale.status.as_u16(),
            409,
            "revocation {revoke}: {}",
            stale.text()
        );
        assert_eq!(stale.json()["error"], "lease_lost");
    }
}

#[tokio::test]
async fn swarm_agent_write_responses_and_approval_reads_obey_board_isolation() {
    let (app, board) = managed_board().await;
    let (_, approval) = pending_review(&app, board, DAVID).await;
    let (root, work, poll) = app
        .db()
        .write(move |tx| {
            for capability in [
                "post_messages",
                "react",
                "manage_threads",
                "external_action",
            ] {
                AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id: AGENT,
                        room_id: Some(board),
                        capability: capability.into(),
                        granted_by_id: DAVID,
                        ..Default::default()
                    },
                )?;
            }
            let work = ChannelThread::create_board_post(
                tx,
                NewChannelThread {
                    room_id: board,
                    creator_id: DAVID,
                    name: Some("Unopted board post".into()),
                    work_status: Some("planned".into()),
                    work_owner_id: Some(BENDER),
                    ..Default::default()
                },
                Some("Managed board work contents".into()),
            )?
            .id;
            let parent_id = tx.conn().query_row(
                "SELECT id FROM messages WHERE thread_id=? AND board_post_opener",
                [work],
                |row| row.get(0),
            )?;
            let parent = campfire_db::Message::find(tx.conn(), parent_id)?;
            let poll = campfire_db::Poll::create_for_message(
                tx,
                &parent,
                campfire_db::NewPoll {
                    labels: vec!["A".into(), "B".into()],
                    multiple: false,
                    anonymous: false,
                    closes_at: None,
                },
            )?;
            Ok((parent.id, work, poll.id))
        })
        .await
        .unwrap();
    let reply_args =
        json!({"room_id":board,"thread_id":work,"body":"A reply","reply_to_message_id":root});
    let replied = tool(&app, "post_message", reply_args.clone()).await;
    assert_eq!(replied["isError"], false, "{replied}");
    let reply = &replied["structuredContent"];
    assert_eq!(reply["reply_to"]["id"], root);
    assert!(reply.to_string().contains("Managed board work contents"));
    assert_eq!(reply["thread_context"]["id"], work);
    let read_poll = tool(&app, "get_poll", json!({"room_id":board,"poll_id":poll})).await;
    assert_eq!(read_poll["isError"], false, "{read_poll}");
    assert_eq!(read_poll["structuredContent"]["id"], poll);
    let shown = tool(&app, "get_approval", json!({"approval_id":approval})).await;
    assert_eq!(shown["isError"], false, "{shown}");
    assert_eq!(shown["structuredContent"]["id"], approval);
    let after = app.db().read(move |conn| {
        Ok(conn.query_row(
            "SELECT count(*) FROM agent_exposures e JOIN swarm_items i ON i.id=e.source_id
             WHERE i.room_id=? AND (i.source_id LIKE 'post:message:%' OR i.source_id LIKE 'poll:%' OR i.source_id LIKE 'approval:%')",
            [board], |r|r.get::<_,i64>(0),
        )?)
    }).await.unwrap();
    assert_eq!(after, 3);

    let visible = app.db().write_durable(move |tx| {
        boards::set_enrolled(tx, board, AGENT, DAVID, false)?;
        let visible = campfire_db::AgentApproval::create(tx, campfire_db::NewApproval {
            agent_id: AGENT, action: "deploy.preview".into(), summary: "Unscoped control".into(),
            ..Default::default()
        })?.id;
        tx.conn().execute(
            "WITH RECURSIVE approvals(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM approvals WHERE n<110)
             INSERT INTO agent_approvals(agent_id,room_id,action,summary,expires_at,created_at,updated_at)
             SELECT ?1,?2,'deploy.preview','Hidden board approval',?3,?4,?4 FROM approvals",
            params![AGENT, board, tx.now().since(jiff::SignedDuration::from_hours(1)), tx.now()],
        )?;
        Ok(visible)
    }).await.unwrap();
    for personal in [false, true] {
        if personal {
            app.db()
                .write(|tx| {
                    tx.conn().execute(
                        "DELETE FROM agent_grants WHERE agent_id=? AND capability='external_action'",
                        [AGENT],
                    )?;
                    tx.conn().execute(
                        "UPDATE agents SET kind='personal',owner_id=? WHERE id=?",
                        params![DAVID, AGENT],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
        }
        for (name, args) in [
            ("post_message", reply_args.clone()),
            ("get_poll", json!({"room_id":board,"poll_id":poll})),
            (
                "create_poll",
                json!({"room_id":board,"question":"Denied","options":["A","B"]}),
            ),
            (
                "create_board_post",
                json!({"room_id":board,"title":"Denied","body":"Denied"}),
            ),
            ("update_work", json!({"work_id":work,"work_status":"done"})),
            (
                "update_board_post",
                json!({"post_id":work,"work_status":"done"}),
            ),
            ("set_result", json!({"post_id":work,"markdown":"Denied"})),
            ("react", json!({"message_id":root,"content":"🎉"})),
            ("pin_message", json!({"message_id":root})),
            ("unpin_message", json!({"message_id":root})),
            ("get_approval", json!({"approval_id":approval})),
        ] {
            let denied = tool(&app, name, args).await;
            assert_eq!(denied["isError"], true, "{name}: {denied}");
            assert!(!denied.to_string().contains("Managed board work contents"));
        }
        if !personal {
            for (name, args) in [
                (
                    "start_stream",
                    json!({"room_id":board,"thread_id":work,"reply_to_message_id":root}),
                ),
                (
                    "handoff_work",
                    json!({"work_id":work,"receiver_agent_id":AGENT,"summary":"Denied"}),
                ),
            ] {
                let denied = tool(&app, name, args).await;
                assert_eq!(denied["isError"], true, "{name}: {denied}");
                assert_eq!(
                    denied["structuredContent"]["error"], "forbidden",
                    "{name}: {denied}"
                );
            }
            let list = app
                .anonymous()
                .send(request(Method::GET, "/agents/approvals", Value::Null))
                .await;
            assert_eq!(list.status.as_u16(), 200, "{}", list.text());
            let page = list.json();
            let approvals = page.as_array().unwrap();
            assert!(approvals.iter().any(|row| row["id"] == visible), "{page}");
            assert!(
                approvals.iter().all(|row| row["room_id"] != board),
                "{page}"
            );
        } else {
            for path in [
                "/agents/approvals".into(),
                format!("/agents/approvals/{approval}"),
            ] {
                let reply = app
                    .anonymous()
                    .send(request(Method::GET, &path, Value::Null))
                    .await;
                assert!(
                    matches!(reply.status.as_u16(), 403 | 404),
                    "{path}: {}",
                    reply.text()
                );
            }
        }
    }
}

async fn grant_board_capabilities(
    app: &TestApp,
    board: i64,
    capabilities: &'static [&'static str],
) {
    app.db()
        .write(move |tx| {
            for &capability in capabilities {
                AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id: AGENT,
                        room_id: Some(board),
                        capability: capability.into(),
                        granted_by_id: DAVID,
                        ..Default::default()
                    },
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

async fn set_board_enrollment(app: &TestApp, board: i64, enrolled: bool) {
    app.db()
        .write_durable(move |tx| boards::set_enrolled(tx, board, AGENT, DAVID, enrolled))
        .await
        .unwrap();
}

#[tokio::test]
async fn swarm_approval_create_replay_and_cancel_require_live_enrollment_and_log_exposures() {
    let (app, board) = managed_board().await;
    let other_board = enroll_named(&app, "Other managed board").await;
    for room in [board, other_board] {
        grant_board_capabilities(&app, room, &["external_action"]).await;
    }
    let input = json!({
        "room_id":board, "action":"deploy.preview", "summary":"Managed action",
        "external_id":"managed-action",
    });
    let path = "/agents/approvals";
    let created = post(&app, path, input.clone()).await;
    assert_eq!(created.status.as_u16(), 201, "{}", created.text());
    let approval = created.json()["id"].as_i64().unwrap();
    let cancel = format!("{path}/{approval}");
    let retry = json!({"room_id":other_board, "external_id":"managed-action", "action":"deploy.preview", "summary":"Retry"});
    let exposures = || async {
        app.db()
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT count(*) FROM agent_exposures e JOIN swarm_items i ON i.id=e.source_id
                 WHERE e.agent_id=? AND i.room_id=? AND i.source_id=?",
                    params![AGENT, board, format!("approval:{approval}")],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap()
    };
    assert_eq!(exposures().await, 1);
    let replay = tool(&app, "request_approval", retry.clone()).await;
    assert_eq!(replay["structuredContent"], created.json(), "{replay}");
    assert_eq!(exposures().await, 2);

    set_board_enrollment(&app, board, false).await;
    let mut new_request = input;
    new_request["external_id"] = json!("managed-denied");
    assert_eq!(
        post(&app, path, new_request.clone()).await.status.as_u16(),
        403
    );
    for args in [new_request, retry] {
        let denied = tool(&app, "request_approval", args).await;
        assert_eq!(denied["isError"], true, "{denied}");
        assert!(denied["structuredContent"]["id"].is_null(), "{denied}");
    }
    let denied = app
        .anonymous()
        .send(request(Method::DELETE, &cancel, Value::Null))
        .await;
    assert_eq!(denied.status.as_u16(), 404, "{}", denied.text());
    assert_eq!(exposures().await, 2);
    app.db()
        .read(move |conn| {
            assert_eq!(
                campfire_db::AgentApproval::find(conn, approval)?
                    .unwrap()
                    .status,
                "pending"
            );
            assert!(
                campfire_db::AgentApproval::find_by_external_id(conn, AGENT, "managed-denied")?
                    .is_none()
            );
            Ok(())
        })
        .await
        .unwrap();

    set_board_enrollment(&app, board, true).await;
    let cancelled = app
        .anonymous()
        .send(request(Method::DELETE, &cancel, Value::Null))
        .await;
    assert_eq!(cancelled.status.as_u16(), 200, "{}", cancelled.text());
    assert_eq!(cancelled.json()["status"], "cancelled");
    assert_eq!(exposures().await, 3);
}

#[tokio::test]
async fn swarm_approval_list_checks_room_capability_before_the_page_limit() {
    let (app, board) = managed_board().await;
    let other_board = enroll_named(&app, "Other managed board").await;
    grant_board_capabilities(&app, other_board, &["external_action"]).await;
    let (visible, hidden) = app
        .db()
        .write(move |tx| {
            let mut insert = |room| {
                campfire_db::AgentApproval::create(
                    tx,
                    campfire_db::NewApproval {
                        agent_id: AGENT,
                        room_id: Some(room),
                        action: "deploy.preview".into(),
                        summary: "Board action".into(),
                        ..Default::default()
                    },
                )
                .map(|approval| approval.id)
            };
            let visible = insert(other_board)?;
            let hidden = insert(board)?;
            for _ in 0..100 {
                insert(board)?;
            }
            Ok((visible, hidden))
        })
        .await
        .unwrap();

    let shown = app
        .anonymous()
        .send(request(
            Method::GET,
            &format!("/agents/approvals/{hidden}"),
            Value::Null,
        ))
        .await;
    assert_eq!(shown.status.as_u16(), 403, "{}", shown.text());
    let listed = app
        .anonymous()
        .send(request(
            Method::GET,
            "/agents/approvals?status=pending",
            Value::Null,
        ))
        .await;
    assert_eq!(listed.status.as_u16(), 200, "{}", listed.text());
    let page = listed.json();
    let rows = page.as_array().unwrap();
    assert!(rows.iter().any(|row| row["id"] == visible), "{page}");
    assert!(rows.iter().all(|row| row["room_id"] != board), "{page}");
}

async fn ordinary_board_post(app: &TestApp, board: i64) -> i64 {
    app.db()
        .write(move |tx| {
            ChannelThread::create_board_post(
                tx,
                NewChannelThread {
                    room_id: board,
                    creator_id: DAVID,
                    name: Some("Board discussion".into()),
                    work_status: Some("planned".into()),
                    ..Default::default()
                },
                Some("Discussion opener".into()),
            )
            .map(|post| post.id)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn swarm_event_ack_requires_enrollment_for_ordinary_managed_events() {
    use campfire_db::models::agent_delivery::{AgentEvent, NewEvent};

    let (app, board) = managed_board().await;
    let thread = ordinary_board_post(&app, board).await;
    let (allowed, mention, work) = app
        .db()
        .write(move |tx| {
            let message = campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: board,
                    creator_id: DAVID,
                    thread_id: Some(thread),
                    markdown_source: Some("Board event".into()),
                    ..Default::default()
                },
            )?;
            let event = |kind: &str, message_id| {
                AgentEvent::create(
                    tx,
                    NewEvent {
                        agent_id: AGENT,
                        room_id: Some(board),
                        message_id,
                        event_type: kind.into(),
                        outcome: Some("pending".into()),
                        ..Default::default()
                    },
                )
                .map(|event| event.id)
            };
            Ok((
                event("mention", Some(message.id))?,
                event("reply", Some(message.id))?,
                event("work_assigned", None)?,
            ))
        })
        .await
        .unwrap();
    let response = post(&app, &format!("/agents/events/{allowed}/ack"), json!({})).await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    set_board_enrollment(&app, board, false).await;
    let response = post(&app, &format!("/agents/events/{mention}/ack"), json!({})).await;
    assert_eq!(response.status.as_u16(), 403, "{}", response.text());
    let ack = tool(&app, "ack_events", json!({"event_ids":[work]})).await;
    assert!(
        ack["structuredContent"]["results"][0]["error"].is_string(),
        "{ack}"
    );
    app.db()
        .read(move |conn| {
            for id in [mention, work] {
                assert_eq!(
                    AgentEvent::find(conn, id)?.unwrap().outcome.as_deref(),
                    Some("pending")
                );
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn swarm_agent_steps_slash_commands_and_stream_updates_require_live_board_access() {
    use campfire_db::{AgentSlashCommand, AgentStep, models::agent_slash_command as commands};

    let (app, board) = managed_board().await;
    grant_board_capabilities(&app, board, &["post_messages"]).await;
    let thread = ordinary_board_post(&app, board).await;
    let (own, foreign) = app
        .db()
        .write(move |tx| {
            let mut create = |creator_id| {
                campfire_db::Message::create(
                    tx,
                    campfire_db::NewMessage {
                        room_id: board,
                        creator_id,
                        thread_id: Some(thread),
                        streaming: creator_id == BENDER,
                        markdown_source: Some("Board message".into()),
                        ..Default::default()
                    },
                )
                .map(|message| message.id)
            };
            Ok((create(BENDER)?, create(DAVID)?))
        })
        .await
        .unwrap();
    let args = json!({"message_id":own, "name":"Managed step"});
    let added = tool(&app, "add_step", args.clone()).await;
    assert_eq!(added["isError"], false, "{added}");
    let step = added["structuredContent"]["id"].as_i64().unwrap();
    let command = json!({"room_id":board, "name":"managed-check"});
    let registered = tool(&app, "register_slash_command", command.clone()).await;
    assert_eq!(registered["isError"], false, "{registered}");

    set_board_enrollment(&app, board, false).await;
    for (name, args) in [
        ("add_step", args),
        ("update_step", json!({"step_id":step, "status":"done"})),
        (
            "register_slash_command",
            json!({"room_id":board, "name":"new-managed-check"}),
        ),
        ("unregister_slash_command", command),
    ] {
        let denied = tool(&app, name, args).await;
        assert_eq!(
            denied["structuredContent"]["error"], "forbidden",
            "{name}: {denied}"
        );
    }
    for name in ["append_stream", "finalize_stream"] {
        let denied = tool(&app, name, json!({"message_id":foreign, "append":" more"})).await;
        assert_eq!(
            denied["structuredContent"]["error"], "Message not found",
            "{name}: {denied}"
        );
    }
    let denied = tool(&app, "finalize_stream", json!({"message_id":own})).await;
    assert_eq!(
        denied["structuredContent"]["error"], "forbidden",
        "{denied}"
    );
    app.db()
        .write(move |tx| {
            let invoked = commands::invoke(
                tx,
                &campfire_db::slash_commands::Context {
                    user_id: DAVID,
                    room_id: board,
                    thread_id: Some(thread),
                    huddles_configured: false,
                },
                "managed-check",
                "",
            )?
            .unwrap();
            assert_eq!(invoked.kind, "error");
            assert_eq!(
                invoked.message.as_deref(),
                Some("“/managed-check” is no longer available.")
            );
            assert!(AgentSlashCommand::find_by_name(tx.conn(), board, "managed-check")?.is_some());
            assert!(
                AgentSlashCommand::find_by_name(tx.conn(), board, "new-managed-check")?.is_none()
            );
            assert_eq!(AgentStep::find(tx.conn(), step)?.unwrap().status, "running");
            assert!(campfire_db::Message::find(tx.conn(), own)?.streaming);
            let events: i64 = tx.conn().query_row(
                "SELECT count(*) FROM agent_events WHERE room_id=? AND event_type='slash_command'",
                [board],
                |r| r.get(0),
            )?;
            assert_eq!(events, 0);
            Ok(())
        })
        .await
        .unwrap();
}

async fn exposure_bodies(app: &TestApp, board: i64, source: String) -> Vec<Value> {
    app.db()
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT p.body FROM agent_exposures e JOIN swarm_items i ON i.id=e.source_id
                 JOIN swarm_item_payloads p ON p.item_id=i.id
                 WHERE e.agent_id=? AND e.source_kind='read' AND i.room_id=? AND i.source_id=?
                 ORDER BY e.epoch,e.seq",
            )?;
            let bodies = stmt
                .query_map(params![AGENT, board, source], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(bodies
                .iter()
                .map(|body| serde_json::from_str(body).unwrap())
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn swarm_fizzy_replay_checks_board_access_before_expiry_and_logs_allowed_receipts() {
    use crate::integrations::fizzy::accounts::{Account, Input};
    use campfire_db::{AgentApproval, NewApproval};

    let (app, board) = managed_board().await;
    let crypto = app.booted.app.ar_encryption.clone();
    let approval = app
        .db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE agents SET owner_id=? WHERE id=?",
                params![DAVID, AGENT],
            )?;
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: AGENT,
                    capability: "external_action".into(),
                    granted_by_id: DAVID,
                    ..Default::default()
                },
            )?;
            Account::disconnect(tx, DAVID)?;
            Account::create(
                tx,
                &crypto,
                &Input {
                    user_id: DAVID,
                    account_id: "fixture",
                    account_name: None,
                    fizzy_user_id: None,
                    fizzy_user_name: None,
                    token: "fixture-token",
                },
            )?;
            tx.conn().execute(
                "DELETE FROM agent_approvals WHERE agent_id=? AND external_id IS NULL",
                [AGENT],
            )?;
            Ok(AgentApproval::create(
                tx,
                NewApproval {
                    agent_id: AGENT,
                    room_id: Some(board),
                    action: "fizzy.close".into(),
                    summary: "Close the card".into(),
                    external_id: Some("board-card".into()),
                    ..Default::default()
                },
            )?
            .id)
        })
        .await
        .unwrap();
    let (_, review) = pending_review(&app, board, DAVID).await;
    let path = "/agents/fizzy/card_actions";
    let rest_args = json!({"kind":"close","number":42,"external_id":"board-card"});
    let mcp_args = json!({"number":42,"external_id":"board-card"});

    let rest = post(&app, path, rest_args.clone()).await;
    assert_eq!(rest.status.as_u16(), 200, "{}", rest.text());
    let receipt = rest.json();
    assert_eq!(receipt["id"], approval);
    assert_eq!(receipt["status"], "pending");
    let source = format!("approval:{approval}");
    assert_eq!(
        exposure_bodies(&app, board, source.clone()).await,
        vec![receipt.clone()]
    );
    let mcp = tool(&app, "close_fizzy_card", mcp_args.clone()).await;
    assert_eq!(mcp["isError"], false, "{mcp}");
    assert_eq!(mcp["structuredContent"], receipt);
    assert_eq!(
        exposure_bodies(&app, board, source.clone()).await,
        vec![receipt.clone(), receipt.clone()]
    );

    set_board_enrollment(&app, board, false).await;
    app.db()
        .write(move |tx| {
            let overdue = tx.now().ago(jiff::SignedDuration::from_secs(1));
            tx.conn().execute(
                "UPDATE agent_approvals SET expires_at=? WHERE id IN (?,?)",
                params![overdue, approval, review],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let rest = post(&app, path, rest_args).await;
    assert_eq!(rest.status.as_u16(), 404, "{}", rest.text());
    assert_eq!(rest.json(), json!({"error":"Approval not found"}));
    for args in [mcp_args, json!({"number":42,"external_id":[null]})] {
        let mcp = tool(&app, "close_fizzy_card", args).await;
        assert_eq!(mcp["isError"], true, "{mcp}");
        assert_eq!(
            mcp["structuredContent"],
            json!({"error":"Approval not found","status":"not_found"})
        );
    }
    app.db()
        .read(move |conn| {
            for id in [approval, review] {
                let row = AgentApproval::find(conn, id)?.unwrap();
                assert_eq!(row.status, "pending");
            }
            let row = AgentApproval::find(conn, review)?.unwrap();
            assert_eq!(row.action, "swarm.review_report");
            assert!(row.external_id.is_none());
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        exposure_bodies(&app, board, source).await,
        vec![receipt.clone(), receipt]
    );
    assert!(
        exposure_bodies(&app, board, format!("approval:{review}"))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn swarm_step_and_slash_registration_responses_log_exposures_on_rest_and_mcp() {
    let (app, board) = managed_board().await;
    grant_board_capabilities(&app, board, &["post_messages"]).await;
    let thread = ordinary_board_post(&app, board).await;
    let message = app
        .db()
        .write(move |tx| {
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: board,
                    creator_id: BENDER,
                    thread_id: Some(thread),
                    markdown_source: Some("Managed message".into()),
                    ..Default::default()
                },
            )
            .map(|message| message.id)
        })
        .await
        .unwrap();

    let rest_step = post(
        &app,
        "/agents/steps",
        json!({"message_id":message,"name":"REST step"}),
    )
    .await;
    assert_eq!(rest_step.status.as_u16(), 201, "{}", rest_step.text());
    let rest_created = rest_step.json();
    let rest_id = rest_created["id"].as_i64().unwrap();
    let rest_source = format!("step:{rest_id}");
    assert_eq!(
        exposure_bodies(&app, board, rest_source.clone()).await,
        vec![rest_created.clone()]
    );
    let rest_step = app
        .anonymous()
        .send(request(
            Method::PATCH,
            &format!("/agents/steps/{rest_id}"),
            json!({"status":"done"}),
        ))
        .await;
    assert_eq!(rest_step.status.as_u16(), 200, "{}", rest_step.text());
    assert_eq!(rest_step.json()["status"], "done");
    assert_eq!(
        exposure_bodies(&app, board, rest_source).await,
        vec![rest_created, rest_step.json()]
    );

    let mcp_step = tool(
        &app,
        "add_step",
        json!({"message_id":message,"name":"MCP step"}),
    )
    .await;
    assert_eq!(mcp_step["isError"], false, "{mcp_step}");
    let mcp_created = mcp_step["structuredContent"].clone();
    let mcp_id = mcp_created["id"].as_i64().unwrap();
    let mcp_source = format!("step:{mcp_id}");
    assert_eq!(
        exposure_bodies(&app, board, mcp_source.clone()).await,
        vec![mcp_created.clone()]
    );
    let mcp_step = tool(
        &app,
        "update_step",
        json!({"step_id":mcp_id,"status":"done"}),
    )
    .await;
    assert_eq!(mcp_step["isError"], false, "{mcp_step}");
    assert_eq!(mcp_step["structuredContent"]["status"], "done");
    assert_eq!(
        exposure_bodies(&app, board, mcp_source).await,
        vec![mcp_created, mcp_step["structuredContent"].clone()]
    );

    let rest = post(
        &app,
        &format!("/rooms/{board}/agents/slash_commands"),
        json!({"name":"managed-rest"}),
    )
    .await;
    assert_eq!(rest.status.as_u16(), 201, "{}", rest.text());
    let mcp = tool(
        &app,
        "register_slash_command",
        json!({"room_id":board,"name":"managed-mcp"}),
    )
    .await;
    assert_eq!(mcp["isError"], false, "{mcp}");
    for (name, payload) in [
        ("managed-rest", rest.json()),
        ("managed-mcp", mcp["structuredContent"].clone()),
    ] {
        assert_eq!(payload["name"], name);
        let id = app
            .db()
            .read(move |conn| {
                Ok(
                    campfire_db::AgentSlashCommand::find_by_name(conn, board, name)?
                        .unwrap()
                        .id,
                )
            })
            .await
            .unwrap();
        assert_eq!(
            exposure_bodies(&app, board, format!("slash_command:{id}")).await,
            vec![payload]
        );
    }
}

#[tokio::test]
async fn swarm_mcp_stream_arrays_select_the_agents_own_candidate() {
    let (app, board) = managed_board().await;
    grant_board_capabilities(&app, board, &["post_messages"]).await;
    let thread = ordinary_board_post(&app, board).await;
    let (foreign, own) = app
        .db()
        .write(move |tx| {
            let mut create = |creator_id, body: &str| {
                campfire_db::Message::create(
                    tx,
                    campfire_db::NewMessage {
                        room_id: board,
                        thread_id: Some(thread),
                        creator_id,
                        streaming: creator_id == BENDER,
                        markdown_source: Some(body.into()),
                        ..Default::default()
                    },
                )
                .map(|message| message.id)
            };
            Ok((
                create(DAVID, "Other message")?,
                create(BENDER, "My stream")?,
            ))
        })
        .await
        .unwrap();
    assert!(foreign < own);
    for (tool_name, append) in [
        ("append_stream", Some(" update")),
        ("finalize_stream", None),
    ] {
        let result = tool(
            &app,
            tool_name,
            json!({"message_id":[foreign,own],"append":append}),
        )
        .await;
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(result["structuredContent"]["id"], own, "{result}");
    }
    app.db()
        .read(move |conn| {
            let own = campfire_db::Message::find(conn, own)?;
            assert!(!own.streaming);
            assert_eq!(own.markdown_source.as_deref(), Some("My stream update"));
            let foreign = campfire_db::Message::find(conn, foreign)?;
            assert_eq!(foreign.markdown_source.as_deref(), Some("Other message"));
            Ok(())
        })
        .await
        .unwrap();
}
