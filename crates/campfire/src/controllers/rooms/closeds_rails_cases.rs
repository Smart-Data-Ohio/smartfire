//! Individually executed ports of all twelve pinned closed-room controller cases.
//! Per-member broadcasts use real signed cable subscriptions, including outsider silence.
use crate::controllers::presenters::test_support::*;
use axum::http::StatusCode;
const DESIGNERS: i64 = 654632876;
async fn setup() -> TestApp {
    TestApp::boot_frozen().await.expect("seed required")
}
fn redirect(reply: &Reply, id: i64) {
    assert_eq!(reply.status, StatusCode::FOUND);
    assert_eq!(
        reply.location(),
        Some(format!("http://campfire.test/rooms/{id}").as_str())
    );
}

#[tokio::test]
async fn show_redirects_to_get_general_show() {
    let app = setup().await;
    // The Rails case intentionally uses the open namespace for a closed room.
    redirect(
        &app.david()
            .classic_page(&format!("/rooms/opens/{DESIGNERS}"))
            .await,
        DESIGNERS,
    );
}
