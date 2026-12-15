use crate::controllers::presenters::test_support::{DAVID, Req, TestApp};
use axum::http::{Method, StatusCode};
use campfire_db::{Timestamp, UserStatusSettings};
use rusqlite::types::Value as SqlValue;
use serde_json::{Value, json};

async fn boot() -> TestApp {
    // The request vectors were recorded with --freeze. A ticking seed clock adds
    // setup/scheduling time to relative expiries and makes them depend on CI load.
    let clock = std::sync::Arc::new(campfire_kit::clock::FrozenClock::new(
        crate::controllers::presenters::test_support::SEED_NOW
            .parse()
            .unwrap(),
    ));
    let app = TestApp::boot_with_clock(clock)
        .await
        .expect("WS17 requires the actual Rails parity seed");
    app.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE two_factor_credentials SET confirmed_at=NULL WHERE user_id=?",
                [DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    app
}
#[tokio::test]
async fn ws17_status_fixture_freezes_request_database_and_transaction_clocks() {
    let app = boot().await;
    let expected = crate::controllers::presenters::test_support::SEED_NOW
        .parse::<jiff::Timestamp>()
        .unwrap();
    assert_eq!(
        app.booted.app.clock.now(),
        expected,
        "request clock must match frozen Rails vectors"
    );
    assert_eq!(
        app.db().env().now(),
        Timestamp::from_jiff(expected),
        "database clock must match frozen Rails vectors"
    );
    app.db()
        .write(move |tx| {
            assert_eq!(
                tx.now(),
                Timestamp::from_jiff(expected),
                "transaction clock must match frozen Rails vectors"
            );
            Ok(())
        })
        .await
        .unwrap();
}

async fn settings(app: &TestApp) -> UserStatusSettings {
    app.db()
        .read(|conn| UserStatusSettings::find(conn, DAVID))
        .await
        .unwrap()
}

// Real socket on the seeded HTTP app, so this checks sink registration and broadcast guards too.

#[tokio::test]
async fn ws17_failed_status_refresh_enqueue_rolls_back_the_entire_http_write() {
    let app = boot().await.without_job_runner().await;
    app.db().write(|tx|{tx.conn().execute_batch("CREATE TRIGGER ws17_refresh_failure BEFORE INSERT ON background_jobs WHEN NEW.job_class='Calendar::MeetingRefreshJob' BEGIN SELECT RAISE(ABORT,'ws17 deliberate enqueue failure'); END;")?;Ok(())}).await.unwrap();

    let mut browser = app.david();
    let reply = browser
        .write(Req::new(Method::PATCH,"/api/v1/settings/status").json_body(&serde_json::json!({"meetingStatusEnabled":true,"presenceSetting":"invisible","oooPreset":"tomorrow"})))
        .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    let u = settings(&app).await;
    assert!(!u.meeting_status_enabled);
    assert_eq!(u.presence_setting, "auto");
    assert!(u.ooo_until.is_none());
    assert!(u.ooo_broadcast.is_none());
    let jobs:i64=app.db().read(|conn|Ok(conn.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class='Calendar::MeetingRefreshJob'",[],|r|r.get(0))?)).await.unwrap();
    assert_eq!(jobs, 0);
}

#[tokio::test]
async fn ws17_failed_calendar_cache_reconciliation_rolls_back_status_and_sends_no_frames() {
    let app = boot().await;
    app.db().write(|tx|{
        tx.conn().execute("UPDATE users SET meeting_status_enabled=1,ooo_calendar_enabled=1 WHERE id=?",[DAVID])?;
        tx.conn().execute("INSERT INTO calendar_meeting_caches(user_id,busy_intervals,ooo_intervals,created_at,updated_at) VALUES (?,'[[\"2026-03-02T15:00:00Z\",\"2026-03-02T17:00:00Z\"]]','[]',?,?)",rusqlite::params![DAVID,tx.now(),tx.now()])?;
        tx.conn().execute_batch("CREATE TRIGGER ws17_cache_failure BEFORE UPDATE OF busy_intervals ON calendar_meeting_caches BEGIN SELECT RAISE(ABORT,'ws17 deliberate cache failure'); END;")?;
        Ok(())
    }).await.unwrap();
    let before = settings(&app).await;

    let mut browser = app.david();
    let reply = browser
        .write(
            Req::new(Method::PATCH, "/api/v1/settings/status").json_body(
                &serde_json::json!({"meetingStatusEnabled":false,"customStatusText":"Changed"}),
            ),
        )
        .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    let u = settings(&app).await;
    assert!(u.meeting_status_enabled);
    assert_eq!(u.custom_status_text, before.custom_status_text);
    assert_eq!(u.ooo_note, before.ooo_note);
    assert_eq!(
        u.meeting_cache
            .unwrap()
            .busy_intervals
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[path = "calendar_tests.rs"]
mod calendar;
