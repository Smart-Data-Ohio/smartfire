//! A stored message whose body can't be rendered shows a short notice in its place: every list it
//! is in still loads, and it can still be deleted.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use campfire_db::{Message, NewMessage, message::UNRENDERABLE_TEXT};
use serde_json::json;

use super::api_tests::{app, get, json_body, parse};
use crate::controllers::presenters::test_support::{
    BENDER_KEY, Browser, DAVID, DIRECT_DAVID_JASON, JASON, Req, TestApp,
};

const BENDERS_ROOM: i64 = 486777696;

/// A message by Jason, found by searching for "needle", whose stored body becomes `body`.
async fn stored(a: &TestApp, room_id: i64, thread_id: Option<i64>, body: &str) -> i64 {
    let body = body.to_owned();
    a.db()
        .write(move |tx| {
            let message = Message::create(
                tx,
                NewMessage {
                    room_id,
                    thread_id,
                    creator_id: JASON,
                    body: Some("needle".into()),
                    ..Default::default()
                },
            )?;
            tx.conn().execute(
                "UPDATE action_text_rich_texts SET body=? WHERE record_type='Message' AND record_id=?",
                rusqlite::params![body, message.id],
            )?;
            Ok(message.id)
        })
        .await
        .unwrap()
}

/// How many bodies or excerpts in the reply are the notice.
async fn notices(b: &mut Browser<'_>, path: &str) -> usize {
    let reply = b.send(get(path)).await;
    assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
    reply.text().matches(UNRENDERABLE_TEXT).count()
}

#[tokio::test]
async fn a_message_that_cannot_be_rendered_does_not_fail_the_lists_it_is_in() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let room = DIRECT_DAVID_JASON;
    let nested = "<div>".repeat(500);
    let mut ids = Vec::new();
    for body in [
        "hi <action-text-attachment></action-text-attachment>",
        r#"<action-text-attachment content-type="image/png" url="not a url"></action-text-attachment>"#,
        &nested,
    ] {
        ids.push(stored(&a, room, None, body).await);
    }
    let started = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/rooms/{room}/threads"),
            &json!({"parentMessageId": ids[0], "name": "Notices", "message": {
                "clientMessageId": "notices-first", "markdownSource": "First",
                "replyToMessageId": null, "replyNotifyAuthor": null}}),
        ))
        .await;
    assert_eq!(started.status, StatusCode::CREATED, "{}", started.text());
    let thread = parse::<api::ThreadCreated>(&started).detail.thread.id;
    ids.push(stored(&a, room, Some(thread), &nested).await);
    for id in &ids {
        let saved = david
            .write(json_body(
                Method::POST,
                "/api/v1/saved",
                &json!({"messageId": id, "remindAt": null}),
            ))
            .await;
        assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.text());
    }
    let pinned = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/messages/{}/pin", ids[0]),
            &json!({}),
        ))
        .await;
    assert!(pinned.status.is_success(), "{}", pinned.text());

    for id in &ids {
        assert!(notices(&mut david, &format!("/api/v1/messages/{id}")).await >= 1);
    }
    for (path, at_least) in [
        (format!("/api/v1/rooms/{room}/messages"), 3),
        (format!("/api/v1/threads/{thread}/messages"), 1),
        (format!("/api/v1/threads/{thread}"), 0),
        (format!("/api/v1/rooms/{room}/threads"), 0),
        (format!("/api/v1/rooms/{room}/pins"), 1),
        ("/api/v1/saved".into(), 4),
        ("/api/v1/search?q=needle".into(), 4),
        ("/api/v1/activity".into(), 1),
        ("/api/v1/sidebar".into(), 0),
        ("/api/v1/switcher".into(), 0),
    ] {
        let found = notices(&mut david, &path).await;
        assert!(found >= at_least, "{path}: {found} of {at_least}");
    }

    stored(&a, BENDERS_ROOM, None, &nested).await;
    let index = a
        .anonymous()
        .send(
            Req::new(
                Method::GET,
                &format!("/rooms/{BENDERS_ROOM}/{BENDER_KEY}/messages"),
            )
            .header("accept", "application/json"),
        )
        .await;
    assert_eq!(index.status, StatusCode::OK, "{}", index.text());
    assert!(index.text().contains(UNRENDERABLE_TEXT), "{}", index.text());

    let mut jason = a.sign_in(JASON).await;
    for id in ids.into_iter().rev() {
        let path = format!("/api/v1/messages/{id}");
        let deleted = jason.write(Req::new(Method::DELETE, &path)).await;
        assert!(deleted.status.is_success(), "{}", deleted.text());
        assert_eq!(jason.send(get(&path)).await.status, StatusCode::NOT_FOUND);
    }
}
