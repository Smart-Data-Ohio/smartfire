//! REST and MCP board creation must reach the recipient's sync socket.
use super::presenters::test_support::JASON;
use super::spa::api_tests::{Sync, serve};
use campfire_api_types::SyncPayload;

#[tokio::test]
async fn ws12_agent_board_creation_reaches_sync_over_both_transports() {
    let corpus = crate::controllers::presenters::test_support::repo_json(
        "vectors/agent_work_writes_http.json",
    );
    for name in ["rest_create_queries_5", "mcp_create_queries_5"] {
        let case = corpus["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap();
        let app = super::agent_reads_tests::prepare(case).await;

        let (address, server) = serve(&app).await;
        let viewer = app.sign_in(JASON).await;
        let mut socket = Sync::connect(address, &viewer.cookie_header(), &[]).await;
        socket.welcome().await;
        let reply = app
            .anonymous()
            .send(super::agent_reads_tests::request(case))
            .await;
        assert_eq!(
            reply.status.as_u16(),
            case["status"].as_u64().unwrap() as u16
        );

        socket.until(|event|matches!(&event.payload,SyncPayload::RoomUnread(row) if row.room_id==486777696), |_|false).await;
        server.abort();
    }
}
