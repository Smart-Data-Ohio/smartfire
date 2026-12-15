use crate::controllers::presenters::test_support::*;
use axum::http::StatusCode;
use campfire_db::{ChannelThread, Message, NewChannelThread, NewMessage};
use campfire_kit::clock::FrozenClock;
use serde_json::Value;
use std::sync::Arc;

fn oracle() -> &'static Value {
    crate::controllers::presenters::test_support::repo_json(
        "vectors/messaging/thread-message-reads.json",
    )
}

async fn fixture() -> (TestApp, i64, i64, Vec<i64>) {
    let app = TestApp::boot_with_test_clock(Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap())))
        .await
        .unwrap();
    let (parent, thread, messages) = app
        .db()
        .write(|tx| {
            let parent = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    markdown_source: Some("Thread parent".into()),
                    client_message_id: Some("reads-parent".into()),
                    ..Default::default()
                },
            )?;
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    parent_message_id: Some(parent.id),
                    name: Some("Read thread".into()),
                    ..Default::default()
                },
            )?;
            let empty = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    name: Some("Empty thread".into()),
                    ..Default::default()
                },
            )?;
            assert_eq!(empty.id, oracle()["empty_id"].as_i64().unwrap());
            let messages = (0..45)
                .map(|index| {
                    Message::create(
                        tx,
                        NewMessage {
                            room_id: ALL_TALK,
                            creator_id: DAVID,
                            thread_id: Some(thread.id),
                            markdown_source: Some(format!("Thread {index}")),
                            client_message_id: Some(format!("reads-{index}")),
                            ..Default::default()
                        },
                    )
                    .map(|message| message.id)
                })
                .collect::<campfire_db::Result<Vec<_>>>()?;
            Ok((parent.id, thread.id, messages))
        })
        .await
        .unwrap();
    assert_eq!(parent, oracle()["parent_id"].as_i64().unwrap());
    assert_eq!(thread, oracle()["thread_id"].as_i64().unwrap());
    assert_eq!(serde_json::json!(messages), oracle()["message_ids"]);
    (app, parent, thread, messages)
}

#[tokio::test]
async fn nested_reads_require_alive_membership_and_both_thread_and_message_scope() {
    let (app, parent, thread, messages) = fixture().await;
    let mut browser = app.david();
    for room in [QUIET_CORNER, DIRECT_KEVIN_BENDER] {
        for suffix in [
            ".json".to_owned(),
            format!("/{}.json", messages[0]),
            format!("/{}/actions.json", messages[0]),
        ] {
            assert_eq!(
                browser
                    .get(&format!("/rooms/{room}/threads/{thread}/messages{suffix}"))
                    .await
                    .status,
                StatusCode::NOT_FOUND
            );
        }
    }
    let base = format!("/rooms/{ALL_TALK}/threads/{thread}/messages");
    for path in [
        format!("{base}/{parent}.json"),
        format!("{base}/{parent}/actions.json"),
        format!("{base}.json?before={parent}"),
        format!("{base}.json?after={parent}"),
        format!(
            "/rooms/{ALL_TALK}/threads/{}/messages/{}.json",
            oracle()["empty_id"],
            messages[0]
        ),
    ] {
        assert_eq!(
            browser.get(&path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    for deletion in [false, true] {
        let (app, _, thread, _) = fixture().await;
        app.db()
            .write(move |tx| {
                if deletion {
                    tx.conn().execute(
                        "UPDATE rooms SET deleted_at = ? WHERE id = ?",
                        (tx.now(), ALL_TALK),
                    )?;
                } else {
                    tx.conn().execute(
                        "DELETE FROM memberships WHERE room_id = ? AND user_id = ?",
                        (ALL_TALK, DAVID),
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            app.david()
                .get(&format!("/rooms/{ALL_TALK}/threads/{thread}/messages.json"))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    }
}
