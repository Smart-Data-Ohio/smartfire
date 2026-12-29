//! PR #176 regressions use the pinned Rails callbacks and real production adapters.
use crate::controllers::presenters::test_support::{BENDER, DAVID, TestApp};
use crate::integrations::{
    net::Network,
    test_support::{FakeResolver, FakeServer, MappingDialer, Route},
};
use serde_json::{Value, json};
use std::sync::Arc;
fn oracle() -> Value {
    serde_json::from_str(include_str!(
        "../../../../../vectors/agents_review_fixes_contract.json"
    ))
    .unwrap()
}
#[tokio::test]
async fn ws11_review_stream_github_failure_precedes_quote_sync() {
    use crate::controllers::presenters::test_support::ALL_TALK;
    use campfire_db::{Message, NewMessage};
    let (app, _dir) = TestApp::boot()
        .await
        .expect("default seed")
        .stop_jobs()
        .await;
    let mid = app
        .db
        .write(|tx| {
            let source = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    body: Some("Quote source".into()),
                    ..Default::default()
                },
            )?;
            let message = Message::create_markdown(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: BENDER,
                    streaming: true,
                    client_message_id: Some("review-stream-reference-order".into()),
                    ..Default::default()
                },
                &format!(
                    "/rooms/{ALL_TALK}/@{} https://github.com/a/b/pull/0",
                    source.id
                ),
            )?;
            Ok(message.id)
        })
        .await
        .unwrap();
    let failed = app
        .db
        .write(move |tx| Message::find(tx.conn(), mid)?.finalize_stream(tx))
        .await;
    assert!(failed.is_err());
    let (streaming, quotes) = app
        .db
        .read(move |conn| {
            Ok((
                Message::find(conn, mid)?.streaming,
                conn.query_row(
                    "SELECT COUNT(*) FROM message_references WHERE message_id=?",
                    [mid],
                    |r| r.get::<_, i64>(0),
                )?,
            ))
        })
        .await
        .unwrap();
    println!("REVIEW stream reference error: streaming={streaming} quote_references={quotes}");
    assert!(!streaming);
    assert_eq!(
        json!(quotes),
        oracle()["results"]["stream_failure"]["quote_references"]
    );
}

