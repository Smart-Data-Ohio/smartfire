//! Request/row differentials from real Rails root-message requests.
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use campfire_db::{
    Boost, ChannelThread, Message, MessagePin, NewChannelThread, NewMessage, NewSavedItem,
    SavedItem,
};
use campfire_kit::clock::FrozenClock;
use serde_json::{Value, json};

use crate::controllers::presenters::test_support::*;

fn oracle() -> &'static Value {
    crate::controllers::presenters::test_support::repo_json("vectors/messaging/root.json")
}

async fn fixture() -> (TestApp, Arc<FrozenClock>, Vec<i64>) {
    let clock = Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap()));
    let app = TestApp::boot_with_test_clock(clock.clone())
        .await
        .expect("WS8bm requires default seed");
    let data = oracle();
    let inputs = data["inputs"].as_array().unwrap().clone();
    let ids = app
        .db()
        .write(move |tx| {
            let mut messages = Vec::new();
            for input in inputs {
                messages.push(Message::create(
                    tx,
                    NewMessage {
                        room_id: ALL_TALK,
                        creator_id: DAVID,
                        body: input["body"].as_str().map(str::to_owned),
                        markdown_source: input["markdown_source"].as_str().map(str::to_owned),
                        client_message_id: input["client_message_id"].as_str().map(str::to_owned),
                        system_note: input["system_note"].as_bool().unwrap_or(false),
                        reply_to_message_id: input["reply_to_message_id"].as_i64(),
                        reply_notify_author: input["reply_notify_author"].as_bool(),
                        ..Default::default()
                    },
                )?);
            }
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: JASON,
                    parent_message_id: Some(messages[0].id),
                    name: Some("Root thread".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(thread.id, data["thread_id"].as_i64().unwrap());
            MessagePin::create(tx, &messages[0], ALL_TALK, DAVID)?;
            let saved = SavedItem::create(
                tx,
                NewSavedItem {
                    user_id: DAVID,
                    message_id: messages[0].id,
                    ..Default::default()
                },
            )?;
            assert_eq!(saved.id, data["saved_id"].as_i64().unwrap());
            for booster in [DAVID, JASON, DAVID] {
                Boost::create(tx, messages[0].id, booster, "👍")?;
            }
            Ok(messages
                .iter()
                .map(|message| message.id)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert_eq!(json!(ids), oracle()["message_ids"]);
    (app, clock, ids)
}

#[tokio::test]
async fn update_rolls_back_text_and_drive_changes_when_atomic_job_insert_fails() {
    let (app, _, ids) = fixture().await;
    let id = ids[0];
    let original = app
        .db()
        .read(move |conn| Message::find(conn, id))
        .await
        .unwrap();
    app.db().write(|tx| {
        tx.conn().execute_batch("CREATE TRIGGER ws8bm_reject_update_job BEFORE INSERT ON background_jobs BEGIN SELECT RAISE(ABORT, 'WS8bm update enqueue rejection'); END;")?;
        Ok(())
    }).await.unwrap();
    let mut david = app.david();
    let reply = david
        .write(
            Req::new(Method::PATCH, &format!("/api/v1/messages/{id}"))
                .json_body(&json!({"markdownSource":"rejected","driveFileIds":["abcdefghij"]})),
        )
        .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        app.db()
            .read(move |conn| Message::find(conn, id))
            .await
            .unwrap(),
        original
    );
    assert!(
        app.db()
            .read(move |conn| Message::find(conn, id)?.drive_file_ids(conn))
            .await
            .unwrap()
            .is_empty()
    );
}
