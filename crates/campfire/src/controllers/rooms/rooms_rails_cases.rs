//! Individually executed RoomController cases. Owner-rendered thread/message cases and
//! the deliberately different atomic queue-failure contract remain explicitly deferred.
use crate::controllers::presenters::test_support::*;
use axum::http::StatusCode;
use campfire_db::CachedStatements;
const JZ: i64 = 773523953;

async fn setup() -> TestApp {
    TestApp::boot_frozen().await.expect("seed required")
}
fn root(reply: &Reply) {
    assert_eq!(reply.status, StatusCode::FOUND);
    assert_eq!(reply.location(), Some("http://campfire.test/"));
}
#[tokio::test]
async fn show_still_redirects_non_members_of_private_rooms() {
    let app = setup().await;
    root(
        &app.sign_in(JZ)
            .await
            .classic_page(&format!("/rooms/{ALL_TALK}"))
            .await,
    );
}
#[tokio::test]
async fn show_still_redirects_non_members_of_deleted_open_rooms() {
    let app = setup().await;
    app.db()
        .write(|tx| {
            tx.conn().execute_cached(
                "UPDATE rooms SET deleted_at=? WHERE id=104393281",
                [tx.now()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    root(&app.sign_in(JZ).await.classic_page("/rooms/104393281").await);
}
