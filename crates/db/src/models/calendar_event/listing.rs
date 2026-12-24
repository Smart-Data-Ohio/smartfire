//! The room's event list and the work-link picker, a page at a time. Both leave out the
//! description, which no list shows.
use std::collections::HashMap;

use super::*;

/// Events one page of a list section or the work-link picker holds.
pub const EVENTS_PER_PAGE: i64 = 100;

/// An event's columns without `description`, which reads as `None` in a listed event.
const LISTED_COLUMNS: &str = "id,room_id,organizer_id,title,NULL AS description,starts_at,ends_at,time_zone,venue_room_id,series_id,recurrence_rule,recurrence_until,meet_link_requested,meet_link,cancelled_at,reminded_at,created_at,updated_at";

/// Not cancelled, and not over at `?2`.
const UPCOMING: &str = "cancelled_at IS NULL AND COALESCE(ends_at,starts_at)>=?2";

/// The sort key of a page's last event: its start and id.
pub type EventCursor = (Timestamp, i64);

#[derive(Debug, Clone, PartialEq)]
pub struct EventPage {
    pub events: Vec<CalendarEvent>,
    /// Where the next page starts; `None` on the last one.
    pub next: Option<EventCursor>,
}

impl EventPage {
    fn new(mut events: Vec<CalendarEvent>) -> Self {
        let more = events.len() > EVENTS_PER_PAGE as usize;
        events.truncate(EVENTS_PER_PAGE as usize);
        let next = events
            .last()
            .filter(|_| more)
            .map(|last| (last.starts_at, last.id));
        Self { events, next }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventSection {
    /// Soonest first, a series once, as its next occurrence.
    Upcoming,
    /// Latest first, as are the cancelled ones.
    Past,
    Cancelled,
}

/// How many rows each section has over all its pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventTotals {
    pub upcoming: i64,
    pub past: i64,
    pub cancelled: i64,
}

impl CalendarEvent {
    pub fn page_for_room(
        conn: &Connection,
        room_id: i64,
        section: EventSection,
        now: Timestamp,
        cursor: Option<EventCursor>,
    ) -> Result<EventPage> {
        let (predicate, ascending) = match section {
            EventSection::Upcoming => (
                format!(
                    "{UPCOMING} AND (series_id IS NULL OR NOT EXISTS (SELECT 1 FROM events sooner WHERE sooner.series_id=events.series_id AND sooner.cancelled_at IS NULL AND COALESCE(sooner.ends_at,sooner.starts_at)>=?2 AND (sooner.starts_at<events.starts_at OR (sooner.starts_at=events.starts_at AND sooner.id<events.id))))"
                ),
                true,
            ),
            EventSection::Past => (
                "cancelled_at IS NULL AND COALESCE(ends_at,starts_at)<?2".into(),
                false,
            ),
            EventSection::Cancelled => ("cancelled_at IS NOT NULL".into(), false),
        };
        page(conn, room_id, now, &predicate, ascending, cursor, None)
    }

    pub fn totals_for_room(conn: &Connection, room_id: i64, now: Timestamp) -> Result<EventTotals> {
        Ok(conn
            .prepare_cached(&format!(
                "SELECT COUNT(CASE WHEN {UPCOMING} AND series_id IS NULL THEN 1 END)+COUNT(DISTINCT CASE WHEN {UPCOMING} THEN series_id END),COUNT(CASE WHEN cancelled_at IS NULL AND COALESCE(ends_at,starts_at)<?2 THEN 1 END),COUNT(cancelled_at) FROM events WHERE room_id=?1"
            ))?
            .query_row(params![room_id, now], |row| {
                Ok(EventTotals {
                    upcoming: row.get(0)?,
                    past: row.get(1)?,
                    cancelled: row.get(2)?,
                })
            })?)
    }

    /// How many occurrences of each series are still to come.
    pub fn remaining_in_series(
        conn: &Connection,
        series_ids: &[i64],
        now: Timestamp,
    ) -> Result<HashMap<i64, i64>> {
        Ok(query_all(
            conn,
            &format!(
                "SELECT series_id,COUNT(*) FROM events WHERE series_id IN (SELECT value FROM json_each(?1)) AND {UPCOMING} GROUP BY series_id"
            ),
            params![serde_json::json!(series_ids).to_string(), now],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
        .into_iter()
        .collect())
    }

    /// Upcoming events of the room that the thread doesn't link to yet, soonest first.
    pub fn work_link_candidates(
        conn: &Connection,
        room_id: i64,
        thread_id: i64,
        now: Timestamp,
        cursor: Option<EventCursor>,
    ) -> Result<EventPage> {
        let predicate = format!(
            "{UPCOMING} AND id NOT IN (SELECT event_id FROM work_thread_links WHERE channel_thread_id=?5 AND event_id IS NOT NULL)"
        );
        page(
            conn,
            room_id,
            now,
            &predicate,
            true,
            cursor,
            Some(thread_id),
        )
    }
}

fn page(
    conn: &Connection,
    room_id: i64,
    now: Timestamp,
    predicate: &str,
    ascending: bool,
    cursor: Option<EventCursor>,
    thread_id: Option<i64>,
) -> Result<EventPage> {
    let (order, past) = if ascending {
        ("ASC", ">")
    } else {
        ("DESC", "<")
    };
    // From the start: a key that sorts before every stored time, or after it.
    let (at, id) = match cursor {
        Some((at, id)) => (at.to_db(), id),
        None if ascending => (String::new(), 0),
        None => ("~".to_owned(), i64::MAX),
    };
    Ok(EventPage::new(query_all(
        conn,
        &format!(
            "SELECT {LISTED_COLUMNS} FROM events WHERE room_id=?1 AND starts_at{past}=?3 AND (starts_at{past}?3 OR id{past}?4) AND {predicate} ORDER BY starts_at {order},id {order} LIMIT ?6"
        ),
        params![room_id, now, at, id, thread_id, EVENTS_PER_PAGE + 1],
        CalendarEvent::from_row,
    )?))
}
