//! Event invitations, activity opens and attendance through the SPA API.
use super::super::*;

use super::support::*;

async fn schedule(app: &TestApp, title: &str, description: Option<&str>, repeating: bool) -> i64 {
    let mut david = app.sign_in(DAVID).await;
    let input = serde_json::json!({"title":title,"description":description,"startsAt":"2026-09-30T15:30","timeZone":"UTC","recurrenceRule":repeating.then_some("weekly"),"recurrenceUntil":repeating.then_some("2026-10-14")});
    let reply = david
        .write(Req::new(Method::POST, &format!("/api/v1{}", index_path())).json_body(&input))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let title = title.to_owned();
    let eid = app
        .db()
        .read(move |c| {
            Ok(
                c.query_row("SELECT MIN(id) FROM events WHERE title=?", [title], |r| {
                    r.get::<_, i64>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(reply.json()["event"]["id"], eid);
    let event = find(app, eid).await;
    assert_eq!(
        event.description.as_deref(),
        Some(description.unwrap_or_default())
    );
    eid
}

async fn inbox_response(app: &TestApp, eid: i64, repeating: bool) {
    let invite = item(app, eid, JASON).await;
    assert_eq!(invite.event_type, "event_invitation");
    let mut jason = app.sign_in(JASON).await;
    let opened = jason
        .write(
            Req::new(
                Method::POST,
                &format!("/api/v1/activity/{}/open", invite.id),
            )
            .json_body(&serde_json::json!({})),
        )
        .await;
    assert_eq!(opened.status, StatusCode::OK, "{}", opened.text());
    let reply = jason
        .write(
            Req::new(Method::PUT, &format!("/api/v1{}/attendance", path(eid)))
                .json_body(&serde_json::json!({"response":"going","applyToFuture":repeating})),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn cutover_interaction_schedule_invitation_inbox_open_and_response() {
    let app = app().await;
    let eid = schedule(&app, "Launch retro", Some("Bring your notes."), false).await;
    inbox_response(&app, eid, false).await;
    assert_eq!(
        app.db()
            .read(move |c| CalendarEvent::find(c, eid)?.response_for(c, Some(JASON)))
            .await
            .unwrap()
            .as_deref(),
        Some("going")
    );
}
#[tokio::test]
async fn cutover_interaction_repeating_schedule_invites_once_and_copies_response() {
    let app = app().await;
    let eid = schedule(&app, "Weekly planning", None, true).await;
    assert_eq!(rows(&app, eid).await.len(), 3);
    assert_eq!(item_rows(&app, eid, JASON, None).await.len(), 1);
    inbox_response(&app, eid, true).await;
    assert_eq!(
        app.db()
            .read(move |c| CalendarEvent::find(c, eid)?
                .series_events(c)?
                .iter()
                .map(|e| e.response_for(c, Some(JASON)))
                .collect::<campfire_db::Result<Vec<_>>>())
            .await
            .unwrap(),
        vec![Some("going".into()); 3]
    );
}
#[tokio::test]
async fn announcement_card_references_the_event_and_attendance_is_saved() {
    let app = app().await;
    let eid = schedule(&app, "Card session", None, false).await;
    let message_id = app.db().read(move |conn| {
        Ok(conn.query_row("SELECT message_id FROM event_references WHERE event_id=? ORDER BY message_id LIMIT 1", [eid], |row| row.get::<_, i64>(0))?)
    }).await.unwrap();
    let mut jason = app.sign_in(JASON).await;
    assert!(message_id > 0);
    let saved = jason
        .write(
            Req::new(Method::PUT, &format!("/api/v1{}/attendance", path(eid)))
                .json_body(&serde_json::json!({"response":"going"})),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    assert_eq!(
        app.db()
            .read(move |c| CalendarEvent::find(c, eid)?.response_for(c, Some(JASON)))
            .await
            .unwrap()
            .as_deref(),
        Some("going")
    );
}
