//! The facts a page of the event list shows, loaded once for all its events and venues.
use super::*;
use std::collections::{HashMap, HashSet};

struct Facts {
    organizers: HashMap<i64, User>,
    venues: HashMap<i64, VenueView>,
    counts: HashMap<(i64, String), i64>,
}
impl Facts {
    fn load(conn: &Connection, user: &User, events: &[CalendarEvent]) -> Result<Self> {
        let event_ids: Vec<_> = events.iter().map(|e| e.id).collect();
        let encoded = serde_json::json!(event_ids).to_string();
        let organizer_ids: Vec<_> = events
            .iter()
            .map(|e| e.organizer_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let organizers = User::where_ids(conn, &organizer_ids)?
            .into_iter()
            .map(|u| (u.id, u))
            .collect();
        let venue_ids: Vec<_> = events
            .iter()
            .filter_map(|e| e.venue_room_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let encoded_venues = serde_json::json!(venue_ids).to_string();
        let venue_members:HashSet<i64>=query_all(conn,"SELECT room_id FROM memberships WHERE user_id=? AND room_id IN (SELECT value FROM json_each(?))",rusqlite::params![user.id,encoded_venues],|r|r.get(0))?.into_iter().collect();
        let mut live_names = HashMap::new();
        for (rid, name) in query_all(
            conn,
            "SELECT s.room_id AS live_room_id,u.* FROM streams s JOIN users u ON u.id=s.user_id WHERE s.ended_at IS NULL AND s.room_id IN (SELECT value FROM json_each(?)) ORDER BY s.id",
            [encoded_venues],
            |r| {
                Ok((
                    r.get::<_, i64>("live_room_id")?,
                    User::from_row(r)?.display_name().to_owned(),
                ))
            },
        )? {
            live_names.entry(rid).or_insert(name);
        }
        let venues = Room::for_ids(conn, &venue_ids)?
            .into_iter()
            .map(|v| {
                let stage = v.room_type == campfire_db::RoomType::Stage;
                let member = venue_members.contains(&v.id);
                (
                    v.id,
                    VenueView {
                        id: v.id,
                        name: v.name.unwrap_or_default(),
                        stage,
                        member,
                        live_user: if stage && member {
                            live_names.remove(&v.id)
                        } else {
                            None
                        },
                    },
                )
            })
            .collect();
        let counts = query_all(
            conn,
            "SELECT event_id,response,COUNT(*) FROM event_attendances WHERE event_id IN (SELECT value FROM json_each(?)) GROUP BY event_id,response",
            [&encoded],
            |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)),
        )?
        .into_iter()
        .collect();
        Ok(Self {
            organizers,
            venues,
            counts,
        })
    }
    fn listed(&self, e: &CalendarEvent, remaining: Option<i64>) -> Result<ListedEvent> {
        let venue = e
            .venue_room_id
            .map(|id| {
                self.venues
                    .get(&id)
                    .cloned()
                    .ok_or(campfire_db::Error::RecordNotFound("Room"))
            })
            .transpose()?;
        Ok(ListedEvent {
            card: CardView {
                id: e.id,
                room_id: e.room_id,
                title: e.title.clone(),
                organizer_name: self
                    .organizers
                    .get(&e.organizer_id)
                    .ok_or(campfire_db::Error::RecordNotFound("User"))?
                    .display_name()
                    .to_owned(),
                starts_at: super::calendar_time(e.starts_at),
                ends_at: e.ends_at.map(super::calendar_time),
                time_zone: e.time_zone.clone(),
                series: e.series(),
                cancelled: e.cancelled(),
                venue_name: venue.as_ref().map(|v| v.name.clone()),
                meet_link: e.meet_link.as_deref().and_then(rails_compat::safe_https),
            },
            venue,
            going: *self.counts.get(&(e.id, "going".into())).unwrap_or(&0),
            maybe: *self.counts.get(&(e.id, "maybe".into())).unwrap_or(&0),
            declined: *self.counts.get(&(e.id, "declined".into())).unwrap_or(&0),
            recurrence_label: e.recurrence_rule.as_deref().map(|r| {
                format!(
                    "Repeats {}",
                    campfire_db::models::calendar_event::recurrence::phrase(r)
                )
            }),
            remaining,
        })
    }
}

/// The rows of `events`, in their order. `remaining` holds the occurrences still to come of each
/// series whose row stands for all of it.
pub fn load(
    conn: &Connection,
    user: &User,
    events: &[CalendarEvent],
    remaining: &HashMap<i64, i64>,
) -> Result<Vec<ListedEvent>> {
    let facts = Facts::load(conn, user, events)?;
    events
        .iter()
        .map(|e| {
            let remaining = e.series_id.and_then(|id| remaining.get(&id).copied());
            facts.listed(e, remaining)
        })
        .collect()
}
