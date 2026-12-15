//! Request-level tests for the room controllers, against the `default` parity seed.

use axum::http::StatusCode;

use crate::controllers::presenters::test_support::*;

#[tokio::test]
async fn inaccessible_rooms_redirect_home_with_an_alert() {
    let Some(app) = TestApp::boot().await else {
        return;
    };
    let mut david = app.david();
    let reply = david.get(&format!("/rooms/{DIRECT_KEVIN_BENDER}")).await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert_eq!(
        reply.location(),
        Some(format!("http://campfire.test/app/r/{DIRECT_KEVIN_BENDER}").as_str())
    );
    assert_eq!(
        david
            .get(&format!("/api/v1/rooms/{DIRECT_KEVIN_BENDER}/messages"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let reply = david.get("/rooms/nonsense").await;
    assert_eq!(reply.status, StatusCode::FOUND);
}

#[tokio::test]
async fn index_redirects_to_the_last_room() {
    let Some(app) = TestApp::boot().await else {
        return;
    };
    let reply = app.david().get("/rooms").await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert!(
        reply
            .location()
            .unwrap()
            .starts_with("http://campfire.test/app/")
    );
    // Anonymous: off to sign in.
    let reply = app.anonymous().get("/rooms").await;
    assert_eq!(
        reply.location(),
        Some("http://campfire.test/app/session/new")
    );
}

#[tokio::test]
async fn the_last_room_cookie_is_set_only_when_it_changes() {
    let Some(app) = TestApp::boot().await else {
        return;
    };
    let mut david = app.david();
    let last_room = |reply: &Reply| {
        reply
            .headers
            .get_all(axum::http::header::SET_COOKIE)
            .iter()
            .any(|c| c.to_str().unwrap().starts_with("last_room="))
    };
    assert!(last_room(&david.get(&format!("/rooms/opens/{HQ}")).await));
    assert!(
        !last_room(&david.get(&format!("/rooms/opens/{HQ}")).await),
        "the same room again"
    );
    assert!(last_room(
        &david.get(&format!("/rooms/opens/{ALL_TALK}")).await
    ));
}
