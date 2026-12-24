//! The lists of threads and events: every page together holds each matching row once, in order.
use super::*;
use crate::channel_thread::{RoomThreads, THREADS_PER_PAGE, ThreadCursor, ThreadPage};
use crate::models::calendar_event::{EVENTS_PER_PAGE, EventCursor, EventPage, EventSection};
use crate::{CalendarEvent, ChannelThread, Room, RoomType, ThreadStatus, Timestamp, User};
use rusqlite::params;
use std::collections::HashMap;

const FIRST: i64 = 5_000_000;
const COUNT: i64 = THREADS_PER_PAGE * 2 + 30;

fn frozen() -> TestDb {
    TestDb::with_clock(
        TestClock::frozen_at(Timestamp::parse_db("2026-09-22 12:00:00").unwrap()),
        4,
    )
}

fn room(t: &TestDb, name: &'static str) -> i64 {
    t.write(move |tx| {
        Ok(Room::create_for(
            tx,
            RoomType::Closed,
            Some(name),
            id("david"),
            &[id("david"), id("jz")],
        )?
        .id)
    })
}

/// `count` threads in `room` that share their times in threes, in every state, with a result.
/// Each tenth is private to david.
fn threads(t: &TestDb, room: i64, first: i64, count: i64) {
    t.write(move |tx| {
        tx.conn().execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i+1<?1)
             INSERT INTO channel_threads(id,room_id,creator_id,name,visibility,closed_at,locked_at,work_status,result_markdown,last_activity_at,created_at,updated_at)
             SELECT ?2+i,?3,?4,'Thread '||i,CASE WHEN i%10=9 THEN 'private' ELSE 'public' END,
               CASE WHEN i%4=1 THEN '2026-09-20 12:00:00' END,CASE WHEN i%8 IN (1,2) THEN '2026-09-20 12:00:00' END,
               CASE i%5 WHEN 1 THEN 'planned' WHEN 2 THEN 'done' END,'A long result',
               datetime('2026-09-22 11:00:00','-'||(i/3)||' hours'),'2026-08-01 12:00:00',
               datetime('2026-09-22 11:00:00','-'||(i/3)||' minutes') FROM n",
            params![count, first, room, id("david")],
        )?;
        tx.conn().execute(
            "INSERT INTO thread_memberships(thread_id,user_id,involvement,joined_at,created_at,updated_at) SELECT id,?,'everything',created_at,created_at,created_at FROM channel_threads WHERE room_id=? AND id%2=0 AND visibility='public'",
            [id("jz"), room],
        )?;
        Ok(())
    });
}

/// Follows the cursors to the last page.
fn all_threads(
    page: impl Fn(Option<ThreadCursor>) -> crate::Result<ThreadPage>,
) -> crate::Result<Vec<ChannelThread>> {
    let (mut rows, mut cursor) = (Vec::new(), None);
    loop {
        let next = page(cursor)?;
        assert!(next.threads.len() <= THREADS_PER_PAGE as usize);
        assert!(next.next.is_none() || next.threads.len() == THREADS_PER_PAGE as usize);
        rows.extend(next.threads);
        cursor = next.next;
        if cursor.is_none() {
            return Ok(rows);
        }
    }
}

fn ids(threads: &[ChannelThread]) -> Vec<i64> {
    threads.iter().map(|thread| thread.id).collect()
}

#[test]
fn room_thread_pages_hold_each_readable_thread_once_without_its_result() {
    let t = frozen();
    let room = room(&t, "Many threads");
    threads(&t, room, FIRST, COUNT);
    t.read(|conn| {
        let now = t.now();
        // The rules a loaded thread answers for itself.
        let mut readable = (0..COUNT)
            .filter(|i| i % 10 != 9)
            .map(|i| ChannelThread::find(conn, FIRST + i))
            .collect::<crate::Result<Vec<_>>>()?;
        readable.sort_by_key(|thread| std::cmp::Reverse((thread.last_activity_at, thread.id)));
        for shown in [
            RoomThreads::Active,
            RoomThreads::Closed,
            RoomThreads::Locked,
            RoomThreads::All,
            RoomThreads::Following,
            RoomThreads::Working,
            RoomThreads::Done,
        ] {
            let rows = all_threads(|cursor| {
                ChannelThread::page_for_room(conn, room, id("jz"), shown, now, cursor)
            })?;
            let mut expected = Vec::new();
            for thread in &readable {
                let status = thread.status(conn, now)?;
                let work = thread.work_status.as_deref();
                if match shown {
                    RoomThreads::Active => status == ThreadStatus::Active,
                    RoomThreads::Closed => {
                        status == ThreadStatus::Closed || thread.closed_at.is_some()
                    }
                    RoomThreads::Locked => thread.locked_at.is_some(),
                    RoomThreads::All => true,
                    RoomThreads::Following => thread.id % 2 == 0,
                    RoomThreads::Working => work.is_some_and(|work| work != "done"),
                    RoomThreads::Done => work == Some("done"),
                } {
                    expected.push(thread.id);
                }
            }
            assert!(!expected.is_empty(), "{shown:?}");
            assert_eq!(ids(&rows), expected, "{shown:?}");
            assert!(rows.iter().all(|thread| thread.result_markdown.is_none()));
        }
        Ok(())
    });
}

