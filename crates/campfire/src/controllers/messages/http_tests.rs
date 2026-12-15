//! Fork-specific request contracts; the Rails-built parity seed is mandatory here.
use axum::http::{Method, StatusCode};
use campfire_db::{ChannelThread, Message, NewChannelThread, NewMessage};

use crate::controllers::presenters::test_support::*;

async fn boot() -> TestApp {
    TestApp::boot().await.expect(
        "WS8bm HTTP tests require the default seed (python3 parity/bin/frozen-seeds restore)",
    )
}

async fn create(app: &TestApp, creator_id: i64, system_note: bool) -> Message {
    app.db()
        .write(move |tx| {
            Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id,
                    system_note,
                    markdown_source: Some("original".into()),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn deleted_room_is_inaccessible_even_with_a_lingering_membership() {
    let app = boot().await;
    let message = create(&app, DAVID, false).await;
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
    let mut david = app.david();
    for path in [
        format!("/rooms/{ALL_TALK}/messages"),
        format!("/rooms/{ALL_TALK}/messages/{}", message.id),
    ] {
        assert_eq!(
            david.classic_page(&path).await.status,
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn removed_and_non_members_cannot_read_or_edit_messages() {
    let app = boot().await;
    let message = create(&app, DAVID, false).await;
    let path = format!("/rooms/{ALL_TALK}/messages/{}", message.id);
    let mut kevin = app.sign_in(KEVIN).await;
    assert_eq!(
        kevin.classic_page(&path).await.status,
        StatusCode::NOT_FOUND
    );
    app.db()
        .write(|tx| {
            tx.conn().execute(
                "DELETE FROM memberships WHERE room_id = ? AND user_id = ?",
                (ALL_TALK, DAVID),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut david = app.david();
    assert_eq!(
        david.classic_page(&path).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        david
            .write(Req::new(Method::PATCH, &path).form(&[("message[body]", "changed")]))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn root_endpoint_cannot_read_edit_or_delete_thread_messages() {
    let app = boot().await;
    let message = create(&app, DAVID, false).await;
    let message = app
        .db()
        .write(move |tx| {
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    parent_message_id: Some(message.id),
                    ..Default::default()
                },
            )?;
            Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    thread_id: Some(thread.id),
                    markdown_source: Some("thread reply".into()),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let path = format!("/rooms/{ALL_TALK}/messages/{}", message.id);
    let mut david = app.david();
    assert_eq!(
        david.classic_page(&path).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        david
            .write(Req::new(Method::PATCH, &path).form(&[("message[body]", "changed")]))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        david
            .write(Req::new(Method::DELETE, &path).header("accept", "text/vnd.turbo-stream.html"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn root_create_rolls_back_when_the_atomic_job_insert_is_rejected() {
    let app = boot().await;
    app.db().write(|tx| {
        tx.conn().execute_batch("CREATE TRIGGER ws8bm_reject_job BEFORE INSERT ON background_jobs BEGIN SELECT RAISE(ABORT, 'WS8bm atomic enqueue rejection'); END;")?;
        Ok(())
    }).await.unwrap();
    let mut david = app.david();
    let reply = david
        .write(
            Req::new(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages")).json_body(&serde_json::json!({"markdownSource":"must roll back","clientMessageId":"ws8bm-rollback"})))
        .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        app.db()
            .read(|conn| Message::find_duplicate(conn, ALL_TALK, DAVID, "ws8bm-rollback"))
            .await
            .unwrap()
            .is_none()
    );
}
