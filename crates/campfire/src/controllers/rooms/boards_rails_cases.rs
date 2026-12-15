//! Each Rooms::BoardsControllerTest declaration, through real session/CSRF/DB and Cable.
use crate::controllers::presenters::test_support::*;
use campfire_db::{Room, RoomType};
const JZ: i64 = 773523953;
const BOARD: i64 = 699448332;

async fn setup() -> TestApp {
    TestApp::boot_frozen().await.expect("default seed required")
}
async fn fresh(app: &TestApp, creator: i64, ids: &[i64]) -> Room {
    let ids = ids.to_vec();
    app.db()
        .write(move |tx| Room::create_for(tx, RoomType::Board, Some("Launch"), creator, &ids))
        .await
        .unwrap()
}

#[tokio::test]
async fn show_redirects_to_get_general_show() {
    let app = setup().await;
    assert_eq!(
        app.david()
            .classic_page(&format!("/rooms/boards/{BOARD}"))
            .await
            .location(),
        Some(format!("http://campfire.test/rooms/{BOARD}").as_str())
    );
}
#[tokio::test]
async fn non_members_cannot_see_the_board_page() {
    let app = setup().await;
    let board = fresh(&app, DAVID, &[DAVID]).await;
    assert_eq!(
        app.sign_in(JZ)
            .await
            .classic_page(&format!("/rooms/{}", board.id))
            .await
            .location(),
        Some("http://campfire.test/")
    );
}
#[tokio::test]
async fn non_members_cannot_reach_the_board_namespace() {
    let app = setup().await;
    let board = fresh(&app, DAVID, &[DAVID]).await;
    let mut browser = app.sign_in(JZ).await;
    for path in [
        format!("/rooms/boards/{}", board.id),
        format!("/rooms/boards/{}/edit", board.id),
    ] {
        assert_eq!(
            browser.classic_page(&path).await.location(),
            Some("http://campfire.test/")
        );
    }
}