#[test]
fn work_pages_hold_each_tracked_thread_once_without_its_result() {
    let t = frozen();
    let room = room(&t, "Much work");
    t.write(|tx| {
        tx.conn()
            .execute("UPDATE channel_threads SET work_status=NULL", [])?;
        Ok(())
    });
    threads(&t, room, FIRST, THREADS_PER_PAGE * 6);
    t.read(|conn| {
        let viewer = User::find(conn, id("jz"))?;
        for (state, statuses) in [
            ("all", &["planned", "done"][..]),
            ("open", &["planned"]),
            ("done", &["done"]),
        ] {
            let rows = all_threads(|cursor| {
                ChannelThread::visible_work_threads(conn, &viewer, state, cursor)
            })?;
            let expected = conn
                .prepare("SELECT id FROM channel_threads WHERE room_id=? AND visibility='public' AND work_status IN (SELECT value FROM json_each(?)) ORDER BY updated_at DESC,id DESC")?
                .query_map(params![room, serde_json::json!(statuses).to_string()], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            assert_eq!(ids(&rows), expected, "{state}");
            assert!(rows.iter().all(|thread| thread.result_markdown.is_none()));
        }
        Ok(())
    });
}

#[test]
fn the_forward_picker_takes_a_few_threads_of_each_room_and_searches_all_of_them() {
    let t = frozen();
    let (busy, quiet) = (room(&t, "Busy"), room(&t, "Quiet"));
    threads(&t, busy, FIRST, 400);
    threads(&t, quiet, FIRST + 1000, 3);
    t.write(move |tx| {
        // The oldest unlocked one, far past the first page.
        tx.conn().execute(
            "UPDATE channel_threads SET name='Fête d''été' WHERE id=?",
            [FIRST + 398],
        )?;
        Ok(())
    });
    t.read(|conn| {
        let load = |query, cursor| {
            ChannelThread::forwardable_for_rooms(conn, &[busy, quiet], id("jz"), query, cursor, 50)
        };
        let rooms = load(None, None)?;
        assert_eq!(rooms[&busy].threads.len(), 50);
        // The other two are locked.
        assert_eq!(ids(&rooms[&quiet].threads), [FIRST + 1000]);
        assert_eq!(rooms[&quiet].next, None);
        assert!(
            rooms[&busy]
                .threads
                .iter()
                .all(|thread| thread.result_markdown.is_none())
        );

        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = load(None, cursor)?.remove(&busy).expect("the busy room");
            seen.extend(ids(&page.threads));
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        let mut expected = (0..400)
            .filter(|i| i % 10 != 9 && !matches!(i % 8, 1 | 2))
            .map(|i| (-(i / 3), FIRST + i))
            .collect::<Vec<_>>();
        expected.sort_by_key(|key| std::cmp::Reverse(*key));
        assert_eq!(seen, expected.iter().map(|(_, id)| *id).collect::<Vec<_>>());

        let found = load(Some("été"), None)?;
        assert_eq!(ids(&found[&busy].threads), [FIRST + 398]);
        assert!(!found.contains_key(&quiet));
        assert!(load(Some("%"), None)?.is_empty());
        Ok(())
    });
}

/// `count` events in the room, one each hour from `start`, in pairs that share it. A series has one
/// at each time.
fn events(
    t: &TestDb,
    first: i64,
    count: i64,
    start: &'static str,
    cancelled: bool,
    series: Option<i64>,
) {
    t.write(move |tx| {
        tx.conn().execute(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i+1<?1)
             INSERT INTO events(id,room_id,organizer_id,title,description,starts_at,time_zone,cancelled_at,series_id,recurrence_rule,recurrence_until,created_at,updated_at)
             SELECT ?2+i,?3,?4,'Event '||i,'A long description',datetime(?5,'+'||(CASE WHEN ?7 IS NULL THEN i/2 ELSE i END)||' hours'),'UTC',
               CASE WHEN ?6 THEN '2026-09-01 12:00:00' END,?7,CASE WHEN ?7 IS NOT NULL THEN 'weekly' END,
               CASE WHEN ?7 IS NOT NULL THEN '2027-09-01' END,'2026-09-01 12:00:00','2026-09-01 12:00:00' FROM n",
            params![count, first, id("designers"), id("david"), start, cancelled, series],
        )?;
        Ok(())
    });
}

