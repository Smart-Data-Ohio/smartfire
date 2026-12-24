//! `/api/v1/admin/slack` and `/api/v1/slack` (S7) over the seeded app with `SPA_ENABLED`. As in
//! the admin tests, each write runs on two apps frozen at the same instant, once through the
//! classic Slack import pages and once through the API, and the whole database and every
//! publication must come out the same.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use campfire_db::models::slack::{NewConnection, SlackConnection, SlackWorkspace};
use rusqlite::params;
use serde_json::{Value, json};

use super::admin_tests::{
    app, assert_parity, audits, classic, dump, error, get, nothing, parse, spa, write,
};
use crate::controllers::presenters::test_support::{Browser, DAVID, KEVIN, Req, TestApp};

/// The conversations a finished dry run found.
fn found() -> Value {
    json!({
        "conversations": [
            {"id": "C1", "name": "general", "type": "public_channel", "members": 4, "messages": 12, "threads": 2, "latest": "1700000000.000100", "dated": true},
            {"id": "G2", "name": "secret", "type": "private_channel", "members": 2, "messages": 3, "scanned_from": 1700000000.0},
            {"id": "D3", "name": "Kevin", "type": "im", "messages": 1}
        ],
        "users": {"total": 3, "matched": 2, "placeholders": 1},
        "counts": {"messages": 16}
    })
}