#[tokio::test]
async fn ws11_review_real_reference_adapters_run_in_rails_order() {
    use crate::controllers::presenters::test_support::ALL_TALK;
    use campfire_db::callbacks::Phase;
    use campfire_db::{Message, NewMessage};
    let (app, _dir) = TestApp::boot()
        .await
        .expect("default seed")
        .stop_jobs()
        .await;
    let stream=app.db.write(|tx| {
        let source=Message::create(tx,NewMessage{room_id:ALL_TALK,creator_id:DAVID,body:Some("Quote source".into()),..Default::default()})?;
        let stream=Message::create_markdown(tx,NewMessage{room_id:ALL_TALK,creator_id:BENDER,streaming:true,..Default::default()},&format!("/rooms/{ALL_TALK}/@{} https://github.com/ws11/order/pull/42 https://app.fizzy.do/897362094/cards/579 https://x.com/ws11/status/12345 https://example.test/reference-order",source.id))?;
        tx.conn().execute_batch("CREATE TEMP TABLE ws11_reference_order(id INTEGER PRIMARY KEY,phase TEXT NOT NULL)")?;
        for (table,phase) in [("github_pull_request_references","sync_github_pull_request_references"),("fizzy_card_references","sync_fizzy_card_references"),("twitter_post_references","sync_twitter_post_references"),("message_references","sync_message_references"),("link_embed_references","sync_link_embed_references")] {
            tx.conn().execute_batch(&format!("CREATE TEMP TRIGGER ws11_order_{table} AFTER INSERT ON {table} BEGIN INSERT INTO ws11_reference_order(phase) VALUES ('{phase}'); END"))?;
        }
        Ok(stream.id)
    }).await.unwrap();
    app.jobs
        .model_callbacks
        .install(Phase::MessageEventReferences, |tx, _| {
            tx.conn().execute(
                "INSERT INTO ws11_reference_order(phase) VALUES ('sync_event_references')",
                [],
            )?;
            Ok(())
        });
    app.db
        .write(move |tx| Message::find(tx.conn(), stream)?.finalize_stream(tx))
        .await
        .unwrap();
    let order = app
        .db
        .write(|tx| {
            Ok(tx
                .conn()
                .prepare("SELECT phase FROM ws11_reference_order ORDER BY id")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(json!(order), oracle()["results"]["stream_success"]["order"]);
}

#[tokio::test]
async fn ws11_review_stale_batch_is_redacted_by_message_and_poll_readers() {
    use crate::controllers::presenters::test_support::ALL_TALK;
    use campfire_db::models::{
        agent_delivery::{AgentEvent, NewEvent},
        agent_event_polling, agent_payloads,
    };
    use campfire_db::{Message, NewMessage};
    let (github, roots) = FakeServer::start_named_tls_ws15e(
        vec![Route::new("GET", "api.github.com", "/repos/mixed/repo", 200).body("{}")],
        vec!["api.github.com".into()],
    )
    .await;
    let net = Network {
        resolver: Arc::new(FakeResolver::new([(
            "api.github.com",
            vec!["93.184.216.34"],
        )])),
        dialer: Arc::new(MappingDialer {
            public: ["93.184.216.34".parse().unwrap()].into(),
            to: github.addr,
            dialed: Default::default(),
        }),
        tls: crate::net::tls_config(roots),
    };
    let (app, _dir) = TestApp::boot_with_github_network(net)
        .await
        .expect("default seed")
        .stop_jobs()
        .await;
    let (agent, thread) = super::tests::setup(&app.db, app.ar_encryption.clone()).await;
    let (message, event) = app
        .db
        .write(move |tx| {
            tx.conn().execute("DELETE FROM agent_grants", [])?;
            campfire_db::Room::find(tx.conn(), ALL_TALK)?.grant_to(tx, &[BENDER])?;
            let message = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    thread_id: Some(thread),
                    body: Some("Repository context".into()),
                    ..Default::default()
                },
            )?;
            let event = AgentEvent::create(
                tx,
                NewEvent {
                    agent_id: agent,
                    room_id: Some(ALL_TALK),
                    message_id: Some(message.id),
                    event_type: "mention".into(),
                    outcome: Some("delivered".into()),
                    metadata: json!({"thread_id":thread}),
                    ..Default::default()
                },
            )?
            .id;
            Ok((message.id, event))
        })
        .await
        .unwrap();
    let messages = app
        .agent_repositories
        .resolve_messages(&app.db, agent, vec![thread])
        .await
        .unwrap();
    let polling = app
        .agent_repositories
        .resolve_events(&app.db, agent, vec![event])
        .await
        .unwrap();
    assert!(!messages.is_empty() && !polling.is_empty());
    app.db.write(|tx|{tx.conn().execute("UPDATE github_connected_accounts SET disconnected_reason='GitHub rejected the linked token (401)' WHERE user_id=?",[DAVID])?;Ok(())}).await.unwrap();
    app.db
        .read(move |c| {
            let pr = agent_payloads::pull_request_for_message(
                c,
                &Message::find(c, message)?,
                Some(DAVID),
                &messages,
            )?;
            assert!(pr["title"].is_null());
            let polled = agent_event_polling::poll(
                c,
                agent,
                Some(&json!(event - 1)),
                None,
                campfire_db::Timestamp::parse_db("2026-03-02 16:00:00").unwrap(),
                &polling,
                |m| Ok(json!({"id":m.id})),
            )?;
            assert_eq!(polled["events"].as_array().unwrap().len(), 1);
            assert!(polled["events"][0]["pull_request"]["title"].is_null());
            Ok(())
        })
        .await
        .unwrap();
}
