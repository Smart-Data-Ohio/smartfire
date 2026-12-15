//! The nine previously deferred poll/quote controller behaviors with integrated WS11 invocation.
use crate::controllers::presenters::test_support::*;
use serde_json::Value;

pub(super) async fn app_rows(rows: Value) -> TestApp {
    app_rows_with_job_runner(rows, false).await
}
async fn app_rows_with_job_runner(rows: Value, run_jobs: bool) -> TestApp {
    let app = TestApp::boot_with_test_clock(std::sync::Arc::new(
        campfire_kit::clock::FrozenClock::new(SEED_NOW.parse().unwrap()),
    ))
    .await
    .expect("WS8bm2 requires default seed");
    let app = if run_jobs {
        app
    } else {
        app.without_job_runner().await
    };
    insert_rows(&app, rows).await;
    app
}
pub(super) async fn insert_rows(app: &TestApp, rows: Value) {
    app.db()
        .write(move |tx| {
            for table in [
                "users",
                "rooms",
                "memberships",
                "webhooks",
                "calendar_meeting_caches",
                "events",
                "event_attendances",
                "event_calendar_entries",
                "twitter_posts",
                "channel_threads",
                "github_pull_requests",
                "fizzy_cards",
                "messages",
                "action_text_rich_texts",
                "message_references",
                "polls",
                "poll_options",
                "poll_votes",
                "message_pins",
                "github_pull_request_references",
                "fizzy_card_references",
                "github_pull_request_threads",
                "link_embeds",
                "link_embed_references",
                "event_references",
                "twitter_post_references",
                "saved_items",
                "scheduled_messages",
                "activity_items",
            ] {
                for row in rows[table].as_array().into_iter().flatten() {
                    let row = row.as_object().unwrap();
                    let columns = row
                        .keys()
                        .map(|k| format!("\"{k}\""))
                        .collect::<Vec<_>>()
                        .join(",");
                    let placeholders = vec!["?"; row.len()].join(",");
                    let values = row.values().map(|v| match v {
                        Value::Null => rusqlite::types::Value::Null,
                        Value::Number(n) => rusqlite::types::Value::Integer(n.as_i64().unwrap()),
                        Value::String(s) => rusqlite::types::Value::Text(s.clone()),
                        _ => panic!("SQL value {v}"),
                    });
                    tx.conn().execute(
                        &format!("INSERT INTO {table} ({columns}) VALUES ({placeholders})"),
                        rusqlite::params_from_iter(values),
                    )?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
}
