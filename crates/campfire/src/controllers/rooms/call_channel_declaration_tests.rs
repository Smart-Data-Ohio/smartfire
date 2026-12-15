//! Remaining request assertions in stages_controller_test.rb and the shared Voice paths.
use super::call_channel_tests::configured;
use crate::controllers::presenters::test_support::{DAVID, TestApp};
use axum::http::StatusCode;
use campfire_db::{Room, RoomType};
const JZ: i64 = 773523953;
async fn fixture(test: &TestApp, kind: RoomType, users: &[i64]) -> Room {
    let users = users.to_vec();
    test.db()
        .write(move |tx| Room::create_for(tx, kind, Some("Town Hall"), DAVID, &users))
        .await
        .unwrap()
}
#[tokio::test]
async fn outsiders_cannot_read_call_channels() {
    for (kind, namespace) in [(RoomType::Stage, "stages"), (RoomType::Voice, "voices")] {
        let Some(test) = TestApp::boot_with_huddle(configured()).await else {
            return;
        };
        let mut browser = test.sign_in(JZ).await;
        let secret = fixture(&test, kind, &[DAVID]).await;
        let secret_id = secret.id;
        test.db()
            .write(move |tx| {
                campfire_db::Message::create(
                    tx,
                    campfire_db::NewMessage {
                        room_id: secret_id,
                        creator_id: DAVID,
                        body: Some("Secret call chat".into()),
                        ..Default::default()
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
        for path in [
            format!("/rooms/{secret_id}"),
            format!("/rooms/{namespace}/{secret_id}"),
            format!("/rooms/{namespace}/{secret_id}/edit"),
        ] {
            let response = browser.classic_page(&path).await;
            assert_eq!(
                response.status,
                StatusCode::FOUND,
                "{path}: {}",
                response.text()
            );
            assert_eq!(response.location(), Some("http://campfire.test/"));
        }
        let response = browser
            .classic_page(&format!("/rooms/{secret_id}/messages"))
            .await;
        assert_eq!(response.status, StatusCode::NOT_FOUND);
    }
}