fn all_events(
    page: impl Fn(Option<EventCursor>) -> crate::Result<EventPage>,
) -> crate::Result<Vec<CalendarEvent>> {
    let (mut rows, mut cursor) = (Vec::new(), None);
    loop {
        let next = page(cursor)?;
        assert!(next.events.len() <= EVENTS_PER_PAGE as usize);
        rows.extend(next.events);
        cursor = next.next;
        if cursor.is_none() {
            return Ok(rows);
        }
    }
}

#[test]
fn event_pages_hold_each_row_once_and_a_series_once() {
    let t = frozen();
    t.write(|tx| {
        tx.conn().execute("DELETE FROM events", [])?;
        Ok(())
    });
    let (upcoming, series, past, cancelled) = (FIRST, FIRST + 1000, FIRST + 2000, FIRST + 3000);
    events(&t, upcoming, 230, "2026-09-23 12:00:00", false, None);
    // Its first two occurrences are over.
    events(&t, series, 8, "2026-09-22 10:00:00", false, Some(77));
    events(&t, past, 130, "2026-08-01 12:00:00", false, None);
    events(&t, cancelled, 110, "2026-09-20 12:00:00", true, None);
    t.read(|conn| {
        let now = t.now();
        let load = |section| {
            let rows = all_events(|cursor| {
                CalendarEvent::page_for_room(conn, id("designers"), section, now, cursor)
            })?;
            assert!(rows.iter().all(|event| event.description.is_none()));
            Ok::<_, crate::Error>(rows.iter().map(|event| event.id).collect::<Vec<_>>())
        };
        let mut expected = vec![series + 2];
        expected.extend((0..230).map(|i| upcoming + i));
        assert_eq!(load(EventSection::Upcoming)?, expected);
        let mut expected = vec![series + 1, series];
        expected.extend((0..130).rev().map(|i| past + i));
        assert_eq!(load(EventSection::Past)?, expected);
        assert_eq!(
            load(EventSection::Cancelled)?,
            (0..110).rev().map(|i| cancelled + i).collect::<Vec<_>>()
        );

        let totals = CalendarEvent::totals_for_room(conn, id("designers"), now)?;
        assert_eq!(
            (totals.upcoming, totals.past, totals.cancelled),
            (231, 132, 110)
        );
        assert_eq!(
            CalendarEvent::remaining_in_series(conn, &[77], now)?,
            HashMap::from([(77, 6)])
        );
        Ok(())
    });
}

#[test]
fn work_link_candidate_pages_skip_linked_events() {
    let t = frozen();
    t.write(|tx| {
        tx.conn().execute("DELETE FROM events", [])?;
        Ok(())
    });
    events(&t, FIRST, 210, "2026-09-23 12:00:00", false, None);
    let thread = channel_thread_test::create_thread(&t, "designers", "david", None, Some("Plan"));
    t.write(move |tx| {
        tx.conn().execute(
            "INSERT INTO work_thread_links(channel_thread_id,event_id,created_by_id,kind,created_at,updated_at) VALUES(?,?,?,'event','2026-09-22 12:00:00','2026-09-22 12:00:00')",
            [thread.id, FIRST + 5, id("david")],
        )?;
        Ok(())
    });
    t.read(|conn| {
        let rows = all_events(|cursor| {
            CalendarEvent::work_link_candidates(conn, id("designers"), thread.id, t.now(), cursor)
        })?;
        assert_eq!(
            rows.iter().map(|event| event.id).collect::<Vec<_>>(),
            (0..210)
                .filter(|i| *i != 5)
                .map(|i| FIRST + i)
                .collect::<Vec<_>>()
        );
        Ok(())
    });
}
