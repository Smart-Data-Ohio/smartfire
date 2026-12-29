use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use campfire_db::{CalendarEvent, NewCalendarEvent, Timestamp};

mod cutover;

async fn event(app: &TestApp) -> CalendarEvent {
    app.db()
        .write(|tx| {
            CalendarEvent::create(
                tx,
                NewCalendarEvent {
                    room_id: ALL_TALK,
                    organizer_id: DAVID,
                    title: "Controller planning".into(),
                    starts_at: Timestamp::parse_db("2026-03-03 09:00:00"),
                    time_zone: "UTC".into(),
                    recurrence_rule: Some("weekly".into()),
                    recurrence_until: Some("2026-03-17".parse().unwrap()),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn attendance_controller_security_blocks_nonmembers_and_bots() {
    let Some(app) = TestApp::boot().await else {
        return;
    };
    let event = event(&app).await;
    let path = format!(
        "/rooms/{ALL_TALK}/events/{}/attendance?message_id=601",
        event.id
    );
    let mut kevin = app.sign_in(KEVIN).await;
    assert_eq!(
        kevin.classic_page(&path).await.status,
        StatusCode::NOT_FOUND
    );
    let mut bot = app.sign_in(BENDER).await;
    assert_eq!(bot.classic_page(&path).await.status, StatusCode::FORBIDDEN);
    let mut david = app.david();
    let wrong = format!("/rooms/{DIRECT_DAVID_JASON}/events/{}/attendance", event.id);
    assert_eq!(
        david.classic_page(&wrong).await.status,
        StatusCode::NOT_FOUND
    );
    app.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE rooms SET deleted_at=? WHERE id=?",
                rusqlite::params![tx.now(), ALL_TALK],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        david.classic_page(&path).await.status,
        StatusCode::NOT_FOUND
    );
}
#[tokio::test]
async fn attendance_copies_future_responses() {
    let Some(app) = TestApp::boot().await else {
        return;
    };
    let head = event(&app).await;
    let rows = app.db().read(move |c| head.series_events(c)).await.unwrap();
    let path = format!("/api/v1/rooms/{ALL_TALK}/events/{}/attendance", rows[1].id);
    let mut david = app.david();
    let saved = david
        .write(
            Req::new(Method::PUT, &path)
                .json_body(&serde_json::json!({"response":"declined","applyToFuture":true})),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    assert_eq!(
        app.db()
            .read(move |c| rows
                .iter()
                .map(|e| e.response_for(c, Some(DAVID)))
                .collect::<campfire_db::Result<Vec<_>>>())
            .await
            .unwrap(),
        vec![
            Some("going".into()),
            Some("declined".into()),
            Some("declined".into())
        ]
    );
}

#[tokio::test]
async fn event_create_update_cancel_keep_zone_and_calendar_jobs() {
    let Some(app) = TestApp::boot_with_clock_and_env(
        seed_clock(),
        &[("APP_URL", "https://calendar.smartfire.test:8443")],
    )
    .await
    else {
        return;
    };
    let app = app.without_job_runner().await;
    let mut david = app.david();
    let collection = format!("/api/v1/rooms/{ALL_TALK}/events");
    let created = david
        .write(Req::new(Method::POST, &collection).json_body(&serde_json::json!({"title": "From form", "startsAt": "2026-10-05T09:00", "endsAt": "2026-10-05T10:00", "timeZone": "Eastern Time (US & Canada)", "meetLinkRequested": true})))
        .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let id = created.json()["event"]["id"].as_i64().unwrap();
    let path = format!("{collection}/{id}");
    let e = app
        .db()
        .read(move |conn| CalendarEvent::find(conn, id))
        .await
        .unwrap();
    assert_eq!(
        e.starts_at,
        Timestamp::parse_db("2026-10-05 13:00:00").unwrap()
    );
    let (body,jobs)=app.db().read(move|conn|{
        let body=conn.query_row("SELECT body FROM action_text_rich_texts WHERE record_type='Message' AND record_id IN (SELECT message_id FROM event_references WHERE event_id=?)",[id],|r|r.get::<_,String>(0))?;
        let mut s=conn.prepare("SELECT job_class,arguments FROM background_jobs WHERE job_class LIKE 'Calendar::%' ORDER BY id")?;
        let jobs=s.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;Ok((body,jobs))
    }).await.unwrap();
    assert!(body.contains(&format!(
        "https://calendar.smartfire.test:8443/rooms/{ALL_TALK}/events/{id}"
    )));
    assert!(
        jobs.iter()
            .any(|(class, args)| class == "Calendar::MeetLinkJob"
                && serde_json::from_str::<serde_json::Value>(args).unwrap()
                    == serde_json::json!({"event_id":id}))
    );
    assert!(
        jobs.iter()
            .any(|(class, args)| class == "Calendar::SyncEntryJob"
                && serde_json::from_str::<serde_json::Value>(args).unwrap()
                    == serde_json::json!({"event_id":id,"user_id":DAVID}))
    );
    let updated = david
        .write(Req::new(Method::PATCH, &path).json_body(&serde_json::json!({"title": "Updated", "startsAt": "2026-10-05T09:00", "endsAt": "2026-10-05T10:00", "timeZone": "Hawaii"})))
        .await;
    assert_eq!(updated.status, StatusCode::OK);
    let saved = app
        .db()
        .read(move |conn| CalendarEvent::find(conn, id))
        .await
        .unwrap();
    assert_eq!(saved.starts_at, e.starts_at);
    assert_eq!(saved.time_zone, e.time_zone);
    let cancelled = david
        .write(
            Req::new(Method::PATCH, &format!("{path}/cancel"))
                .json_body(&serde_json::json!({"cancelScope":"this_event"})),
        )
        .await;
    assert_eq!(cancelled.status, StatusCode::OK);
    assert_eq!(
        david
            .write(
                Req::new(Method::PATCH, &format!("{path}/cancel"))
                    .json_body(&serde_json::json!({"cancelScope":"this_event"}))
            )
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn event_create_keeps_commit_after_announcement_failure_and_jobs_reject_atomically() {
    let Some(app) = TestApp::boot().await else {
        return;
    };
    app.db()
        .write(|tx| {
tx.conn().execute_batch("CREATE TRIGGER reject_announcement BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'rejected announcement'); END;")?;
            Ok(())
        })
        .await
        .unwrap();
    let create = async |title: &'static str| {
        app.db()
            .write(move |tx| {
                CalendarEvent::create(
                    tx,
                    NewCalendarEvent {
                        room_id: ALL_TALK,
                        organizer_id: DAVID,
                        title: title.into(),
                        starts_at: Timestamp::parse_db("2026-10-05 09:00:00"),
                        time_zone: "UTC".into(),
                        ..Default::default()
                    },
                )
            })
            .await
    };
    let before = app
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM events WHERE room_id=?",
                [ALL_TALK],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(
        create("Committed despite announcement failure")
            .await
            .is_err()
    );
    let (events, attendances, invitations) = app
        .db()
        .read(|conn| {
            let id = conn.query_row(
                "SELECT id FROM events WHERE title='Committed despite announcement failure'",
                [],
                |r| r.get::<_, i64>(0),
            )?;
            Ok((
                conn.query_row(
                    "SELECT COUNT(*) FROM events WHERE room_id=?",
                    [ALL_TALK],
                    |r| r.get::<_, i64>(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM event_attendances WHERE event_id=?",
                    [id],
                    |r| r.get::<_, i64>(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM activity_items WHERE source_type='Event' AND source_id=?",
                    [id],
                    |r| r.get::<_, i64>(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(events, before + 1);
    assert_eq!(attendances, 1);
    assert_eq!(invitations, 1);
    app.db().write(|tx|{tx.conn().execute_batch("CREATE TRIGGER ws14e_reject_calendar_job BEFORE INSERT ON background_jobs WHEN NEW.job_class='Calendar::SyncEntryJob' BEGIN SELECT RAISE(ABORT,'reject durable calendar job'); END;")?;Ok(())}).await.unwrap();
    let error = create("Rolled back durable job").await.unwrap_err();
    assert!(
        error.to_string().contains("reject durable calendar job"),
        "{error}"
    );
    assert_eq!(
        app.db()
            .read(|conn| Ok(conn.query_row(
                "SELECT COUNT(*) FROM events WHERE title='Rolled back durable job'",
                [],
                |r| r.get::<_, i64>(0)
            )?))
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn rescued_not_found_matches_rails_empty_bodies_and_headers() {
    let Some(app) = TestApp::boot().await else {
        return;
    };
    let vectors: serde_json::Value =
        serde_json::from_str(include_str!("http_errors.json")).unwrap();
    for v in vectors.as_array().unwrap() {
        let mut browser = app.sign_in(v["user_id"].as_i64().unwrap()).await;
        let response = browser
            .send(
                Req::new(Method::GET, v["path"].as_str().unwrap())
                    .header("accept", v["accept"].as_str().unwrap())
                    .header("x-requested-with", "XMLHttpRequest"),
            )
            .await;
        assert_eq!(
            response.status.as_u16(),
            v["status"].as_u64().unwrap() as u16
        );
        assert_eq!(
            response.text(),
            v["body"].as_str().unwrap(),
            "{} {}",
            v["path"],
            v["accept"]
        );
        assert_eq!(
            response
                .headers
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap(),
            v["content_type"].as_str().unwrap()
        );
    }
}
