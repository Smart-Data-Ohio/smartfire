//! Request ports of `test/controllers/saved_items_controller_test.rb`.
use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use campfire_db::{Message, NewMessage, SavedItem};
use serde_json::{Value, json};
use std::sync::Arc;

async fn fixture() -> (TestApp, i64, Arc<campfire_kit::clock::FrozenClock>) {
    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        SEED_NOW.parse().unwrap(),
    ));
    let app = TestApp::boot_with_test_clock(clock.clone())
        .await
        .expect("WS8bm2 requires default seed")
        .without_job_runner()
        .await;
    let message = app
        .db()
        .write(|tx| {
            Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    markdown_source: Some("Saved <message> & example".into()),
                    client_message_id: Some("saved-example".into()),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    (app, message.id, clock)
}
fn req(method: Method, path: &str, value: Value) -> Req {
    Req::new(method, path)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&value).unwrap())
}
async fn save(browser: &mut Browser<'_>, message: i64, remind: Option<&str>) -> Reply {
    browser
        .write(req(
            Method::POST,
            "/saved",
            json!({"message_id": message, "saved_item": {"remind_at": remind}}),
        ))
        .await
}
async fn item(app: &TestApp, message: i64) -> SavedItem {
    app.db()
        .read(move |conn| Ok(SavedItem::find_by_user_and_message(conn, DAVID, message)?.unwrap()))
        .await
        .unwrap()
}

#[tokio::test]
async fn create_is_404_for_a_message_the_user_cannot_see() {
    let (app, message, _) = fixture().await;
    assert_eq!(
        save(&mut app.sign_in(KEVIN).await, message, None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}
#[tokio::test]
async fn update_and_destroy_are_404_for_hidden_or_foreign_items() {
    let (app, message, _) = fixture().await;
    let (hidden, foreign) = app
        .db()
        .write(move |tx| {
            let hidden = SavedItem::save_for(tx, DAVID, message, None)?;
            let foreign = SavedItem::save_for(tx, JASON, message, None)?;
            tx.conn().execute(
                "DELETE FROM memberships WHERE user_id=? AND room_id=?",
                (DAVID, ALL_TALK),
            )?;
            Ok((hidden.id, foreign.id))
        })
        .await
        .unwrap();
    let mut browser = app.david();
    for id in [hidden, foreign] {
        for method in [Method::PATCH, Method::DELETE] {
            assert_eq!(
                browser
                    .write(req(
                        method,
                        &format!("/saved/{id}"),
                        json!({"saved_item":{"status":"done"}})
                    ))
                    .await
                    .status,
                StatusCode::NOT_FOUND
            );
        }
    }
    assert!(item(&app, message).await.in_progress());
}
