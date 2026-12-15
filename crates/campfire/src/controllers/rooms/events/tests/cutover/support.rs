use super::super::*;
use campfire_db::{ActivityItem, fixtures};
use std::sync::Arc;
pub(super) fn id(label: &str) -> i64 {
    fixtures::identify(label)
}
pub(super) fn path(eid: i64) -> String {
    format!("/rooms/{}/events/{eid}", id("designers"))
}
pub(super) fn index_path() -> String {
    format!("/rooms/{}/events", id("designers"))
}
pub(super) async fn app() -> TestApp {
    let app = TestApp::boot_with_test_clock(Arc::new(campfire_kit::FrozenClock::new(
        "2026-09-22T12:00:00Z".parse().unwrap(),
    )))
    .await
    .expect("pinned default seed")
    .without_job_runner()
    .await;
    app.db()
        .write(|tx| {
            // The parity seed adds rows in non-fixture tables. Clear application
            // tables as Rails' test database does before loading its exact fixtures.
            tx.conn().execute_batch("PRAGMA defer_foreign_keys=ON")?;
            let tables=tx.conn().prepare("SELECT name FROM pragma_table_list WHERE schema='main' AND type='table' AND name NOT LIKE 'sqlite_%' AND name NOT IN ('schema_migrations','ar_internal_metadata')")?.query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for table in tables {tx.conn().execute(&format!("DELETE FROM \"{}\"",table.replace('"',"\"\"")),[])?;}
            fixtures::load(
                tx.conn(),
                &fixtures::reference_dir(),
                &fixtures::Options {
                    now: tx.now(),
                    bcrypt_cost: 4,
                },
            )
        })
        .await
        .unwrap();
    app
}
pub(super) async fn find(app: &TestApp, eid: i64) -> CalendarEvent {
    app.db()
        .read(move |c| CalendarEvent::find(c, eid))
        .await
        .unwrap()
}
pub(super) async fn rows(app: &TestApp, eid: i64) -> Vec<CalendarEvent> {
    app.db()
        .read(move |c| CalendarEvent::find(c, eid)?.series_events(c))
        .await
        .unwrap()
}
pub(super) async fn item(app: &TestApp, eid: i64, user: i64) -> ActivityItem {
    app.db()
        .read(move |c| ActivityItem::find_by_user_and_source(c, user, "Event", eid))
        .await
        .unwrap()
        .unwrap()
}
pub(super) async fn item_rows(
    app: &TestApp,
    head: i64,
    user: i64,
    kind: Option<&str>,
) -> Vec<(i64, String)> {
    let kind = kind.map(str::to_owned);
    app.db().read(move |c|{let mut q=c.prepare("SELECT source_id,event_type FROM activity_items WHERE source_type='Event' AND user_id=? AND source_id IN (SELECT id FROM events WHERE series_id=?) AND (? IS NULL OR event_type=?) ORDER BY source_id")?;Ok(q.query_map(rusqlite::params![user,head,kind,kind],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)}).await.unwrap()
}
