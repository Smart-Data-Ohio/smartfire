//! A failed send must leave the scheduled message available for retry.
use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use campfire_db::{NewScheduledMessage, ScheduledMessage};
use serde_json::{Value, json};

async fn app() -> TestApp {
    TestApp::boot_with_test_clock(std::sync::Arc::new(campfire_kit::clock::FrozenClock::new(
        SEED_NOW.parse().unwrap(),
    )))
    .await
    .expect("WS8bm2 requires default seed")
}
fn req(method: Method, path: &str, value: Value) -> Req {
    Req::new(method, path)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&value).unwrap())
}
async fn row(app: &TestApp, user: i64, room: i64, body: &str) -> ScheduledMessage {
    let body = body.to_owned();
    app.db()
        .write(move |tx| {
            ScheduledMessage::create(
                tx,
                NewScheduledMessage {
                    user_id: user,
                    room_id: room,
                    thread_id: None,
                    reply_to_message_id: None,
                    markdown_source: body,
                    send_at: campfire_db::Timestamp::from_jiff(
                        "2026-03-02T17:00:00Z".parse().unwrap(),
                    ),
                },
            )
        })
        .await
        .unwrap()
}
async fn send(browser: &mut Browser<'_>, id: i64) -> Reply {
    browser
        .write(req(
            Method::POST,
            &format!("/api/v1/scheduled_messages/{id}/send_now"),
            json!({}),
        ))
        .await
}
async fn reload(app: &TestApp, id: i64) -> ScheduledMessage {
    app.db()
        .read(move |conn| ScheduledMessage::find(conn, id))
        .await
        .unwrap()
}

#[tokio::test]
async fn scheduled_send_rolls_back_claim_post_and_history_when_job_insert_fails() {
    let app = app().await;
    let scheduled = row(&app, DAVID, ALL_TALK, "Atomic scheduled post").await;
    let before: i64 = app
        .db()
        .read(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?))
        .await
        .unwrap();
    app.db().write(|tx|{tx.conn().execute_batch("CREATE TRIGGER reject_scheduled_job BEFORE INSERT ON background_jobs BEGIN SELECT RAISE(ABORT,'reject scheduled job'); END;")?;Ok(())}).await.unwrap();
    assert_eq!(
        send(&mut app.david(), scheduled.id).await.status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let saved = reload(&app, scheduled.id).await;
    assert!(saved.pending() && saved.claimed_at.is_none() && saved.sent_message_id.is_none());
    let after: i64 = app
        .db()
        .read(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(before, after);
    app.db()
        .write(|tx| {
            tx.conn()
                .execute_batch("DROP TRIGGER reject_scheduled_job")?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        send(&mut app.david(), scheduled.id).await.status,
        StatusCode::OK
    );
}
