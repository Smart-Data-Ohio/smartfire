//! One individually executed native test for each opens_controller_test.rb declaration.
//! The larger parity seed contains inactive people, so open grants assert User.active
//! (the actual Ruby callback) rather than assuming every fixture user is active.
use crate::controllers::presenters::test_support::*;
use axum::http::StatusCode;
use campfire_db::{Room, RoomType};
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
    let id = app
        .db()
        .read(|conn| {
            let mut rooms = Room::for_user(conn, DAVID)?;
            rooms.retain(|r| r.room_type == RoomType::Open);
            Ok(rooms.last().unwrap().id)
        })
        .await
        .unwrap();
    redirect(&app.david().get(&format!("/rooms/opens/{id}")).await, id);
}
