//! The lists `/api/v1` and the retained JSON routes answer a page at a time: following the
//! cursors reaches every row once, and a longer page takes no more reads.

use axum::http::StatusCode;
use campfire_api_types as api;
use serde_json::Value;

use super::api_tests::{app, get, parse, tag};
use crate::controllers::presenters::test_support::{Browser, DAVID, KEVIN, TestApp};

const DESIGNERS: i64 = 654632876;
const FIRST: i64 = 9_100_000;
/// Two pages of a thread or work list, and part of a third.
const THREADS: i64 = 450;
/// Two pages of an event list, and part of a third.
const EVENTS: i64 = 250;

async fn boot() -> TestApp {
    app(true)
        .await
        .expect("frozen seeds required")
        .without_job_runner()
        .await
}

/// `count` tracked threads in Designers, newest first by id, the last tenth private to David. They
/// share their times in threes.
async fn threads(a: &TestApp, count: i64) {
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i+1<?1)
                 INSERT INTO channel_threads(id,room_id,creator_id,name,visibility,work_status,result_markdown,last_activity_at,created_at,updated_at)
                 SELECT ?2-i,?3,?4,'Numbered '||i,CASE WHEN i>=?1*9/10 THEN 'private' ELSE 'public' END,'planned','A long result',
                   datetime('2026-03-01 11:00:00','-'||(i/3)||' minutes'),'2026-02-01 12:00:00',
                   datetime('2026-03-01 11:00:00','-'||(i/3)||' minutes') FROM n",
                [count, FIRST, DESIGNERS, DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// `count` events in Designers, one an hour from `start`.
async fn events(a: &TestApp, first: i64, count: i64, start: &'static str) {
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i+1<?1)
                 INSERT INTO events(id,room_id,organizer_id,title,starts_at,time_zone,created_at,updated_at)
                 SELECT ?2+i,?3,?4,'Numbered '||i,datetime(?5,'+'||i||' hours'),'UTC','2026-02-01 12:00:00','2026-02-01 12:00:00' FROM n",
                (count, first, DESIGNERS, DAVID, start),
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn read<T: serde::de::DeserializeOwned>(browser: &mut Browser<'_>, path: &str) -> T {
    let reply = browser.send(get(path)).await;
    assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
    parse(&reply)
}

/// How many reads one answer takes.
async fn reads(a: &TestApp, browser: &mut Browser<'_>, path: &str) -> usize {
    read::<Value>(browser, path).await;
    let log = a.db().capture_read_queries();
    read::<Value>(browser, path).await;
    a.db().stop_capturing_read_queries();
    log.lock().unwrap().len()
}

fn after(path: &str, cursor: Option<&str>) -> String {
    let join = if path.contains('?') { '&' } else { '?' };
    cursor.map_or_else(
        || path.to_owned(),
        |cursor| format!("{path}{join}before={cursor}"),
    )
}

/// The ids `rows` finds on every page, following the cursor at `next`.
async fn follow(
    browser: &mut Browser<'_>,
    path: &str,
    next: &str,
    rows: impl Fn(&Value) -> Vec<i64>,
    pages: usize,
) -> Vec<i64> {
    let (mut ids, mut cursor, mut read_pages) = (Vec::new(), None::<String>, 0);
    loop {
        let page: Value = read(browser, &after(path, cursor.as_deref())).await;
        ids.extend(rows(&page));
        read_pages += 1;
        match page.pointer(next).and_then(Value::as_str) {
            Some(cursor_) => cursor = Some(cursor_.to_owned()),
            None => break,
        }
    }
    assert_eq!(read_pages, pages, "{path}");
    ids
}

fn numbered(rows: &Value, id: &str) -> Vec<i64> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| row.pointer(id).and_then(Value::as_i64).unwrap())
        .filter(|id| *id > FIRST - THREADS && *id <= FIRST)
        .collect()
}

async fn refused(browser: &mut Browser<'_>, path: &str) {
    let reply = browser.send(get(path)).await;
    assert_eq!(
        (reply.status, tag(&reply)),
        (StatusCode::UNPROCESSABLE_ENTITY, "Validation".into()),
        "{path}"
    );
}

#[tokio::test]
async fn thread_and_work_lists_page_to_every_readable_thread() {
    let a = boot().await;
    threads(&a, THREADS).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let everything: Vec<i64> = (0..THREADS).map(|i| FIRST - i).collect();
    let public = &everything[..THREADS as usize * 9 / 10];
    for (path, id, next) in [
        (
            format!("/api/v1/rooms/{DESIGNERS}/threads?state=all"),
            "/thread/id",
            "/nextCursor",
        ),
        ("/api/v1/work?state=all".into(), "/thread/id", "/nextCursor"),
        (
            format!("/rooms/{DESIGNERS}/threads.json?state=all"),
            "/id",
            "/next_cursor",
        ),
        ("/work.json?state=all".into(), "/id", "/next_cursor"),
    ] {
        let rows = |page: &Value| numbered(&page["threads"], id);
        assert_eq!(follow(&mut david, &path, next, rows, 3).await, everything);
        assert_eq!(follow(&mut kevin, &path, next, rows, 3).await, public);
        let page: Value = read(&mut david, &path).await;
        assert_eq!(page["threads"].as_array().unwrap().len(), 200, "{path}");
        assert!(!page.to_string().contains("A long result"), "{path}");
    }
    refused(
        &mut david,
        &format!("/api/v1/rooms/{DESIGNERS}/threads?before=nope"),
    )
    .await;
    refused(&mut david, "/api/v1/work?before=nope").await;
}

