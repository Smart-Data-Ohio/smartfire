//! Individually executed ports of every directs_controller_test.rb declaration.
use crate::controllers::presenters::test_support::*;
use axum::http::StatusCode;
use campfire_db::{CachedStatements, Room, RoomType};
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
pub(super) async fn pending_destroy(app: &TestApp, id: i64) {
    app.db().read(move|conn| {
        let room=Room::find(conn,id)?;
        assert!(room.deleted_at.is_some()); assert!(room.destroy_enqueued_at.is_some());
        assert!(room.user_ids(conn)?.is_empty());
        let queued:bool=conn.query_row_cached("SELECT EXISTS(SELECT 1 FROM background_jobs WHERE job_class='Room::DestroyJob' AND arguments LIKE ?)",[format!("%{id}%")],|r|r.get(0))?;
        assert!(queued,"the deletion must have a durable job"); Ok(())
    }).await.unwrap();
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
