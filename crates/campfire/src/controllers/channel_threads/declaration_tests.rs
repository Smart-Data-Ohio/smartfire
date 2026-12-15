//! The remaining ordinary-thread declarations, using actual requests and SQL tracing.
use crate::controllers::presenters::test_support::*;
use axum::http::StatusCode;
use campfire_db::{ChannelThread, NewChannelThread};
use campfire_kit::clock::FrozenClock;
use std::sync::Arc;

async fn app() -> TestApp {
    TestApp::boot_with_test_clock(Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap())))
        .await
        .unwrap()
}

async fn queries(app: &TestApp, path: &str) -> Vec<String> {
    let mut viewer = app.david();
    viewer.authenticity_token().await;
    let log = app.db().capture_read_queries();
    let response = viewer.get(path).await;
    app.db().stop_capturing_read_queries();
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let captured = log.lock().unwrap().clone();
    assert!(!captured.is_empty());
    captured
}

#[tokio::test]
async fn closed_listing_uses_one_thread_query_including_locked_and_stale_without_writes() {
    let app = app().await;
    let ids=app.db().write(|tx| {
        let mut ids=Vec::new();
        for (name,hours,closed,locked) in [("Recent closed",1,true,false),("Locked",2,true,true),("Stale",3,false,false),("Old closed",4,true,false),("Active",0,false,false)] {
            let thread=ChannelThread::create(tx,NewChannelThread {room_id:ALL_TALK,creator_id:JASON,name:Some(name.into()),auto_archive_after_minutes:Some(60),..Default::default()})?;
            let activity=tx.now().since(jiff::SignedDuration::from_hours(-hours));
            tx.conn().execute("UPDATE channel_threads SET last_activity_at=?,closed_at=?,locked_at=? WHERE id=?",(activity,closed.then_some(activity),locked.then_some(activity),thread.id))?;
            ids.push(thread.id);
        }
        Ok(ids)
    }).await.unwrap();
    let path = format!("/rooms/{ALL_TALK}/threads.json?state=closed");
    let captured = queries(&app, &path).await;
    // Count thread-row loads, excluding board unread EXISTS clauses in membership projections.
    let selects = captured
        .iter()
        .filter(|sql| {
            let sql = sql.to_lowercase();
            sql.starts_with("select \"channel_threads\".* from \"channel_threads\"")
                || sql.starts_with("select * from \"channel_threads\"")
                || sql.starts_with("select * from channel_threads")
        })
        .collect::<Vec<_>>();
    assert_eq!(selects.len(), 1, "{selects:#?}");
    let response = app.david().get(&path).await;
    let actual = response.json()["threads"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_i64())
        .collect::<Vec<_>>();
    assert_eq!(actual, ids[..4]);
    let oracle: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../vectors/messaging/thread-declarations.json"
    ))
    .unwrap();
    let expected = oracle["rows"][0]["body"].as_str().unwrap();
    if response.text() != expected {
        rails_mismatch(&response.text(), expected, "closed thread declaration");
    }
    let stale = ids[2];
    assert!(
        app.db()
            .read(move |conn| ChannelThread::find(conn, stale))
            .await
            .unwrap()
            .closed_at
            .is_none()
    );
}