#[tokio::test]
async fn thread_lists_and_the_forward_picker_read_a_long_page_like_a_short_one() {
    let mut counts = Vec::new();
    for size in [10, 200] {
        let a = boot().await;
        threads(&a, size).await;
        let mut kevin = a.sign_in(KEVIN).await;
        let mut reading = Vec::new();
        for path in [
            format!("/api/v1/rooms/{DESIGNERS}/threads?state=all"),
            "/api/v1/work?state=all".to_owned(),
            "/api/v1/forward_destinations".to_owned(),
            format!("/rooms/{DESIGNERS}/threads.json?state=all"),
            "/work.json?state=all".to_owned(),
        ] {
            reading.push(reads(&a, &mut kevin, &path).await);
        }
        counts.push(reading);
    }
    assert_eq!(counts[0], counts[1]);
}

#[tokio::test]
async fn the_forward_picker_pages_and_searches_each_rooms_threads() {
    let a = boot().await;
    threads(&a, THREADS).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let designers = |list: api::ForwardDestinationList| {
        list.destinations
            .into_iter()
            .find(|room| room.room_id == DESIGNERS)
    };
    let every: api::ForwardDestinationList = read(&mut david, "/api/v1/forward_destinations").await;
    assert!(every.destinations.len() > 1);
    let first = designers(every).unwrap();
    assert_eq!(first.threads.len(), 50);
    let last = first.threads[49].id;
    assert!(first.threads.iter().any(|thread| thread.id == FIRST));

    let cursor = first.next_cursor.unwrap();
    let next: api::ForwardDestinationList = read(
        &mut david,
        &format!("/api/v1/forward_destinations?roomId={DESIGNERS}&before={cursor}"),
    )
    .await;
    assert_eq!(next.destinations.len(), 1);
    assert_eq!(next.destinations[0].threads[0].id, last - 1);

    // A thread past every room's first page, by its name in any case.
    let search = "/api/v1/forward_destinations?query=NUMBERED%20399";
    let found: api::ForwardDestinationList = read(&mut david, search).await;
    assert_eq!(found.destinations.len(), 1);
    assert_eq!(found.destinations[0].threads.len(), 1);
    assert_eq!(found.destinations[0].threads[0].id, FIRST - 399);
    let private: api::ForwardDestinationList = read(
        &mut kevin,
        "/api/v1/forward_destinations?query=Numbered%20449",
    )
    .await;
    assert!(private.destinations.is_empty(), "{private:?}");
    // A room its name matches keeps its threads.
    let room: api::ForwardDestinationList =
        read(&mut david, "/api/v1/forward_destinations?query=designers").await;
    assert_eq!(designers(room).unwrap().threads.len(), 50);
    refused(&mut david, "/api/v1/forward_destinations?before=nope").await;
}

#[tokio::test]
async fn event_sections_page_on_their_own_and_count_every_event() {
    let a = boot().await;
    events(&a, FIRST, EVENTS, "2027-01-01 09:00:00").await;
    events(&a, FIRST + 1_000, EVENTS, "2025-01-01 09:00:00").await;
    let mut david = a.sign_in(DAVID).await;
    let path = format!("/api/v1/rooms/{DESIGNERS}/events");
    let list: api::EventList = read(&mut david, &path).await;
    assert_eq!((list.upcoming.len(), list.past.len()), (100, 100));
    assert!(list.totals.upcoming >= EVENTS && list.totals.past >= EVENTS);
    assert!(list.next_cursors.upcoming.is_some() && list.next_cursors.past.is_some());

    for (section, first) in [("upcoming", FIRST), ("past", FIRST + 1_000)] {
        let ids = follow(
            &mut david,
            &format!("{path}?section={section}"),
            &format!("/nextCursors/{section}"),
            |page| {
                for other in ["upcoming", "past", "cancelled"] {
                    let rows = page[other].as_array().unwrap();
                    assert!(other == section || rows.is_empty(), "{other}");
                }
                page[section]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["id"].as_i64().unwrap())
                    .filter(|id| (first..first + EVENTS).contains(id))
                    .collect()
            },
            3,
        )
        .await;
        let mut expected: Vec<i64> = (first..first + EVENTS).collect();
        if section == "past" {
            expected.reverse();
        }
        assert_eq!(ids, expected, "{section}");
    }
    let cursor = list.next_cursors.past.unwrap();
    refused(&mut david, &format!("{path}?before={cursor}")).await;
    refused(&mut david, &format!("{path}?section=soon")).await;
    refused(&mut david, &format!("{path}?section=past&before=nope")).await;
}

#[tokio::test]
async fn the_work_link_picker_pages_to_the_last_upcoming_event() {
    let a = boot().await;
    events(&a, FIRST, EVENTS, "2027-01-01 09:00:00").await;
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE channel_threads SET work_status='planned' WHERE id=1",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let path = "/api/v1/threads/1/work/links/new";
    let ids = follow(
        &mut david,
        path,
        "/nextCursor",
        |page| {
            let rows = page["events"].as_array().unwrap();
            assert!(rows.len() <= 100);
            rows.iter()
                .map(|row| row["id"].as_i64().unwrap())
                .filter(|id| (FIRST..FIRST + EVENTS).contains(id))
                .collect()
        },
        3,
    )
    .await;
    assert_eq!(ids, (FIRST..FIRST + EVENTS).collect::<Vec<_>>());
    refused(&mut david, &format!("{path}?before=nope")).await;
}
