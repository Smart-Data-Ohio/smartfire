use super::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use serde_json::Value;

mod pr201_review;
mod query_read_growth;
mod query_round_two;

#[tokio::test]
async fn human_pr_link_and_fetch_claim_roll_back_when_the_durable_job_is_rejected() {
    let oracle =
        crate::controllers::presenters::test_support::repo_json("vectors/human_work_http.json");
    let row = oracle["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "link-pr")
        .unwrap();
    let app = TestApp::boot_frozen()
        .await
        .expect("default seed required")
        .without_job_runner()
        .await;
    setup(&app, row).await;
    app.db().write(|tx| {
        tx.conn().execute_batch("CREATE TRIGGER reject_human_link_fetch BEFORE INSERT ON background_jobs WHEN NEW.job_class='Github::FetchPullRequestJob' BEGIN SELECT RAISE(ABORT,'rejected work link PR fetch'); END")?;
        Ok(())
    }).await.unwrap();
    let response = app
        .david()
        .write(
            Req::new(Method::POST, "/api/v1/threads/90/work/links")
                .header("content-type", "application/json")
                .body(serde_json::json!({"kind":row["input"]["kind"],"driveUrl":row["input"]["drive_url"],"pullRequestUrl":row["input"]["pull_request_url"]}).to_string()),
        )
        .await;
    assert_eq!(response.status, 500);
    app.db().read(|conn| {
        let links = campfire_db::WorkThreadLink::for_thread(conn, 90)?;
        assert!(links.iter().all(|link| link.github_pull_request_id.is_none()), "rejected enqueue must roll back the new link");
        // for_reference builds the shared identity before the link save, like Rails.
        let id: i64 = conn.query_row("SELECT id FROM github_pull_requests WHERE owner='rails' AND repo='rails' AND number=12", [], |row| row.get(0))?;
        assert!(crate::integrations::github::pull_requests::PullRequest::find(conn, id)?.fetch_requested_at.is_none());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class='Github::FetchPullRequestJob'", [], |row| row.get::<_,i64>(0))?, 0);
        Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn human_links_save_no_activity_and_claim_one_real_pr_fetch_across_threads() {
    let oracle =
        crate::controllers::presenters::test_support::repo_json("vectors/human_work_http.json");
    let row = oracle["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "link-pr")
        .unwrap();
    let app = TestApp::boot_frozen()
        .await
        .expect("default seed required")
        .without_job_runner()
        .await;
    setup(&app, row).await;
    let before = app
        .db()
        .read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM activity_items", [], |r| {
                    r.get::<_, i64>(0)
                })?,
            )
        })
        .await
        .unwrap();
    let mut browser = app.david();
    for thread in [90, 91] {
        let response = browser
            .write(
                Req::new(
                    Method::POST,
                    &format!("/api/v1/threads/{thread}/work/links"),
                )
                .header("content-type", "application/json")
                .body(serde_json::json!({"kind":row["input"]["kind"],"driveUrl":row["input"]["drive_url"],"pullRequestUrl":row["input"]["pull_request_url"]}).to_string()),
            )
            .await;
        assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());
    }
    let id=app.db().read(move |conn| {
        let id:i64=conn.query_row("SELECT id FROM github_pull_requests WHERE owner='rails' AND repo='rails' AND number=12",[],|r|r.get(0))?;
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM work_thread_links WHERE github_pull_request_id=?",[id],|r|r.get::<_,i64>(0))?,2);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class='Github::FetchPullRequestJob' AND json_extract(arguments,'$.pull_request_id')=?",[id],|r|r.get::<_,i64>(0))?,1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM activity_items",[],|r|r.get::<_,i64>(0))?,before);
        Ok(id)
    }).await.unwrap();
    let link = app
        .db()
        .read(|conn| {
            Ok(campfire_db::WorkThreadLink::for_thread(conn, 90)?
                .into_iter()
                .find(|link| link.github_pull_request_id.is_some())
                .unwrap()
                .id)
        })
        .await
        .unwrap();
    let response = browser
        .write(Req::new(
            Method::DELETE,
            &format!("/api/v1/threads/90/work/links/{link}"),
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK);
    app.db()
        .read(move |conn| {
            assert!(campfire_db::WorkThreadLink::find(conn, link)?.is_none());
            assert_eq!(
                crate::integrations::github::pull_requests::PullRequest::find(conn, id)?.id,
                id
            );
            assert_eq!(
                conn.query_row("SELECT COUNT(*) FROM activity_items", [], |r| r
                    .get::<_, i64>(0))?,
                before
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn human_drive_title_uses_the_real_google_api_and_linkers_encrypted_account() {
    use crate::app::google_api_tests as support;
    use campfire_db::Timestamp;
    let oracle =
        crate::controllers::presenters::test_support::repo_json("vectors/human_work_http.json");
    let row = oracle["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "link-drive")
        .unwrap();
    for mode in ["title", "forbidden", "missing-drive", "other-user"] {
        let app = TestApp::boot_frozen()
            .await
            .expect("default seed required")
            .without_job_runner()
            .await;
        setup(&app, row).await;
        app.db()
            .write(|tx| {
                tx.conn().execute("DELETE FROM google_accounts", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let transport = support::Recorded::new(vec![]);
        support::install(&app, transport.clone()).await;
        let expires = Timestamp::from_jiff(app.booted.app.clock.now())
            .since(jiff::SignedDuration::from_hours(1));
        support::grant(
            &app,
            if mode == "other-user" { KEVIN } else { DAVID },
            expires,
            mode != "missing-drive",
        )
        .await;
        if mode == "title" {
            transport.answer(200, serde_json::json!({"name":"Plan <&> title"}));
        } else {
            transport.answer(403, serde_json::json!({"error":{"message":"private file"}}));
        }
        let response = app
            .david()
            .write(
                Req::new(Method::POST, "/api/v1/threads/90/work/links")
                    .header("content-type", "application/json")
                    .body(serde_json::json!({"kind":row["input"]["kind"],"driveUrl":row["input"]["drive_url"],"pullRequestUrl":row["input"]["pull_request_url"]}).to_string()),
            )
            .await;
        assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());
        let title = app
            .db()
            .read(|conn| {
                Ok(campfire_db::WorkThreadLink::for_thread(conn, 90)?
                    .last()
                    .unwrap()
                    .title
                    .clone())
            })
            .await
            .unwrap();
        assert_eq!(title, (mode == "title").then(|| "Plan <&> title".into()));
        let calls = transport.calls.lock().unwrap();
        if matches!(mode, "missing-drive" | "other-user") {
            assert!(calls.is_empty());
        } else {
            assert_eq!(calls.len(), 1);
            assert!(
                calls[0]["path"]
                    .as_str()
                    .unwrap()
                    .starts_with("/drive/v3/files/1AbcDefGhIjKlMnOpQrSt?")
            );
            assert_eq!(calls[0]["access_token"], "access-token");
        }
    }
}

async fn setup(app: &TestApp, row: &Value) {
    let setup = row["setup"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sql| sql.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    app.db()
        .write(move |tx| {
            for sql in setup {
                tx.conn().execute_batch(&sql)?;
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn human_handoff_http_commits_history_audit_ledger_and_job_together() {
    let oracle =
        crate::controllers::presenters::test_support::repo_json("vectors/human_work_http.json");
    let row = oracle["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "handoff-create-json")
        .unwrap();
    let app = TestApp::boot_frozen()
        .await
        .expect("default seed required")
        .without_job_runner()
        .await;
    setup(&app, row).await;
    app.db().write(|tx| {
        tx.conn().execute_batch("CREATE TRIGGER reject_human_handoff_job BEFORE INSERT ON background_jobs WHEN NEW.job_class='Agent::EventWebhookJob' AND EXISTS(SELECT 1 FROM agent_events WHERE id=json_extract(NEW.arguments,'$.event_id') AND event_type='work_handed_off') BEGIN SELECT RAISE(ABORT,'rejected human handoff job'); END")?;
        Ok(())
    }).await.unwrap();
    let mut browser = app.david();
    let mut package = serde_json::json!({"receiverAgentId": row["input"]["receiver_agent_id"], "links":["https://example.com/spec"], "openQuestions":["Which API?"]});
    package["summary"] = serde_json::json!("Halfway there");
    let request = || {
        Req::new(Method::POST, "/api/v1/threads/90/work/handoff")
            .header("content-type", "application/json")
            .body(package.to_string())
    };
    let rejected = browser.write(request()).await;
    assert_eq!(rejected.status, 500, "{}", rejected.text());
    app.db()
        .read(|conn| {
            assert_eq!(
                campfire_db::ChannelThread::find(conn, 90)?.work_owner_id,
                Some(DAVID)
            );
            for (table, clause) in [
                ("work_handoffs", "channel_thread_id=90"),
                ("work_thread_events", "channel_thread_id=90"),
                ("audit_logs", "action='work.handoff' AND target_id=90"),
                ("agent_events", "json_extract(metadata,'$.thread_id')=90"),
            ] {
                assert_eq!(
                    conn.query_row(
                        &format!("SELECT COUNT(*) FROM {table} WHERE {clause}"),
                        [],
                        |row| row.get::<_, i64>(0)
                    )?,
                    0,
                    "{table}"
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    app.db()
        .write(|tx| {
            tx.conn()
                .execute_batch("DROP TRIGGER reject_human_handoff_job")?;
            Ok(())
        })
        .await
        .unwrap();
    let response = browser.write(request()).await;
    assert_eq!(response.status, 201, "{}", response.text());
    app.db().read(|conn| {
        assert_eq!(campfire_db::ChannelThread::find(conn,90)?.work_owner_id,Some(BENDER));
        for (table,clause) in [("work_handoffs","channel_thread_id=90"),("work_thread_events","channel_thread_id=90"),("audit_logs","action='work.handoff' AND target_id=90"),("agent_events","event_type='work_handed_off' AND json_extract(metadata,'$.thread_id')=90"),("background_jobs","job_class='Agent::EventWebhookJob' AND json_extract(arguments,'$.event_id') IN (SELECT id FROM agent_events WHERE event_type='work_handed_off' AND json_extract(metadata,'$.thread_id')=90)")] {
            assert_eq!(conn.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE {clause}"),[],|row|row.get::<_,i64>(0))?,1,"{table}");
        }
        Ok(())
    }).await.unwrap();
}
