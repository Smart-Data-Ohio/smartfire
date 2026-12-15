use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};

#[tokio::test]
async fn legacy_refresh_redirects_members_and_denies_nonmembers() {
    let app = TestApp::boot_frozen().await.expect("seed required");
    for accept in [
        "text/html",
        "text/vnd.turbo-stream.html",
        "application/json",
    ] {
        let reply = app
            .david()
            .send(
                Req::new(Method::GET, "/rooms/699448329/refresh?since=1772467200000")
                    .header("Accept", accept),
            )
            .await;
        assert_eq!(reply.status, StatusCode::FOUND);
        assert_eq!(
            reply.location(),
            Some("http://campfire.test/rooms/699448329")
        );
        assert!(reply.text().is_empty());
    }
    let denied = app
        .sign_in(KEVIN)
        .await
        .get(&format!("/rooms/{ALL_TALK}/refresh?since=0"))
        .await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
}
