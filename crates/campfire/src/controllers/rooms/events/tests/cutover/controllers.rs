//! Open assertions from test/controllers/rooms/events_controller_test.rb, in declaration order.
use super::super::*;
use super::support::*;
#[tokio::test]
async fn cutover_events_signed_out_index_redirects_to_sign_in() {
    let app = app().await;
    let mut guest = app.anonymous();
    let reply = guest.get(&index_path()).await;
    assert_eq!(reply.status, StatusCode::FOUND);
    assert_eq!(
        reply.location(),
        Some("http://campfire.test/app/session/new")
    );
}
