//! Membership endpoint/row parity and parent-room authorization, over the real seeded router.
use crate::controllers::presenters::test_support::*;
use axum::http::StatusCode;
use campfire_db::{ChannelThread, Message, NewChannelThread, NewMessage, ThreadMembership};
use campfire_kit::clock::FrozenClock;
use serde_json::Value;
use std::sync::Arc;

fn oracle() -> Value {
    serde_json::from_str(include_str!(
        "../../../../../vectors/messaging/thread-memberships.json"
    ))
    .unwrap()
}

async fn fixture() -> (TestApp, Arc<FrozenClock>, i64) {
    let clock = Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap()));
    let app = TestApp::boot_with_test_clock(clock.clone()).await.unwrap();
    let id = app
        .db()
        .write(|tx| {
            let parent = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    markdown_source: Some("Membership parent".into()),
                    client_message_id: Some("membership-parent".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(parent.id, oracle()["parent_id"].as_i64().unwrap());
            Ok(ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: JASON,
                    parent_message_id: Some(parent.id),
                    name: Some("Membership thread".into()),
                    ..Default::default()
                },
            )?
            .id)
        })
        .await
        .unwrap();
    assert_eq!(id, oracle()["thread_id"].as_i64().unwrap());
    (app, clock, id)
}

#[tokio::test]
async fn thread_pages_require_alive_parent_membership_and_nested_room_scope() {
    let (app, _, id) = fixture().await;
    let mut david = app.david();
    assert_eq!(
        david
            .get(&format!("/rooms/{QUIET_CORNER}/threads/{id}.json"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let mut kevin = app.sign_in(KEVIN).await;
    for path in [
        format!("/rooms/{ALL_TALK}/threads.json"),
        format!("/rooms/{ALL_TALK}/threads/{id}.json"),
    ] {
        assert_eq!(kevin.get(&path).await.status, StatusCode::NOT_FOUND);
    }
    app.db()
        .write(|tx| {
            tx.conn().execute(
                "DELETE FROM memberships WHERE user_id = ? AND room_id = ?",
                (DAVID, ALL_TALK),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        david
            .get(&format!("/rooms/{ALL_TALK}/threads.json"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let mut jason = app.sign_in(JASON).await;
    app.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE rooms SET deleted_at = ? WHERE id = ?",
                (tx.now(), ALL_TALK),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        jason
            .get(&format!("/rooms/{ALL_TALK}/threads/{id}.json"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn thread_pages_deny_bot_keys_without_joining_the_browser() {
    let (app, _, id) = fixture().await;
    let mut bot = app.anonymous();
    for path in [
        format!("/rooms/{ALL_TALK}/threads.json"),
        format!("/rooms/{ALL_TALK}/threads/{id}.json"),
    ] {
        assert_eq!(
            bot.get(&format!("{path}?bot_key={BENDER_KEY}"))
                .await
                .status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(app.david().get(&path).await.status, StatusCode::OK);
    }
    assert!(
        app.db()
            .read(move |conn| ThreadMembership::find_by_thread_and_user(conn, id, DAVID))
            .await
            .unwrap()
            .is_none()
    );
}
