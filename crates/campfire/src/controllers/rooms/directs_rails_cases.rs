//! Individually executed ports of every directs_controller_test.rb declaration.
use crate::controllers::presenters::test_support::*;
use axum::http::StatusCode;
use campfire_db::{Room, RoomType};
const JZ: i64 = 773523953;

async fn setup() -> TestApp {
    TestApp::boot_frozen().await.expect("seed required")
}
pub(super) async fn group(app: &TestApp, ids: &[i64], creator: i64) -> i64 {
    let ids = ids.to_vec();
    app.db()
        .write(move |tx| {
            let room = Room::create(tx, RoomType::Direct, None, creator)?;
            room.grant_to(tx, &ids)?;
            Ok(room.id)
        })
        .await
        .unwrap()
}
fn root(reply: &Reply) {
    assert_eq!(reply.status, StatusCode::FOUND);
    assert_eq!(reply.location(), Some("http://campfire.test/"));
}
#[tokio::test]
async fn a_non_member_cannot_read_the_group() {
    let app = setup().await;
    let id = group(&app, &[JASON, KEVIN, JZ], JASON).await;
    root(&app.david().classic_page(&format!("/rooms/{id}")).await);
}
#[tokio::test]
async fn a_removed_member_loses_access_to_the_group() {
    let app = setup().await;
    let id = group(&app, &[DAVID, JASON, KEVIN], DAVID).await;
    app.db()
        .write(move |tx| Room::find(tx.conn(), id)?.leave_direct(tx, DAVID))
        .await
        .unwrap();
    root(&app.david().classic_page(&format!("/rooms/{id}")).await);
}