/// The Slack app set up by David, with or without his own Slack connection.
async fn set_up(a: &TestApp, connected: bool) {
    let crypto = rails_compat::ar_encryption::ArEncryption::new(&a.booted.app.secrets);
    a.db()
        .write(move |tx| {
            let workspace = SlackWorkspace::create(
                tx,
                &crypto,
                "fixture-client",
                "fixture-secret",
                Some(DAVID),
            )?;
            tx.conn().execute(
                "UPDATE slack_workspaces SET team_id='TFIXTURE', team_name='Fixture' WHERE id=?",
                [workspace.id],
            )?;
            if connected {
                SlackConnection::create(
                    tx,
                    &crypto,
                    NewConnection {
                        workspace_id: workspace.id,
                        user_id: DAVID,
                        slack_user_id: "UFIXTURE",
                        access_token: Some("fixture-user-grant"),
                        scopes: None,
                    },
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

/// A run of David's, as the importer leaves it, by id.
async fn run(a: &TestApp, kind: &str, mode: &str, status: &str, options: Value) -> i64 {
    let (kind, mode, status) = (kind.to_owned(), mode.to_owned(), status.to_owned());
    a.db()
        .write(move |tx| {
            let (workspace, connection): (i64, Option<i64>) = tx.conn().query_row(
                "SELECT w.id, c.id FROM slack_workspaces w LEFT JOIN slack_connections c ON c.slack_workspace_id = w.id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let finished = (status == "completed").then(|| tx.now());
            tx.conn().execute(
                "INSERT INTO slack_imports(slack_workspace_id,slack_connection_id,user_id,kind,mode,status,options,stats,started_at,finished_at,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                params![workspace, connection, DAVID, kind, mode, status, options.to_string(), found().to_string(), tx.now(), finished, tx.now(), tx.now()],
            )?;
            Ok(tx.conn().last_insert_rowid())
        })
        .await
        .unwrap()
}

async fn connected(a: &TestApp, _: &mut Browser<'_>) -> Value {
    set_up(a, true).await;
    Value::Null
}

async fn a_finished_dry_run(a: &TestApp, _: &mut Browser<'_>) -> Value {
    set_up(a, true).await;
    json!(
        run(
            a,
            "workspace",
            "dry_run",
            "completed",
            json!({"include_private": true})
        )
        .await
    )
}

async fn a_running_dry_run(a: &TestApp, _: &mut Browser<'_>) -> Value {
    set_up(a, true).await;
    json!(run(a, "workspace", "dry_run", "running", json!({})).await)
}

async fn a_finished_full_import(a: &TestApp, _: &mut Browser<'_>) -> Value {
    set_up(a, true).await;
    let options = json!({
        "conversation_ids": ["C1"],
        "room_targets": {"C1": "new"},
        "include_private": true
    });
    json!(run(a, "workspace", "import", "completed", options).await)
}

async fn a_finished_personal_import(a: &TestApp, _: &mut Browser<'_>) -> Value {
    set_up(a, true).await;
    json!(
        run(
            a,
            "personal",
            "import",
            "completed",
            json!({"conversation_ids": ["D3"]})
        )
        .await
    )
}

async fn a_running_personal_import(a: &TestApp, _: &mut Browser<'_>) -> Value {
    set_up(a, true).await;
    json!(run(a, "personal", "import", "running", json!({})).await)
}

/// A refused write leaves nothing behind and answers the classic alert as a 422.
async fn refused(b: &mut Browser<'_>, method: Method, path: &str, body: Value, alert: &str) {
    let reply = write(b, method, path, body).await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{path}: {}",
        reply.text()
    );
    let error = error(&reply);
    assert_eq!(error["_tag"], "Validation", "{path}");
    assert_eq!(error["message"], alert, "{path}");
}

/// A classic redirect's flash, read from the page it lands on: the classic page's SPA screen,
/// whose shell carries the flash.
async fn flash(b: &mut Browser<'_>, method: Method, path: &str, fields: &[(&str, &str)]) -> String {
    let mut reply = b.write(Req::new(method, path).form(fields)).await;
    assert!(
        reply.status.is_redirection(),
        "{path}: {}: {}",
        reply.status,
        reply.text()
    );
    for _ in 0..3 {
        let Some(location) = reply.header("location").map(str::to_owned) else {
            break;
        };
        reply = b.send(Req::new(Method::GET, &location)).await;
    }
    reply.text()
}

// --- Reads and gates ---------------------------------------------------------------------------

#[tokio::test]
async fn members_reach_only_their_own_imports() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let davids = run(&a, "personal", "import", "completed", json!({})).await;
    let mut kevin = a.sign_in(KEVIN).await;
    for path in [
        "/api/v1/admin/slack".to_string(),
        "/api/v1/admin/slack/runs".to_string(),
        format!("/api/v1/admin/slack/runs/{davids}"),
    ] {
        let reply = kevin.send(get(&path)).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{path}");
    }
    let before = dump(&a).await;
    let reply = write(
        &mut kevin,
        Method::POST,
        "/api/v1/admin/slack/runs",
        json!({"includePrivate": true, "oldest": null, "latest": null}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(dump(&a).await, before);

    let personal: api::SlackPersonal = parse(&kevin.send(get("/api/v1/slack/imports")).await);
    assert!(personal.team_known);
    assert_eq!(personal.connection, api::SlackConnectionState::None);
    assert_eq!(
        personal.connect_path,
        "/slack/oauth/start?return_to=%2Fslack%2Fimports"
    );
    assert!(personal.runs.is_empty(), "only their own runs");
    for path in [
        format!("/api/v1/slack/imports/{davids}"),
        format!("/api/v1/slack/imports/{davids}/status"),
    ] {
        let reply = kevin.send(get(&path)).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{path}");
    }
    let reply = write(
        &mut kevin,
        Method::POST,
        &format!("/api/v1/slack/imports/{davids}/undo"),
        Value::Null,
    )
    .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn signed_out_requests_are_unauthorized() {
    let Some(a) = app().await else { return };
    let mut nobody = a.anonymous();
    for path in ["/api/v1/admin/slack", "/api/v1/slack/imports"] {
        let reply = nobody.send(get(path)).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn guarded_writes_change_nothing_without_the_password() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let mut b = a.sign_in(DAVID).await;
    let before = dump(&a).await;
    for (method, path, body) in [
        (
            Method::PUT,
            "/api/v1/admin/slack",
            json!({"clientId": "other", "clientSecret": null}),
        ),
        (Method::DELETE, "/api/v1/admin/slack", Value::Null),
        (Method::DELETE, "/api/v1/slack/connection", Value::Null),
    ] {
        let reply = write(&mut b, method.clone(), path, body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{method} {path}");
        assert_eq!(error(&reply)["_tag"], "SudoRequired", "{method} {path}");
        assert_eq!(dump(&a).await, before, "{method} {path} changed something");
    }
}

#[tokio::test]
async fn the_setup_reads_as_the_classic_page() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let blank: api::SlackSetup = parse(&david.send(get("/api/v1/admin/slack")).await);
    assert!(!blank.configured);
    assert!(!blank.team_known);
    assert_eq!(blank.client_id, None);
    assert_eq!(blank.connection, api::SlackConnectionState::None);
    assert!(
        blank.manifest.contains("display_information"),
        "{}",
        blank.manifest
    );
    assert_eq!(
        blank.connect_path,
        "/slack/oauth/start?return_to=%2Faccount%2Fslack_import"
    );

    set_up(&a, true).await;
    let id = run(&a, "workspace", "dry_run", "running", json!({})).await;
    let setup: api::SlackSetup = parse(&david.send(get("/api/v1/admin/slack")).await);
    assert!(setup.configured);
    assert!(setup.team_known);
    assert_eq!(setup.client_id.as_deref(), Some("fixture-client"));
    assert_eq!(setup.configured_by.as_deref(), Some("David"));
    assert_eq!(setup.team_name.as_deref(), Some("Fixture"));
    assert_eq!(setup.connection, api::SlackConnectionState::Connected);
    let active = setup.active_run.expect("the running dry run");
    assert_eq!(active.id, id);
    assert_eq!(active.status, api::SlackRunStatus::Running);
}

#[tokio::test]
async fn a_run_reads_as_its_classic_page() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let id = run(&a, "workspace", "dry_run", "completed", json!({})).await;
    let mut david = a.sign_in(DAVID).await;
    let page: api::SlackRunPage = parse(
        &david
            .send(get(&format!("/api/v1/admin/slack/runs/{id}")))
            .await,
    );
    let run = page.run;
    assert_eq!(run.id, id);
    assert_eq!(run.kind, api::SlackRunKind::Workspace);
    assert_eq!(run.mode, api::SlackRunMode::DryRun);
    assert_eq!(run.status, api::SlackRunStatus::Completed);
    assert!(!run.plan_ready);
    assert!(!run.catch_up);
    assert!(!run.active);
    assert!(!run.cancellable);
    assert_eq!(run.started_by, "David");
    let people = run.people.expect("the people tally");
    assert_eq!(
        (people.total, people.matched, people.placeholders),
        (3, 2, 1)
    );
    assert_eq!(run.counts.expect("the counts").messages, 16);
    assert!(page.issues.is_empty());
    assert_eq!(page.next_page, None);

    let status: api::SlackRun = parse(
        &david
            .send(get(&format!("/api/v1/admin/slack/runs/{id}/status")))
            .await,
    );
    assert_eq!(status.id, id);
    assert_eq!(status.title, run.title);

    let list: api::SlackRunList = parse(&david.send(get("/api/v1/admin/slack/runs")).await);
    assert_eq!(list.runs.iter().map(|row| row.id).collect::<Vec<_>>(), [id]);

    let plan: api::SlackPlan = parse(
        &david
            .send(get(&format!("/api/v1/admin/slack/runs/{id}/plan")))
            .await,
    );
    assert_eq!(plan.run_id, id);
    let kinds: Vec<_> = plan
        .conversations
        .iter()
        .map(|each| {
            (
                each.conversation.id.as_str(),
                each.conversation.kind.as_str(),
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("C1", "Public channel"),
            ("G2", "Private channel"),
            ("D3", "Direct message")
        ]
    );
    assert!(
        !plan.rooms.is_empty(),
        "the rooms a conversation can merge into"
    );
    assert!(!plan.default_oldest.is_empty());
    let last_messages: Vec<_> = plan
        .conversations
        .iter()
        .map(|each| each.conversation.last_message_at.as_deref())
        .collect();
    assert_eq!(
        last_messages,
        [Some("2023-11-14T22:13:20.000Z"), None, None],
        "a dry run's newest Slack ts, on the wire"
    );
    let scanned_from: Vec<_> = plan
        .conversations
        .iter()
        .map(|each| each.conversation.scanned_from.as_deref())
        .collect();
    assert_eq!(
        scanned_from,
        [None, Some("2023-11-14T22:13:20.000Z"), None],
        "where a catch-up dry run started reading a channel"
    );
    let dated: Vec<_> = plan
        .conversations
        .iter()
        .map(|each| each.conversation.dated)
        .collect();
    assert_eq!(dated, [true, false, false], "only runs that recorded dates");
    assert_eq!((plan.scanned_from, plan.scanned_until), (None, None));
    assert!(
        plan.started_at.is_some(),
        "the plan measures the year from it"
    );

    let bounded = self::run(
        &a,
        "workspace",
        "dry_run",
        "completed",
        json!({"oldest": "2026-01-02T00:00:00-05:00", "latest": "2026-03-01T00:00:00Z"}),
    )
    .await;
    let bounded: api::SlackPlan = parse(
        &david
            .send(get(&format!("/api/v1/admin/slack/runs/{bounded}/plan")))
            .await,
    );
    assert_eq!(
        (
            bounded.scanned_from.as_deref(),
            bounded.scanned_until.as_deref()
        ),
        (
            Some("2026-01-02T05:00:00.000Z"),
            Some("2026-03-01T00:00:00.000Z")
        ),
        "the dry run's date bounds, so the plan knows what it counted"
    );

    let running = running_dry_run(&a).await;
    let early = david
        .send(get(&format!("/api/v1/admin/slack/runs/{running}/plan")))
        .await;
    assert_eq!(early.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        error(&early)["message"],
        "The plan is ready when the dry run completes."
    );
    let missing = david.send(get("/api/v1/admin/slack/runs/999999")).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

/// A second dry run, still running, beside whatever the test set up.
pub(super) async fn running_dry_run(a: &TestApp) -> i64 {
    run(a, "workspace", "dry_run", "running", json!({})).await
}

#[tokio::test]
async fn slack_admin_run_management_hides_personal_details() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let workspace = run(&a, "workspace", "import", "running", json!({})).await;
    let personal = run(&a, "personal", "import", "running", json!({})).await;
    a.db()
        .write(move |tx| {
            let stats = json!({"phase":"messages","current":"Coworker DM", "counts":{"messages":1},
            "conversations":[{"id":"DSECRET","done":true,"target":{
                "room_id":1234,"room_name":"Coworker DM","action":"merge","direct":true
            }}]});
            tx.conn().execute(
                "UPDATE slack_imports SET user_id=?,stats=?,error='Secret Slack name' WHERE id=?",
                params![KEVIN, stats.to_string(), personal],
            )?;
            campfire_db::models::slack_import::SlackImport::record_issue(
                tx,
                personal,
                campfire_db::models::slack_import::IssueLevel::Warning,
                Some("channel:DSECRET"),
                "A personal conversation warning",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut admin = a.sign_in(DAVID).await;
    let mut member = a.sign_in(KEVIN).await;
    let setup: api::SlackSetup = parse(&admin.send(get("/api/v1/admin/slack")).await);
    assert_eq!(setup.active_run.unwrap().id, workspace);
    assert!(setup.other_import_active);
    let page: api::SlackRunPage = parse(
        &admin
            .send(get(&format!("/api/v1/admin/slack/runs/{personal}")))
            .await,
    );
    assert!(page.issues.is_empty());
    for actual in [
        page.run,
        parse(
            &admin
                .send(get(&format!("/api/v1/admin/slack/runs/{personal}/status")))
                .await,
        ),
    ] {
        assert!(actual.imported_rooms.is_empty());
        assert!(actual.current.is_none());
        assert!(actual.error.is_none());
        assert_eq!(actual.phase.as_deref(), Some("messages"));
        assert_eq!(actual.counts.unwrap().messages, 1);
        assert_eq!(actual.issues_count, 1);
        assert!(actual.cancellable);
    }
    let own: api::SlackRun = parse(
        &member
            .send(get(&format!("/api/v1/slack/imports/{personal}/status")))
            .await,
    );
    assert_eq!(own.current.as_deref(), Some("Coworker DM"));
    assert_eq!(own.imported_rooms[0].room_name, "Coworker DM");
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE slack_imports SET status='completed' WHERE id=?",
                [workspace],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let setup: api::SlackSetup = parse(&admin.send(get("/api/v1/admin/slack")).await);
    assert!(setup.active_run.is_none());
    assert!(setup.other_import_active);
}

#[tokio::test]
async fn a_preview_reads_with_its_conversations() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let id = run(&a, "personal", "dry_run", "completed", json!({})).await;
    let mut david = a.sign_in(DAVID).await;
    let preview: api::SlackRun = parse(
        &david
            .send(get(&format!("/api/v1/slack/imports/{id}")))
            .await,
    );
    assert!(!preview.plan_ready, "a preview has no workspace plan");
    let ids: Vec<_> = preview
        .conversations
        .iter()
        .map(|each| each.id.as_str())
        .collect();
    assert_eq!(ids, ["C1", "G2", "D3"]);

    // The administrator's run page never lists a person's conversations, as classic's doesn't.
    let page: api::SlackRunPage = parse(
        &david
            .send(get(&format!("/api/v1/admin/slack/runs/{id}")))
            .await,
    );
    assert_eq!(page.run.conversations, []);
    let status: api::SlackRun = parse(
        &david
            .send(get(&format!("/api/v1/admin/slack/runs/{id}/status")))
            .await,
    );
    assert_eq!(status.conversations, []);

    let personal: api::SlackPersonal = parse(&david.send(get("/api/v1/slack/imports")).await);
    assert_eq!(personal.connection, api::SlackConnectionState::Connected);
    assert_eq!(
        personal.runs.iter().map(|row| row.id).collect::<Vec<_>>(),
        [id]
    );
}

#[tokio::test]
async fn slack_self_dm_preview_name_reaches_the_spa_conversation() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let id = run(&a, "personal", "dry_run", "completed", json!({})).await;
    a.db().write(move |tx| {
        tx.conn().execute("UPDATE slack_imports SET stats=? WHERE id=?", params![
            json!({"conversations":[{"id":"DSELF","name":"your notes","type":"im","members":1,"messages":2,
                "target":{"action":"create","room_id":null,"room_name":"your notes"}}]}).to_string(), id])?;
        Ok(())
    }).await.unwrap();
    let mut david = a.sign_in(DAVID).await;
    let preview: api::SlackRun = parse(
        &david
            .send(get(&format!("/api/v1/slack/imports/{id}")))
            .await,
    );
    assert_eq!(preview.conversations.len(), 1);
    assert_eq!(preview.conversations[0].name, "your notes");
    assert_eq!(preview.conversations[0].kind, "Direct message");
}

// --- Setup writes ------------------------------------------------------------------------------

#[tokio::test]
async fn credentials_save_as_the_classic_form_does() {
    let Some(spa_side) = assert_parity(
        nothing,
        async |b, _| {
            classic(
                b,
                Method::PATCH,
                "/account/slack_import",
                &[("client_id", " 123.456 "), ("client_secret", "shh")],
            )
            .await
        },
        async |b, _| {
            let change: api::SlackSetupChange = spa(
                b,
                Method::PUT,
                "/api/v1/admin/slack",
                json!({"clientId": " 123.456 ", "clientSecret": "shh"}),
            )
            .await;
            assert_eq!(change.notice, "Slack app credentials saved.");
            assert_eq!(change.setup.client_id.as_deref(), Some("123.456"));
            assert!(change.setup.configured);
            assert_eq!(change.setup.configured_by.as_deref(), Some("David"));
        },
    )
    .await
    else {
        return;
    };
    assert!(
        audits(&spa_side).contains("slack.workspace.configure"),
        "{}",
        audits(&spa_side)
    );
}

#[tokio::test]
async fn a_blank_secret_keeps_the_saved_one_as_the_classic_form_does() {
    assert_parity(
        connected,
        async |b, _| {
            classic(
                b,
                Method::PATCH,
                "/account/slack_import",
                &[("client_id", "renamed"), ("client_secret", " ")],
            )
            .await
        },
        async |b, _| {
            let change: api::SlackSetupChange = spa(
                b,
                Method::PUT,
                "/api/v1/admin/slack",
                json!({"clientId": "renamed", "clientSecret": " "}),
            )
            .await;
            assert!(change.setup.configured, "the saved secret stays");
        },
    )
    .await;
}

#[tokio::test]
async fn a_new_secret_is_stored_as_the_classic_form_stores_it() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let _: api::SlackSetupChange = spa(
        &mut david,
        Method::PUT,
        "/api/v1/admin/slack",
        json!({"clientId": "123.456", "clientSecret": " shh "}),
    )
    .await;
    let crypto = rails_compat::ar_encryption::ArEncryption::new(&a.booted.app.secrets);
    let secret = a
        .db()
        .read(move |conn| {
            SlackWorkspace::current(conn)?
                .expect("saved")
                .client_secret(&crypto)
        })
        .await
        .unwrap();
    assert_eq!(secret.as_deref(), Some("shh"));
}

#[tokio::test]
async fn blank_credentials_are_refused_as_the_classic_form_refuses_them() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let before = dump(&a).await;
    let page = david
        .write(Req::new(Method::PATCH, "/account/slack_import").form(&[("client_id", " ")]))
        .await;
    assert_eq!(page.status, StatusCode::UNPROCESSABLE_ENTITY);
    let reply = write(
        &mut david,
        Method::PUT,
        "/api/v1/admin/slack",
        json!({"clientId": " ", "clientSecret": null}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let message = error(&reply)["message"].as_str().unwrap().to_owned();

    assert!(message.contains("can't be blank"), "{message}");
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn credentials_go_as_the_classic_page_removes_them() {
    let Some(spa_side) = assert_parity(
        connected,
        async |b, _| classic(b, Method::DELETE, "/account/slack_import", &[]).await,
        async |b, _| {
            let change: api::SlackSetupChange =
                spa(b, Method::DELETE, "/api/v1/admin/slack", Value::Null).await;
            assert_eq!(change.notice, "Slack credentials removed.");
            assert!(!change.setup.configured);
            assert_eq!(change.setup.connection, api::SlackConnectionState::None);
        },
    )
    .await
    else {
        return;
    };
    assert!(
        audits(&spa_side).contains("slack.workspace.remove_credentials"),
        "{}",
        audits(&spa_side)
    );
}

#[tokio::test]
async fn credentials_stay_while_a_run_is_active_as_the_classic_page_keeps_them() {
    assert_parity(
        a_running_dry_run,
        async |b, _| {
            let text = flash(b, Method::DELETE, "/account/slack_import", &[]).await;
            assert!(text.contains("Finish or cancel the running import first."));
        },
        async |b, _| {
            refused(
                b,
                Method::DELETE,
                "/api/v1/admin/slack",
                Value::Null,
                "Finish or cancel the running import first.",
            )
            .await
        },
    )
    .await;
}

#[tokio::test]
async fn disconnecting_matches_the_classic_button() {
    let Some(spa_side) = assert_parity(
        connected,
        async |b, _| classic(b, Method::DELETE, "/slack/connection", &[]).await,
        async |b, _| {
            let done: api::SlackDisconnected =
                spa(b, Method::DELETE, "/api/v1/slack/connection", Value::Null).await;
            assert_eq!(done.notice, "Slack disconnected.");
        },
    )
    .await
    else {
        return;
    };
    assert_eq!(spa_side.rows["slack_connections"], json!([]));
}

#[tokio::test]
async fn disconnecting_waits_for_a_running_import_as_the_classic_button_does() {
    assert_parity(
        a_running_personal_import,
        async |b, _| {
            let text = flash(b, Method::DELETE, "/slack/connection", &[]).await;
            assert!(text.contains("Finish or cancel your running Slack import first."));
        },
        async |b, _| {
            refused(
                b,
                Method::DELETE,
                "/api/v1/slack/connection",
                Value::Null,
                "Finish or cancel your running Slack import first.",
            )
            .await
        },
    )
    .await;
}

// --- Workspace runs ----------------------------------------------------------------------------

#[tokio::test]
async fn slack_legacy_starts_refuse_without_creating_runs() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let preview = run(&a, "workspace", "dry_run", "completed", json!({})).await;
    let import = run(&a, "workspace", "import", "completed", json!({})).await;
    let mut admin = a.sign_in(DAVID).await;
    let mut member = a.sign_in(KEVIN).await;
    let before = dump(&a).await;
    let alert = "Start Slack imports from the Slack import modal.";
    for (api, classic, payload, form) in [
        (
            "/api/v1/admin/slack/runs".into(),
            "/account/slack_import/runs".into(),
            json!({"includePrivate":true}),
            vec![("include_private", "1")],
        ),
        (
            format!("/api/v1/admin/slack/runs/{preview}/import"),
            format!("/account/slack_import/runs/{preview}/import"),
            json!({"conversationIds":["C1"],"preset":"full"}),
            vec![("conversation_ids[]", "C1"), ("preset", "full")],
        ),
        (
            format!("/api/v1/admin/slack/runs/{import}/catch_up"),
            format!("/account/slack_import/runs/{import}/catch_up"),
            json!({}),
            vec![],
        ),
        (
            "/api/v1/slack/imports".into(),
            "/slack/imports".into(),
            json!({"conversationIds":["G2"],"mode":"import"}),
            vec![("conversation_ids[]", "G2"), ("mode", "import")],
        ),
    ] {
        let browser = if api.starts_with("/api/v1/admin/") {
            &mut admin
        } else {
            &mut member
        };
        refused(browser, Method::POST, &api, payload, alert).await;
        assert!(
            flash(browser, Method::POST, &classic, &form)
                .await
                .contains(alert)
        );
    }
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn a_run_cancels_as_the_classic_button_cancels_it() {
    let Some(spa_side) = assert_parity(
        a_running_dry_run,
        async |b, run| {
            classic(
                b,
                Method::POST,
                &format!("/account/slack_import/runs/{run}/cancel"),
                &[],
            )
            .await
        },
        async |b, run| {
            let change: api::SlackRunChange = spa(
                b,
                Method::POST,
                &format!("/api/v1/admin/slack/runs/{run}/cancel"),
                Value::Null,
            )
            .await;
            assert_eq!(change.notice, "Import cancelled.");
            assert_eq!(change.run.status, api::SlackRunStatus::Cancelled);
        },
    )
    .await
    else {
        return;
    };
    assert!(
        audits(&spa_side).contains("slack.import.cancel"),
        "{}",
        audits(&spa_side)
    );
}

#[tokio::test]
async fn a_finished_run_cannot_cancel_as_the_classic_button_says() {
    assert_parity(
        a_finished_dry_run,
        async |b, run| {
            let text = flash(
                b,
                Method::POST,
                &format!("/account/slack_import/runs/{run}/cancel"),
                &[],
            )
            .await;
            assert!(text.contains("That run already finished."));
        },
        async |b, run| {
            refused(
                b,
                Method::POST,
                &format!("/api/v1/admin/slack/runs/{run}/cancel"),
                Value::Null,
                "That run already finished.",
            )
            .await
        },
    )
    .await;
}

#[tokio::test]
async fn an_import_undoes_as_the_classic_button_undoes_it() {
    let Some(spa_side) = assert_parity(
        a_finished_full_import,
        async |b, run| {
            classic(
                b,
                Method::POST,
                &format!("/account/slack_import/runs/{run}/undo"),
                &[],
            )
            .await
        },
        async |b, run| {
            let change: api::SlackRunChange = spa(
                b,
                Method::POST,
                &format!("/api/v1/admin/slack/runs/{run}/undo"),
                Value::Null,
            )
            .await;
            assert_eq!(change.notice, "Undo started.");
            assert_eq!(change.run.status, api::SlackRunStatus::Undoing);
        },
    )
    .await
    else {
        return;
    };
    assert!(
        audits(&spa_side).contains("slack.import.undo"),
        "{}",
        audits(&spa_side)
    );
}

#[tokio::test]
async fn a_dry_run_cannot_undo_as_the_classic_button_says() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let id = run(&a, "workspace", "dry_run", "completed", json!({})).await;
    let mut david = a.sign_in(DAVID).await;
    let page: api::SlackRunPage = parse(
        &david
            .send(get(&format!("/api/v1/admin/slack/runs/{id}")))
            .await,
    );
    assert!(!page.run.undoable);
    let before = dump(&a).await;
    let text = flash(
        &mut david,
        Method::POST,
        &format!("/account/slack_import/runs/{id}/undo"),
        &[],
    )
    .await;
    let reply = write(
        &mut david,
        Method::POST,
        &format!("/api/v1/admin/slack/runs/{id}/undo"),
        Value::Null,
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let message = error(&reply)["message"].as_str().unwrap().to_owned();
    assert!(
        text.contains(&askama_escape(&message)),
        "{message} is the classic alert"
    );
    assert_eq!(dump(&a).await, before);
}

/// Text as the classic page escapes it (as Rails does).
fn askama_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

// --- Personal runs -----------------------------------------------------------------------------

#[tokio::test]
async fn a_personal_import_cancels_as_the_classic_button_cancels_it() {
    assert_parity(
        a_running_personal_import,
        async |b, run| {
            classic(
                b,
                Method::POST,
                &format!("/slack/imports/{run}/cancel"),
                &[],
            )
            .await
        },
        async |b, run| {
            let change: api::SlackRunChange = spa(
                b,
                Method::POST,
                &format!("/api/v1/slack/imports/{run}/cancel"),
                Value::Null,
            )
            .await;
            assert_eq!(change.notice, "Import cancelled.");
        },
    )
    .await;
}

#[tokio::test]
async fn a_personal_import_undoes_as_the_classic_button_undoes_it() {
    assert_parity(
        a_finished_personal_import,
        async |b, run| classic(b, Method::POST, &format!("/slack/imports/{run}/undo"), &[]).await,
        async |b, run| {
            let change: api::SlackRunChange = spa(
                b,
                Method::POST,
                &format!("/api/v1/slack/imports/{run}/undo"),
                Value::Null,
            )
            .await;
            assert_eq!(change.notice, "Undo started.");
        },
    )
    .await;
}

/// Signed-in people land on the SPA's Slack pages from the classic URLs, whatever their stored
/// preference and with or without `?classic=1`, while the classic forms still post and redirect
/// as before. A notice a classic write left goes with the redirect to the SPA shell, which shows
/// it once.
#[tokio::test]
async fn the_slack_pages_redirect_and_legacy_starts_flash_once() {
    use crate::test_support::ui_preference::{self, UiPreference};

    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let dry_run = run(&a, "workspace", "dry_run", "completed", json!({})).await;
    let preview = run(&a, "personal", "dry_run", "completed", json!({})).await;
    a.db()
        .write(|tx| ui_preference::store(tx, DAVID, UiPreference::Next))
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    for (classic, spa) in [
        (
            "/account/slack_import".to_string(),
            "/app/admin/slack".to_string(),
        ),
        (
            "/account/slack_import/runs".into(),
            "/app/admin/slack/runs".into(),
        ),
        (
            format!("/account/slack_import/runs/{dry_run}"),
            format!("/app/admin/slack/runs/{dry_run}"),
        ),
        (
            format!("/account/slack_import/runs/{dry_run}/plan"),
            format!("/app/admin/slack/runs/{dry_run}/plan"),
        ),
        ("/slack/imports".into(), "/app/settings/slack".into()),
        (
            format!("/slack/imports/{preview}"),
            format!("/app/settings/slack/{preview}"),
        ),
    ] {
        let reply = david.get(&classic).await;
        assert_eq!(reply.status, StatusCode::FOUND, "{classic}");
        assert_eq!(
            reply.location(),
            Some(format!("http://campfire.test{spa}").as_str()),
            "{classic}"
        );
    }

    // `?classic=1` no longer keeps the classic page.
    let kept = david
        .get(&format!("/account/slack_import/runs/{dry_run}?classic=1"))
        .await;
    assert_eq!(kept.status, StatusCode::FOUND);
    assert!(
        kept.location().is_some_and(|spa| spa.starts_with(&format!(
            "http://campfire.test/app/admin/slack/runs/{dry_run}"
        ))),
        "{:?}",
        kept.location()
    );

    // The retired form redirects with an alert that the SPA shows once.
    let save = david
        .write(
            Req::new(Method::POST, "/account/slack_import/runs")
                .header("accept", "text/html")
                .form(&[("include_private", "1")]),
        )
        .await;
    assert!(save.status.is_redirection(), "{:?}", save.status);
    let location = save.location().expect("the classic redirect").to_owned();
    assert!(!location.contains("/app/"), "{location}");

    // The page the notice waits for goes to the SPA, which shows the notice once.
    let redirected = david.get(&location).await;
    assert_eq!(redirected.status, StatusCode::FOUND);
    let spa = redirected
        .location()
        .filter(|spa| spa.starts_with("http://campfire.test/app/admin/slack"))
        .unwrap_or_else(|| panic!("{:?}", redirected.location()))
        .trim_start_matches("http://campfire.test")
        .to_owned();
    let shown = david.get(&spa).await;
    assert_eq!(shown.status, StatusCode::OK, "{:?}", shown.location());
    assert!(
        shown
            .text()
            .contains("Start Slack imports from the Slack import modal.")
    );
    let again = david.get(&spa).await;
    assert_eq!(again.status, StatusCode::OK);
    assert!(
        !again
            .text()
            .contains("Start Slack imports from the Slack import modal.")
    );

    // A HEAD navigation redirects as a GET does.
    let head = david
        .send(Req::new(Method::HEAD, "/slack/imports").header("accept", "text/html"))
        .await;
    assert_eq!(head.status, StatusCode::FOUND);
    assert_eq!(
        head.location(),
        Some("http://campfire.test/app/settings/slack")
    );

    // Kevin hasn't opted in: the SPA all the same.
    let mut kevin = a.sign_in(KEVIN).await;
    let reply = kevin.get("/slack/imports").await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert_eq!(
        reply.location(),
        Some("http://campfire.test/app/settings/slack")
    );
}

// --- Undo blocked, credentials of agents, racing starts ---------------------------------------

/// A finished workspace import of `C1` by `user`, started at `started` (database time text).
async fn an_import_of_c1(a: &TestApp, user: i64, started: &str, state: Value) -> i64 {
    let started = started.to_owned();
    a.db()
        .write(move |tx| {
            let workspace: i64 =
                tx.conn()
                    .query_row("SELECT id FROM slack_workspaces", [], |row| row.get(0))?;
            let stats = json!({"conversations": [
                {"id": "C1", "name": "general", "type": "public_channel", "target": {"action": "create"}}
            ]});
            tx.conn().execute(
                "INSERT INTO slack_imports(slack_workspace_id,user_id,kind,mode,status,options,stats,state,started_at,finished_at,created_at,updated_at) VALUES(?,?,'workspace','import','completed',?,?,?,?,?,?,?)",
                params![workspace, user, json!({"conversation_ids": ["C1"]}).to_string(), stats.to_string(), state.to_string(), started, started, started, started],
            )?;
            Ok(tx.conn().last_insert_rowid())
        })
        .await
        .unwrap()
}

/// Why the run can't be undone, as its page says, and the undo the API refuses with it.
async fn blocked(b: &mut Browser<'_>, id: i64) -> String {
    let run: api::SlackRun = parse(
        &b.send(get(&format!("/api/v1/admin/slack/runs/{id}/status")))
            .await,
    );
    assert!(!run.undoable, "a blocked undo isn't offered");
    let reason = run.undo_blocked_reason.expect("a reason");
    let reply = write(
        b,
        Method::POST,
        &format!("/api/v1/admin/slack/runs/{id}/undo"),
        Value::Null,
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert_eq!(error(&reply)["_tag"], "Validation");
    reason
}

#[tokio::test]
async fn an_undo_waits_for_a_later_import_of_the_same_conversations() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let first = an_import_of_c1(&a, DAVID, "2026-01-01 10:00:00", json!({})).await;
    let later = an_import_of_c1(&a, DAVID, "2026-01-02 10:00:00", json!({})).await;
    let mut david = a.sign_in(DAVID).await;
    assert_eq!(
        blocked(&mut david, first).await,
        format!(
            "A later import (#{later}) also imported some of these conversations; undo that one first."
        )
    );
}

#[tokio::test]
async fn an_undo_names_who_ran_the_later_import() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let first = an_import_of_c1(&a, DAVID, "2026-01-01 10:00:00", json!({})).await;
    an_import_of_c1(&a, KEVIN, "2026-01-02 10:00:00", json!({})).await;
    let kevin: String = a
        .db()
        .read(|conn| {
            Ok(
                conn.query_row("SELECT name FROM users WHERE id = ?", [KEVIN], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    assert_eq!(
        blocked(&mut david, first).await,
        format!(
            "A later import by {kevin} also imported some of these conversations. It has to be undone first; ask them or an administrator."
        )
    );
}

#[tokio::test]
async fn an_undo_waits_for_the_import_to_finish_its_last_step() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let stamp: String = a
        .db()
        .write(|tx| Ok(campfire_db::models::slack_import::lease_stamp(tx.now())))
        .await
        .unwrap();
    let id = an_import_of_c1(
        &a,
        DAVID,
        "2026-01-01 10:00:00",
        json!({"step_started_at": stamp}),
    )
    .await;
    let mut david = a.sign_in(DAVID).await;
    assert_eq!(
        blocked(&mut david, id).await,
        "This import is still finishing. Wait for it to finish, then undo."
    );
}

#[tokio::test]
async fn an_undo_waits_for_a_queued_run() {
    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    let id = an_import_of_c1(&a, DAVID, "2026-01-01 10:00:00", json!({})).await;
    run(&a, "workspace", "dry_run", "queued", json!({})).await;
    let mut david = a.sign_in(DAVID).await;
    assert_eq!(
        blocked(&mut david, id).await,
        "Another import is queued or running. Wait for it to finish, then undo."
    );
}

#[tokio::test]
async fn bot_keys_and_agent_tokens_are_refused() {
    use crate::controllers::agent_http_tests::{SECRET, initialize};
    use crate::controllers::presenters::test_support::BENDER_KEY;

    let Some(a) = app().await else { return };
    set_up(&a, true).await;
    initialize(&a).await;
    let id = run(&a, "personal", "dry_run", "completed", json!({})).await;
    let token = |method: Method, path: &str| {
        Req::new(method, path)
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .header("authorization", &format!("Bearer {SECRET}"))
    };
    // Authenticating stamps the credential's last use; the snapshot starts after that.
    a.anonymous()
        .send(token(Method::GET, "/api/v1/slack/imports"))
        .await;
    let before = dump(&a).await;
    let paths = [
        (Method::GET, "/api/v1/admin/slack".to_string()),
        (Method::GET, "/api/v1/admin/slack/runs".to_string()),
        (Method::GET, format!("/api/v1/admin/slack/runs/{id}/status")),
        (Method::POST, "/api/v1/admin/slack/runs".to_string()),
        (Method::GET, "/api/v1/slack/imports".to_string()),
        (Method::GET, format!("/api/v1/slack/imports/{id}")),
        (Method::POST, "/api/v1/slack/imports".to_string()),
        (Method::DELETE, "/api/v1/slack/connection".to_string()),
    ];
    for (method, path) in paths {
        let keyed = a
            .anonymous()
            .send(
                Req::new(method.clone(), &format!("{path}?bot_key={BENDER_KEY}"))
                    .header("accept", "application/json"),
            )
            .await;
        assert_eq!(
            keyed.status,
            StatusCode::FORBIDDEN,
            "bot key {method} {path}"
        );
        let bearer = a.anonymous().send(token(method.clone(), &path)).await;
        assert_eq!(
            bearer.status,
            StatusCode::FORBIDDEN,
            "agent token {method} {path}"
        );
    }
    assert_eq!(dump(&a).await, before, "nothing changed");
}

mod modal {
    use super::*;
    use crate::controllers::presenters::test_support::{JASON, SEED_NOW};
    use crate::integrations::slack::client::tests::fake;
    use crate::integrations::test_support::{ResponseGate, Route};
    use campfire_app::integrations::slack::{
        client::Client, jobs, runner::Runner, store::SqlStore, undoer::Undoer,
    };
    use campfire_db::{Room, models::slack_import::SlackImport};
    use std::sync::Arc;
    use std::time::Duration;

    const ADMIN: &str = "/api/v1/admin/slack/catalog";
    const PERSONAL: &str = "/api/v1/slack/catalog";
    const START_ADMIN: &str = "/api/v1/admin/slack/imports";
    const START_DM: &str = "/api/v1/slack/imports/start";

    fn slack(path: &str, payload: Value) -> Route {
        Route::new("GET", "slack.com", path, 200).body(payload.to_string())
    }

    fn ts(date: &str) -> String {
        let time: jiff::Timestamp = date.parse().unwrap();
        format!("{}.{:06}", time.as_second(), time.subsec_microsecond())
    }

    fn text_at(date: &str, user: &str, text: &str) -> Value {
        json!({"type":"message","ts":ts(date),"user":user,"text":text})
    }

    fn history(id: &str, oldest: &str, scan: bool, messages: Vec<Value>) -> Route {
        let bound = ts(oldest);
        let latest = ts(SEED_NOW);
        let path = if scan {
            format!("/api/conversations.history?channel={id}&oldest={bound}&limit=10")
        } else {
            format!(
                "/api/conversations.history?channel={id}&oldest={bound}&latest={latest}&limit=1000"
            )
        };
        slack(&path, json!({"ok":true,"messages":messages}))
    }

    async fn fixture(
        routes: Vec<Route>,
    ) -> Option<(
        TestApp,
        crate::integrations::test_support::FakeServer,
        Arc<campfire_kit::FrozenClock>,
    )> {
        let (server, network) = fake(routes).await;
        let clock = Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
        let app = TestApp::boot_with_network_clock_and_env(
            network,
            clock.clone(),
            &[("SPA_ENABLED", "1")],
        )
        .await?;
        let app = app.without_job_runner().await;
        set_up(&app, true).await;
        Some((app, server, clock))
    }

    async fn read_catalog(b: &mut Browser<'_>, path: &str) -> Value {
        let reply = b.send(get(path)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        parse(&reply)
    }

    async fn scan(b: &mut Browser<'_>, path: &str, options: Value) -> Value {
        spa(b, Method::POST, &format!("{path}/scan"), options).await
    }

    async fn catalog_finished(b: &mut Browser<'_>, path: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let answer = read_catalog(b, path).await;
                if answer["status"] != "running" {
                    return answer;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("catalog scan timed out")
    }

    async fn import_step(a: &TestApp, id: i64, budget: Option<Duration>) -> SlackImport {
        let app = a.booted.app.clone();
        jobs::perform_import(
            a.db().clone(),
            app.ar_encryption.clone(),
            id,
            move |run, lease, token| async move {
                let client = Client::for_workspace(&app, run.slack_workspace_id, token, None);
                let store = SqlStore {
                    db: app.db.clone(),
                    lease: Some(lease),
                    allowed_domains: Default::default(),
                };
                let runner = Runner::new(store, client, run);
                match budget {
                    Some(budget) => runner.with_budget(budget).step().await,
                    None => runner.step().await,
                }
            },
        )
        .await
        .unwrap();
        a.db()
            .read(move |conn| Ok(SlackImport::find(conn, id)?.unwrap()))
            .await
            .unwrap()
    }

    async fn drive_import(a: &TestApp, id: i64) -> SlackImport {
        for _ in 0..20 {
            let run = import_step(a, id, None).await;
            if !run.active() {
                assert_eq!(run.status, "completed", "{:?}", run.error);
                return run;
            }
        }
        panic!("run {id} did not finish");
    }

    async fn undo(a: &TestApp, browser: &mut Browser<'_>, id: i64) {
        let _: api::SlackRunChange = spa(
            browser,
            Method::POST,
            &format!("/api/v1/slack/imports/{id}/undo"),
            json!({}),
        )
        .await;
        drive_undo(a, id).await;
    }

    async fn drive_undo(a: &TestApp, id: i64) {
        for _ in 0..12 {
            let db = a.db().clone();
            jobs::perform_undo(db.clone(), id, move |_, lease| async move {
                Undoer { db, id, lease }.step().await
            })
            .await
            .unwrap();
            let run = a
                .db()
                .read(move |conn| Ok(SlackImport::find(conn, id)?.unwrap()))
                .await
                .unwrap();
            if run.status == "undone" {
                return;
            }
        }
        panic!("run {id} was not undone");
    }

    const SIX: &str = "2025-09-02T16:00:00Z";
    const WEEK: &str = "2026-02-23T16:00:00Z";
    const ONE: &str = "2026-02-02T16:00:00Z";
    const RECENT: &str = "2026-02-28T11:00:00Z";
    const OLDER: &str = "2025-10-31T12:00:00Z";

    fn workspace_routes(gate: Option<Arc<ResponseGate>>) -> Vec<Route> {
        let recent = text_at(RECENT, "UFIXTURE", "Recent text");
        let older = text_at(OLDER, "UFIXTURE", "Older text");
        let stale = text_at("2025-08-31T12:00:00Z", "UFIXTURE", "Outside cap");
        let mut active = history("CGEN", SIX, true, vec![recent.clone()]);
        active.response_gate = gate;
        let channels = json!([
            {"id":"CGEN","name":"hq","num_members":3},
            {"id":"CSECRET","name":"hq","num_members":2,"is_private":true},
            {"id":"CARCH","name":"archived","is_archived":true,"num_members":7},
            {"id":"CEMPTY","name":"empty","num_members":0},
            {"id":"CSTALE","name":"stale","num_members":2},
            {"id":"CFILE","name":"files","num_members":2}
        ]);
        vec![
            slack(
                "/api/users.list?limit=1000",
                json!({"ok":true,"members":[{"id":"UFIXTURE","real_name":"David"}]}),
            ),
            slack(
                "/api/conversations.list?types=public_channel%2Cprivate_channel&exclude_archived=true&limit=1000",
                json!({"ok":true,"channels":channels}),
            ),
            slack(
                "/api/conversations.info?channel=CGEN",
                json!({
                    "ok":true,"channel":{"id":"CGEN","is_private":false,"is_archived":false}
                }),
            ),
            slack(
                "/api/conversations.info?channel=CSECRET",
                json!({
                    "ok":true,"channel":{"id":"CSECRET","is_private":true,"is_archived":false}
                }),
            ),
            active,
            history("CSECRET", SIX, true, vec![older.clone()]),
            history("CSTALE", SIX, true, vec![stale.clone()]),
            history(
                "CFILE",
                SIX,
                true,
                vec![json!({"ts":ts(RECENT),"text":"","files":[{"name":"secret.txt"}]})],
            ),
            slack(
                "/api/conversations.members?channel=CSECRET&limit=1000",
                json!({"ok":true,"members":["UFIXTURE"]}),
            ),
            history("CGEN", SIX, false, vec![recent, stale, older.clone()]),
            history("CSECRET", SIX, false, vec![older]),
        ]
    }

    #[tokio::test]
    async fn slack_two_racing_modal_starts_begin_one_run() {
        let Some((a, _server, _clock)) = fixture(workspace_routes(None)).await else {
            return;
        };
        let mut first = a.sign_in(DAVID).await;
        let mut second = a.sign_in(DAVID).await;
        scan(&mut first, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut first, ADMIN).await;
        let body = json!({"scanId":catalog["scanId"], "includePrivate":true,
        "channels":[{"conversationId":"CGEN","action":"create","name":"Slack archive"}]});
        let (one, two) = tokio::join!(
            write(&mut first, Method::POST, START_ADMIN, body.clone()),
            write(&mut second, Method::POST, START_ADMIN, body.clone()),
        );
        let mut statuses = [one.status, two.status];
        statuses.sort();
        assert_eq!(
            statuses,
            [StatusCode::OK, StatusCode::UNPROCESSABLE_ENTITY],
            "{} / {}",
            one.text(),
            two.text()
        );
        let refusal = if one.status == StatusCode::OK {
            &two
        } else {
            &one
        };
        assert_eq!(
            error(refusal)["message"],
            "Another import is already running. Wait for it to finish."
        );
        let runs: i64 = a
            .db()
            .read(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM slack_imports", [], |row| row.get(0))?)
            })
            .await
            .unwrap();
        assert_eq!(runs, 1);
    }
    #[tokio::test]
    async fn workspace_scan_filters_cancels_and_reuses_directory_during_an_import() {
        let gate = Arc::new(ResponseGate::default());
        let Some((a, server, _clock)) = fixture(workspace_routes(Some(gate.clone()))).await else {
            return;
        };
        let busy = run(&a, "workspace", "import", "running", json!({})).await;
        let mut admin = a.sign_in(DAVID).await;
        let mut member = a.sign_in(KEVIN).await;
        let idle = read_catalog(&mut admin, ADMIN).await;
        assert_eq!(idle["status"], "idle");
        for (method, path, body) in [
            (
                Method::POST,
                format!("{ADMIN}/scan"),
                json!({"includePrivate":true}),
            ),
            (Method::POST, format!("{ADMIN}/cancel"), json!({})),
            (Method::POST, START_ADMIN.into(), json!({})),
        ] {
            assert_eq!(
                write(&mut member, method, &path, body).await.status,
                StatusCode::FORBIDDEN
            );
        }
        let running = scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        assert_eq!(running["status"], "running");
        tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
            .await
            .unwrap();
        let cancelled: Value = spa(
            &mut admin,
            Method::POST,
            &format!("{ADMIN}/cancel"),
            json!({}),
        )
        .await;
        assert_eq!(cancelled["status"], "cancelled");
        assert_eq!(cancelled["scanId"], running["scanId"]);
        gate.released.notify_one();
        server.replace_routes(workspace_routes(None));
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        assert_eq!(catalog["skippedEmpty"], 2);
        assert_eq!(catalog["skippedStale"], 2);
        assert_eq!(catalog["checkedCount"], 4);
        assert_eq!(catalog["totalCount"], 4);
        assert_eq!(catalog["channels"].as_array().unwrap().len(), 2);
        let general = &catalog["channels"][0];
        let private = &catalog["channels"][1];
        assert_eq!(general["id"], "CGEN");
        assert_eq!(general["defaultAction"], "merge");
        assert_eq!(private["id"], "CSECRET");
        assert_eq!(private["defaultAction"], "create");
        assert_eq!(private["defaultMergeRoomId"], Value::Null);
        let calls = server.received.lock().unwrap().clone();
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.target.starts_with("/api/users.list"))
                .count(),
            1
        );
        assert!(calls.iter().all(|call| !call.target.contains("CEMPTY")
            && !call.target.contains("CARCH")
            && !call.target.starts_with("/api/conversations.members")));
        refused(
            &mut admin,
            Method::POST,
            START_ADMIN,
            json!({
                "scanId":catalog["scanId"],"includePrivate":true,"channels":[]
            }),
            "Another import is already running. Wait for it to finish.",
        )
        .await;
        a.db()
            .write(move |tx| {
                tx.conn().execute(
                    "UPDATE slack_imports SET status='completed' WHERE id=?",
                    [busy],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let room = general["defaultMergeRoomId"].as_i64().unwrap();
        let before = a
            .db()
            .read(move |conn| Room::find(conn, room)?.user_ids(conn))
            .await
            .unwrap();
        let started: api::SlackRunChange = spa(&mut admin, Method::POST, START_ADMIN, json!({
            "scanId":catalog["scanId"],"includePrivate":true,
            "channels":[{"conversationId":"CGEN","action":"merge","roomId":room},
                        {"conversationId":"CSECRET","action":"create","name":"  Slack Archive  "}]
        })).await;
        assert_eq!(
            started.run.window_preset,
            Some(api::SlackTimeWindow::SixMonths)
        );
        assert_eq!(started.run.total_conversations, 2);
        let result = drive_import(&a, started.run.id).await;
        assert_eq!(result.stats["counts"]["messages"], 3);
        assert_eq!(result.stats["counts"]["rooms_created"], 1);
        assert_eq!(result.stats["counts"]["rooms_merged"], 1);
        a.db().read(move |conn| {
            assert_eq!(Room::find(conn, room)?.user_ids(conn)?, before);
            let mut stmt = conn.prepare("SELECT m.markdown_source FROM messages m JOIN slack_import_records r ON r.record_id=m.id WHERE m.room_id=? AND r.slack_kind='message' AND r.slack_import_id=? ORDER BY m.created_at")?;
            let texts = stmt.query_map(params![room, result.id], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(texts, ["Older text", "Recent text"]);
            let archived: i64 = conn.query_row("SELECT id FROM rooms WHERE name='Slack Archive' AND type='Rooms::Closed'", [], |row| row.get(0))?;
            assert_ne!(room, archived);
            Ok(())
        }).await.unwrap();
        let updated = read_catalog(&mut admin, ADMIN).await;
        assert_eq!(updated["channels"][0]["coverage"]["runId"], started.run.id);
        assert_eq!(
            updated["channels"][1]["coverage"]["roomName"],
            "Slack Archive"
        );
        let run: api::SlackRun = parse(
            &admin
                .send(get(&format!(
                    "/api/v1/admin/slack/runs/{}/status",
                    started.run.id
                )))
                .await,
        );
        assert_eq!(run.completed_conversations, 2);
        assert_eq!(run.imported_rooms.len(), 2);
        assert!(server.received.lock().unwrap().iter().all(|call| {
            !call
                .target
                .starts_with("/api/conversations.members?channel=CGEN")
        }));
    }

    #[tokio::test]
    async fn slack_channel_revalidation_and_dead_mapping_replacement() {
        let mut routes = workspace_routes(None);
        routes.retain(|route| route.path != "/api/conversations.info?channel=CSECRET");
        routes.push(slack(
            "/api/conversations.info?channel=CSECRET",
            json!({
                "ok":true,"channel":{"id":"CSECRET","is_private":true,"is_archived":true}
            }),
        ));
        routes.push(slack(
            "/api/conversations.members?channel=CGEN&limit=1000",
            json!({"ok":true,"members":["UFIXTURE"]}),
        ));
        let Some((a, server, _clock)) = fixture(routes).await else {
            return;
        };
        let partial = run(&a, "workspace", "import", "cancelled", json!({})).await;
        let room = a
            .db()
            .write(move |tx| {
                let room = Room::create_for(
                    tx,
                    campfire_db::RoomType::Open,
                    Some("Prior target"),
                    DAVID,
                    &[DAVID],
                )?;
                let run = SlackImport::find(tx.conn(), partial)?.unwrap();
                use campfire_app::integrations::slack::users::record;
                record(tx, &run, "conversation", "CGEN", "Room", room.id, true)?;
                let old = campfire_db::Message::create_imported(
                    tx,
                    campfire_db::NewMessage {
                        room_id: room.id,
                        creator_id: DAVID,
                        markdown_source: Some("Prior import".into()),
                        ..Default::default()
                    },
                    tx.now(),
                    None,
                )?;
                record(
                    tx,
                    &run,
                    "message",
                    &format!("CGEN:{}", ts(RECENT)),
                    "Message",
                    old.id,
                    true,
                )?;
                Ok(room.id)
            })
            .await
            .unwrap();
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let item = &catalog["channels"][0];
        assert_eq!(item["id"], "CGEN");
        assert_eq!(item["coverage"], Value::Null);
        assert_eq!(item["lockedRoomId"], room);
        assert_eq!(item["lockedRoomName"], "Prior target");
        assert_eq!(item["defaultMergeRoomId"], room);
        let form = json!({"scanId":catalog["scanId"],"includePrivate":true,"channels":[
            {"conversationId":"CGEN","action":"create","name":"Replacement"},
            {"conversationId":"CSECRET","action":"create","name":"Archived Slack channel"}
        ]});
        refused(
            &mut admin,
            Method::POST,
            START_ADMIN,
            form.clone(),
            "#hq: already mapped to an existing room. Select that room to catch up.",
        )
        .await;
        a.db()
            .write(move |tx| {
                tx.conn().execute(
                    "UPDATE rooms SET deleted_at=? WHERE id=?",
                    params![tx.now(), room],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let listing = read_catalog(&mut admin, ADMIN).await;
        assert_eq!(listing["channels"][0]["lockedRoomId"], Value::Null);
        let mut long_name = form.clone();
        long_name["channels"][0]["name"] = json!("n".repeat(101));
        refused(
            &mut admin,
            Method::POST,
            START_ADMIN,
            long_name,
            "#hq: the room name is too long (maximum is 100 characters).",
        )
        .await;
        let started: api::SlackRunChange = spa(&mut admin, Method::POST, START_ADMIN, form).await;
        let id = started.run.id;
        // A run started before names were limited keeps the start of a longer one.
        a.db()
            .write(move |tx| {
                tx.conn().execute(
                    "UPDATE slack_imports SET options=json_set(options,'$.channel_names.CGEN',?) WHERE id=?",
                    params!["n".repeat(150), id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let result = drive_import(&a, id).await;
        assert_eq!(result.stats["counts"]["messages"], 2);
        assert_eq!(result.stats["conversations"][1]["target"]["action"], "skip");
        let page: api::SlackRunPage = parse(
            &admin
                .send(get(&format!("/api/v1/admin/slack/runs/{id}")))
                .await,
        );
        assert!(page.issues.iter().any(|issue| {
            issue.slack_ref.as_deref() == Some("channel:CSECRET")
                && issue
                    .message
                    .contains("Channel visibility or archive state changed")
        }));
        let imported = page.run.imported_rooms[0].room_id;
        assert_ne!(imported, room);
        let name = a
            .db()
            .read(move |conn| Ok(Room::find(conn, imported)?.name))
            .await
            .unwrap();
        assert_eq!(name, Some("n".repeat(100)));
        assert!(
            server.received.lock().unwrap().iter().all(|request| {
                !request
                    .target
                    .contains("conversations.history?channel=CSECRET")
                    || request.target.ends_with("limit=10")
            }),
            "the archived channel is probed only during catalog discovery"
        );
    }

    #[tokio::test]
    async fn slack_catalog_follows_probe_cursors_and_skips_inaccessible_channels() {
        let mut routes = workspace_routes(None);
        let probe_path = |id: &str| {
            format!(
                "/api/conversations.history?channel={id}&oldest={}&limit=10",
                ts(SIX)
            )
        };
        routes
            .retain(|route| route.path != probe_path("CGEN") && route.path != probe_path("CFILE"));
        let file = text_at(
            RECENT,
            "UFIXTURE",
            "<https://team.slack.com/files/U/F/spec.pdf|File>",
        );
        routes.extend([
            slack(
                &probe_path("CGEN"),
                json!({
                    "ok":true,"messages":[file],"response_metadata":{"next_cursor":"1"}
                }),
            ),
            slack(
                &probe_path("CFILE"),
                json!({"ok":false,"error":"channel_not_found"}),
            ),
        ]);
        for page in 1..=7 {
            let path = format!(
                "/api/conversations.history?channel=CGEN&oldest={}&cursor={page}&limit=100",
                ts(SIX)
            );
            let payload = if page == 7 {
                json!({"ok":true,"messages":[text_at(OLDER,"UFIXTURE","Older discussion")]})
            } else {
                json!({"ok":true,"messages":[file],"response_metadata":{"next_cursor":(page + 1).to_string()}})
            };
            routes.push(slack(&path, payload));
        }
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        let started = scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let result = catalog_finished(&mut admin, ADMIN).await;
        assert_eq!(result["status"], "completed", "{result}");
        assert_eq!(result["checkedCount"], 4);
        assert_eq!(result["skippedEmpty"], 3);
        assert_eq!(result["skippedStale"], 1);
        let general = result["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "CGEN")
            .unwrap();
        assert_eq!(general["lastMessageAt"], "2025-10-31T12:00:00.000Z");
        assert_eq!(started["scanId"], result["scanId"]);
    }

    #[tokio::test]
    async fn slack_catalog_and_modal_import_keep_broadcast_replies_to_file_only_parents() {
        let parent = json!({
            "type":"message","subtype":"file_share","ts":ts(RECENT),"user":"UFIXTURE",
            "files":[{"name":"spec.pdf"}],"reply_count":2,"pinned_to":["CGEN"],
            "reactions":[{"name":"thumbsup","count":1,"users":["UFIXTURE"]}]
        });
        let file_reply = json!({"ts":ts("2026-03-01T12:00:00Z"),"user":"UFIXTURE",
            "thread_ts":parent["ts"],"files":[{"name":"notes.pdf"}]});
        let mut reply = text_at("2026-03-01T15:00:00Z", "UFIXTURE", "Discussion of the file");
        reply["thread_ts"] = parent["ts"].clone();
        reply["subtype"] = json!("thread_broadcast");
        let file_parent = |sent_at: &str, latest_reply: &str| {
            json!({"ts":ts(sent_at),"user":"UFIXTURE","files":[{"name":"other.pdf"}],
                "reply_count":1,"latest_reply":latest_reply})
        };
        let missing_thread = file_parent("2026-02-20T12:00:00Z", "unknown");
        let missing_message = file_parent("2026-02-21T12:00:00Z", "");
        let too_old = file_parent("2026-02-22T12:00:00Z", &ts("2025-08-31T12:00:00Z"));
        let already_found = file_parent("2026-02-23T12:00:00Z", reply["ts"].as_str().unwrap());
        let mut routes = workspace_routes(None);
        routes.retain(|route| {
            !route
                .path
                .starts_with("/api/conversations.history?channel=CGEN&")
        });
        routes.extend([
            history(
                "CGEN",
                SIX,
                true,
                vec![
                    too_old,
                    missing_thread.clone(),
                    missing_message.clone(),
                    parent.clone(),
                    reply.clone(),
                    already_found,
                ],
            ),
            history("CGEN", SIX, false, vec![parent.clone(), reply.clone()]),
            slack(
                "/api/conversations.members?channel=CGEN&limit=1000",
                json!({"ok":true,"members":["UFIXTURE"]}),
            ),
        ]);
        let parent_ts = parent["ts"].as_str().unwrap();
        let replies = format!(
            "/api/conversations.replies?channel=CGEN&ts={parent_ts}&oldest={}",
            ts(SIX)
        );
        for (parent, error) in [
            (missing_thread, "thread_not_found"),
            (missing_message, "message_not_found"),
        ] {
            routes.push(slack(
                &format!(
                    "/api/conversations.replies?channel=CGEN&ts={}&oldest={}&limit=10",
                    parent["ts"].as_str().unwrap(),
                    ts(SIX),
                ),
                json!({"ok":false,"error":error}),
            ));
        }
        routes.extend([
            slack(&format!("{replies}&limit=10"), json!({
                "ok":true,"messages":[parent, file_reply],"response_metadata":{"next_cursor":"next"}
            })),
            slack(&format!("{replies}&cursor=next&limit=100"), json!({
                "ok":true,"messages":[reply]
            })),
            slack(&format!("{replies}&latest={}&limit=1000", ts(SEED_NOW)), json!({
                "ok":true,"messages":[parent, file_reply, reply]
            })),
        ]);
        let Some((a, server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        let channel = catalog["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "CGEN")
            .expect("the text reply makes the channel active");
        assert_eq!(channel["lastMessageAt"], "2026-03-01T15:00:00.000Z");
        assert_eq!(
            server
                .received()
                .iter()
                .filter(|request| request
                    .target
                    .starts_with("/api/conversations.replies?channel=CGEN&"))
                .count(),
            4,
            "probe two missing threads once each and the surviving thread across two pages",
        );
        let started: api::SlackRunChange = spa(
            &mut admin,
            Method::POST,
            START_ADMIN,
            json!({
                "scanId":catalog["scanId"],"includePrivate":true,
                "channels":[{"conversationId":"CGEN","action":"create","name":"File discussion"}]
            }),
        )
        .await;
        let run = drive_import(&a, started.run.id).await;
        let room = run.stats["conversations"][0]["target"]["room_id"]
            .as_i64()
            .unwrap();
        assert_eq!(run.stats["counts"]["messages"], 1);
        assert_eq!(run.stats["counts"]["replies"], 1);
        a.db()
            .read(move |conn| {
                let (anchor, thread_parent): (i64, i64) = conn.query_row(
                    "SELECT parent.id, thread.parent_message_id FROM messages parent
                 JOIN channel_threads thread ON thread.room_id=parent.room_id
                 JOIN messages reply ON reply.thread_id=thread.id
                 WHERE parent.room_id=? AND parent.markdown_source='[File omitted]'
                   AND reply.markdown_source='Discussion of the file'",
                    [room],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(thread_parent, anchor);
                let (boosts, pins): (i64, i64) = conn.query_row(
                    "SELECT (SELECT count(*) FROM boosts WHERE message_id=?1 AND booster_id=?2),
                        (SELECT count(*) FROM message_pins WHERE message_id=?1 AND room_id=?3)",
                    params![anchor, DAVID, room],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(
                    (boosts, pins),
                    (1, 1),
                    "the anchor keeps its reaction and pin"
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    fn dm_list(owner: &str, peer: &str) -> Route {
        slack(
            "/api/conversations.list?types=im%2Cmpim&exclude_archived=true&limit=1000",
            json!({
                "ok":true,"channels":[
                    {"id":"DPAIR","is_im":true,"user":peer},
                    {"id":"DSTAY","is_im":true,"user":"UUNMAPPED"},
                    {"id":"DSELF","is_im":true,"user":owner},
                    {"id":"GTEAM","is_mpim":true,"is_private":true},
                    {"id":"GOTHER","is_mpim":true,"is_private":true},
                    {"id":"GSKIP","is_mpim":true},
                    {"id":"DSYSTEM","is_im":true,"user":"USLACKBOT"},
                    {"id":"DAPP","is_im":true,"user":"UAPP"},
                    {"id":"CNO","is_private":true},
                    {"id":"DQUIET","is_im":true,"user":"UUNMAPPED"}
                ]
            }),
        )
    }

    fn dm_routes(owner: &str, peer: &str) -> Vec<Route> {
        let recent = text_at(RECENT, "UPEER", "Recent pair");
        let old = text_at(OLDER, "UFIXTURE", "Old pair");
        let historical = text_at(RECENT, "UHISTORY", "Historical author mentions <@UTALK>");
        let note = text_at(RECENT, owner, "Personal note");
        let mut routes = vec![
            slack(
                "/api/users.list?limit=1000",
                json!({"ok":true,"members":[
                    {"id":"UFIXTURE","real_name":"David"},
                    {"id":"UPEER","real_name":"Kevin"},
                    {"id":"UHISTORY","real_name":"Former colleague"},
                    {"id":"UTALK","real_name":"Third person"},
                    {"id":"UAPP","is_app_user":true}
                ]}),
            ),
            dm_list(owner, peer),
            history("DPAIR", SIX, true, vec![recent.clone()]),
            history("DSTAY", SIX, true, vec![recent.clone()]),
            history("DSELF", SIX, true, vec![note.clone()]),
            history("GTEAM", SIX, true, vec![historical.clone()]),
            history("GOTHER", SIX, true, vec![historical.clone()]),
            history("GSKIP", SIX, true, vec![historical.clone()]),
            history("DQUIET", SIX, true, vec![]),
            history("DPAIR", WEEK, false, vec![recent.clone()]),
            history("DPAIR", ONE, false, vec![recent.clone(), old.clone()]),
            history("DPAIR", SIX, false, vec![recent, old]),
            history("DSELF", ONE, false, vec![note]),
            history("GTEAM", ONE, false, vec![historical.clone()]),
            history("GOTHER", ONE, false, vec![historical]),
        ];
        for id in ["GTEAM", "GOTHER", "GSKIP"] {
            routes.push(slack(
                &format!("/api/conversations.members?channel={id}&limit=1000"),
                json!({
                    "ok":true,"members":[owner, peer, "UHISTORY", "UTALK"]
                }),
            ));
        }
        routes
    }

    #[tokio::test]
    async fn slack_personal_discovery_heartbeats_and_preserves_unseen_directory_entries() {
        use campfire_db::models::slack_catalog::SlackWorkspaceUser;
        let first = Arc::new(ResponseGate::default());
        let second = Arc::new(ResponseGate::default());
        let mut routes = dm_routes("UFIXTURE", "UPEER");
        routes.retain(|route| route.path != "/api/users.list?limit=1000");
        let mut page_one = slack(
            "/api/users.list?limit=1000",
            json!({
                "ok":true, "members":[{"id":"UFIXTURE","real_name":"David"}],
                "response_metadata":{"next_cursor":"next"}
            }),
        );
        page_one.response_gate = Some(first.clone());
        let mut page_two = slack(
            "/api/users.list?cursor=next&limit=1000",
            json!({
                "ok":true,"members":[{"id":"UPEER","real_name":"Kevin"},{"id":"UAPP","is_app_user":true}]
            }),
        );
        page_two.response_gate = Some(second.clone());
        routes.extend([page_one, page_two]);
        let Some((a, _server, clock)) = fixture(routes).await else {
            return;
        };
        let workspace = a
            .db()
            .write(|tx| {
                let workspace = SlackWorkspace::current(tx.conn())?.unwrap().id;
                SlackWorkspaceUser::upsert(
                    tx,
                    workspace,
                    &[SlackWorkspaceUser {
                        slack_user_id: "UOTHER".into(),
                        display_name: "Unseen guest".into(),
                        email: None,
                        is_bot: false,
                        is_deleted: false,
                        is_restricted: false,
                        raw_json: "{}".into(),
                    }],
                )?;
                Ok(workspace)
            })
            .await
            .unwrap();
        let mut david = a.sign_in(DAVID).await;
        scan(&mut david, PERSONAL, json!({"refresh":true})).await;
        let tick = jiff::SignedDuration::from_secs(240);
        tokio::time::timeout(Duration::from_secs(5), first.entered.notified())
            .await
            .unwrap();
        clock.advance(tick);
        first.released.notify_one();
        tokio::time::timeout(Duration::from_secs(5), second.entered.notified())
            .await
            .unwrap();
        clock.advance(tick);
        let running = read_catalog(&mut david, PERSONAL).await;
        assert_eq!(running["status"], "running");
        assert_eq!(running["users"], json!([]));
        assert_eq!(running["conversations"], json!([]));
        second.released.notify_one();
        assert_eq!(
            catalog_finished(&mut david, PERSONAL).await["status"],
            "completed"
        );
        a.db()
            .read(move |conn| {
                let users =
                    SlackWorkspaceUser::list_for_ids(conn, workspace, &["UOTHER", "UPEER"])?;
                assert_eq!(users.len(), 2);
                Ok(())
            })
            .await
            .unwrap();
    }

    fn by_id<'a>(catalog: &'a Value, id: &str) -> &'a Value {
        catalog["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap()
    }

    async fn personal_import_status(browser: &mut Browser<'_>, id: i64) -> api::SlackRun {
        let reply = browser
            .send(get(&format!("/api/v1/slack/imports/{id}/status")))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        parse(&reply)
    }

    #[tokio::test]
    async fn slack_personal_empty_window_leaves_new_dm_rooms_for_a_wider_import() {
        let ids = ["DOLDER", "GTWO", "GTHREE"];
        let mut routes = vec![
            slack(
                "/api/users.list?limit=1000",
                json!({"ok":true,"members":[
                    {"id":"UFIXTURE","real_name":"David"},
                    {"id":"UPEER","real_name":"Kevin"},
                    {"id":"UTHIRD","real_name":"Jason"}
                ]}),
            ),
            slack(
                "/api/conversations.list?types=im%2Cmpim&exclude_archived=true&limit=1000",
                json!({"ok":true,"channels":[
                    {"id":"DOLDER","is_im":true,"user":"UPEER"},
                    {"id":"GTWO","is_mpim":true},
                    {"id":"GTHREE","is_mpim":true}
                ]}),
            ),
        ];
        for (id, members) in [
            ("GTWO", json!(["UFIXTURE", "UPEER"])),
            ("GTHREE", json!(["UFIXTURE", "UPEER", "UTHIRD"])),
        ] {
            routes.push(slack(
                &format!("/api/conversations.members?channel={id}&limit=1000"),
                json!({"ok":true,"members":members}),
            ));
        }
        for id in ids {
            let old = text_at(OLDER, "UPEER", &format!("Older message in {id}"));
            routes.extend([
                history(id, SIX, true, vec![old.clone()]),
                history(id, ONE, false, vec![]),
                history(id, "2025-12-02T16:00:00Z", false, vec![]),
                history(id, SIX, false, vec![old]),
            ]);
        }
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let baseline = a
            .db()
            .write(|tx| {
                if let Some(pair) = Room::find_direct_for(tx.conn(), &[DAVID, KEVIN])? {
                    tx.conn().execute(
                        "UPDATE rooms SET deleted_at=? WHERE id=?",
                        params![tx.now(), pair.id],
                    )?;
                }
                Ok(tx
                    .conn()
                    .query_row("SELECT count(*) FROM rooms", [], |r| r.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        let mut browser = a.sign_in(DAVID).await;
        scan(&mut browser, PERSONAL, json!({})).await;
        let catalog = catalog_finished(&mut browser, PERSONAL).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        for id in ids {
            assert!(by_id(&catalog, id)["lastMessageAt"].is_string());
        }
        let conversations = json!([
            {"conversationId":"DOLDER","userMappings":{"UPEER":KEVIN}},
            {"conversationId":"GTWO","userMappings":{"UPEER":KEVIN}},
            {"conversationId":"GTHREE","userMappings":{"UPEER":KEVIN,"UTHIRD":JASON}}
        ]);
        for window in ["1m", "3m"] {
            let started: api::SlackRunChange = spa(
                &mut browser,
                Method::POST,
                START_DM,
                json!({"window":window,"conversations":conversations}),
            )
            .await;
            let run = drive_import(&a, started.run.id).await;
            assert_eq!(run.stats["counts"]["messages"], 0);
            assert_eq!(run.stats["counts"]["rooms_created"], 0, "{window} import");
            assert!(run.touched_mapping_keys().is_empty());
            let status = personal_import_status(&mut browser, run.id).await;
            assert_eq!(status.completed_conversations, 3);
            assert!(status.imported_rooms.is_empty());
            a.db()
                .read(move |conn| {
                    let counts: (i64, i64, i64) = conn.query_row(
                        "SELECT (SELECT count(*) FROM rooms),
                                (SELECT count(*) FROM slack_import_records WHERE slack_import_id=?1),
                                (SELECT count(*) FROM slack_import_coverages WHERE slack_import_id=?1)",
                        [run.id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )?;
                    assert_eq!(counts, (baseline, 0, 0));
                    Ok(())
                })
                .await
                .unwrap();
        }
        let started: api::SlackRunChange = spa(
            &mut browser,
            Method::POST,
            START_DM,
            json!({"window":"6m","conversations":conversations}),
        )
        .await;
        let run = drive_import(&a, started.run.id).await;
        assert_eq!(run.stats["counts"]["rooms_created"], 3);
        assert_eq!(run.stats["counts"]["messages"], 3);
        let rooms = personal_import_status(&mut browser, run.id)
            .await
            .imported_rooms;
        assert_eq!(rooms.len(), 3);
        a.db()
            .read(move |conn| {
                for id in ids {
                    let room = rooms
                        .iter()
                        .find(|room| room.conversation_id == id)
                        .unwrap();
                    assert_eq!(room.action, "create");
                    let message: String = conn.query_row(
                        "SELECT markdown_source FROM messages WHERE room_id=?",
                        [room.room_id],
                        |r| r.get(0),
                    )?;
                    assert_eq!(message, format!("Older message in {id}"));
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    fn group_file_routes(mut reply: Value) -> (Vec<Route>, Route) {
        let parent = json!({
            "type":"message","subtype":"file_share","ts":ts(RECENT),"user":"UHISTORY",
            "files":[{"name":"spec.pdf"}],"reply_count":1
        });
        reply["thread_ts"] = parent["ts"].clone();
        let replies = slack(
            &format!(
                "/api/conversations.replies?channel=GTEAM&ts={}&oldest={}&latest={}&limit=1000",
                parent["ts"].as_str().unwrap(),
                ts(ONE),
                ts(SEED_NOW),
            ),
            json!({"ok":true,"messages":[parent,reply]}),
        );
        let mut routes = dm_routes("UFIXTURE", "UPEER");
        routes.retain(|route| {
            !route
                .path
                .starts_with("/api/conversations.history?channel=GTEAM&")
        });
        routes.extend([
            history("GTEAM", SIX, true, vec![text_at(OLDER, "UFIXTURE", "Older discussion")]),
            history(
                "GTEAM",
                ONE,
                false,
                vec![
                    parent,
                    json!({"type":"message","subtype":"message_deleted","ts":ts("2026-02-27T11:00:00Z"),
                        "user":"UHISTORY","text":"Deleted text"}),
                ],
            ),
        ]);
        (routes, replies)
    }

    async fn start_group_file_import(browser: &mut Browser<'_>) -> i64 {
        scan(browser, PERSONAL, json!({})).await;
        let catalog = catalog_finished(browser, PERSONAL).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        assert!(by_id(&catalog, "GTEAM")["lastMessageAt"].is_string());
        let started: api::SlackRunChange = spa(
            browser,
            Method::POST,
            START_DM,
            json!({"window":"1m","conversations":[
                {"conversationId":"GTEAM","userMappings":{"UPEER":KEVIN}}
            ]}),
        )
        .await;
        started.run.id
    }

    #[tokio::test]
    async fn slack_personal_group_dm_skips_file_only_and_deleted_messages_without_creating_records()
    {
        let (mut routes, replies) = group_file_routes(json!({
            "type":"message","subtype":"file_share","ts":ts("2026-03-01T15:00:00Z"),
            "user":"UHISTORY","files":[{"name":"notes.pdf"}]
        }));
        routes.push(replies);
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut browser = a.sign_in(DAVID).await;
        let id = start_group_file_import(&mut browser).await;
        let run = drive_import(&a, id).await;
        assert_eq!(run.stats["counts"]["messages"], 0);
        assert_eq!(run.stats["counts"]["replies"], 0);
        assert_eq!(run.stats["counts"]["rooms_created"], 0);
        assert!(
            personal_import_status(&mut browser, id)
                .await
                .imported_rooms
                .is_empty()
        );
        a.db()
            .read(move |conn| {
                let counts: (i64, i64, i64) = conn.query_row(
                    "SELECT (SELECT count(*) FROM slack_import_records WHERE slack_import_id=?1),
                            (SELECT count(*) FROM slack_import_coverages WHERE slack_import_id=?1),
                            (SELECT count(*) FROM users WHERE name='Former colleague')",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                assert_eq!(counts, (0, 0, 0));
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slack_personal_group_dm_materializes_on_a_text_reply_and_undo_removes_it() {
        let (mut routes, mut replies) = group_file_routes(text_at(
            "2026-03-01T15:00:00Z",
            "UHISTORY",
            "Discussion of the file",
        ));
        let gate = Arc::new(ResponseGate::default());
        replies.response_gate = Some(gate.clone());
        routes.push(replies);
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut browser = a.sign_in(DAVID).await;
        let id = start_group_file_import(&mut browser).await;
        let before_replies = async {
            tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
                .await
                .unwrap();
            let records = a
                .db()
                .read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT count(*) FROM slack_import_records WHERE slack_import_id=?",
                        [id],
                        |r| r.get::<_, i64>(0),
                    )?)
                })
                .await
                .unwrap();
            gate.released.notify_one();
            records
        };
        let (run, records) = tokio::join!(drive_import(&a, id), before_replies);
        assert_eq!(records, 0, "before Slack returns the first text reply");
        assert_eq!(run.stats["counts"]["rooms_created"], 1);
        assert_eq!(run.stats["counts"]["messages"], 1);
        assert_eq!(run.stats["counts"]["replies"], 1);
        let imported = personal_import_status(&mut browser, id)
            .await
            .imported_rooms;
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].conversation_id, "GTEAM");
        let room = imported[0].room_id;
        a.db()
            .read(move |conn| {
                let parent: String = conn.query_row(
                    "SELECT parent.markdown_source FROM messages reply
                     JOIN messages parent ON parent.id=reply.reply_to_message_id AND parent.room_id=reply.room_id
                     WHERE reply.room_id=? AND reply.markdown_source='Discussion of the file'",
                    [room],
                    |r| r.get(0),
                )?;
                assert_eq!(parent, "[File omitted]");
                Ok(())
            })
            .await
            .unwrap();
        undo(&a, &mut browser, id).await;
        assert!(
            personal_import_status(&mut browser, id)
                .await
                .imported_rooms
                .is_empty()
        );
        a.db()
            .read(move |conn| {
                assert!(Room::find_by_id(conn, room)?.is_none_or(|room| room.deleted()));
                let counts: (i64, i64, i64) = conn.query_row(
                    "SELECT (SELECT count(*) FROM messages WHERE room_id=?1),
                            (SELECT count(*) FROM slack_import_records WHERE slack_import_id=?2),
                            (SELECT count(*) FROM slack_import_coverages WHERE slack_import_id=?2)",
                    params![room, id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                assert_eq!(counts, (0, 0, 0));
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slack_personal_empty_window_updates_coverage_for_an_existing_dm() {
        let mut routes = dm_routes("UFIXTURE", "UPEER");
        let empty = history("DPAIR", ONE, false, vec![]);
        routes.retain(|route| route.path != empty.path);
        routes.push(empty);
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let (room, updated_at) = a
            .db()
            .read(|conn| {
                let room = Room::find_direct_for(conn, &[DAVID, KEVIN])?.unwrap();
                Ok((room.id, room.updated_at))
            })
            .await
            .unwrap();
        let mut browser = a.sign_in(DAVID).await;
        scan(&mut browser, PERSONAL, json!({})).await;
        let catalog = catalog_finished(&mut browser, PERSONAL).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        let started: api::SlackRunChange = spa(
            &mut browser,
            Method::POST,
            START_DM,
            json!({"window":"1m","conversations":[
                {"conversationId":"DPAIR","userMappings":{"UPEER":KEVIN}}
            ]}),
        )
        .await;
        let run = drive_import(&a, started.run.id).await;
        assert_eq!(run.stats["counts"]["rooms_created"], 0);
        assert_eq!(run.stats["counts"]["rooms_merged"], 1);
        assert_eq!(run.stats["counts"]["messages"], 0);
        let imported = personal_import_status(&mut browser, run.id)
            .await
            .imported_rooms;
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].room_id, room);
        assert_eq!(imported[0].action, "merge");
        a.db()
            .read(move |conn| {
                assert_eq!(Room::find(conn, room)?.updated_at, updated_at);
                let coverage: (i64, i64) = conn.query_row(
                    "SELECT room_id, messages_imported FROM slack_import_coverages
                     WHERE slack_import_id=? AND slack_conversation_id='DPAIR'",
                    [run.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                assert_eq!(coverage, (room, 0));
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slack_personal_catalog_probes_newer_file_only_parent_over_older_text() {
        let newer_parent = json!({
            "type":"message","subtype":"file_share","ts":ts("2026-03-01T10:00:00Z"),
            "user":"UHISTORY","files":[{"name":"spec.pdf"}],
            "reply_count":1,"latest_reply":ts("2026-03-02T12:00:00Z")
        });
        let mut reply = text_at("2026-03-02T12:00:00Z", "UHISTORY", "Reply on the file");
        reply["thread_ts"] = newer_parent["ts"].clone();
        let older_text = text_at("2026-02-15T12:00:00Z", "UFIXTURE", "Two weeks ago");
        let older_parent = json!({
            "type":"message","subtype":"file_share","ts":ts("2026-02-01T10:00:00Z"),
            "user":"UHISTORY","files":[{"name":"old.pdf"}],
            "reply_count":1,"latest_reply":ts("2026-03-02T14:00:00Z")
        });
        let parent_ts = newer_parent["ts"].as_str().unwrap().to_owned();
        let mut routes = dm_routes("UFIXTURE", "UPEER");
        routes.retain(|route| {
            !route
                .path
                .starts_with("/api/conversations.history?channel=GTEAM&")
        });
        routes.extend([
            history(
                "GTEAM",
                SIX,
                true,
                vec![newer_parent.clone(), older_text, older_parent],
            ),
            slack(
                &format!(
                    "/api/conversations.replies?channel=GTEAM&ts={parent_ts}&oldest={}&limit=10",
                    ts(SIX),
                ),
                json!({"ok":true,"messages":[newer_parent.clone(), reply.clone()]}),
            ),
            history("GTEAM", WEEK, false, vec![newer_parent.clone()]),
            slack(
                &format!(
                    "/api/conversations.replies?channel=GTEAM&ts={parent_ts}&oldest={}&latest={}&limit=1000",
                    ts(WEEK),
                    ts(SEED_NOW),
                ),
                json!({"ok":true,"messages":[newer_parent, reply]}),
            ),
        ]);
        let Some((a, server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut browser = a.sign_in(DAVID).await;
        scan(&mut browser, PERSONAL, json!({})).await;
        let catalog = catalog_finished(&mut browser, PERSONAL).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        assert_eq!(
            by_id(&catalog, "GTEAM")["lastMessageAt"],
            "2026-03-01T10:00:00.000Z"
        );
        assert_eq!(
            server
                .received()
                .iter()
                .filter(|req| req
                    .target
                    .starts_with("/api/conversations.replies?channel=GTEAM&"))
                .count(),
            1,
            "probe only the file-only parent newer than the standalone text message",
        );
        let started: api::SlackRunChange = spa(
            &mut browser,
            Method::POST,
            START_DM,
            json!({"window":"1w","conversations":[
                {"conversationId":"GTEAM","userMappings":{"UPEER":KEVIN}}
            ]}),
        )
        .await;
        let run = drive_import(&a, started.run.id).await;
        assert_eq!(run.stats["counts"]["rooms_created"], 1);
        assert_eq!(run.stats["counts"]["messages"], 1);
        assert_eq!(run.stats["counts"]["replies"], 1);
    }

    #[tokio::test]
    async fn slack_personal_catalog_uses_parent_timestamp_when_cutoff_splits_parent_and_reply() {
        let parent = json!({
            "type":"message","subtype":"file_share","ts":ts("2026-02-18T10:00:00Z"),
            "user":"UHISTORY","files":[{"name":"spec.pdf"}],
            "reply_count":1,"latest_reply":ts("2026-03-01T12:00:00Z")
        });
        let mut reply = text_at("2026-03-01T12:00:00Z", "UHISTORY", "Reply inside one week");
        reply["thread_ts"] = parent["ts"].clone();
        let parent_ts = parent["ts"].as_str().unwrap().to_owned();
        let mut routes = dm_routes("UFIXTURE", "UPEER");
        routes.retain(|route| {
            !route
                .path
                .starts_with("/api/conversations.history?channel=GTEAM&")
        });
        routes.extend([
            history("GTEAM", SIX, true, vec![parent.clone()]),
            slack(
                &format!(
                    "/api/conversations.replies?channel=GTEAM&ts={parent_ts}&oldest={}&limit=10",
                    ts(SIX),
                ),
                json!({"ok":true,"messages":[parent.clone(), reply.clone()]}),
            ),
            history("GTEAM", WEEK, false, vec![]),
            history("GTEAM", ONE, false, vec![parent.clone()]),
            slack(
                &format!(
                    "/api/conversations.replies?channel=GTEAM&ts={parent_ts}&oldest={}&latest={}&limit=1000",
                    ts(ONE),
                    ts(SEED_NOW),
                ),
                json!({"ok":true,"messages":[parent, reply]}),
            ),
        ]);
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut browser = a.sign_in(DAVID).await;
        scan(&mut browser, PERSONAL, json!({})).await;
        let catalog = catalog_finished(&mut browser, PERSONAL).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        assert_eq!(
            by_id(&catalog, "GTEAM")["lastMessageAt"],
            "2026-02-18T10:00:00.000Z"
        );
        let one_week: api::SlackRunChange = spa(
            &mut browser,
            Method::POST,
            START_DM,
            json!({"window":"1w","conversations":[
                {"conversationId":"GTEAM","userMappings":{"UPEER":KEVIN}}
            ]}),
        )
        .await;
        let week_run = drive_import(&a, one_week.run.id).await;
        assert_eq!(week_run.stats["counts"]["rooms_created"], 0);
        assert_eq!(week_run.stats["counts"]["messages"], 0);
        let one_month: api::SlackRunChange = spa(
            &mut browser,
            Method::POST,
            START_DM,
            json!({"window":"1m","conversations":[
                {"conversationId":"GTEAM","userMappings":{"UPEER":KEVIN}}
            ]}),
        )
        .await;
        let month_run = drive_import(&a, one_month.run.id).await;
        assert_eq!(month_run.stats["counts"]["rooms_created"], 1);
        assert_eq!(month_run.stats["counts"]["messages"], 1);
        assert_eq!(month_run.stats["counts"]["replies"], 1);
    }

    #[tokio::test]
    async fn slack_workspace_catalog_keeps_standalone_text_fast_path() {
        let newer_parent = json!({
            "type":"message","subtype":"file_share","ts":ts("2026-03-01T10:00:00Z"),
            "user":"UFIXTURE","files":[{"name":"spec.pdf"}],
            "reply_count":1,"latest_reply":ts("2026-03-02T12:00:00Z")
        });
        let older_text = text_at("2026-02-15T12:00:00Z", "UFIXTURE", "Standalone update");
        let mut routes = workspace_routes(None);
        routes.retain(|route| {
            !route
                .path
                .starts_with("/api/conversations.history?channel=CGEN&")
        });
        routes.push(history("CGEN", SIX, true, vec![newer_parent, older_text]));
        let Some((a, server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        let general = catalog["channels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "CGEN")
            .unwrap();
        assert_eq!(general["lastMessageAt"], "2026-02-15T12:00:00.000Z");
        assert_eq!(
            server
                .received()
                .iter()
                .filter(|req| req.target.starts_with("/api/conversations.replies?"))
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn mapped_dms_backfill_and_undo_with_shared_coverage_and_private_notes() {
        let Some((a, server, _clock)) = fixture(dm_routes("UFIXTURE", "UPEER")).await else {
            return;
        };
        let crypto = a.booted.app.ar_encryption.clone();
        a.db()
            .write(move |tx| {
                let workspace = SlackWorkspace::current(tx.conn())?.unwrap();
                SlackConnection::create(
                    tx,
                    &crypto,
                    NewConnection {
                        workspace_id: workspace.id,
                        user_id: KEVIN,
                        slack_user_id: "UPEER",
                        access_token: Some("fixture-kevin-grant"),
                        scopes: None,
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let mut david = a.sign_in(DAVID).await;
        let mut kevin = a.sign_in(KEVIN).await;
        scan(&mut david, PERSONAL, json!({})).await;
        let catalog = catalog_finished(&mut david, PERSONAL).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        assert_eq!(catalog["skippedEmpty"], 3);
        assert_eq!(catalog["skippedStale"], 1);
        assert_eq!(
            by_id(&catalog, "DPAIR")["peers"][0]["suggestedUserId"],
            KEVIN
        );
        assert_eq!(by_id(&catalog, "DPAIR")["peers"][0]["verified"], true);
        assert_eq!(
            by_id(&catalog, "DPAIR")["peers"][0]["matchSource"],
            "verified"
        );
        assert_eq!(by_id(&catalog, "DSELF")["selfDm"], true);
        assert!(
            by_id(&catalog, "DSELF")["peers"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let _: Value = spa(
            &mut kevin,
            Method::POST,
            &format!("{PERSONAL}/cancel"),
            json!({}),
        )
        .await;
        let idle = read_catalog(&mut kevin, PERSONAL).await;
        assert_eq!(idle["status"], "idle");
        assert_eq!(idle["users"], json!([]));
        assert_eq!(idle["conversations"], json!([]));
        for (selection, alert) in [
            (
                json!({"conversationId":"CNO","userMappings":{}}),
                "Select each direct message once from the completed scan.",
            ),
            (
                json!({"conversationId":"DPAIR","userMappings":{"UPEER":-1}}),
                "Map each Slack participant to an active Smartfire member.",
            ),
        ] {
            refused(
                &mut david,
                Method::POST,
                START_DM,
                json!({"window":"1m","conversations":[selection]}),
                alert,
            )
            .await;
        }
        for (selection, alert) in [
            (
                json!({"conversationId":"DPAIR","userMappings":{"UPEER":JASON}}),
                "Direct message: this mapping conflicts with a verified Slack identity.",
            ),
            (
                json!({"conversationId":"GTEAM","userMappings":{"UHISTORY":KEVIN}}),
                "Group DM: this mapping conflicts with a verified Slack identity.",
            ),
            (
                json!({"conversationId":"GTEAM","userMappings":{"UHISTORY":JASON,"UTALK":JASON}}),
                "Group DM: map each Slack participant to a different Smartfire member.",
            ),
        ] {
            refused(
                &mut david,
                Method::POST,
                START_DM,
                json!({"window":"1m","conversations":[selection]}),
                alert,
            )
            .await;
        }
        let first: api::SlackRunChange = spa(
            &mut david,
            Method::POST,
            START_DM,
            json!({"window":"1m","conversations":[
                {"conversationId":"DPAIR","userMappings":{"UPEER":KEVIN}},
                {"conversationId":"DSTAY","userMappings":{}},
                {"conversationId":"GTEAM","userMappings":{"UPEER":KEVIN}},
                {"conversationId":"GOTHER","userMappings":{"UPEER":KEVIN}},
                {"conversationId":"GSKIP","userMappings":{}},
                {"conversationId":"DSELF","userMappings":{}}
            ]}),
        )
        .await;
        assert_eq!(
            first.run.window_preset,
            Some(api::SlackTimeWindow::OneMonth)
        );
        let first = drive_import(&a, first.run.id).await;
        assert_eq!(first.stats["counts"]["messages"], 4);
        let first_id = first.id;
        let group_id = a.db().read(move |conn| {
            let summary = first.stats["conversations"].as_array().unwrap();
            let item = |id: &str| summary.iter().find(|item| item["id"] == id).unwrap();
            assert_eq!(item("DSTAY")["target"]["action"], "skip");
            assert_eq!(item("GSKIP")["target"]["action"], "skip");
            let group = item("GTEAM")["target"]["room_id"].as_i64().unwrap();
            let pair = item("DPAIR")["target"]["room_id"].as_i64().unwrap();
            assert_ne!(group, pair);
            assert!(Room::find(conn, group)?.direct_group_capable(conn)?);
            assert_eq!(Room::find_direct_for(conn, &[DAVID, KEVIN])?.unwrap().id, pair);
            assert_eq!(conn.query_row(
                "SELECT COUNT(*) FROM slack_import_records r JOIN memberships m ON m.id=r.record_id
                 WHERE r.slack_kind='membership' AND m.room_id=? AND m.last_read_message_id IS NOT NULL",
                [group], |row| row.get::<_, i64>(0)
            )?, 2);
            assert_eq!(Room::note_to_self_for(conn, DAVID)?.unwrap().id, item("DSELF")["target"]["room_id"].as_i64().unwrap());
            let historical: (i64, String, i64) = conn.query_row(
                "SELECT u.id,u.name,u.status FROM users u JOIN messages m ON m.creator_id=u.id
                 JOIN slack_import_records r ON r.record_id=m.id AND r.slack_kind='message'
                 WHERE r.slack_import_id=? AND r.slack_key LIKE 'GTEAM:%'",
                [first_id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
            )?;
            assert_eq!(historical.1, "Former colleague (Slack)");
            assert_eq!(historical.2, 1);
            let other = item("GOTHER")["target"]["room_id"].as_i64().unwrap();
            assert_ne!(other, group);
            assert_eq!(historical.0, conn.query_row("SELECT creator_id FROM messages WHERE room_id=?", [other], |row| row.get::<_, i64>(0))?);
            let text: String = conn.query_row("SELECT markdown_source FROM messages WHERE room_id=?", [group], |row| row.get(0))?;
            assert_eq!(text, "Historical author mentions @Third person");
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM users WHERE name='Third person'", [], |row| row.get::<_, i64>(0))?, 0);
            let mut actual = Room::find(conn, group)?.user_ids(conn)?;
            actual.sort_unstable();
            let mut expected = vec![DAVID, KEVIN];
            expected.sort_unstable();
            assert_eq!(actual, expected);
            assert!(!actual.contains(&historical.0));
            let poisoned: i64 = conn.query_row("SELECT COUNT(*) FROM slack_import_records WHERE slack_kind='user' AND slack_key IN ('UPEER','UUNMAPPED','UHISTORY')", [], |r| r.get(0))?;
            assert_eq!(poisoned, 0);
            Ok(group)
        }).await.unwrap();
        assert!(group_id > 0);

        server.replace_routes(dm_routes("UPEER", "UFIXTURE"));
        scan(&mut kevin, PERSONAL, json!({})).await;
        let coworker = catalog_finished(&mut kevin, PERSONAL).await;
        assert_eq!(coworker["status"], "completed", "{coworker}");
        assert!(
            coworker["users"]
                .as_array()
                .unwrap()
                .iter()
                .all(|user| user["email"].is_null())
        );
        assert!(
            catalog["users"]
                .as_array()
                .unwrap()
                .iter()
                .any(|user| user["email"].is_string())
        );
        let covered = &by_id(&coworker, "DPAIR")["coverage"];
        assert_eq!(covered["runId"], first_id);
        assert_eq!(covered["importedBySelf"], false);
        assert_eq!(by_id(&coworker, "DSELF")["coverage"], Value::Null);
        let second: api::SlackRunChange = spa(
            &mut david,
            Method::POST,
            START_DM,
            json!({"window":"6m","conversations":[
                {"conversationId":"DPAIR","userMappings":{"UPEER":KEVIN}}
            ]}),
        )
        .await;
        let second = drive_import(&a, second.run.id).await;
        assert_eq!(second.stats["counts"]["messages"], 1);
        let widened = read_catalog(&mut david, PERSONAL).await;
        assert_eq!(
            by_id(&widened, "DPAIR")["coverage"]["oldestAt"],
            "2025-09-02T16:00:00.000Z"
        );
        assert_eq!(by_id(&widened, "DPAIR")["coverage"]["runId"], second.id);
        let narrow: api::SlackRunChange = spa(&mut david, Method::POST, START_DM, json!({
            "window":"1w","conversations":[{"conversationId":"DPAIR","userMappings":{"UPEER":KEVIN}}]
        })).await;
        drive_import(&a, narrow.run.id).await;
        let summary = read_catalog(&mut david, PERSONAL).await;
        assert_eq!(by_id(&summary, "DPAIR")["coverage"]["runId"], narrow.run.id);
        assert_eq!(by_id(&summary, "DPAIR")["coverage"]["windowPreset"], "6m");
        undo(&a, &mut david, narrow.run.id).await;
        undo(&a, &mut david, second.id).await;
        let surviving = read_catalog(&mut kevin, PERSONAL).await;
        assert_eq!(by_id(&surviving, "DPAIR")["coverage"]["runId"], first_id);
        assert_eq!(
            by_id(&surviving, "DPAIR")["coverage"]["oldestAt"],
            "2026-02-02T16:00:00.000Z"
        );
        undo(&a, &mut david, first_id).await;
        let remainder = read_catalog(&mut kevin, PERSONAL).await;
        assert_eq!(by_id(&remainder, "DPAIR")["coverage"], Value::Null);
        assert!(server.received.lock().unwrap().iter().all(|call| {
            !call.target.contains("DSTAY&oldest=") || call.target.ends_with("limit=10")
        }));
    }

    /// (author id, author name) of the DM's one message, its reaction's author, and the members.
    async fn imported_pair(a: &TestApp, run: &SlackImport) -> ((i64, String), i64, Vec<i64>) {
        let item = run.stats["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "DPAIR")
            .unwrap();
        let room = item["target"]["room_id"].as_i64().unwrap();
        a.db()
            .read(move |conn| {
                let author = conn.query_row(
                    "SELECT u.id,u.name FROM messages m JOIN users u ON u.id=m.creator_id
                     JOIN slack_import_records r ON r.record_id=m.id AND r.slack_kind='message'
                     WHERE r.slack_key LIKE 'DPAIR:%'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let reactor = conn.query_row(
                    "SELECT b.booster_id FROM boosts b
                     JOIN slack_import_records r ON r.record_id=b.id AND r.slack_kind='reaction'",
                    [],
                    |row| row.get(0),
                )?;
                let mut members = Room::find(conn, room)?.user_ids(conn)?;
                members.sort_unstable();
                Ok((author, reactor, members))
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn slack_personal_import_writes_as_a_member_only_when_their_slack_identity_is_proven() {
        let mut routes = dm_routes("UFIXTURE", "UPEER");
        let pair_path = history("DPAIR", ONE, false, vec![]).path;
        routes.retain(|route| route.path != pair_path);
        let mut message = text_at(RECENT, "UPEER", "A message from the other side");
        message["reactions"] = json!([{"name":"thumbsup","users":["UPEER"]}]);
        routes.push(history("DPAIR", ONE, false, vec![message]));
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut browser = a.sign_in(DAVID).await;
        scan(&mut browser, PERSONAL, json!({})).await;
        assert_eq!(
            catalog_finished(&mut browser, PERSONAL).await["status"],
            "completed"
        );
        // Slack has Kevin's address for this person, but nothing shows that Kevin owns it yet.
        a.db()
            .write(|tx| {
                tx.conn().execute(
                    "UPDATE slack_workspace_users SET email=(SELECT email_address FROM users WHERE id=?)
                     WHERE slack_user_id='UPEER'",
                    [KEVIN],
                )?;
                tx.conn().execute("DELETE FROM google_identities WHERE user_id=?", [KEVIN])?;
                tx.conn().execute(
                    "UPDATE users SET google_email_link_allowed=0 WHERE id=?",
                    [KEVIN],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let start = async |browser: &mut Browser<'_>| -> i64 {
            let started: api::SlackRunChange = spa(browser, Method::POST, START_DM, json!({
                "window":"1m","conversations":[{"conversationId":"DPAIR","userMappings":{"UPEER":KEVIN}}]
            })).await;
            started.run.id
        };
        let mut both = vec![DAVID, KEVIN];
        both.sort_unstable();

        let first = start(&mut browser).await;
        let first_run = drive_import(&a, first).await;
        assert_eq!(first_run.stats["counts"]["messages"], 1);
        let (author, reactor, members) = imported_pair(&a, &first_run).await;
        assert_eq!(author.1, "Kevin (Slack)");
        assert_ne!(author.0, KEVIN);
        assert_eq!(reactor, author.0);
        assert_eq!(
            members, both,
            "the chosen member still joins the conversation"
        );

        let again = start(&mut browser).await;
        let again_run = drive_import(&a, again).await;
        assert_eq!(again_run.stats["counts"]["messages"], 0);
        assert_eq!(imported_pair(&a, &again_run).await.0, author);
        undo(&a, &mut browser, again).await;
        undo(&a, &mut browser, first).await;

        a.db()
            .write(|tx| {
                tx.conn().execute(
                    "UPDATE users SET google_email_link_allowed=1 WHERE id=?",
                    [KEVIN],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let proven = start(&mut browser).await;
        let proven_run = drive_import(&a, proven).await;
        let (author, reactor, members) = imported_pair(&a, &proven_run).await;
        assert_eq!((author.0, reactor), (KEVIN, KEVIN));
        assert_eq!(members, both);
    }

    #[tokio::test]
    async fn slack_personal_contact_and_room_conflicts_skip_only_the_affected_dm() {
        let Some((a, _server, _clock)) = fixture(dm_routes("UFIXTURE", "UPEER")).await else {
            return;
        };
        let mut david = a.sign_in(DAVID).await;
        scan(&mut david, PERSONAL, json!({})).await;
        assert_eq!(
            catalog_finished(&mut david, PERSONAL).await["status"],
            "completed"
        );
        let set_block = async |blocked: bool| {
            a.db()
                .write(move |tx| {
                    campfire_db::models::user_block::UserBlock::set(tx, KEVIN, DAVID, blocked)
                })
                .await
                .unwrap();
        };
        let pair = json!({"conversationId":"DPAIR","userMappings":{"UPEER":KEVIN}});
        let notes = json!({"conversationId":"DSELF","userMappings":{}});
        let form = json!({"window":"1m", "conversations":[pair,notes]});
        set_block(true).await;
        refused(
            &mut david,
            Method::POST,
            START_DM,
            form.clone(),
            "One of these people has blocked direct messages from you.",
        )
        .await;
        set_block(false).await;
        let prior = run(&a, "personal", "import", "completed", json!({})).await;
        a.db()
            .write(move |tx| {
                let room = Room::find_or_create_direct_for(tx, &[DAVID, KEVIN], DAVID)?;
                let run = SlackImport::find(tx.conn(), prior)?.unwrap();
                campfire_app::integrations::slack::users::record(
                    tx,
                    &run,
                    "conversation",
                    "DPAIR",
                    "Room",
                    room.id,
                    false,
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let first: api::SlackRunChange =
            spa(&mut david, Method::POST, START_DM, form.clone()).await;
        set_block(true).await;
        let run = drive_import(&a, first.run.id).await;
        assert_eq!(run.stats["issues_count"], 1);
        assert_eq!(run.stats["counts"]["messages"], 1);
        assert_eq!(run.stats["conversations"][0]["target"]["action"], "skip");

        set_block(false).await;
        a.db()
            .write(move |tx| {
                let run = SlackImport::find(tx.conn(), prior)?.unwrap();
                let id = campfire_app::integrations::slack::users::mapped_id(
                    tx.conn(),
                    run.slack_workspace_id,
                    "conversation",
                    "DPAIR",
                )?
                .unwrap();
                Room::find(tx.conn(), id)?.revoke_from(tx, &[KEVIN])?;
                Ok(())
            })
            .await
            .unwrap();
        let second: api::SlackRunChange = spa(&mut david, Method::POST, START_DM, form).await;
        let run = drive_import(&a, second.run.id).await;
        assert_eq!(run.stats["issues_count"], 1);
        assert_eq!(run.stats["conversations"][0]["target"]["action"], "skip");
        assert_eq!(run.stats["conversations"][1]["target"]["action"], "merge");
    }

    #[tokio::test]
    async fn slack_catalog_poll_returns_live_counts_without_decoding_incomplete_items() {
        use campfire_db::models::slack_catalog::{CatalogKind, SlackCatalogScan};

        let Some((a, _server, _clock)) = fixture(vec![]).await else {
            return;
        };
        let mut browser = a.sign_in(DAVID).await;
        let idle = read_catalog(&mut browser, ADMIN).await;
        assert_eq!(idle["activeCount"], 0);
        assert_eq!(idle["rooms"], json!([]));
        a.db()
            .write(|tx| {
                let grant =
                    campfire_app::integrations::slack::catalog::grant(tx.conn(), DAVID)?.unwrap();
                for kind in [CatalogKind::Workspace, CatalogKind::Personal] {
                    let id = SlackCatalogScan::create(tx, &grant, kind, true)?;
                    tx.conn().execute(
                        "UPDATE slack_catalog_scans
                         SET checked_count=4,total_count=9,items='[{},{}]' WHERE id=?",
                        [id],
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        for (path, items, targets) in [
            (ADMIN, "channels", "rooms"),
            (PERSONAL, "conversations", "users"),
        ] {
            let result = read_catalog(&mut browser, path).await;
            assert_eq!(result["status"], "running");
            assert_eq!(result["checkedCount"], 4);
            assert_eq!(result["totalCount"], 9);
            assert_eq!(result["activeCount"], 2);
            assert_eq!(result[items], json!([]));
            assert_eq!(result[targets], json!([]));
        }
    }

    #[tokio::test]
    async fn slack_catalog_retries_service_errors_and_fails_on_persistent_unknown_codes() {
        use campfire_app::integrations::slack::catalog;
        use campfire_db::models::slack_catalog::CatalogKind;

        let path = format!(
            "/api/conversations.history?channel=CGEN&oldest={}&limit=10",
            ts(SIX)
        );
        let mut routes = workspace_routes(None);
        routes.retain(|route| route.path != path);
        let gate = Arc::new(ResponseGate::default());
        let mut transient = slack(&path, json!({"ok":false,"error":"internal_error"}));
        transient.response_gate = Some(gate.clone());
        routes.push(transient);
        let Some((a, server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut app = a.booted.app.fixture_huddle_config(|_| None);
        Arc::get_mut(&mut app).unwrap().config.environment = "test".into();
        let mut admin = a.sign_in(DAVID).await;
        catalog::start(&app, DAVID, CatalogKind::Workspace, true, false)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
            .await
            .unwrap();
        server.replace_routes(workspace_routes(None));
        gate.released.notify_one();
        let result = catalog_finished(&mut admin, ADMIN).await;
        assert_eq!(result["status"], "completed", "{result}");
        assert_eq!(result["activeCount"], 2);

        let mut routes = workspace_routes(None);
        routes.retain(|route| route.path != path);
        routes.push(slack(
            &path,
            json!({"ok":false,"error":"a_new_service_code"}),
        ));
        server.replace_routes(routes);
        catalog::start(&app, DAVID, CatalogKind::Workspace, true, false)
            .await
            .unwrap()
            .unwrap();
        let result = catalog_finished(&mut admin, ADMIN).await;
        assert_eq!(result["status"], "failed", "{result}");
        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("a_new_service_code")
        );
        assert_eq!(result["rooms"], json!([]));
        let calls = server.received.lock().unwrap();
        assert_eq!(calls.iter().filter(|call| call.target == path).count(), 6);
    }

    #[tokio::test]
    async fn slack_concurrent_catalog_scans_wait_through_the_runner_queue_limit() {
        use campfire_app::integrations::slack::{catalog, rate_limit::MethodBucket};
        use campfire_db::models::slack_catalog::{CatalogKind, ScanStatus, SlackCatalogScan};

        let mut routes = workspace_routes(None);
        routes
            .iter_mut()
            .find(|route| route.path.starts_with("/api/conversations.list"))
            .unwrap()
            .body = json!({"ok":true,"channels":[{"id":"CGEN","name":"hq"}]})
            .to_string()
            .into_bytes();
        routes.extend([
            slack(
                "/api/conversations.list?types=im%2Cmpim&exclude_archived=true&limit=1000",
                json!({"ok":true,"channels":[{"id":"DPAIR","is_im":true,"user":"UPEER"}]}),
            ),
            history(
                "DPAIR",
                SIX,
                true,
                vec![text_at(RECENT, "UPEER", "Recent DM")],
            ),
        ]);
        let Some((a, _server, clock)) = fixture(routes).await else {
            return;
        };
        let mut app = a.booted.app.fixture_huddle_config(|_| None);
        Arc::get_mut(&mut app).unwrap().config.environment = "development".into();
        let grant = a
            .db()
            .read(|conn| catalog::grant(conn, DAVID))
            .await
            .unwrap()
            .unwrap();
        let workspace = grant.slack_workspace_id;
        let kinds = [CatalogKind::Workspace, CatalogKind::Personal];
        app.slack_rate_limiter.note_rate_limited(
            workspace,
            MethodBucket::ConversationsHistory,
            Duration::from_secs(90),
        );
        for kind in kinds {
            catalog::start(&app, DAVID, kind, true, false)
                .await
                .unwrap()
                .unwrap();
        }
        let read = async |kind| {
            let grant = grant.clone();
            a.db()
                .read(move |conn| SlackCatalogScan::latest(conn, &grant, kind))
                .await
                .unwrap()
                .unwrap()
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        for kind in kinds {
            loop {
                assert!(
                    std::time::Instant::now() < deadline,
                    "scan did not reach its first probe"
                );
                let scan = read(kind).await;
                assert_eq!(scan.status, ScanStatus::Running, "{scan:?}");
                if scan.progress.total_count == 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }

        tokio::time::pause();
        // Keep Tokio from advancing past the queue while SQLite is working on its own thread.
        let keep_clock_paused = tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        });
        clock.advance(jiff::SignedDuration::from_secs(35));
        tokio::time::advance(Duration::from_secs(35)).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        for kind in kinds {
            let id = read(kind).await.id;
            loop {
                assert!(
                    std::time::Instant::now() < deadline,
                    "scan heartbeat did not refresh"
                );
                let touched: campfire_db::Timestamp = a
                    .db()
                    .read(move |conn| {
                        Ok(conn.query_row(
                            "SELECT updated_at FROM slack_catalog_scans WHERE id=?",
                            [id],
                            |row| row.get(0),
                        )?)
                    })
                    .await
                    .unwrap();
                if touched.jiff() > SEED_NOW.parse::<jiff::Timestamp>().unwrap() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            assert_eq!(read(kind).await.status, ScanStatus::Running);
        }
        tokio::time::advance(Duration::from_secs(60)).await;
        keep_clock_paused.abort();
        tokio::time::resume();
        let mut browser = a.sign_in(DAVID).await;
        for path in [ADMIN, PERSONAL] {
            let catalog = catalog_finished(&mut browser, path).await;
            assert_eq!(catalog["status"], "completed", "{catalog}");
            assert_eq!(catalog["activeCount"], 1);
        }
    }

    #[tokio::test]
    async fn slack_dm_block_between_pages_stops_only_that_conversation() {
        let mut routes = dm_routes("UFIXTURE", "UPEER");
        let path = format!(
            "/api/conversations.history?channel=DPAIR&oldest={}&latest={}",
            ts(ONE),
            ts(SEED_NOW)
        );
        routes.retain(|route| route.path != format!("{path}&limit=1000"));
        routes.push(slack(
            &format!("{path}&limit=1000"),
            json!({
                "ok":true,"messages":[text_at(RECENT,"UPEER","First page")],
                "response_metadata":{"next_cursor":"next"}
            }),
        ));
        let gate = Arc::new(ResponseGate::default());
        let mut second = slack(
            &format!("{path}&cursor=next&limit=1000"),
            json!({
                "ok":true,"messages":[text_at("2026-02-27T11:00:00Z","UPEER","Blocked page")]
            }),
        );
        second.response_gate = Some(gate.clone());
        routes.push(second);
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut browser = a.sign_in(DAVID).await;
        scan(&mut browser, PERSONAL, json!({})).await;
        assert_eq!(
            catalog_finished(&mut browser, PERSONAL).await["status"],
            "completed"
        );
        let run: api::SlackRunChange = spa(
            &mut browser,
            Method::POST,
            START_DM,
            json!({
                "window":"1m","conversations":[
                    {"conversationId":"DPAIR","userMappings":{"UPEER":KEVIN}},
                    {"conversationId":"DSELF","userMappings":{}}
                ]
            }),
        )
        .await;
        let id = run.run.id;
        let block = async {
            tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let current = a
                        .db()
                        .read(move |conn| SlackImport::find(conn, id))
                        .await
                        .unwrap()
                        .unwrap();
                    if current.stats["conversations"][0]["messages"] == 1 {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            a.db()
                .write(move |tx| {
                    let first_page = SlackImport::find(tx.conn(), id)?.unwrap();
                    assert_eq!(first_page.stats["conversations"][0]["messages"], 1);
                    campfire_db::models::user_block::UserBlock::set(tx, KEVIN, DAVID, true)
                })
                .await
                .unwrap();
            gate.released.notify_one();
        };
        let (run, ()) = tokio::join!(drive_import(&a, id), block);
        assert_eq!(run.stats["counts"]["messages"], 2);
        assert_eq!(run.stats["conversations"][0]["target"]["action"], "merge");
        assert!(run.stats["conversations"][0]["target"]["room_id"].is_i64());
        assert!(run.touched_mapping_keys().contains("DPAIR"));
        a.db().read(move |conn| {
            let coverage: Vec<String> = conn.prepare(
                "SELECT slack_conversation_id FROM slack_import_coverages WHERE slack_import_id=?"
            )?.query_map([id], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
            assert_eq!(coverage, ["DSELF"]);
            let warning: String = conn.query_row(
                "SELECT message FROM slack_import_issues WHERE slack_import_id=? AND level='warning'",
                [id], |row| row.get(0),
            )?;
            assert!(warning.contains("Stopped partial import"));
            assert!(warning.contains("blocked direct messages"));
            Ok(())
        }).await.unwrap();
    }

    #[tokio::test]
    async fn slack_archived_catchup_retains_undo_order_after_committing_a_page() {
        let Some((a, server, _clock)) = fixture(workspace_routes(None)).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let room = catalog["channels"][0]["defaultMergeRoomId"]
            .as_i64()
            .unwrap();
        let form = json!({"scanId":catalog["scanId"],"includePrivate":true,"channels":[
            {"conversationId":"CGEN","action":"merge","roomId":room}
        ]});
        let prior: api::SlackRunChange =
            spa(&mut admin, Method::POST, START_ADMIN, form.clone()).await;
        drive_import(&a, prior.run.id).await;

        let mut routes = workspace_routes(None);
        let path = format!(
            "/api/conversations.history?channel=CGEN&oldest={}&latest={}&limit=1000",
            ts("2026-01-31T16:00:00Z"),
            ts(SEED_NOW)
        );
        routes.push(slack(&path, json!({
            "ok":true,"messages":[text_at("2026-03-01T15:00:00Z","UFIXTURE","Catchup page one")],
            "response_metadata":{"next_cursor":"next"}
        })));
        server.replace_routes(routes.clone());
        let next: api::SlackRunChange = spa(&mut admin, Method::POST, START_ADMIN, form).await;
        let id = next.run.id;
        for _ in 0..3 {
            import_step(&a, id, None).await;
        }
        let partial = import_step(&a, id, Some(Duration::ZERO)).await;
        assert_eq!(partial.state["convo"]["history_cursor"], "next");
        assert_eq!(partial.stats["counts"]["messages"], 1);

        routes.retain(|route| route.path != "/api/conversations.info?channel=CGEN");
        routes.push(slack(
            "/api/conversations.info?channel=CGEN",
            json!({
                "ok":true,"channel":{"id":"CGEN","is_private":false,"is_archived":true}
            }),
        ));
        server.replace_routes(routes);
        let result = drive_import(&a, id).await;
        assert_eq!(
            result.stats["conversations"][0]["target"]["action"],
            "merge"
        );
        assert_eq!(result.stats["conversations"][0]["target"]["room_id"], room);
        assert_eq!(result.stats["issues_count"], 1);
        let prior_id = prior.run.id;
        a.db()
            .read(move |conn| {
                let prior = SlackImport::find(conn, prior_id)?.unwrap();
                assert_eq!(prior.later_overlapping_import(conn)?.unwrap().id, id);
                let coverage: i64 = conn.query_row(
                    "SELECT count(*) FROM slack_import_coverages WHERE slack_import_id=?",
                    [id],
                    |row| row.get(0),
                )?;
                assert_eq!(coverage, 0);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slack_private_channel_merge_requires_confirmation_and_rechecks_live_visibility() {
        let gate = Arc::new(ResponseGate::default());
        let mut routes = workspace_routes(None);
        routes
            .iter_mut()
            .find(|route| {
                route
                    .path
                    .starts_with("/api/conversations.history?channel=CSECRET")
                    && route.path.ends_with("limit=1000")
            })
            .unwrap()
            .response_gate = Some(gate.clone());
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let room = a
            .db()
            .write(|tx| {
                Ok(Room::create_for(
                    tx,
                    campfire_db::RoomType::Open,
                    Some("Visibility changes"),
                    DAVID,
                    &[DAVID],
                )?
                .id)
            })
            .await
            .unwrap();
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let form = json!({"scanId":catalog["scanId"],"includePrivate":true,"channels":[
            {"conversationId":"CSECRET","action":"merge","roomId":room}
        ]});
        refused(
            &mut admin,
            Method::POST,
            START_ADMIN,
            form.clone(),
            "#hq: confirm merging a private channel into an Open room.",
        )
        .await;

        let set_visibility = async |kind: campfire_db::RoomType| {
            a.db()
                .write(move |tx| {
                    tx.conn()
                        .execute("UPDATE rooms SET type=? WHERE id=?", params![kind, room])?;
                    Ok(())
                })
                .await
                .unwrap();
        };
        set_visibility(campfire_db::RoomType::Closed).await;
        let pending: api::SlackRunChange =
            spa(&mut admin, Method::POST, START_ADMIN, form.clone()).await;
        let open_during_fetch = async {
            tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
                .await
                .unwrap();
            set_visibility(campfire_db::RoomType::Open).await;
            gate.released.notify_one();
        };
        let (stopped, ()) = tokio::join!(drive_import(&a, pending.run.id), open_during_fetch);
        assert_eq!(stopped.stats["counts"]["messages"], 0);
        let page: api::SlackRunPage = parse(
            &admin
                .send(get(&format!("/api/v1/admin/slack/runs/{}", stopped.id)))
                .await,
        );
        assert!(page.issues.iter().any(|issue| issue.message.contains(
            "destination room is now Open and was not confirmed for private channel history"
        )));

        let mut confirmed = form;
        confirmed["channels"][0]["allowOpenRoom"] = json!(true);
        let pending: api::SlackRunChange =
            spa(&mut admin, Method::POST, START_ADMIN, confirmed).await;
        gate.released.notify_one();
        let complete = drive_import(&a, pending.run.id).await;
        assert_eq!(complete.options["allow_open_rooms"], json!(["CSECRET"]));
        assert_eq!(complete.stats["counts"]["messages"], 1);
    }

    #[tokio::test]
    async fn slack_partial_group_dm_has_all_names_and_survives_clearing_its_name() {
        let Some((a, _server, _clock)) = fixture(dm_routes("UFIXTURE", "UPEER")).await else {
            return;
        };
        let mut browser = a.sign_in(DAVID).await;
        scan(&mut browser, PERSONAL, json!({})).await;
        assert_eq!(
            catalog_finished(&mut browser, PERSONAL).await["status"],
            "completed"
        );
        let started: api::SlackRunChange = spa(&mut browser, Method::POST, START_DM, json!({
            "window":"1m","conversations":[{"conversationId":"GTEAM","userMappings":{"UPEER":KEVIN}}]
        })).await;
        let result = drive_import(&a, started.run.id).await;
        let id = result.stats["conversations"][0]["target"]["room_id"]
            .as_i64()
            .unwrap();
        a.db()
            .write(move |tx| {
                let mut group = Room::find(tx.conn(), id)?;
                let name = group.name.as_deref().unwrap();
                for member in [DAVID, KEVIN] {
                    let user = campfire_db::User::find(tx.conn(), member)?;
                    assert!(name.contains(user.display_name()), "{name}");
                }
                assert!(name.contains("Former colleague") && name.contains("Third person"));
                assert_eq!(
                    group.direct_member_key.as_deref(),
                    Some(format!("group:{id}").as_str())
                );
                let seeded_pair = Room::find_direct_for(tx.conn(), &[DAVID, KEVIN])?.unwrap();
                tx.conn().execute(
                    "UPDATE rooms SET deleted_at=? WHERE id=?",
                    params![tx.now(), seeded_pair.id],
                )?;
                group.rename_direct(tx, "", DAVID)?;
                group.grant_to(tx, &[JASON])?;
                group.revoke_from(tx, &[JASON])?;
                assert!(group.direct_group_capable(tx.conn())?);
                assert!(Room::find(tx.conn(), id)?.name.is_none());
                assert!(Room::find_direct_for(tx.conn(), &[DAVID, KEVIN])?.is_none());
                let pair = Room::find_or_create_direct_for(tx, &[DAVID, KEVIN], DAVID)?;
                assert_ne!(pair.id, group.id);
                Ok(())
            })
            .await
            .unwrap();
        let detail: Value = parse(&browser.send(get(&format!("/api/v1/rooms/{id}"))).await);
        assert_eq!(detail["memberCount"], 2);
        assert_eq!(detail["groupCapable"], true);
        let sidebar: Value = parse(&browser.send(get("/api/v1/sidebar")).await);
        let row = sidebar["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["room"]["id"] == id)
            .expect("the imported group is on the sidebar");
        assert_eq!(row["groupCapable"], true);
    }

    fn closed_channel_member_routes() -> Vec<Route> {
        channel_member_routes("UFIXTURE", true)
    }

    /// Two channels that David (UFIXTURE) and UGUEST are in; the second can be public.
    fn channel_member_routes(author: &str, other_private: bool) -> Vec<Route> {
        let mut routes = vec![
            slack(
                "/api/users.list?limit=1000",
                json!({"ok":true,"members":[
                    {"id":"UFIXTURE","real_name":"David"},
                    {"id":"UGUEST","real_name":"Guest","profile":{"email":"slack-guest@example.test"}}
                ]}),
            ),
            slack(
                "/api/conversations.list?types=public_channel%2Cprivate_channel&exclude_archived=true&limit=1000",
                json!({"ok":true,"channels":[
                    {"id":"CPRIVATE","name":"first-private","num_members":2,"is_private":true},
                    {"id":"COTHER","name":"second-private","num_members":2,"is_private":other_private}
                ]}),
            ),
        ];
        for (channel, private) in [("CPRIVATE", true), ("COTHER", other_private)] {
            let text = text_at(RECENT, author, "Private channel history");
            routes.extend([
                slack(
                    &format!("/api/conversations.info?channel={channel}"),
                    json!({"ok":true,"channel":{"id":channel,"is_private":private,"is_archived":false}}),
                ),
                slack(
                    &format!("/api/conversations.members?channel={channel}&limit=1000"),
                    json!({"ok":true,"members":["UFIXTURE","UGUEST"]}),
                ),
                // A repeat import reads the last 30 days again.
                history(channel, "2026-01-31T16:00:00Z", false, vec![text.clone()]),
                history(channel, SIX, true, vec![text.clone()]),
                history(channel, SIX, false, vec![text]),
            ]);
        }
        routes
    }

    async fn import_closed_channel(
        a: &TestApp,
        admin: &mut Browser<'_>,
        catalog: &Value,
        channel: &str,
    ) -> SlackImport {
        let started: api::SlackRunChange = spa(
            admin,
            Method::POST,
            START_ADMIN,
            json!({
                "scanId":catalog["scanId"],"includePrivate":true,
                "channels":[{"conversationId":channel,"action":"create","name":channel}]
            }),
        )
        .await;
        drive_import(a, started.run.id).await
    }

    /// An earlier import matched UGUEST to Kevin.
    async fn match_guest_to_kevin(a: &TestApp) {
        let earlier = run(a, "workspace", "import", "cancelled", json!({})).await;
        a.db()
            .write(move |tx| {
                let run = SlackImport::find(tx.conn(), earlier)?.unwrap();
                campfire_app::integrations::slack::users::record(
                    tx, &run, "user", "UGUEST", "User", KEVIN, false,
                )
            })
            .await
            .unwrap();
    }

    async fn connect_guest(a: &TestApp, user_id: i64) {
        let crypto = rails_compat::ar_encryption::ArEncryption::new(&a.booted.app.secrets);
        a.db()
            .write(move |tx| {
                let workspace_id = SlackWorkspace::current(tx.conn())?.unwrap().id;
                SlackConnection::create(
                    tx,
                    &crypto,
                    NewConnection {
                        workspace_id,
                        user_id,
                        slack_user_id: "UGUEST",
                        access_token: Some("fixture-guest-grant"),
                        scopes: None,
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Imports the channels, into these rooms when they are given and into new ones otherwise.
    async fn import_channels(
        a: &TestApp,
        admin: &mut Browser<'_>,
        catalog: &Value,
        channels: &[(&str, Option<i64>)],
    ) -> SlackImport {
        let channels: Vec<_> = channels
            .iter()
            .map(|(id, room)| match room {
                Some(room) => json!({"conversationId":id,"action":"merge","roomId":room}),
                None => json!({"conversationId":id,"action":"create","name":id}),
            })
            .collect();
        let started: api::SlackRunChange = spa(
            admin,
            Method::POST,
            START_ADMIN,
            json!({"scanId":catalog["scanId"],"includePrivate":true,"channels":channels}),
        )
        .await;
        drive_import(a, started.run.id).await
    }

    async fn undo_channels(a: &TestApp, admin: &mut Browser<'_>, id: i64) {
        let path = format!("/api/v1/admin/slack/runs/{id}/undo");
        let _: api::SlackRunChange = spa(admin, Method::POST, &path, json!({})).await;
        drive_undo(a, id).await;
    }

    fn room_of(run: &SlackImport, channel: &str) -> i64 {
        run.stats["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == channel)
            .unwrap()["target"]["room_id"]
            .as_i64()
            .unwrap()
    }

    async fn in_room(a: &TestApp, room: i64, user: i64) -> bool {
        a.db()
            .read(move |conn| Ok(Room::find(conn, room)?.user_ids(conn)?.contains(&user)))
            .await
            .unwrap()
    }

    async fn guest_warnings(a: &TestApp, run: &SlackImport) -> Vec<String> {
        let id = run.id;
        a.db()
            .read(move |conn| {
                Ok(conn
                    .prepare(
                        "SELECT message FROM slack_import_issues
                         WHERE slack_import_id=? AND slack_ref='user:UGUEST' AND level='warning'",
                    )?
                    .query_map([id], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn slack_channel_import_adds_a_matched_member_to_private_rooms_once_confirmed() {
        let Some((a, _server, _clock)) = fixture(channel_member_routes("UGUEST", true)).await
        else {
            return;
        };
        match_guest_to_kevin(&a).await;
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let first = import_channels(
            &a,
            &mut admin,
            &catalog,
            &[("CPRIVATE", None), ("COTHER", None)],
        )
        .await;
        let (room, other) = (room_of(&first, "CPRIVATE"), room_of(&first, "COTHER"));
        for room in [room, other] {
            assert!(in_room(&a, room, DAVID).await);
            assert!(!in_room(&a, room, KEVIN).await);
        }
        let warnings = guest_warnings(&a, &first).await;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with("Kevin was not added to #second-private, #first-private:"),
            "{warnings:?}"
        );
        // The history still belongs to the member it was matched to.
        let author: i64 = a
            .db()
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT creator_id FROM messages WHERE room_id=?",
                    [room],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(author, KEVIN);

        let repeat = [("CPRIVATE", Some(room))];
        let unchanged = import_channels(&a, &mut admin, &catalog, &repeat).await;
        assert!(!in_room(&a, room, KEVIN).await);
        assert_eq!(guest_warnings(&a, &unchanged).await.len(), 1);

        connect_guest(&a, KEVIN).await;
        let added = import_channels(&a, &mut admin, &catalog, &repeat).await;
        assert_eq!(added.stats["counts"]["messages"], 0);
        assert!(in_room(&a, room, KEVIN).await);
        assert!(
            !in_room(&a, other, KEVIN).await,
            "only the repeated channel"
        );
        assert!(guest_warnings(&a, &added).await.is_empty());

        undo_channels(&a, &mut admin, added.id).await;
        assert!(!in_room(&a, room, KEVIN).await);
        import_channels(&a, &mut admin, &catalog, &repeat).await;
        assert!(in_room(&a, room, KEVIN).await);

        // Someone removed from the room later stays removed.
        a.db()
            .write(move |tx| Room::find(tx.conn(), room)?.revoke_from(tx, &[KEVIN]))
            .await
            .unwrap();
        import_channels(&a, &mut admin, &catalog, &repeat).await;
        assert!(!in_room(&a, room, KEVIN).await);
    }

    #[tokio::test]
    async fn slack_warning_about_a_left_out_member_survives_a_new_nickname() {
        let Some((a, _server, _clock)) = fixture(closed_channel_member_routes()).await else {
            return;
        };
        match_guest_to_kevin(&a).await;
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        // Kevin picks a nickname between the two channels.
        a.db()
            .write(|tx| {
                tx.conn().execute_batch(&format!(
                    "CREATE TRIGGER new_nickname AFTER INSERT ON slack_import_issues BEGIN
                       UPDATE users SET nickname='Kev' WHERE id={KEVIN}; END"
                ))?;
                Ok(())
            })
            .await
            .unwrap();
        let channels = [("CPRIVATE", None), ("COTHER", None)];
        let import = import_channels(&a, &mut admin, &catalog, &channels).await;
        let warnings = guest_warnings(&a, &import).await;
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with("Kevin was not added to #second-private, #first-private:"),
            "{warnings:?}"
        );
    }

    /// UGUEST has no email address, so an import makes a deactivated author for them.
    fn addressless_guest_routes() -> Vec<Route> {
        let mut routes = closed_channel_member_routes();
        routes[0] = slack(
            "/api/users.list?limit=1000",
            json!({"ok":true,"members":[
                {"id":"UFIXTURE","real_name":"David"},
                {"id":"UGUEST","real_name":"Guest"}
            ]}),
        );
        routes
    }

    async fn inactive_guest_author(a: &TestApp) -> i64 {
        a.db()
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT u.id FROM users u JOIN slack_import_records r ON r.record_id=u.id
                     WHERE r.slack_kind='user' AND r.slack_key='UGUEST' AND r.created_record=1
                       AND u.status=1",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .expect("someone without an email address is imported as an inactive author")
    }

    #[tokio::test]
    async fn slack_private_rooms_go_to_the_connected_member_and_not_an_inactive_author() {
        let Some((a, _server, _clock)) = fixture(addressless_guest_routes()).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", None)]).await;
        let author = inactive_guest_author(&a).await;

        connect_guest(&a, KEVIN).await;
        let second = import_channels(&a, &mut admin, &catalog, &[("COTHER", None)]).await;
        let room = room_of(&second, "COTHER");
        assert!(in_room(&a, room, KEVIN).await);
        assert!(!in_room(&a, room, author).await);
        assert!(guest_warnings(&a, &second).await.is_empty());
    }

    #[tokio::test]
    async fn slack_repeat_import_puts_the_connected_member_in_an_inactive_authors_place() {
        let mut routes = addressless_guest_routes();
        for route in channel_member_routes("UGUEST", true) {
            if route.path.starts_with("/api/conversations.history") {
                routes.retain(|other| other.path != route.path);
                routes.push(route);
            }
        }
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let first = import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", None)]).await;
        let room = room_of(&first, "CPRIVATE");
        let author = inactive_guest_author(&a).await;
        let repeat = [("CPRIVATE", Some(room))];
        import_channels(&a, &mut admin, &catalog, &repeat).await;
        assert!(in_room(&a, room, author).await);

        connect_guest(&a, KEVIN).await;
        let replaced = import_channels(&a, &mut admin, &catalog, &repeat).await;
        assert!(in_room(&a, room, KEVIN).await);
        assert!(!in_room(&a, room, author).await);
        assert!(guest_warnings(&a, &replaced).await.is_empty());
        let creators: Vec<i64> = a
            .db()
            .read(move |conn| {
                Ok(conn
                    .prepare("SELECT creator_id FROM messages WHERE room_id=?")?
                    .query_map([room], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap();
        assert_eq!(creators, [author], "the history keeps its author");

        undo_channels(&a, &mut admin, replaced.id).await;
        assert!(!in_room(&a, room, KEVIN).await);
        import_channels(&a, &mut admin, &catalog, &repeat).await;
        assert!(in_room(&a, room, KEVIN).await);

        a.db()
            .write(move |tx| Room::find(tx.conn(), room)?.revoke_from(tx, &[KEVIN]))
            .await
            .unwrap();
        import_channels(&a, &mut admin, &catalog, &repeat).await;
        assert!(!in_room(&a, room, KEVIN).await);
    }

    #[tokio::test]
    async fn slack_repeat_import_leaves_out_an_inactive_authors_member_removed_by_hand() {
        let Some((a, _server, _clock)) = fixture(addressless_guest_routes()).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let first = import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", None)]).await;
        let room = room_of(&first, "CPRIVATE");
        connect_guest(&a, KEVIN).await;
        a.db()
            .write(move |tx| {
                let room = Room::find(tx.conn(), room)?;
                room.grant_to(tx, &[KEVIN])?;
                room.revoke_from(tx, &[KEVIN])
            })
            .await
            .unwrap();
        import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", Some(room))]).await;
        assert!(!in_room(&a, room, KEVIN).await);
    }

    #[tokio::test]
    async fn slack_import_stops_with_its_administrator_and_another_one_can_undo_it() {
        let Some((a, _server, _clock)) = fixture(closed_channel_member_routes()).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let started: api::SlackRunChange = spa(
            &mut admin,
            Method::POST,
            START_ADMIN,
            json!({"scanId":catalog["scanId"],"includePrivate":true,"channels":[
                {"conversationId":"CPRIVATE","action":"create","name":"First"},
                {"conversationId":"COTHER","action":"create","name":"Second"}
            ]}),
        )
        .await;
        let id = started.run.id;
        let mut under_way = import_step(&a, id, Some(Duration::ZERO)).await;
        while under_way.stats["counts"]["rooms_created"] != 1 {
            assert_eq!(under_way.status, "running", "{:?}", under_way.error);
            under_way = import_step(&a, id, Some(Duration::ZERO)).await;
        }
        a.db()
            .write(|tx| {
                tx.conn()
                    .execute("UPDATE users SET role=0 WHERE id=?", [DAVID])?;
                tx.conn()
                    .execute("UPDATE users SET role=1 WHERE id=?", [JASON])?;
                Ok(())
            })
            .await
            .unwrap();
        let stopped = import_step(&a, id, None).await;
        assert_eq!(stopped.status, "cancelled");
        assert_eq!(stopped.stats["counts"]["rooms_created"], 1);
        let mut other = a.sign_in(JASON).await;
        undo_channels(&a, &mut other, id).await;
    }

    #[tokio::test]
    async fn slack_repeat_import_leaves_out_someone_added_by_hand_and_then_removed() {
        let Some((a, _server, _clock)) = fixture(closed_channel_member_routes()).await else {
            return;
        };
        match_guest_to_kevin(&a).await;
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let first = import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", None)]).await;
        let room = room_of(&first, "CPRIVATE");
        a.db()
            .write(move |tx| {
                let room = Room::find(tx.conn(), room)?;
                room.grant_to(tx, &[KEVIN])?;
                room.revoke_from(tx, &[KEVIN])
            })
            .await
            .unwrap();
        connect_guest(&a, KEVIN).await;
        import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", Some(room))]).await;
        assert!(!in_room(&a, room, KEVIN).await);
    }

    #[tokio::test]
    async fn slack_repeat_import_adds_only_people_still_in_the_channel() {
        let Some((a, server, _clock)) = fixture(closed_channel_member_routes()).await else {
            return;
        };
        match_guest_to_kevin(&a).await;
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let first = import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", None)]).await;
        let room = room_of(&first, "CPRIVATE");
        connect_guest(&a, KEVIN).await;
        let mut routes = closed_channel_member_routes();
        let members = "/api/conversations.members?channel=CPRIVATE&limit=1000";
        routes.retain(|route| route.path != members);
        routes.push(slack(members, json!({"ok":true,"members":["UFIXTURE"]})));
        server.replace_routes(routes);
        import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", Some(room))]).await;
        assert!(!in_room(&a, room, KEVIN).await);
    }

    #[tokio::test]
    async fn slack_channel_import_adds_confirmed_members_and_keeps_existing_ones() {
        let Some((a, _server, _clock)) = fixture(closed_channel_member_routes()).await else {
            return;
        };
        match_guest_to_kevin(&a).await;
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let first = import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", None)]).await;
        let room = room_of(&first, "CPRIVATE");
        assert!(!in_room(&a, room, KEVIN).await);
        a.db()
            .write(move |tx| Room::find(tx.conn(), room)?.grant_to(tx, &[KEVIN]))
            .await
            .unwrap();
        let repeat = import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", Some(room))]).await;
        assert!(in_room(&a, room, KEVIN).await);
        assert!(guest_warnings(&a, &repeat).await.is_empty());
        undo_channels(&a, &mut admin, repeat.id).await;
        assert!(in_room(&a, room, KEVIN).await);

        // Slack's address for this person is one Kevin has confirmed.
        a.db()
            .write(|tx| {
                tx.conn().execute(
                    "INSERT INTO user_email_addresses (user_id,email_address,created_at,updated_at)
                     VALUES (?,'slack-guest@example.test',?,?)",
                    params![KEVIN, tx.now(), tx.now()],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let proven = import_channels(&a, &mut admin, &catalog, &[("COTHER", None)]).await;
        assert!(in_room(&a, room_of(&proven, "COTHER"), KEVIN).await);
        assert!(guest_warnings(&a, &proven).await.is_empty());
    }

    #[tokio::test]
    async fn slack_channel_import_adds_the_member_connected_as_that_person() {
        let Some((a, _server, _clock)) = fixture(channel_member_routes("UGUEST", false)).await
        else {
            return;
        };
        match_guest_to_kevin(&a).await;
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;

        // Rooms open to everyone are unaffected.
        let open = import_channels(&a, &mut admin, &catalog, &[("COTHER", None)]).await;
        let open_room = room_of(&open, "COTHER");
        a.db()
            .read(move |conn| {
                assert!(Room::find(conn, open_room)?.open());
                let involvement = |user: i64| {
                    conn.query_row(
                        "SELECT involvement FROM memberships WHERE room_id=? AND user_id=?",
                        params![open_room, user],
                        |row| row.get::<_, String>(0),
                    )
                };
                assert_eq!(involvement(KEVIN)?, involvement(DAVID)?);
                assert_eq!(involvement(JASON)?, "invisible");
                Ok(())
            })
            .await
            .unwrap();
        assert!(guest_warnings(&a, &open).await.is_empty());

        connect_guest(&a, JASON).await;
        let private = import_channels(&a, &mut admin, &catalog, &[("CPRIVATE", None)]).await;
        let room = room_of(&private, "CPRIVATE");
        assert!(in_room(&a, room, JASON).await);
        assert!(!in_room(&a, room, KEVIN).await);
        assert!(guest_warnings(&a, &private).await.is_empty());
    }

    #[tokio::test]
    async fn slack_undo_keeps_a_silent_placeholder_in_its_kept_closed_room() {
        use campfire_app::integrations::slack::users::mapped_id;

        let Some((a, _server, _clock)) = fixture(closed_channel_member_routes()).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let run = import_closed_channel(&a, &mut admin, &catalog, "CPRIVATE").await;
        let room = run.stats["conversations"][0]["target"]["room_id"]
            .as_i64()
            .unwrap();
        let workspace = run.slack_workspace_id;
        let placeholder = a
            .db()
            .write(move |tx| {
                campfire_db::Message::create_imported(
                    tx,
                    campfire_db::NewMessage {
                        room_id: room,
                        creator_id: DAVID,
                        markdown_source: Some("A new local post".into()),
                        ..Default::default()
                    },
                    tx.now(),
                    None,
                )?;
                Ok(mapped_id(tx.conn(), workspace, "user", "UGUEST")?.unwrap())
            })
            .await
            .unwrap();
        let _: api::SlackRunChange = spa(
            &mut admin,
            Method::POST,
            &format!("/api/v1/admin/slack/runs/{}/undo", run.id),
            json!({}),
        )
        .await;
        drive_undo(&a, run.id).await;
        a.db()
            .read(move |conn| {
                let kept = Room::find(conn, room)?;
                assert!(kept.closed() && !kept.deleted());
                assert!(kept.user_ids(conn)?.contains(&placeholder));
                assert!(campfire_db::User::find_by_id(conn, placeholder)?.is_some());
                assert_eq!(
                    mapped_id(conn, workspace, "user", "UGUEST")?,
                    Some(placeholder)
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slack_undo_keeps_a_placeholder_until_the_later_closed_room_is_undone() {
        use campfire_app::integrations::slack::users::mapped_id;

        let Some((a, _server, _clock)) = fixture(closed_channel_member_routes()).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        assert_eq!(catalog["status"], "completed", "{catalog}");
        let mut runs = Vec::new();
        for channel in ["CPRIVATE", "COTHER"] {
            runs.push(import_closed_channel(&a, &mut admin, &catalog, channel).await);
        }
        let first = runs[0].id;
        let second = runs[1].id;
        let workspace = runs[0].slack_workspace_id;
        let room = |run: &SlackImport| {
            run.stats["conversations"][0]["target"]["room_id"]
                .as_i64()
                .unwrap()
        };
        let (first_room, second_room) = (room(&runs[0]), room(&runs[1]));
        assert_ne!(first_room, second_room);
        let _: api::SlackRunChange = spa(
            &mut admin,
            Method::POST,
            &format!("/api/v1/admin/slack/runs/{first}/undo"),
            json!({}),
        )
        .await;
        drive_undo(&a, first).await;
        let placeholder = a.db().read(move |conn| {
            assert!(Room::find_by_id(conn, first_room)?.is_none_or(|room| room.deleted()));
            assert!(Room::find(conn, second_room)?.closed());
            let (placeholder, room_id): (i64, i64) = conn.query_row(
                "SELECT u.id, m.room_id FROM slack_import_records u_record
                 JOIN users u ON u.id=u_record.record_id
                 JOIN memberships m ON m.user_id=u.id
                 JOIN slack_import_records m_record ON m_record.record_id=m.id
                 WHERE u_record.slack_workspace_id=? AND u_record.slack_import_id=?
                   AND u_record.slack_kind='user' AND u_record.slack_key='UGUEST' AND u_record.created_record=1
                   AND m_record.slack_import_id=? AND m_record.slack_kind='membership'",
                params![workspace, first, second], |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(room_id, second_room);
            let (posts, boosts): (i64, i64) = conn.query_row(
                "SELECT (SELECT count(*) FROM messages WHERE creator_id=?1),
                        (SELECT count(*) FROM boosts WHERE booster_id=?1)",
                [placeholder], |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!((posts, boosts), (0, 0));
            assert_eq!(SlackImport::find(conn, first)?.unwrap().stats["issues_count"], 0);
            Ok(placeholder)
        }).await.unwrap();
        let _: api::SlackRunChange = spa(
            &mut admin,
            Method::POST,
            &format!("/api/v1/admin/slack/runs/{second}/undo"),
            json!({}),
        )
        .await;
        drive_undo(&a, second).await;
        a.db()
            .read(move |conn| {
                assert!(Room::find_by_id(conn, second_room)?.is_none_or(|room| room.deleted()));
                assert_eq!(
                    conn.query_row(
                        "SELECT count(*) FROM memberships WHERE room_id=? AND user_id=?",
                        params![second_room, placeholder],
                        |row| row.get::<_, i64>(0),
                    )?,
                    0
                );
                assert!(campfire_db::User::find_by_id(conn, placeholder)?.is_none());
                assert_eq!(mapped_id(conn, workspace, "user", "UGUEST")?, None);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slack_undo_keeps_a_placeholder_until_its_later_dm_boost_is_undone() {
        use campfire_app::integrations::slack::users::mapped_id;

        let mut routes = dm_routes("UFIXTURE", "UPEER");
        let pair_path = history("DPAIR", ONE, false, vec![]).path;
        routes.retain(|route| route.path != pair_path);
        let mut boosted = text_at(RECENT, "UPEER", "A message in a separate DM");
        boosted["reactions"] = json!([{"name":"thumbsup","users":["UHISTORY"]}]);
        routes.push(history("DPAIR", ONE, false, vec![boosted]));
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut browser = a.sign_in(DAVID).await;
        scan(&mut browser, PERSONAL, json!({})).await;
        assert_eq!(
            catalog_finished(&mut browser, PERSONAL).await["status"],
            "completed"
        );
        let start = async |browser: &mut Browser<'_>, conversation: &str| -> api::SlackRunChange {
            spa(browser, Method::POST, START_DM, json!({
                "window":"1m","conversations":[{"conversationId":conversation,"userMappings":{"UPEER":KEVIN}}]
            })).await
        };
        let first = start(&mut browser, "GTEAM").await.run.id;
        drive_import(&a, first).await;
        let second = start(&mut browser, "DPAIR").await.run.id;
        assert_eq!(
            drive_import(&a, second).await.stats["counts"]["reactions"],
            1
        );
        undo(&a, &mut browser, first).await;
        let (workspace, placeholder) = a
            .db()
            .read(move |conn| {
                let run = SlackImport::find(conn, second)?.unwrap();
                let placeholder = mapped_id(
                    conn,
                    run.slack_workspace_id,
                    "user",
                    "historical-labeled:UHISTORY",
                )?
                .unwrap();
                assert_eq!(
                    campfire_db::User::find(conn, placeholder)?.display_name(),
                    "Former colleague (Slack)"
                );
                assert_eq!(conn.query_row(
                "SELECT count(*) FROM boosts b JOIN slack_import_records r ON r.record_id=b.id
                 WHERE r.slack_import_id=? AND r.slack_kind='reaction' AND b.booster_id=?",
                params![second, placeholder], |row| row.get::<_, i64>(0),
            )?, 1);
                assert_eq!(
                    conn.query_row(
                        "SELECT count(*) FROM messages WHERE creator_id=?",
                        [placeholder],
                        |row| row.get::<_, i64>(0)
                    )?,
                    0
                );
                Ok((run.slack_workspace_id, placeholder))
            })
            .await
            .unwrap();
        undo(&a, &mut browser, second).await;
        a.db()
            .read(move |conn| {
                assert!(campfire_db::User::find_by_id(conn, placeholder)?.is_none());
                assert_eq!(
                    mapped_id(conn, workspace, "user", "historical-labeled:UHISTORY")?,
                    None
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn paged_history_prefetches_and_thread_catchup_skips_complete_replies() {
        let first_gate = Arc::new(ResponseGate::default());
        let second_gate = Arc::new(ResponseGate::default());
        let prefetch_gate = Arc::new(ResponseGate::default());
        let first_reply = text_at("2026-03-01T15:00:00Z", "UFIXTURE", "First reply");
        let second_reply = text_at("2026-03-01T12:00:00Z", "UFIXTURE", "Second reply");
        let mut first_parent = text_at(RECENT, "UFIXTURE", "First parent");
        let mut second_parent = text_at("2026-02-27T11:00:00Z", "UFIXTURE", "Second parent");
        for (parent, reply) in [
            (&mut first_parent, &first_reply),
            (&mut second_parent, &second_reply),
        ] {
            parent["reply_count"] = json!(1);
            parent["latest_reply"] = reply["ts"].clone();
        }
        let mut routes = workspace_routes(None);
        routes.retain(|route| {
            !(route.path.contains("channel=CGEN&") && route.path.ends_with("limit=1000"))
        });
        let history_path = format!(
            "/api/conversations.history?channel=CGEN&oldest={}&latest={}",
            ts(SIX),
            ts(SEED_NOW)
        );
        routes.push(slack(&format!("{history_path}&limit=1000"), json!({
            "ok":true,"messages":[first_parent, second_parent],"response_metadata":{"next_cursor":"next"}
        })));
        let mut page_two = slack(
            &format!("{history_path}&cursor=next&limit=1000"),
            json!({
                "ok":true,"messages":[text_at(OLDER, "UFIXTURE", "Second history page")]
            }),
        );
        page_two.response_gate = Some(prefetch_gate.clone());
        routes.push(page_two);
        for (parent, reply, gate) in [
            (&first_parent, first_reply, first_gate.clone()),
            (&second_parent, second_reply, second_gate.clone()),
        ] {
            let parent_ts = parent["ts"].as_str().unwrap();
            let mut route = slack(
                &format!(
                    "/api/conversations.replies?channel=CGEN&ts={parent_ts}&oldest={}&latest={}&limit=1000",
                    ts(SIX),
                    ts(SEED_NOW)
                ),
                json!({"ok":true,"messages":[parent,reply]}),
            );
            route.response_gate = Some(gate);
            routes.push(route);
        }
        routes.push(history(
            "CGEN",
            "2026-01-31T16:00:00Z",
            false,
            vec![first_parent, second_parent],
        ));
        let Some((a, server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let form = json!({"scanId":catalog["scanId"],"includePrivate":true,"channels":[
            {"conversationId":"CGEN","action":"merge","roomId":catalog["channels"][0]["defaultMergeRoomId"]}
        ]});
        let first: api::SlackRunChange =
            spa(&mut admin, Method::POST, START_ADMIN, form.clone()).await;
        let first_id = first.run.id;
        let observing = async {
            tokio::time::timeout(Duration::from_secs(8), async {
                tokio::join!(
                    first_gate.entered.notified(),
                    second_gate.entered.notified(),
                    prefetch_gate.entered.notified()
                );
            })
            .await
            .expect("both threads and the next history page should be in flight");
            second_gate.released.notify_one();
            let progress = a
                .db()
                .read(move |conn| Ok(SlackImport::find(conn, first_id)?.unwrap().stats))
                .await
                .unwrap();
            assert_eq!(progress["counts"]["messages"], 2);
            assert_eq!(
                progress["counts"]["replies"], 0,
                "second thread waits for the first to commit"
            );
            first_gate.released.notify_one();
            prefetch_gate.released.notify_one();
        };
        let (result, ()) = tokio::join!(drive_import(&a, first_id), observing);
        assert_eq!(result.stats["counts"]["messages"], 3);
        assert_eq!(result.stats["counts"]["replies"], 2);
        let second: api::SlackRunChange = spa(&mut admin, Method::POST, START_ADMIN, form).await;
        let duplicate = drive_import(&a, second.run.id).await;
        assert_eq!(duplicate.stats["counts"]["messages"], 0);
        assert_eq!(duplicate.stats["counts"]["replies"], 0);
        let calls = server.received.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|request| request.target.starts_with("/api/conversations.replies?"))
                .count(),
            2
        );
        assert!(calls.iter().any(|request| {
            request
                .target
                .contains(&format!("oldest={}", ts("2026-01-31T16:00:00Z")))
        }));
    }

    #[tokio::test]
    async fn catalogue_status_sweeps_stalled_scans_and_keeps_slack_auth_failure_visible() {
        let Some((a, server, clock)) = fixture(vec![slack(
            "/api/users.list?limit=1000",
            json!({"ok":false,"error":"token_revoked"}),
        )])
        .await
        else {
            return;
        };
        let uid = DAVID;
        let scan = a
            .db()
            .write(move |tx| {
                use campfire_db::models::slack_catalog::{CatalogKind, SlackCatalogScan};
                let grant = SlackConnection::for_user(tx.conn(), uid)?.unwrap();
                let id = SlackCatalogScan::create(tx, &grant, CatalogKind::Personal, false)?;
                Ok(id)
            })
            .await
            .unwrap();
        clock.advance(jiff::SignedDuration::from_secs(301));
        let mut admin = a.sign_in(DAVID).await;
        let stale = read_catalog(&mut admin, PERSONAL).await;
        assert_eq!(stale["scanId"], scan);
        assert_eq!(stale["status"], "failed");
        assert!(
            stale["error"]
                .as_str()
                .unwrap()
                .contains("stopped responding")
        );
        self::scan(&mut admin, PERSONAL, json!({"refresh":true})).await;
        let failed = catalog_finished(&mut admin, PERSONAL).await;
        assert_eq!(failed["status"], "failed");
        assert!(failed["error"].as_str().unwrap().contains("token_revoked"));
        let stored = a
            .db()
            .read(move |conn| {
                Ok(SlackConnection::for_user(conn, uid)?
                    .unwrap()
                    .disconnected_reason)
            })
            .await
            .unwrap();
        assert_eq!(stored.as_deref(), failed["error"].as_str());
        assert_eq!(server.received.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn slack_undo_removes_later_placeholder_when_earlier_undone_run_kept_open_room() {
        use campfire_app::integrations::slack::users::mapped_id;

        let build_routes = |members: Value| {
            let open_text = text_at(RECENT, "UOPEN", "Public channel post");
            let second_text = text_at(RECENT, "ULATER", "Second channel post");
            vec![
                slack(
                    "/api/users.list?limit=1000",
                    json!({"ok":true,"members":members}),
                ),
                slack(
                    "/api/conversations.list?types=public_channel%2Cprivate_channel&exclude_archived=true&limit=1000",
                    json!({"ok":true,"channels":[
                        {"id":"COPEN","name":"kept-public","num_members":2,"is_private":false},
                        {"id":"CSECOND","name":"later-public","num_members":2,"is_private":false}
                    ]}),
                ),
                slack(
                    "/api/conversations.info?channel=COPEN",
                    json!({"ok":true,"channel":{"id":"COPEN","is_private":false,"is_archived":false}}),
                ),
                slack(
                    "/api/conversations.members?channel=COPEN&limit=1000",
                    json!({"ok":true,"members":["UFIXTURE","UOPEN"]}),
                ),
                slack(
                    "/api/conversations.info?channel=CSECOND",
                    json!({"ok":true,"channel":{"id":"CSECOND","is_private":false,"is_archived":false}}),
                ),
                slack(
                    "/api/conversations.members?channel=CSECOND&limit=1000",
                    json!({"ok":true,"members":["UFIXTURE","ULATER"]}),
                ),
                history("COPEN", SIX, true, vec![open_text.clone()]),
                history("COPEN", SIX, false, vec![open_text]),
                history("CSECOND", SIX, true, vec![second_text.clone()]),
                history("CSECOND", SIX, false, vec![second_text]),
            ]
        };
        let Some((a, server, _clock)) = fixture(build_routes(json!([
            {"id":"UFIXTURE","real_name":"David"},
            {"id":"UOPEN","real_name":"First Placeholder","profile":{"email":"first-placeholder@example.test"}}
        ])))
        .await
        else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let first = import_closed_channel(&a, &mut admin, &catalog, "COPEN").await;
        let kept_room = first.stats["conversations"][0]["target"]["room_id"]
            .as_i64()
            .unwrap();
        let workspace = first.slack_workspace_id;
        let first_placeholder = a
            .db()
            .write(move |tx| {
                campfire_db::Message::create_imported(
                    tx,
                    campfire_db::NewMessage {
                        room_id: kept_room,
                        creator_id: DAVID,
                        markdown_source: Some("Keep this public channel".into()),
                        ..Default::default()
                    },
                    tx.now(),
                    None,
                )?;
                Ok(mapped_id(tx.conn(), workspace, "user", "UOPEN")?.unwrap())
            })
            .await
            .unwrap();
        let _: api::SlackRunChange = spa(
            &mut admin,
            Method::POST,
            &format!("/api/v1/admin/slack/runs/{}/undo", first.id),
            json!({}),
        )
        .await;
        drive_undo(&a, first.id).await;

        // A later refresh introduces a brand-new Slack member who gets auto-granted into kept_room.
        server.replace_routes(build_routes(json!([
            {"id":"UFIXTURE","real_name":"David"},
            {"id":"UOPEN","real_name":"First Placeholder","profile":{"email":"first-placeholder@example.test"}},
            {"id":"ULATER","real_name":"Later Placeholder","profile":{"email":"later-placeholder@example.test"}}
        ])));
        scan(
            &mut admin,
            ADMIN,
            json!({"includePrivate":true,"refresh":true}),
        )
        .await;
        let second_catalog = catalog_finished(&mut admin, ADMIN).await;
        let second = import_closed_channel(&a, &mut admin, &second_catalog, "CSECOND").await;
        let later_placeholder = a
            .db()
            .read(move |conn| {
                let id = mapped_id(conn, workspace, "user", "ULATER")?.unwrap();
                assert!(Room::find(conn, kept_room)?.user_ids(conn)?.contains(&id));
                Ok(id)
            })
            .await
            .unwrap();
        let _: api::SlackRunChange = spa(
            &mut admin,
            Method::POST,
            &format!("/api/v1/admin/slack/runs/{}/undo", second.id),
            json!({}),
        )
        .await;
        drive_undo(&a, second.id).await;

        a.db()
            .read(move |conn| {
                assert!(campfire_db::User::find_by_id(conn, later_placeholder)?.is_none());
                assert_eq!(mapped_id(conn, workspace, "user", "ULATER")?, None);
                assert!(campfire_db::User::find_by_id(conn, first_placeholder)?.is_some());
                assert_eq!(
                    mapped_id(conn, workspace, "user", "UOPEN")?,
                    Some(first_placeholder)
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slack_undo_preserves_placeholder_starred_by_coworker() {
        use campfire_app::integrations::slack::users::mapped_id;

        let Some((a, _server, _clock)) = fixture(closed_channel_member_routes()).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let first = import_closed_channel(&a, &mut admin, &catalog, "CPRIVATE").await;
        let second = import_closed_channel(&a, &mut admin, &catalog, "COTHER").await;
        let workspace = first.slack_workspace_id;
        let placeholder = a
            .db()
            .write(move |tx| {
                let id = mapped_id(tx.conn(), workspace, "user", "UGUEST")?.unwrap();
                tx.conn().execute(
                    "INSERT INTO user_stars (user_id, starred_user_id, created_at, updated_at) VALUES (?, ?, ?, ?)",
                    params![DAVID, id, tx.now(), tx.now()],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        for run_id in [first.id, second.id] {
            let _: api::SlackRunChange = spa(
                &mut admin,
                Method::POST,
                &format!("/api/v1/admin/slack/runs/{run_id}/undo"),
                json!({}),
            )
            .await;
            drive_undo(&a, run_id).await;
        }
        a.db()
            .read(move |conn| {
                assert!(campfire_db::User::find_by_id(conn, placeholder)?.is_some());
                assert_eq!(
                    mapped_id(conn, workspace, "user", "UGUEST")?,
                    Some(placeholder)
                );
                let stars: i64 = conn.query_row(
                    "SELECT count(*) FROM user_stars WHERE user_id=? AND starred_user_id=?",
                    params![DAVID, placeholder],
                    |row| row.get(0),
                )?;
                assert_eq!(stars, 1);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slack_undo_preserves_promoted_placeholder_on_creating_run() {
        use campfire_app::integrations::slack::users::mapped_id;

        let Some((a, _server, _clock)) = fixture(closed_channel_member_routes()).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let run = import_closed_channel(&a, &mut admin, &catalog, "CPRIVATE").await;
        let workspace = run.slack_workspace_id;
        let placeholder = a
            .db()
            .write(move |tx| {
                let id = mapped_id(tx.conn(), workspace, "user", "UGUEST")?.unwrap();
                tx.conn().execute(
                    "UPDATE users SET role=? WHERE id=?",
                    params![campfire_db::Role::Administrator, id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();
        let _: api::SlackRunChange = spa(
            &mut admin,
            Method::POST,
            &format!("/api/v1/admin/slack/runs/{}/undo", run.id),
            json!({}),
        )
        .await;
        drive_undo(&a, run.id).await;
        a.db()
            .read(move |conn| {
                let user = campfire_db::User::find_by_id(conn, placeholder)?
                    .expect("promoted placeholder survives creating-run undo");
                assert_eq!(user.role, campfire_db::Role::Administrator);
                assert_eq!(
                    mapped_id(conn, workspace, "user", "UGUEST")?,
                    Some(placeholder)
                );
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn slack_modal_import_finishes_when_thread_vanishes_during_replies() {
        let mut parent = text_at(RECENT, "UFIXTURE", "Parent whose replies vanished");
        parent["reply_count"] = json!(1);
        parent["latest_reply"] = json!(ts("2026-03-01T15:00:00Z"));
        let parent_ts = parent["ts"].as_str().unwrap().to_owned();
        let routes = vec![
            slack(
                "/api/users.list?limit=1000",
                json!({"ok":true,"members":[{"id":"UFIXTURE","real_name":"David"}]}),
            ),
            slack(
                "/api/conversations.list?types=public_channel%2Cprivate_channel&exclude_archived=true&limit=1000",
                json!({"ok":true,"channels":[
                    {"id":"CVANISH","name":"vanished-thread","num_members":1,"is_private":false}
                ]}),
            ),
            slack(
                "/api/conversations.info?channel=CVANISH",
                json!({"ok":true,"channel":{"id":"CVANISH","is_private":false,"is_archived":false}}),
            ),
            slack(
                "/api/conversations.members?channel=CVANISH&limit=1000",
                json!({"ok":true,"members":["UFIXTURE"]}),
            ),
            history("CVANISH", SIX, true, vec![parent.clone()]),
            history("CVANISH", SIX, false, vec![parent]),
            slack(
                &format!(
                    "/api/conversations.replies?channel=CVANISH&ts={parent_ts}&oldest={}&latest={}&limit=1000",
                    ts(SIX),
                    ts(SEED_NOW)
                ),
                json!({"ok":false,"error":"thread_not_found"}),
            ),
        ];
        let Some((a, _server, _clock)) = fixture(routes).await else {
            return;
        };
        let mut admin = a.sign_in(DAVID).await;
        scan(&mut admin, ADMIN, json!({"includePrivate":true})).await;
        let catalog = catalog_finished(&mut admin, ADMIN).await;
        let done = import_closed_channel(&a, &mut admin, &catalog, "CVANISH").await;
        assert_eq!(done.status, "completed");
        assert_eq!(done.stats["counts"]["messages"], 1);
        assert_eq!(done.stats["counts"]["threads"], 0);
    }
}
