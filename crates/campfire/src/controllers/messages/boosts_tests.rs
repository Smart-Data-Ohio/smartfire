use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use campfire_db::{Boost, Message, NewMessage};
use serde_json::Value;

pub(crate) fn oracle() -> &'static Value {
    crate::controllers::presenters::test_support::repo_json("vectors/messaging/modern-boosts.json")
}
pub(crate) async fn fixture(app: &TestApp) -> i64 {
    app.db().write(|tx| {
        let m = Message::create(tx, NewMessage {room_id: ALL_TALK, creator_id: DAVID, markdown_source: Some("Reaction source".into()), client_message_id: Some("modern-boosts".into()), ..Default::default()})?;
        tx.conn().execute("INSERT INTO workspace_icons (name,title,creator_id,created_at,updated_at) VALUES ('ws8bm_icon','Workspace <&>',?,?,?)", (DAVID,tx.now(),tx.now()))?;
        assert_eq!(oracle()["message_id"],m.id);
        Ok(m.id)
    }).await.unwrap()
}

#[tokio::test]
async fn duplicate_toggle_rolls_back_on_touch_failure_and_concurrent_toggles_serialize() {
    let app = TestApp::boot().await.unwrap();
    let id = fixture(&app).await;
    app.db().write(move |tx| {
        Boost::create(tx,id,DAVID,"👍")?;
        Boost::create(tx,id,DAVID,"👍")?;
        tx.conn().execute_batch("CREATE TRIGGER ws8bm_reject_boost_touch BEFORE UPDATE ON messages WHEN OLD.client_message_id = 'modern-boosts' BEGIN SELECT RAISE(ABORT,'boost touch rejected'); END;")?;
        Ok(())
    }).await.unwrap();
    let path = format!("/api/v1/messages/{id}/boosts");
    let response = app
        .david()
        .write(
            Req::new(Method::POST, &path).json_body(&serde_json::json!({"content":":thumbsup:"})),
        )
        .await;
    assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        app.db()
            .read(move |conn| Boost::for_message(conn, id))
            .await
            .unwrap()
            .len(),
        2
    );
    app.db()
        .write(move |tx| {
            tx.conn()
                .execute_batch("DROP TRIGGER ws8bm_reject_boost_touch")?;
            for boost in Boost::for_message(tx.conn(), id)? {
                boost.destroy(tx)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let (mut first, mut second) = (app.david(), app.david());
    let (first, second) = tokio::join!(
        first.write(Req::new(Method::POST, &path).json_body(&serde_json::json!({"content":"👍"}))),
        second.write(
            Req::new(Method::POST, &path).json_body(&serde_json::json!({"content":":thumbsup:"}))
        )
    );
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(second.status, StatusCode::OK);
    assert!(
        app.db()
            .read(move |conn| Boost::for_message(conn, id))
            .await
            .unwrap()
            .is_empty()
    );
}
