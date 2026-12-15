use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use campfire_db::{Message, NewMessage, NewPoll, Poll};
use serde_json::json;

async fn fixture() -> (TestApp, i64, i64) {
    let app = TestApp::boot()
        .await
        .expect("WS8bm2 requires the default parity seed");
    let (poll, option) = app
        .db()
        .write(|tx| {
            let message = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    markdown_source: Some("Lunch?".into()),
                    client_message_id: Some("feature-poll".into()),
                    ..Default::default()
                },
            )?;
            let poll = Poll::create_for_message(
                tx,
                &message,
                NewPoll {
                    labels: vec!["Tacos".into(), "Pizza".into()],
                    ..Default::default()
                },
            )?;
            Ok((poll.id, poll.options(tx.conn())?[0].id))
        })
        .await
        .unwrap();
    (app, poll, option)
}

fn request(method: Method, path: &str, value: serde_json::Value) -> Req {
    Req::new(method, path)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&value).unwrap())
}

#[tokio::test]
async fn pins_require_reachable_messages_and_rooms() {
    let (app, poll, _) = fixture().await;
    let message = app
        .db()
        .read(move |conn| Ok(Poll::find(conn, poll)?.message_id))
        .await
        .unwrap();
    let mut kevin = app.sign_in(KEVIN).await;
    for method in [Method::POST, Method::DELETE] {
        assert_eq!(
            kevin
                .write(request(
                    method,
                    &format!("/messages/{message}/pin"),
                    json!({})
                ))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        kevin
            .classic_page(&format!("/rooms/{ALL_TALK}/pins"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

fn oracle() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../../../vectors/messaging/features.json"
    ))
    .unwrap()
}

#[test]
fn builder_dates_match_rails_zones_and_dst_gap_fold() {
    for row in oracle()["dates"].as_array().unwrap() {
        let zone =
            campfire_presentation::time::Zone::lookup(row["zone"].as_str().unwrap()).unwrap();
        let time = super::parse_time(
            row["raw"].as_str().unwrap(),
            &zone,
            SEED_NOW.parse().unwrap(),
        )
        .unwrap()
        .map(campfire_db::poll::json_time);
        assert_eq!(json!(time), row["time"], "{row}");
    }
}
