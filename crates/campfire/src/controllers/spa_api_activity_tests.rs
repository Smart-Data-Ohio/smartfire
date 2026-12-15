//! The S3 inbox, saved and scheduled endpoints on `/api/v1` (`campfire_api::activity`,
//! `message_actions` saved, `composer` scheduled): each answers in the contract's shape, pages
//! by cursor, and publishes its JSON twin (`activity.item`, `activity.removed`,
//! `scheduled.changed`, `scheduled.removed`, `saved.changed`) on the owner's `user` topic.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use serde_json::json;

use super::api_tests::{BOOSTED, Sync, app, get, json_body, parse, serve, tag};
use crate::controllers::presenters::test_support::{DAVID, JASON, KEVIN, Req, TestApp};

const DESIGNERS: i64 = 654632876;
const THREAD: i64 = 1;
/// Jason's reply in Designers' thread 1.
const JASONS_REPLY: i64 = 935962046;
const ROOT_MESSAGE: i64 = 935962057;
const LATER: &str = "2030-01-01T09:00:00Z";

/// Inserts an inbox item, answering its id.
async fn item(
    a: &TestApp,
    user_id: i64,
    source: (&'static str, i64),
    event_type: &'static str,
    age_seconds: i64,
) -> i64 {
    let at =
        campfire_db::Timestamp::from_second(a.booted.app.db.env().now().as_second() - age_seconds);
    a.db()
        .write(move |tx| {
            Ok(tx.conn().query_row(
                "INSERT INTO activity_items (user_id, source_type, source_id, event_type, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
                rusqlite::params![user_id, source.0, source.1, event_type, at, at],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

fn validation_fields(reply: &crate::controllers::presenters::test_support::Reply) -> Vec<String> {
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    let api::ApiError::Validation { fields, .. } = parse::<api::ApiErrorResponse>(reply).error
    else {
        panic!("{}", reply.text())
    };
    fields.into_keys().collect()
}

fn activity_item(id: i64) -> impl Fn(&api::SyncEvent) -> bool {
    move |event| matches!(&event.payload, api::SyncPayload::ActivityItem(changed) if changed.item.as_ref().unwrap().id == id)
}

#[tokio::test]
async fn the_inbox_lists_changes_and_publishes_items() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let before: api::ActivityUnreadCount =
        parse(&david.send(get("/api/v1/activity/unread_count")).await);

    let mention = item(&a, DAVID, ("Message", JASONS_REPLY), "mention", 60).await;
    let reply = item(&a, DAVID, ("Message", ROOT_MESSAGE), "reply", 30).await;
    let kevins = item(&a, KEVIN, ("Message", BOOSTED), "mention", 30).await;

    let response = david.send(get("/api/v1/activity")).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(response.header("cache-control"), Some("no-store"));
    let list: api::ActivityList = parse(&response);
    assert_eq!(list.unread_count, before.unread_count + 2);
    assert_eq!(list.next_cursor, None);
    // Newest first, unread only by default.
    let ids = list.items.iter().map(|item| item.id).collect::<Vec<_>>();
    let (at_reply, at_mention) = (
        ids.iter().position(|id| *id == reply).unwrap(),
        ids.iter().position(|id| *id == mention).unwrap(),
    );
    assert!(at_reply < at_mention, "{ids:?}");
    assert!(!ids.contains(&kevins));
    let listed = &list.items[at_mention];
    assert_eq!(
        (listed.event_type, listed.state, listed.read_at.as_deref()),
        (
            api::ActivityEventType::Mention,
            api::ActivityState::Unread,
            None
        )
    );
    let source = &listed.source;
    assert_eq!(
        (
            source.source_type,
            source.source_id,
            source.room_id,
            source.thread_id,
            source.message_id,
            source.creator_id
        ),
        (
            api::ActivitySourceType::Message,
            JASONS_REPLY,
            Some(DESIGNERS),
            Some(THREAD),
            Some(JASONS_REPLY),
            Some(JASON)
        )
    );
    assert!(source.title.starts_with("Designers"), "{source:?}");
    assert!(
        !source.body.is_empty() && !source.path.is_empty(),
        "{source:?}"
    );
    assert!(list.users.iter().any(|user| user.id == JASON));

    // The tabs filter by type.
    let mentions: api::ActivityList =
        parse(&david.send(get("/api/v1/activity?type=mentions")).await);
    assert!(mentions.items.iter().any(|item| item.id == mention));
    let events: api::ActivityList = parse(&david.send(get("/api/v1/activity?type=events")).await);
    assert!(
        events
            .items
            .iter()
            .all(|item| item.id != mention && item.id != reply)
    );

    // Reading answers the item and the count, and tells the other tabs.
    let path = format!("/api/v1/activity/{mention}");
    let response = david
        .write(json_body(Method::PATCH, &path, &json!({"action": "read"})))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let changed: api::ActivityItemChanged = parse(&response);
    assert_eq!(
        changed.item.as_ref().unwrap().state,
        api::ActivityState::Read
    );
    assert!(changed.item.as_ref().unwrap().read_at.is_some());
    assert_eq!(changed.unread_count, before.unread_count + 1);
    let event = sync.until(activity_item(mention), |_| false).await;
    assert_eq!(event.topic, "user");
    let api::SyncPayload::ActivityItem(published) = &event.payload else {
        panic!("activity item event required")
    };
    let published_at: jiff::Timestamp = published.evaluated_at.parse().unwrap();
    assert!(published_at <= a.booted.app.db.env().now().jiff());
    let mut expected = changed.clone();
    expected.evaluated_at = published.evaluated_at.clone();
    assert_eq!(event.payload, api::SyncPayload::ActivityItem(expected));
    let read: api::ActivityList = parse(&david.send(get("/api/v1/activity?status=read")).await);
    assert!(read.items.iter().any(|item| item.id == mention));

    for (action, state) in [
        ("handled", api::ActivityState::Handled),
        ("unhandled", api::ActivityState::Read),
        ("unread", api::ActivityState::Unread),
    ] {
        let changed: api::ActivityItemChanged = parse(
            &david
                .write(json_body(Method::PATCH, &path, &json!({"action": action})))
                .await,
        );
        assert_eq!(changed.item.as_ref().unwrap().state, state, "{action}");
        let event = sync.until(activity_item(mention), |_| false).await;
        let api::SyncPayload::ActivityItem(published) = event.payload else {
            unreachable!()
        };
        assert_eq!(published.item.as_ref().unwrap().state, state, "{action}");
    }

    // Opening marks it read, never handled.
    let response = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/activity/{reply}/open"),
            &json!({}),
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let opened: api::ActivityItemChanged = parse(&response);
    assert_eq!(
        opened.item.as_ref().unwrap().state,
        api::ActivityState::Read
    );
    let count: api::ActivityUnreadCount =
        parse(&david.send(get("/api/v1/activity/unread_count")).await);
    assert_eq!(count.unread_count, before.unread_count + 1);

    // Someone else's item, or none, is a 404; an unknown action or a bad cursor a 422.
    for path in [
        format!("/api/v1/activity/{kevins}"),
        "/api/v1/activity/999999999".into(),
    ] {
        let response = david
            .write(json_body(Method::PATCH, &path, &json!({"action": "read"})))
            .await;
        assert_eq!(response.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(tag(&response), "NotFound");
    }
    let response = kevin
        .write(json_body(
            Method::POST,
            &format!("/api/v1/activity/{mention}/open"),
            &json!({}),
        ))
        .await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);
    let response = david
        .write(json_body(
            Method::PATCH,
            &path,
            &json!({"action": "archive"}),
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        response.text()
    );
    let response = david
        .send(get("/api/v1/activity?before=not-a-cursor"))
        .await;
    assert_eq!(validation_fields(&response), ["before"]);
    server.abort();
}

#[tokio::test]
async fn activity_count_persists_in_both_uis_across_fresh_sessions() {
    let a = app(true)
        .await
        .expect("activity count test requires the default seed");
    a.db()
        .write(|tx| {
            tx.conn()
                .execute("DELETE FROM activity_items WHERE user_id=?", [DAVID])?;
            Ok(())
        })
        .await
        .unwrap();
    let read = item(&a, DAVID, ("Message", JASONS_REPLY), "mention", 60).await;
    let handled = item(&a, DAVID, ("Message", ROOT_MESSAGE), "reply", 30).await;
    let mut david = a.sign_in(DAVID).await;
    let count: api::ActivityUnreadCount =
        parse(&david.send(get("/api/v1/activity/unread_count")).await);
    assert_eq!(count.unread_count, 2);

    // SPA "Mark handled" and classic "Mark read" must clear the same persisted count.
    let changed: api::ActivityItemChanged = parse(
        &david
            .write(json_body(
                Method::PATCH,
                &format!("/api/v1/activity/{handled}"),
                &json!({"action": "handled"}),
            ))
            .await,
    );
    assert_eq!(changed.unread_count, 1);
    assert_eq!(changed.unread_revision, count.unread_revision + 1);
    assert!(
        changed.item.as_ref().unwrap().read_at.is_some()
            && changed.item.as_ref().unwrap().handled_at.is_some()
    );
    let response = david
        .write(
            Req::new(Method::PATCH, &format!("/activity/{read}/read"))
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());

    let mut reopened = a.sign_in(DAVID).await;
    let final_count: api::ActivityUnreadCount =
        parse(&reopened.send(get("/api/v1/activity/unread_count")).await);
    assert_eq!(final_count.unread_count, 0);
    assert_eq!(final_count.unread_revision, changed.unread_revision + 1);
    for path in ["/api/v1/activity/unread_count", "/activity/unread_count"] {
        let response = reopened.send(get(path)).await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        assert_eq!(response.header("cache-control"), Some("no-store"));
        let count = serde_json::from_slice::<serde_json::Value>(&response.body).unwrap();
        assert_eq!(
            count
                .get("unreadCount")
                .or_else(|| count.get("unread_count")),
            Some(&json!(0)),
            "{path}"
        );
    }
    let page: api::ActivityList = parse(&reopened.send(get("/api/v1/activity")).await);
    assert!(page.items.is_empty());
    assert_eq!(page.unread_count, 0);
    assert_eq!(page.unread_revision, final_count.unread_revision);
}

#[tokio::test]
async fn the_inbox_pages_by_cursor() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let now = a.booted.app.db.env().now();
    // 130 dropped scheduled messages, each with its inbox item, some sharing a time.
    a.db()
        .write(move |tx| {
            for n in 0..130_i64 {
                let at = campfire_db::Timestamp::from_second(now.as_second() - 1_000 + n / 3);
                let id: i64 = tx.conn().query_row(
                    "INSERT INTO scheduled_messages (user_id, room_id, markdown_source, send_at, dropped_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
                    rusqlite::params![DAVID, DESIGNERS, format!("Dropped {n}"), at, at, at, at],
                    |row| row.get(0),
                )?;
                tx.conn().execute(
                    "INSERT INTO activity_items (user_id, source_type, source_id, event_type, created_at, updated_at) VALUES (?, 'ScheduledMessage', ?, 'scheduled_message_dropped', ?, ?)",
                    rusqlite::params![DAVID, id, at, at],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let path = match &cursor {
            Some(before) => format!("/api/v1/activity?before={before}"),
            None => "/api/v1/activity".into(),
        };
        let reply = david.send(get(&path)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let page: api::ActivityList = parse(&reply);
        assert!(page.items.len() <= 100);
        assert!(page.next_cursor.is_none() || page.items.len() == 100);
        seen.extend(page.items);
        pages += 1;
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let keys = seen
        .iter()
        .map(|item| (item.updated_at.clone(), item.id))
        .collect::<Vec<_>>();
    let mut sorted = keys.clone();
    sorted.sort();
    sorted.reverse();
    sorted.dedup();
    assert_eq!(keys, sorted, "in order, each once");
    assert!(seen.len() >= 130 && pages == 2, "{} in {pages}", seen.len());
    let dropped = seen
        .iter()
        .find(|item| item.event_type == api::ActivityEventType::ScheduledMessageDropped)
        .unwrap();
    assert_eq!(
        (
            dropped.source.source_type,
            dropped.source.room_id,
            dropped.source.creator_id
        ),
        (
            api::ActivitySourceType::ScheduledMessage,
            Some(DESIGNERS),
            Some(DAVID)
        )
    );
}

#[tokio::test]
async fn a_dropped_scheduled_message_keeps_its_spoilers_out_of_the_inbox() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let now = a.booted.app.db.env().now();
    a.db()
        .write(move |tx| {
            for (source, reason) in [("see ||SECRET one|| later", Some("its room was deleted")), ("||SECRET two|| soon", None)] {
                let id: i64 = tx.conn().query_row(
                    "INSERT INTO scheduled_messages (user_id, room_id, markdown_source, send_at, dropped_at, drop_reason, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
                    rusqlite::params![DAVID, DESIGNERS, source, now, now, reason, now, now],
                    |row| row.get(0),
                )?;
                tx.conn().execute(
                    "INSERT INTO activity_items (user_id, source_type, source_id, event_type, created_at, updated_at) VALUES (?, 'ScheduledMessage', ?, 'scheduled_message_dropped', ?, ?)",
                    rusqlite::params![DAVID, id, now, now],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let page: api::ActivityList = parse(&david.send(get("/api/v1/activity")).await);
    let mut bodies = page
        .items
        .iter()
        .filter(|item| item.event_type == api::ActivityEventType::ScheduledMessageDropped)
        .map(|item| item.source.body.clone())
        .collect::<Vec<_>>();
    bodies.sort();
    assert_eq!(
        bodies,
        [
            "You no longer have access to this room, so your scheduled message was not sent: spoiler soon",
            "Your scheduled message was not sent (its room was deleted): see spoiler later",
        ]
    );
}

#[tokio::test]
async fn saved_items_list_page_change_and_drop_their_reminders() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;

    let mut saved = Vec::new();
    for message_id in [JASONS_REPLY, ROOT_MESSAGE, BOOSTED] {
        let reply = david
            .write(json_body(
                Method::POST,
                "/api/v1/saved",
                &json!({"messageId": message_id, "remindAt": null}),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
        saved.push(parse::<api::SavedItem>(&reply));
    }
    let response = david.send(get("/api/v1/saved")).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let list: api::SavedItemList = parse(&response);
    assert_eq!(list.next_cursor, None);
    // Newest saved first, with each message, its creator and its conversation.
    let ids = list.items.iter().map(|item| item.id).collect::<Vec<_>>();
    assert_eq!(ids[..3], [saved[2].id, saved[1].id, saved[0].id]);
    assert_eq!(list.messages.len(), list.items.len());
    let reply_message = list.messages.iter().find(|m| m.id == JASONS_REPLY).unwrap();
    assert!(
        list.users
            .iter()
            .any(|user| user.id == reply_message.creator_id)
    );
    assert!(list.conversations.iter().any(|name| {
        (name.room_id, name.thread_id) == (DESIGNERS, Some(THREAD))
            && name.thread_name.as_deref() == Some("Launch review")
    }));
    let kevins: api::SavedItemList = parse(&kevin.send(get("/api/v1/saved")).await);
    assert!(kevins.items.iter().all(|item| !ids.contains(&item.id)));

    // Marking one done answers it, moves it between the filters and tells the other tabs.
    let one = format!("/api/v1/saved/{}", saved[1].id);
    let response = david
        .write(json_body(Method::PATCH, &one, &json!({"status": "done"})))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let done: api::SavedItem = parse(&response);
    assert_eq!(
        (done.id, done.status),
        (saved[1].id, api::SavedStatus::Done)
    );
    let event = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::SavedChanged(changed) if changed.item.as_ref().is_some_and(|item| item.status == api::SavedStatus::Done)),
            |_| false,
        )
        .await;
    assert_eq!(event.topic, "user");
    let done_list: api::SavedItemList = parse(&david.send(get("/api/v1/saved?status=done")).await);
    // The seed's own done item is listed too.
    assert!(done_list.items.iter().any(|item| item.id == saved[1].id));
    assert!(
        done_list
            .items
            .iter()
            .all(|item| item.status == api::SavedStatus::Done)
    );
    let open: api::SavedItemList =
        parse(&david.send(get("/api/v1/saved?status=in_progress")).await);
    assert!(open.items.iter().all(|item| item.id != saved[1].id));
    let all: api::SavedItemList = parse(&david.send(get("/api/v1/saved?status=whatever")).await);
    assert_eq!(all.items.len(), list.items.len());
    let response = kevin
        .write(json_body(Method::PATCH, &one, &json!({"status": "done"})))
        .await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);
    let response = david
        .write(json_body(
            Method::PATCH,
            &one,
            &json!({"status": "archived"}),
        ))
        .await;
    assert_eq!(
        response.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        response.text()
    );
    let response = david.send(get("/api/v1/saved?before=garbage")).await;
    assert_eq!(validation_fields(&response), ["before"]);

    // Unsaving one whose reminder fired removes its inbox item: `activity.removed`.
    let reminder = item(&a, DAVID, ("SavedItem", saved[0].id), "message_reminder", 5).await;
    let reply = david
        .write(
            Req::new(Method::DELETE, &format!("/api/v1/saved/{}", saved[0].id))
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    let event = sync
        .until(
            |event| matches!(event.payload, api::SyncPayload::ActivityRemoved(_)),
            |_| false,
        )
        .await;
    let api::SyncPayload::ActivityRemoved(removed) = event.payload else {
        unreachable!()
    };
    let count: api::ActivityUnreadCount =
        parse(&david.send(get("/api/v1/activity/unread_count")).await);
    let removed_at: jiff::Timestamp = removed.evaluated_at.parse().unwrap();
    let counted_at: jiff::Timestamp = count.evaluated_at.parse().unwrap();
    assert!(removed_at <= counted_at);
    assert_eq!(
        removed,
        api::ActivityItemRemoved {
            id: reminder,
            additional_ids: None,
            unread_count: count.unread_count,
            unread_revision: count.unread_revision,
            evaluated_at: removed.evaluated_at.clone(),
        }
    );
    server.abort();
}

#[tokio::test]
async fn saved_items_page_by_cursor() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let now = a.booted.app.db.env().now();
    // 120 saves, some sharing a time, of new messages in Designers.
    a.db()
        .write(move |tx| {
            for n in 0..120_i64 {
                let at = campfire_db::Timestamp::from_second(now.as_second() - 1_000 + n / 3);
                let message_id: i64 = tx.conn().query_row(
                    "INSERT INTO messages (room_id, creator_id, client_message_id, markdown_source, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
                    rusqlite::params![DESIGNERS, JASON, format!("paged-{n}"), format!("Paged {n}"), at, at],
                    |row| row.get(0),
                )?;
                tx.conn().execute(
                    "INSERT INTO saved_items (user_id, message_id, status, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
                    rusqlite::params![DAVID, message_id, if n % 2 == 0 { "in_progress" } else { "done" }, at, at],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    for status in ["all", "done"] {
        let mut seen = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let path = match &cursor {
                Some(before) => format!("/api/v1/saved?status={status}&before={before}"),
                None => format!("/api/v1/saved?status={status}"),
            };
            let reply = david.send(get(&path)).await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
            let page: api::SavedItemList = parse(&reply);
            assert!(page.items.len() <= 50);
            assert!(page.next_cursor.is_none() || page.items.len() == 50);
            assert_eq!(page.messages.len(), page.items.len());
            seen.extend(page.items);
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let ids = seen.iter().map(|item| item.id).collect::<Vec<_>>();
        let mut unique = ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "{status}: each once");
        if status == "done" {
            // The 60 and the seed's own done item.
            assert_eq!(ids.len(), 61);
            assert!(
                seen.iter()
                    .all(|item| item.status == api::SavedStatus::Done)
            );
        } else {
            assert!(ids.len() >= 120);
        }
    }
}

#[tokio::test]
async fn scheduled_messages_tell_the_other_tabs() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let scheduled_changed = |id: i64, state: api::ScheduledMessageState| {
        move |event: &api::SyncEvent| matches!(&event.payload, api::SyncPayload::ScheduledChanged(row) if row.id == id && row.state == state)
    };
    let path = format!("/api/v1/rooms/{DESIGNERS}/scheduled_messages");
    let body = json!({"markdownSource": "Later", "sendAt": LATER});

    let row: api::ScheduledMessage =
        parse(&david.write(json_body(Method::POST, &path, &body)).await);
    let event = sync
        .until(
            scheduled_changed(row.id, api::ScheduledMessageState::Pending),
            |_| false,
        )
        .await;
    assert_eq!(event.topic, "user");
    assert_eq!(
        event.payload,
        api::SyncPayload::ScheduledChanged(row.clone())
    );

    let one = format!("/api/v1/scheduled_messages/{}", row.id);
    let changed: api::ScheduledMessage = parse(
        &david
            .write(json_body(
                Method::PATCH,
                &one,
                &json!({"markdownSource": "Later, all"}),
            ))
            .await,
    );
    let event = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::ScheduledChanged(row) if row.markdown_source == "Later, all"),
            |_| false,
        )
        .await;
    assert_eq!(event.payload, api::SyncPayload::ScheduledChanged(changed));

    let reply = david
        .write(json_body(Method::DELETE, &one, &json!({})))
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let event = sync
        .until(
            |event| matches!(event.payload, api::SyncPayload::ScheduledRemoved(_)),
            |_| false,
        )
        .await;
    assert_eq!(
        event.payload,
        api::SyncPayload::ScheduledRemoved(api::ScheduledMessageRemoved {
            id: row.id,
            room_id: DESIGNERS
        })
    );

    // Sending now publishes the sent row.
    let row: api::ScheduledMessage =
        parse(&david.write(json_body(Method::POST, &path, &body)).await);
    let reply = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/scheduled_messages/{}/send_now", row.id),
            &json!({}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let sent: api::ScheduledMessage = parse(&reply);
    let event = sync
        .until(
            scheduled_changed(row.id, api::ScheduledMessageState::Sent),
            |_| false,
        )
        .await;
    assert_eq!(event.payload, api::SyncPayload::ScheduledChanged(sent));

    // One dropped for lost access: the bare reason as the 422's message, the dropped row and
    // its inbox item.
    let row: api::ScheduledMessage =
        parse(&david.write(json_body(Method::POST, &path, &body)).await);
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "DELETE FROM memberships WHERE room_id = ? AND user_id = ?",
                [DESIGNERS, DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let reply = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/scheduled_messages/{}/send_now", row.id),
            &json!({}),
        ))
        .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    let api::ApiError::Validation { message, fields } =
        parse::<api::ApiErrorResponse>(&reply).error
    else {
        panic!("{}", reply.text())
    };
    assert_eq!((message.as_str(), fields.len()), ("channel access lost", 0));
    // The two twins are read afresh by separate deferred jobs, so either may come first.
    let dropped_row = scheduled_changed(row.id, api::ScheduledMessageState::Dropped);
    let dropped_item = |event: &api::SyncEvent| matches!(&event.payload, api::SyncPayload::ActivityItem(changed) if changed.item.as_ref().unwrap().event_type == api::ActivityEventType::ScheduledMessageDropped);
    let (mut row_seen, mut item) = (false, None);
    while !row_seen || item.is_none() {
        let event = sync
            .until(|event| dropped_row(event) || dropped_item(event), |_| false)
            .await;
        match event.payload {
            api::SyncPayload::ActivityItem(changed) => item = Some(changed),
            _ => row_seen = true,
        }
    }
    assert_eq!(item.unwrap().item.unwrap().source.source_id, row.id);
    server.abort();
}

const ALL_PETS: i64 = super::api_tests::ALL_PETS;
const HQ: i64 = crate::controllers::presenters::test_support::HQ;

fn activity_removed(id: i64) -> impl Fn(&api::SyncEvent) -> bool {
    move |event| matches!(&event.payload, api::SyncPayload::ActivityRemoved(removed) if removed.id == id)
}

async fn post_in(
    b: &mut crate::controllers::presenters::test_support::Browser<'_>,
    room_id: i64,
    client_id: &str,
    source: &str,
) -> api::MessageDTO {
    let body = json!({"clientMessageId": format!("0199b3c4-1b-{client_id}"), "markdownSource": source, "replyToMessageId": null, "replyNotifyAuthor": null});
    let reply = b
        .write(json_body(
            Method::POST,
            &format!("/api/v1/rooms/{room_id}/messages"),
            &body,
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    parse(&reply)
}

async fn message_activity(
    a: &TestApp,
    user_id: i64,
    message_id: i64,
) -> Option<campfire_db::ActivityItem> {
    a.db()
        .read(move |conn| {
            campfire_db::ActivityItem::find_by_user_and_source(conn, user_id, "Message", message_id)
        })
        .await
        .unwrap()
}

async fn mention_count_change(sync: &mut Sync, item_id: i64, removed: bool, count: i64) {
    let (mut activity_seen, mut row_seen) = (false, false);
    while !(activity_seen && row_seen) {
        let event = sync
            .until(
                |event| match &event.payload {
                    api::SyncPayload::ActivityRemoved(item) => removed && item.id == item_id,
                    api::SyncPayload::ActivityItem(changed) => {
                        !removed && changed.item.as_ref().unwrap().id == item_id
                    }
                    api::SyncPayload::SidebarRowUpserted(row) => {
                        row.room.id == DESIGNERS && row.mention_count == count
                    }
                    _ => false,
                },
                |_| false,
            )
            .await;
        match event.payload {
            api::SyncPayload::ActivityRemoved(item) => {
                assert_eq!(item.unread_count, count);
                activity_seen = true;
            }
            api::SyncPayload::ActivityItem(changed) => {
                assert_eq!(changed.unread_count, count);
                activity_seen = true;
            }
            api::SyncPayload::SidebarRowUpserted(row) => {
                if removed {
                    assert_eq!(row.notification_count, 0);
                }
                row_seen = true;
            }
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn mention_edits_remove_activity_and_live_counts() {
    for token in [format!("<@{DAVID}>"), "@[David]".into()] {
        let Some(a) = app(true).await else { return };
        quiet_designers(&a, "mentions").await;
        let mut david = a.sign_in(DAVID).await;
        let mut kevin = a.sign_in(KEVIN).await;
        let message = post_in(
            &mut kevin,
            DESIGNERS,
            "remove-mention",
            &format!("Hello {token}"),
        )
        .await;
        let item = message_activity(&a, DAVID, message.id).await.unwrap();
        assert_eq!(item.event_type, "mention");
        let row = designers_row(&mut david).await;
        assert_eq!((row.mention_count, row.notification_count), (1, 1));

        let (addr, server) = serve(&a).await;
        let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
        sync.welcome().await;
        let reply = kevin
            .write(json_body(
                Method::PATCH,
                &format!("/api/v1/messages/{}", message.id),
                &json!({"markdownSource": "Hello"}),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert!(message_activity(&a, DAVID, message.id).await.is_none());
        let row = designers_row(&mut david).await;
        assert_eq!((row.mention_count, row.notification_count), (0, 0));
        let unread: api::ActivityUnreadCount =
            parse(&david.send(get("/api/v1/activity/unread_count")).await);
        assert_eq!(unread.unread_count, 0);
        mention_count_change(&mut sync, item.id, true, 0).await;
        server.abort();
    }
}

#[tokio::test]
async fn mention_edits_notify_only_added_user() {
    for (kept, added) in [
        (format!("<@{DAVID}>"), format!("<@{JASON}>")),
        ("@[David]".into(), "@[Jason]".into()),
    ] {
        let Some(a) = app(true).await else { return };
        quiet_designers(&a, "mentions").await;
        exec(
            &a,
            "DELETE FROM activity_items WHERE user_id = ?",
            vec![JASON.into()],
        )
        .await;
        let mut kevin = a.sign_in(KEVIN).await;
        let jason = a.sign_in(JASON).await;
        let message = post_in(
            &mut kevin,
            DESIGNERS,
            "add-mention",
            &format!("Hello {kept}"),
        )
        .await;
        let previous = message_activity(&a, DAVID, message.id).await.unwrap();
        let previous = a
            .db()
            .write(move |tx| previous.mark_handled(tx))
            .await
            .unwrap();
        assert!(message_activity(&a, JASON, message.id).await.is_none());

        let (addr, server) = serve(&a).await;
        let mut sync = Sync::connect(addr, &jason.cookie_header(), &[]).await;
        sync.welcome().await;
        let reply = kevin
            .write(json_body(
                Method::PATCH,
                &format!("/api/v1/messages/{}", message.id),
                &json!({"markdownSource": format!("Hello {kept} {added} {added}")}),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(
            message_activity(&a, DAVID, message.id).await,
            Some(previous)
        );
        let added = message_activity(&a, JASON, message.id).await.unwrap();
        assert_eq!(added.event_type, "mention");
        assert!(added.unread());
        mention_count_change(&mut sync, added.id, false, 1).await;
        server.abort();
    }
}

#[tokio::test]
async fn mention_edits_promote_reply_and_demote_with_live_counts() {
    let Some(a) = app(true).await else { return };
    quiet_designers(&a, "mentions").await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let question = post_in(&mut david, DESIGNERS, "mention-reply-question", "Question").await;
    let response = kevin.write(json_body(
        Method::POST,
        &format!("/api/v1/rooms/{DESIGNERS}/messages"),
        &json!({"clientMessageId": "0199b3c4-1b-mention-reply", "markdownSource": "Answer", "replyToMessageId": question.id, "replyNotifyAuthor": true}),
    )).await;
    assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());
    let message: api::MessageDTO = parse(&response);
    let before = message_activity(&a, DAVID, message.id).await.unwrap();
    assert_eq!(before.event_type, "reply");
    let before = a
        .db()
        .write(move |tx| before.mark_handled(tx))
        .await
        .unwrap();
    let (addr, server) = serve(&a).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let response = kevin
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/messages/{}", message.id),
            &json!({"markdownSource": format!("Answer <@{DAVID}>")}),
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let promoted = message_activity(&a, DAVID, message.id).await.unwrap();
    assert_eq!(promoted.id, before.id);
    assert_eq!(promoted.event_type, "mention");
    assert!(promoted.unread());
    mention_count_change(&mut sync, promoted.id, false, 1).await;

    let response = kevin
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/messages/{}", message.id),
            &json!({"markdownSource": "Answer"}),
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let demoted = message_activity(&a, DAVID, message.id).await.unwrap();
    assert_eq!(demoted.id, before.id);
    assert_eq!(demoted.event_type, "reply");
    assert!(demoted.unread());
    let (mut item_seen, mut row_seen) = (false, false);
    while !(item_seen && row_seen) {
        let event = sync
            .until(
                |event| match &event.payload {
                    api::SyncPayload::ActivityItem(changed) => {
                        changed.item.as_ref().unwrap().id == before.id
                            && changed.item.as_ref().unwrap().event_type
                                == api::ActivityEventType::Reply
                    }
                    api::SyncPayload::SidebarRowUpserted(row) => {
                        row.room.id == DESIGNERS && row.mention_count == 0
                    }
                    _ => false,
                },
                |_| false,
            )
            .await;
        match event.payload {
            api::SyncPayload::ActivityItem(changed) => {
                assert_eq!(changed.unread_count, 1);
                item_seen = true;
            }
            api::SyncPayload::SidebarRowUpserted(row) => {
                assert_eq!(row.notification_count, 1);
                row_seen = true;
            }
            _ => unreachable!(),
        }
    }
    let row = designers_row(&mut david).await;
    assert_eq!((row.mention_count, row.notification_count), (0, 1));
    server.abort();
}

#[tokio::test]
async fn mention_edits_preserve_unchanged_activity() {
    for (before, after) in [
        (format!("<@{DAVID}>"), "@[David]".into()),
        ("@[David]".into(), format!("<@{DAVID}>")),
    ] {
        let Some(a) = app(true).await else { return };
        quiet_designers(&a, "mentions").await;
        let mut kevin = a.sign_in(KEVIN).await;
        let message = post_in(
            &mut kevin,
            DESIGNERS,
            "keep-mention",
            &format!("Hello {before}"),
        )
        .await;
        let previous = message_activity(&a, DAVID, message.id).await.unwrap();
        let previous = a
            .db()
            .write(move |tx| previous.mark_handled(tx))
            .await
            .unwrap();
        let reply = kevin
            .write(json_body(
                Method::PATCH,
                &format!("/api/v1/messages/{}", message.id),
                &json!({"markdownSource": format!("Hello again {after} {after}")}),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(
            message_activity(&a, DAVID, message.id).await,
            Some(previous)
        );
        let mut david = a.sign_in(DAVID).await;
        assert_eq!(designers_row(&mut david).await.mention_count, 0);
        let unread: api::ActivityUnreadCount =
            parse(&david.send(get("/api/v1/activity/unread_count")).await);
        assert_eq!(unread.unread_count, 0);
    }
}

/// An active agent owned by `owner`, with a pending approval (outside any room) and a
/// `messages` budget notice: `(approval, notice)`.
async fn agent_sources(a: &TestApp, owner: i64) -> (i64, i64) {
    a.db()
        .write(move |tx| {
            let now = tx.now();
            let user: i64 = tx.conn().query_row(
                "INSERT INTO users (name, role, status, created_at, updated_at) VALUES ('Helper', 2, 0, ?, ?) RETURNING id",
                rusqlite::params![now, now],
                |row| row.get(0),
            )?;
            let agent: i64 = tx.conn().query_row(
                "INSERT INTO agents (user_id, owner_id, created_at, updated_at) VALUES (?, ?, ?, ?) RETURNING id",
                rusqlite::params![user, owner, now, now],
                |row| row.get(0),
            )?;
            let approval = tx.conn().query_row(
                "INSERT INTO agent_approvals (action, agent_id, summary, expires_at, created_at, updated_at) VALUES ('post_message', ?, 'Post the launch note', '2030-01-01 00:00:00', ?, ?) RETURNING id",
                rusqlite::params![agent, now, now],
                |row| row.get(0),
            )?;
            let notice = tx.conn().query_row(
                "INSERT INTO agent_budget_notices (agent_id, cap, day, created_at, updated_at) VALUES (?, 'messages', '2026-03-02', ?, ?) RETURNING id",
                rusqlite::params![agent, now, now],
                |row| row.get(0),
            )?;
            Ok((approval, notice))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn inbox_items_leave_with_their_source_and_only_their_owner_hears() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let mut kevins_sync = Sync::connect(addr, &kevin.cookie_header(), &[]).await;
    kevins_sync.welcome().await;

    // A deleted message: each owner hears of their own item only.
    let posted = post_in(&mut david, DESIGNERS, "message", "Going away").await;
    let davids = item(&a, DAVID, ("Message", posted.id), "mention", 5).await;
    let kevins = item(&a, KEVIN, ("Message", posted.id), "mention", 5).await;
    let reply = david
        .write(
            Req::new(Method::DELETE, &format!("/api/v1/messages/{}", posted.id))
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    sync.until(activity_removed(davids), activity_removed(kevins))
        .await;
    kevins_sync
        .until(activity_removed(kevins), activity_removed(davids))
        .await;

    // A deleted thread takes its replies' items.
    let in_thread = item(&a, DAVID, ("Message", JASONS_REPLY), "thread_activity", 5).await;
    a.db()
        .write(|tx| campfire_db::ChannelThread::find(tx.conn(), THREAD)?.destroy(tx))
        .await
        .unwrap();
    sync.until(activity_removed(in_thread), |_| false).await;

    // A deleted approval.
    let (approval, _) = agent_sources(&a, DAVID).await;
    let approval_item = item(
        &a,
        DAVID,
        ("AgentApproval", approval),
        "agent_approval_request",
        5,
    )
    .await;
    a.db()
        .write(move |tx| {
            campfire_db::AgentApproval::find(tx.conn(), approval)?
                .expect("the approval")
                .destroy(tx)
        })
        .await
        .unwrap();
    sync.until(activity_removed(approval_item), |_| false).await;

    // A deleted room, soft first: its items leave reach at once.
    let in_hq = post_in(&mut david, HQ, "hq", "Head office").await;
    let hq_item = item(&a, DAVID, ("Message", in_hq.id), "mention", 5).await;
    a.db()
        .write(|tx| campfire_db::Room::find(tx.conn(), HQ)?.begin_destroy(tx))
        .await
        .unwrap();
    sync.until(activity_removed(hq_item), |_| false).await;

    // A room's events go with it.
    let event_item = {
        let event: i64 = a
            .db()
            .write(|tx| {
                let now = tx.now();
                Ok(tx.conn().query_row(
                    "INSERT INTO events (room_id, organizer_id, title, starts_at, time_zone, created_at, updated_at) VALUES (?, ?, 'Pet show', '2030-01-01 12:00:00', 'UTC', ?, ?) RETURNING id",
                    rusqlite::params![ALL_PETS, JASON, now, now],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        item(&a, DAVID, ("Event", event), "event_invitation", 5).await
    };
    a.db()
        .write(|tx| campfire_db::Room::find(tx.conn(), ALL_PETS)?.destroy(tx))
        .await
        .unwrap();
    sync.until(activity_removed(event_item), |_| false).await;

    // Kevin heard none of David's: his next event is his own.
    let kevins_post = post_in(&mut kevin, DESIGNERS, "kevin", "Still here").await;
    let own = item(&a, KEVIN, ("Message", kevins_post.id), "mention", 1).await;
    let reply = kevin
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/activity/{own}"),
            &json!({"action": "read"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let david_ids = [in_thread, approval_item, hq_item, event_item];
    kevins_sync
        .until(activity_item(own), |event| match &event.payload {
            api::SyncPayload::ActivityRemoved(removed) => david_ids.contains(&removed.id),
            api::SyncPayload::ActivityItem(changed) => changed.item.as_ref().unwrap().id != own,
            _ => false,
        })
        .await;
    server.abort();
}

#[tokio::test]
async fn agent_items_show_to_their_owner_and_admins_only() {
    let Some(a) = app(true).await else { return };
    // Kevin owns the agent; Jason is an administrator; JZ is neither.
    let jz: i64 = a
        .db()
        .read(|conn| {
            Ok(
                conn.query_row("SELECT id FROM users WHERE name = 'JZ'", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    let (approval, notice) = agent_sources(&a, KEVIN).await;
    for (viewer, sees) in [(KEVIN, true), (JASON, true), (jz, false)] {
        let approval_item = item(
            &a,
            viewer,
            ("AgentApproval", approval),
            "agent_approval_request",
            10,
        )
        .await;
        let notice_item = item(
            &a,
            viewer,
            ("AgentBudgetNotice", notice),
            "agent_budget_exceeded",
            5,
        )
        .await;
        let mut browser = a.sign_in(viewer).await;
        let list: api::ActivityList =
            parse(&browser.send(get("/api/v1/activity?type=agents")).await);
        let listed = |id: i64| list.items.iter().find(|item| item.id == id);
        let count: api::ActivityUnreadCount =
            parse(&browser.send(get("/api/v1/activity/unread_count")).await);
        assert_eq!(list.unread_count, count.unread_count, "{viewer}");
        let reply = browser
            .write(json_body(
                Method::PATCH,
                &format!("/api/v1/activity/{approval_item}"),
                &json!({"action": "read"}),
            ))
            .await;
        if !sees {
            assert!(
                listed(approval_item).is_none() && listed(notice_item).is_none(),
                "{viewer}"
            );
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{viewer}");
            continue;
        }
        let approval_row = listed(approval_item).expect("the approval item");
        assert_eq!(
            (
                approval_row.event_type,
                approval_row.source.source_type,
                approval_row.source.approval_status,
                approval_row.source.room_id
            ),
            (
                api::ActivityEventType::AgentApprovalRequest,
                api::ActivitySourceType::AgentApproval,
                Some(api::AgentApprovalStatus::Pending),
                None
            ),
            "{viewer}"
        );
        let notice_row = listed(notice_item).expect("the budget item");
        assert_eq!(
            (
                notice_row.source.source_type,
                notice_row.source.budget_cap,
                notice_row.source.room_id
            ),
            (
                api::ActivitySourceType::AgentBudgetNotice,
                Some(api::AgentBudgetCap::Messages),
                None
            ),
            "{viewer}"
        );
        assert!(
            notice_row.source.title.starts_with("Helper"),
            "{:?}",
            notice_row.source
        );
        assert_eq!(reply.status, StatusCode::OK, "{viewer}: {}", reply.text());
        let changed: api::ActivityItemChanged = parse(&reply);
        assert_eq!(changed.unread_count, count.unread_count - 1, "{viewer}");
    }
}

#[tokio::test]
async fn losing_a_room_takes_its_items_out_of_the_inbox() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let mention = item(&a, DAVID, ("Message", JASONS_REPLY), "mention", 5).await;
    let before: api::ActivityList = parse(&david.send(get("/api/v1/activity")).await);
    assert!(before.items.iter().any(|item| item.id == mention));

    a.db()
        .write(|tx| {
            campfire_db::Membership::find_by_room_and_user(tx.conn(), DESIGNERS, DAVID)?
                .expect("David is in Designers")
                .destroy(tx)
        })
        .await
        .unwrap();
    let after: api::ActivityList = parse(&david.send(get("/api/v1/activity")).await);
    assert!(after.items.iter().all(|item| item.id != mention));
    // Every unread item reached through Designers leaves the count. (Scheduled messages and
    // agent approvals there stay: they're reached through their author or agent.)
    let in_designers = before
        .items
        .iter()
        .filter(|item| {
            item.source.room_id == Some(DESIGNERS)
                && !matches!(
                    item.source.source_type,
                    api::ActivitySourceType::ScheduledMessage
                        | api::ActivitySourceType::AgentApproval
                )
        })
        .count() as i64;
    assert_eq!(after.unread_count, before.unread_count - in_designers);
    let count: api::ActivityUnreadCount =
        parse(&david.send(get("/api/v1/activity/unread_count")).await);
    assert_eq!(count.unread_count, after.unread_count);
    let path = format!("/api/v1/activity/{mention}");
    let reply = david
        .write(json_body(Method::PATCH, &path, &json!({"action": "read"})))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    let reply = david
        .write(json_body(Method::POST, &format!("{path}/open"), &json!({})))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
}

#[tokio::test]
async fn a_cursor_outlives_its_row() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let now = a.booted.app.db.env().now();
    a.db()
        .write(move |tx| {
            for n in 0..110_i64 {
                let at = campfire_db::Timestamp::from_second(now.as_second() - 1_000 + n);
                let id: i64 = tx.conn().query_row(
                    "INSERT INTO scheduled_messages (user_id, room_id, markdown_source, send_at, dropped_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
                    rusqlite::params![DAVID, DESIGNERS, format!("Dropped {n}"), at, at, at, at],
                    |row| row.get(0),
                )?;
                tx.conn().execute(
                    "INSERT INTO activity_items (user_id, source_type, source_id, event_type, created_at, updated_at) VALUES (?, 'ScheduledMessage', ?, 'scheduled_message_dropped', ?, ?)",
                    rusqlite::params![DAVID, id, at, at],
                )?;
                let message_id: i64 = tx.conn().query_row(
                    "INSERT INTO messages (room_id, creator_id, client_message_id, markdown_source, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
                    rusqlite::params![DESIGNERS, JASON, format!("cursor-{n}"), format!("Cursor {n}"), at, at],
                    |row| row.get(0),
                )?;
                tx.conn().execute(
                    "INSERT INTO saved_items (user_id, message_id, status, created_at, updated_at) VALUES (?, ?, 'in_progress', ?, ?)",
                    rusqlite::params![DAVID, message_id, at, at],
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();

    // The inbox: the cursor's item is deleted.
    let first: api::ActivityList = parse(&david.send(get("/api/v1/activity")).await);
    let cursor = first.next_cursor.clone().expect("a second page");
    let second_path = format!("/api/v1/activity?before={cursor}");
    let second: api::ActivityList = parse(&david.send(get(&second_path)).await);
    let last = first.items.last().unwrap().id;
    a.db()
        .write(move |tx| {
            tx.conn()
                .execute("DELETE FROM activity_items WHERE id = ?", [last])?;
            Ok(())
        })
        .await
        .unwrap();
    let again: api::ActivityList = parse(&david.send(get(&second_path)).await);
    let ids = |items: &[api::ActivityItem]| items.iter().map(|item| item.id).collect::<Vec<_>>();
    assert_eq!(ids(&again.items), ids(&second.items));

    // Saved: the cursor's item is unsaved.
    let first: api::SavedItemList = parse(&david.send(get("/api/v1/saved")).await);
    let cursor = first.next_cursor.clone().expect("a second page");
    let second_path = format!("/api/v1/saved?before={cursor}");
    let second: api::SavedItemList = parse(&david.send(get(&second_path)).await);
    let last = first.items.last().unwrap().id;
    let reply = david
        .write(
            Req::new(Method::DELETE, &format!("/api/v1/saved/{last}"))
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    let again: api::SavedItemList = parse(&david.send(get(&second_path)).await);
    assert_eq!(again.items, second.items);
}

#[tokio::test]
async fn credentials_threads_scheduled_and_saved_tell_the_other_tabs() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;

    // Signing out another session, or removing two-step sign-in, takes their items.
    let _other = a.sign_in(DAVID).await;
    let (session, credential): (i64, i64) = a
        .db()
        .write(|tx| {
            let now = tx.now();
            let session = tx.conn().query_row(
                "SELECT MAX(id) FROM sessions WHERE user_id = ?",
                [DAVID],
                |row| row.get(0),
            )?;
            tx.conn().execute(
                "INSERT INTO two_factor_credentials (user_id, secret, created_at, updated_at) VALUES (?, 'JBSWY3DPEHPK3PXP', ?, ?) ON CONFLICT (user_id) DO NOTHING",
                rusqlite::params![DAVID, now, now],
            )?;
            let credential = tx.conn().query_row(
                "SELECT id FROM two_factor_credentials WHERE user_id = ?",
                [DAVID],
                |row| row.get(0),
            )?;
            Ok((session, credential))
        })
        .await
        .unwrap();
    let sign_in = item(&a, DAVID, ("Session", session), "new_sign_in", 5).await;
    let lockout = item(
        &a,
        DAVID,
        ("TwoFactorCredential", credential),
        "two_factor_lockout",
        5,
    )
    .await;
    a.db()
        .write(move |tx| campfire_db::Session::find(tx.conn(), session)?.destroy(tx))
        .await
        .unwrap();
    sync.until(activity_removed(sign_in), |_| false).await;
    a.db()
        .write(move |tx| campfire_db::TwoFactorCredential::find(tx.conn(), credential)?.destroy(tx))
        .await
        .unwrap();
    sync.until(activity_removed(lockout), |_| false).await;

    // An unread grouped thread item moved to a newer reply is sent again.
    a.db()
        .write(|tx| {
            let now = tx.now();
            tx.conn().execute(
                "UPDATE memberships SET involvement = 'everything' WHERE room_id = ? AND user_id = ?",
                [DESIGNERS, DAVID],
            )?;
            tx.conn().execute("DELETE FROM thread_memberships WHERE thread_id = ? AND user_id = ?", [THREAD, DAVID])?;
            tx.conn().execute(
                "INSERT INTO thread_memberships (thread_id, user_id, involvement, joined_at, created_at, updated_at) VALUES (?, ?, 'everything', ?, ?, ?)",
                rusqlite::params![THREAD, DAVID, now, now, now],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let path = format!("/api/v1/threads/{THREAD}/messages");
    let mut replies = Vec::new();
    for n in 0..2 {
        let body = json!({"clientMessageId": format!("0199b3c4-1b-thread-{n}"), "markdownSource": format!("Reply {n}"), "replyToMessageId": null, "replyNotifyAuthor": null});
        let reply = jason.write(json_body(Method::POST, &path, &body)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
        replies.push(parse::<api::MessageDTO>(&reply).id);
    }
    let newer = replies[1];
    let event = sync
        .until(
            move |event| matches!(&event.payload, api::SyncPayload::ActivityItem(changed) if changed.item.as_ref().unwrap().source.message_id == Some(newer)),
            |_| false,
        )
        .await;
    let api::SyncPayload::ActivityItem(touched) = event.payload else {
        unreachable!()
    };
    assert_eq!(
        (
            touched.item.as_ref().unwrap().event_type,
            touched.item.as_ref().unwrap().state
        ),
        (
            api::ActivityEventType::ThreadActivity,
            api::ActivityState::Unread
        )
    );

    // A sent scheduled message whose message is deleted loses its link.
    let row: api::ScheduledMessage = parse(
        &david
            .write(json_body(
                Method::POST,
                &format!("/api/v1/rooms/{DESIGNERS}/scheduled_messages"),
                &json!({"markdownSource": "Later", "sendAt": LATER}),
            ))
            .await,
    );
    let sent: api::ScheduledMessage = parse(
        &david
            .write(json_body(
                Method::POST,
                &format!("/api/v1/scheduled_messages/{}/send_now", row.id),
                &json!({}),
            ))
            .await,
    );
    let message = sent.sent_message_id.expect("sent");
    let reply = david
        .write(
            Req::new(Method::DELETE, &format!("/api/v1/messages/{message}"))
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    sync.until(
        move |event| matches!(&event.payload, api::SyncPayload::ScheduledChanged(changed) if changed.id == row.id && changed.sent_message_id.is_none()),
        |_| false,
    )
    .await;

    // A PATCH that changes nothing tells no one.
    let saved: api::SavedItem = parse(
        &david
            .write(json_body(
                Method::POST,
                "/api/v1/saved",
                &json!({"messageId": ROOT_MESSAGE, "remindAt": null}),
            ))
            .await,
    );
    let one = format!("/api/v1/saved/{}", saved.id);
    let saved_status = |status: api::SavedStatus| move |event: &api::SyncEvent| matches!(&event.payload, api::SyncPayload::SavedChanged(changed) if changed.item.as_ref().is_some_and(|item| item.status == status));
    for status in ["done", "done", "in_progress"] {
        let reply = david
            .write(json_body(Method::PATCH, &one, &json!({ "status": status })))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }
    sync.until(saved_status(api::SavedStatus::Done), |_| false)
        .await;
    sync.until(
        saved_status(api::SavedStatus::InProgress),
        saved_status(api::SavedStatus::Done),
    )
    .await;
    server.abort();
}

/// Waits for the server to see that `user_id` has no sync socket open.
async fn disconnected(a: &TestApp, user_id: i64) {
    for _ in 0..500 {
        if !a.booted.app.cable.sync_connected(user_id) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("{user_id} still connected");
}

/// The welcome's `(epoch, seq)`.
async fn position(sync: &mut Sync) -> (String, i64) {
    let Some(api::ServerFrame::Welcome { epoch, seq, .. }) = sync.next().await else {
        panic!("a welcome")
    };
    (epoch, seq)
}

#[tokio::test]
async fn an_owner_away_from_every_tab_gets_a_gap_and_refetches() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let david = a.sign_in(DAVID).await;
    let cookie = david.cookie_header();
    let (approval, _) = agent_sources(&a, DAVID).await;
    let approval_item = item(
        &a,
        DAVID,
        ("AgentApproval", approval),
        "agent_approval_request",
        5,
    )
    .await;

    // Away with nothing for David meanwhile: the resume carries on.
    let mut sync = Sync::connect(addr, &cookie, &[]).await;
    let (epoch, seq) = position(&mut sync).await;
    drop(sync);
    disconnected(&a, DAVID).await;
    let mut sync = Sync::open(addr, &cookie, &[], json!({"epoch": epoch, "seq": seq})).await;
    let Some(api::ServerFrame::Welcome {
        resumed: true, seq, ..
    }) = sync.next().await
    else {
        panic!("a resumed welcome")
    };
    drop(sync);
    disconnected(&a, DAVID).await;

    // Away while an item of David's leaves: no `activity.removed` is built for him, and his
    // resume from before it starts afresh instead.
    a.db()
        .write(move |tx| {
            campfire_db::AgentApproval::find(tx.conn(), approval)?
                .expect("the approval")
                .destroy(tx)
        })
        .await
        .unwrap();
    let mut sync = Sync::open(addr, &cookie, &[], json!({"epoch": epoch, "seq": seq})).await;
    assert!(
        matches!(
            sync.next().await,
            Some(api::ServerFrame::Welcome { resumed: false, .. })
        ),
        "a fresh start"
    );
    // Now connected, he hears the next one, and never the one he missed.
    let mut david = david;
    let posted = post_in(&mut david, DESIGNERS, "gap", "Back again").await;
    let next = item(&a, DAVID, ("Message", posted.id), "mention", 1).await;
    let reply = david
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/activity/{next}"),
            &json!({"action": "read"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    sync.until(activity_item(next), activity_removed(approval_item))
        .await;
    server.abort();
}

#[tokio::test]
async fn deleting_an_agent_takes_its_budget_notices_out_of_the_inbox() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let (_, notice) = agent_sources(&a, DAVID).await;
    let notice_item = item(
        &a,
        DAVID,
        ("AgentBudgetNotice", notice),
        "agent_budget_exceeded",
        5,
    )
    .await;
    let listed: api::ActivityList = parse(&david.send(get("/api/v1/activity?type=agents")).await);
    assert!(listed.items.iter().any(|item| item.id == notice_item));

    a.db()
        .write(move |tx| {
            let agent: i64 = tx.conn().query_row(
                "SELECT agent_id FROM agent_budget_notices WHERE id = ?",
                [notice],
                |row| row.get(0),
            )?;
            campfire_db::Agent::find(tx.conn(), agent)?
                .expect("the agent")
                .destroy(tx)
        })
        .await
        .unwrap();
    sync.until(activity_removed(notice_item), |_| false).await;
    let listed: api::ActivityList = parse(&david.send(get("/api/v1/activity?type=agents")).await);
    assert!(listed.items.iter().all(|item| item.id != notice_item));
    let count: api::ActivityUnreadCount =
        parse(&david.send(get("/api/v1/activity/unread_count")).await);
    assert_eq!(count.unread_count, listed.unread_count);
    server.abort();
}

#[tokio::test]
async fn deactivating_an_agent_takes_its_approvals_out_of_the_inbox() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let (approval, notice) = agent_sources(&a, DAVID).await;
    let approval_item = item(
        &a,
        DAVID,
        ("AgentApproval", approval),
        "agent_approval_request",
        5,
    )
    .await;
    let notice_item = item(
        &a,
        DAVID,
        ("AgentBudgetNotice", notice),
        "agent_budget_exceeded",
        6,
    )
    .await;
    a.db()
        .write(move |tx| {
            let agent_user: i64 = tx.conn().query_row(
                "SELECT g.user_id FROM agents g JOIN agent_approvals p ON p.agent_id = g.id WHERE p.id = ?",
                [approval],
                |row| row.get(0),
            )?;
            campfire_db::User::find(tx.conn(), agent_user)?.deactivate(tx)
        })
        .await
        .unwrap();
    // `accessible_to` shows an approval only while its agent's user is active; a budget notice
    // stays.
    sync.until(
        activity_removed(approval_item),
        activity_removed(notice_item),
    )
    .await;
    let listed: api::ActivityList = parse(&david.send(get("/api/v1/activity?type=agents")).await);
    let ids: Vec<i64> = listed.items.iter().map(|item| item.id).collect();
    assert!(
        !ids.contains(&approval_item) && ids.contains(&notice_item),
        "{ids:?}"
    );
    server.abort();
}

/// A message in Designers by Jason, `seconds` after now: on the root timeline, or in `thread`.
async fn designers_message(
    a: &TestApp,
    thread: Option<i64>,
    system_note: bool,
    seconds: i64,
) -> i64 {
    let at = campfire_db::Timestamp::from_second(a.booted.app.db.env().now().as_second() + seconds);
    a.db()
        .write(move |tx| {
            Ok(tx.conn().query_row(
                "INSERT INTO messages (client_message_id, created_at, creator_id, room_id, thread_id, system_note, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
                rusqlite::params![format!("red-count-{seconds}"), at, JASON, DESIGNERS, thread, system_note, at],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// Runs SQL against the app's database.
async fn exec(a: &TestApp, sql: &'static str, params: Vec<rusqlite::types::Value>) {
    a.db()
        .write(move |tx| {
            tx.conn().execute(sql, rusqlite::params_from_iter(params))?;
            Ok(())
        })
        .await
        .unwrap();
}

/// David with an empty inbox, his Designers membership set to `involvement` and read through its
/// newest root message, as `Membership#read` leaves it, and thread 1 read.
async fn quiet_designers(a: &TestApp, involvement: &'static str) {
    exec(
        a,
        "DELETE FROM activity_items WHERE user_id = ?",
        vec![DAVID.into()],
    )
    .await;
    exec(
        a,
        "UPDATE memberships SET involvement = ?, unread_at = NULL, last_read_message_id = (SELECT id FROM messages WHERE room_id = memberships.room_id AND thread_id IS NULL ORDER BY created_at DESC, id DESC LIMIT 1) WHERE room_id = ? AND user_id = ?",
        vec![involvement.to_owned().into(), DESIGNERS.into(), DAVID.into()],
    )
    .await;
    thread_unread(a, false).await;
}

/// Sets David's Designers involvement, leaving the read position alone.
async fn designers_involvement(a: &TestApp, involvement: &'static str) {
    exec(
        a,
        "UPDATE memberships SET involvement = ? WHERE room_id = ? AND user_id = ?",
        vec![
            involvement.to_owned().into(),
            DESIGNERS.into(),
            DAVID.into(),
        ],
    )
    .await;
}

/// Makes Designers unread for David from `message_id` on, as `Room#unread_memberships` does.
async fn unread_from(a: &TestApp, message_id: i64) {
    exec(
        a,
        "UPDATE memberships SET unread_at = (SELECT created_at FROM messages WHERE id = ?) WHERE room_id = ? AND user_id = ?",
        vec![message_id.into(), DESIGNERS.into(), DAVID.into()],
    )
    .await;
}

/// David follows thread 1, unread or read.
async fn thread_unread(a: &TestApp, unread: bool) {
    exec(
        a,
        "INSERT INTO thread_memberships (created_at, involvement, joined_at, thread_id, unread_at, updated_at, user_id) VALUES (datetime('now'), 'everything', datetime('now'), ?1, CASE WHEN ?2 THEN datetime('now') END, datetime('now'), ?3) ON CONFLICT (thread_id, user_id) DO UPDATE SET unread_at = excluded.unread_at",
        vec![THREAD.into(), unread.into(), DAVID.into()],
    )
    .await;
}

async fn designers_row(
    david: &mut crate::controllers::presenters::test_support::Browser<'_>,
) -> api::SidebarRow {
    let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
    sidebar
        .rows
        .into_iter()
        .find(|row| row.room.id == DESIGNERS)
        .expect("Designers in David's sidebar")
}

/// `(unreadCount, notificationCount, threadNotificationCount)`.
fn counts(row: &api::SidebarRow) -> (i64, i64, i64) {
    (
        row.unread_count,
        row.notification_count,
        row.thread_notification_count,
    )
}

/// The next Designers row published to the socket.
async fn next_designers_row(sync: &mut Sync) -> api::SidebarRow {
    let event = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::SidebarRowUpserted(row) if row.room.id == DESIGNERS),
            |_| false,
        )
        .await;
    let api::SyncPayload::SidebarRowUpserted(row) = event.payload else {
        unreachable!()
    };
    row
}

#[tokio::test]
async fn the_red_count_follows_the_classic_policy_for_each_involvement() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "everything").await;
    // Four new root messages, pinged by a mention, nothing, a keyword and a reply to David; a
    // thread mention, and a keyword alert on another reply in that thread.
    let mentioned = designers_message(&a, None, false, 10).await;
    designers_message(&a, None, false, 20).await;
    let keyword = designers_message(&a, None, false, 30).await;
    let replied = designers_message(&a, None, false, 40).await;
    let thread_keyword = designers_message(&a, Some(THREAD), false, 50).await;
    item(&a, DAVID, ("Message", mentioned), "mention", 5).await;
    item(&a, DAVID, ("Message", keyword), "keyword_alert", 5).await;
    item(&a, DAVID, ("Message", replied), "reply", 5).await;
    item(&a, DAVID, ("Message", JASONS_REPLY), "mention", 5).await;
    item(&a, DAVID, ("Message", thread_keyword), "keyword_alert", 5).await;
    unread_from(&a, mentioned).await;
    thread_unread(&a, true).await;

    // Every root message pushes in an `everything` room; the thread mention counts once more,
    // and the thread's keyword alert doesn't (keywords alone never push).
    assert_eq!(counts(&designers_row(&mut david).await), (4, 5, 1));
    // `mentions`: the messages that mention or reply to David; the keyword alone doesn't push.
    designers_involvement(&a, "mentions").await;
    assert_eq!(counts(&designers_row(&mut david).await), (4, 3, 1));
    // `muted` still pushes mentions, and only mentions.
    designers_involvement(&a, "muted").await;
    assert_eq!(counts(&designers_row(&mut david).await), (4, 2, 1));
    // `nothing` never pushes, though the inbox keeps its mentions.
    designers_involvement(&a, "nothing").await;
    let row = designers_row(&mut david).await;
    assert_eq!((counts(&row), row.mention_count), ((4, 0, 0), 2));
}

#[tokio::test]
async fn a_system_note_never_notifies() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "everything").await;
    // One unread message, then a pin note: both unread, only the message would have pushed.
    let message = designers_message(&a, None, false, 10).await;
    designers_message(&a, None, true, 20).await;
    unread_from(&a, message).await;

    assert_eq!(counts(&designers_row(&mut david).await), (2, 1, 0));
}

#[tokio::test]
async fn reading_the_room_clears_its_count_on_the_server() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;
    let ping = designers_message(&a, None, false, 10).await;
    item(&a, DAVID, ("Message", ping), "mention", 5).await;
    unread_from(&a, ping).await;
    assert_eq!(counts(&designers_row(&mut david).await), (1, 1, 0));

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let path = format!("/api/v1/rooms/{DESIGNERS}/read");
    let response = david
        .write(json_body(Method::POST, &path, &json!({})))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());

    // The server publishes the read row, and a reload agrees: the badge doesn't come back,
    // and reading the room also marks its root message mention read in Activity.
    assert_eq!(counts(&next_designers_row(&mut sync).await), (0, 0, 0));
    let row = designers_row(&mut david).await;
    assert_eq!((counts(&row), row.mention_count), ((0, 0, 0), 0));
    server.abort();
}

#[tokio::test]
async fn a_thread_ping_counts_until_the_thread_is_read() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;
    item(&a, DAVID, ("Message", JASONS_REPLY), "mention", 5).await;
    // A read thread's ping doesn't count; an unread thread's does, though the room is read.
    assert_eq!(counts(&designers_row(&mut david).await), (0, 0, 0));
    thread_unread(&a, true).await;
    assert_eq!(counts(&designers_row(&mut david).await), (0, 1, 1));

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let path = format!("/api/v1/threads/{THREAD}/read");
    let response = david
        .write(json_body(Method::POST, &path, &json!({})))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(counts(&next_designers_row(&mut sync).await), (0, 0, 0));
    server.abort();
}

/// Marks thread 1 unread for David as a new reply does (`ChannelThread#receive`).
async fn thread_receives(a: &TestApp) {
    exec(
        a,
        "UPDATE thread_memberships SET unread_at = datetime('now') WHERE thread_id = ? AND user_id = ?",
        vec![THREAD.into(), DAVID.into()],
    )
    .await;
}

/// A ping David read stays read: an ordinary reply that makes the thread unread again doesn't
/// count it a second time; only a mention posted after the read counts.
#[tokio::test]
async fn a_read_thread_ping_stays_read_when_a_reply_follows() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;
    // David follows thread 1 for mentions only.
    exec(
        &a,
        "UPDATE thread_memberships SET involvement = 'mentions' WHERE thread_id = ? AND user_id = ?",
        vec![THREAD.into(), DAVID.into()],
    )
    .await;
    let mention = designers_message(&a, Some(THREAD), false, 1).await;
    item(&a, DAVID, ("Message", mention), "mention", 0).await;
    thread_receives(&a).await;
    assert_eq!(counts(&designers_row(&mut david).await), (0, 1, 1));

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let path = format!("/api/v1/threads/{THREAD}/read");
    let response = david
        .write(json_body(Method::POST, &path, &json!({})))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(counts(&next_designers_row(&mut sync).await), (0, 0, 0));

    // An ordinary reply: the thread goes unread, but a mentions-only follower gets no item.
    designers_message(&a, Some(THREAD), false, 2).await;
    thread_receives(&a).await;
    assert_eq!(counts(&designers_row(&mut david).await), (0, 0, 0));

    let later = designers_message(&a, Some(THREAD), false, 3).await;
    item(&a, DAVID, ("Message", later), "mention", 0).await;
    assert_eq!(counts(&designers_row(&mut david).await), (0, 1, 1));
    server.abort();
}

/// The classic thread read (`ChannelThreadsController#read`) records the same boundary.
#[tokio::test]
async fn the_classic_thread_read_keeps_read_pings_read() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;
    let mention = designers_message(&a, Some(THREAD), false, 1).await;
    item(&a, DAVID, ("Message", mention), "mention", 0).await;
    thread_receives(&a).await;
    assert_eq!(counts(&designers_row(&mut david).await), (0, 1, 1));

    let path = format!("/rooms/{DESIGNERS}/threads/{THREAD}/read.json");
    let response = david.write(Req::new(Method::POST, &path)).await;
    assert!(
        response.status.is_success(),
        "{} {}",
        response.status,
        response.text()
    );
    designers_message(&a, Some(THREAD), false, 2).await;
    thread_receives(&a).await;
    assert_eq!(counts(&designers_row(&mut david).await), (0, 0, 0));
}

#[tokio::test]
async fn deleting_the_only_ping_republishes_the_row() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    quiet_designers(&a, "mentions").await;
    item(&a, DAVID, ("Message", JASONS_REPLY), "mention", 5).await;
    thread_unread(&a, true).await;
    assert_eq!(counts(&designers_row(&mut david).await), (0, 1, 1));

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let path = format!("/api/v1/messages/{JASONS_REPLY}");
    let response = jason
        .write(json_body(Method::DELETE, &path, &json!({})))
        .await;
    assert_eq!(
        response.status,
        StatusCode::NO_CONTENT,
        "{}",
        response.text()
    );
    assert_eq!(counts(&next_designers_row(&mut sync).await), (0, 0, 0));
    server.abort();
}

#[tokio::test]
async fn reading_an_inbox_ping_republishes_the_row() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;
    let mention = item(&a, DAVID, ("Message", JASONS_REPLY), "mention", 5).await;
    thread_unread(&a, true).await;

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let path = format!("/api/v1/activity/{mention}");
    let response = david
        .write(json_body(Method::PATCH, &path, &json!({"action": "read"})))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let row = next_designers_row(&mut sync).await;
    assert_eq!((counts(&row), row.mention_count), ((0, 0, 0), 0));
    server.abort();
}

#[tokio::test]
async fn the_sidebar_reads_its_counts_in_one_snapshot() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let log = a.db().capture_read_queries();
    let response = david.send(get("/api/v1/sidebar")).await;
    a.db().stop_capturing_read_queries();
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let log = log.lock().unwrap().clone();
    // `Snapshot::begin`: one read transaction, rolled back once read.
    let begin = log
        .iter()
        .position(|sql| sql.trim_start().starts_with("BEGIN"))
        .expect("the sidebar opens a snapshot");
    let end = log
        .iter()
        .skip(begin)
        .position(|sql| sql.trim_start().starts_with("ROLLBACK"))
        .map(|offset| begin + offset)
        .expect("and closes it");
    // Every membership, message and inbox read falls inside it.
    for (index, sql) in log.iter().enumerate() {
        if ["memberships", "messages", "activity_items"]
            .iter()
            .any(|table| sql.contains(table))
        {
            assert!(begin < index && index < end, "outside the snapshot: {sql}");
        }
    }
}

#[tokio::test]
async fn ordinary_replies_in_a_followed_thread_count_once() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    quiet_designers(&a, "everything").await;
    exec(
        &a,
        "UPDATE thread_memberships SET involvement = 'everything' WHERE thread_id = ? AND user_id = ?",
        vec![THREAD.into(), DAVID.into()],
    )
    .await;
    let path = format!("/api/v1/threads/{THREAD}/messages");
    for n in 0..2 {
        let body = json!({"clientMessageId": format!("0199b3c4-1c-grouped-{n}"), "markdownSource": format!("Reply {n}"), "replyToMessageId": null, "replyNotifyAuthor": null});
        let reply = jason.write(json_body(Method::POST, &path, &body)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    }

    // Both replies would have pushed, but thread activity is one inbox item per thread, and the
    // unit for thread pings is the unread item.
    let items: i64 = a
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM activity_items WHERE user_id = ? AND event_type = 'thread_activity' AND read_at IS NULL",
                [DAVID],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(items, 1);
    assert_eq!(counts(&designers_row(&mut david).await), (0, 1, 1));
}

/// David's Designers row with one unread thread ping, and his socket.
async fn thread_ping(
    a: &TestApp,
    addr: std::net::SocketAddr,
) -> (
    crate::controllers::presenters::test_support::Browser<'_>,
    Sync,
) {
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(a, "mentions").await;
    item(a, DAVID, ("Message", JASONS_REPLY), "mention", 5).await;
    thread_unread(a, true).await;
    assert_eq!(counts(&designers_row(&mut david).await), (0, 1, 1));
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    (david, sync)
}

#[tokio::test]
async fn leaving_a_thread_republishes_the_row() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let (mut david, mut sync) = thread_ping(&a, addr).await;
    let path = format!("/api/v1/threads/{THREAD}/join");
    let response = david
        .write(json_body(Method::DELETE, &path, &json!({})))
        .await;
    assert_eq!(
        response.status,
        StatusCode::NO_CONTENT,
        "{}",
        response.text()
    );
    assert_eq!(counts(&next_designers_row(&mut sync).await), (0, 0, 0));
    server.abort();
}

#[tokio::test]
async fn leaving_a_thread_in_the_classic_app_republishes_the_row() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let (mut david, mut sync) = thread_ping(&a, addr).await;
    let path = format!("/rooms/{DESIGNERS}/threads/{THREAD}/leave");
    let response = david
        .write(Req::new(Method::DELETE, &path).header("accept", "application/json"))
        .await;
    assert_eq!(
        response.status,
        StatusCode::NO_CONTENT,
        "{}",
        response.text()
    );
    assert_eq!(counts(&next_designers_row(&mut sync).await), (0, 0, 0));
    server.abort();
}

#[tokio::test]
async fn being_present_in_the_classic_app_republishes_the_read_row() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "everything").await;
    let message = designers_message(&a, None, false, 10).await;
    unread_from(&a, message).await;
    assert_eq!(counts(&designers_row(&mut david).await), (1, 1, 0));

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    let mut cable =
        crate::channels::tests::support::classic_cable(addr, &david.cookie_header()).await;
    cable
        .confirm(&crate::channels::tests::support::room_identifier(
            "PresenceChannel",
            DESIGNERS,
        ))
        .await;
    // `present` reads the room: an authoritative row follows, so a row read before the read
    // can't leave the badge up.
    assert_eq!(counts(&next_designers_row(&mut sync).await), (0, 0, 0));
    server.abort();
}

#[tokio::test]
async fn mark_all_activity_read_clears_unread_and_muted_items_refreshes_sidebar_and_broadcasts() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;

    // Pick a second room David is in that we will mute, with an unread mention inside it.
    let (muted_room, muted_msg): (i64, i64) = a
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT m.room_id, m.id FROM messages m \
                 JOIN memberships ms ON ms.room_id = m.room_id \
                 WHERE ms.user_id = ?1 AND m.room_id != ?2 AND m.thread_id IS NULL \
                 ORDER BY m.id DESC LIMIT 1",
                rusqlite::params![DAVID, DESIGNERS],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();

    let ping = designers_message(&a, None, false, 10).await;
    unread_from(&a, ping).await;
    let session_id: i64 = a
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT id FROM sessions WHERE user_id = ?1 ORDER BY id DESC LIMIT 1",
                [DAVID],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    item(&a, DAVID, ("Message", ping), "mention", 5).await;
    item(&a, DAVID, ("Message", muted_msg), "mention", 4).await;
    // Also seed a non-message item (new_sign_in -> source_type Session) so non-message items clear too.
    item(&a, DAVID, ("Session", session_id), "new_sign_in", 3).await;

    // Mute the second room so its unread item is hidden from the badge count but still listed in Unread.
    let mute_resp = david
        .write(json_body(
            Method::PATCH,
            "/api/v1/settings/notifications",
            &json!({"roomMute": {"roomId": muted_room, "duration": "forever"}}),
        ))
        .await;
    assert_eq!(mute_resp.status, StatusCode::OK, "{}", mute_resp.text());

    let before_count: api::ActivityUnreadCount =
        parse(&david.send(get("/api/v1/activity/unread_count")).await);
    // Designers mention + new_sign_in = 2 (muted_room mention excluded from badge count).
    assert_eq!(before_count.unread_count, 2);
    let before_list: api::ActivityList = parse(
        &david
            .send(get("/api/v1/activity?status=unread&type=all"))
            .await,
    );
    assert_eq!(before_list.items.len(), 3);
    assert_eq!(designers_row(&mut david).await.mention_count, 1);

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;

    let response = david
        .write(json_body(Method::POST, "/api/v1/activity/read", &json!({})))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let after: api::ActivityUnreadCount = parse(&response);
    assert_eq!(after.unread_count, 0);
    assert!(after.unread_revision > before_count.unread_revision);

    // Unread list is completely empty — including the item from the muted room!
    let after_list: api::ActivityList = parse(
        &david
            .send(get("/api/v1/activity?status=unread&type=all"))
            .await,
    );
    assert!(after_list.items.is_empty(), "{:?}", after_list.items);
    assert_eq!(after_list.unread_count, 0);

    // Both the bulk activity.read frame and the Designers sidebar row refresh reach the socket.
    let bulk = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::ActivityRead(r) if r.item_ids.is_none()),
            |_| false,
        )
        .await;
    let api::SyncPayload::ActivityRead(bulk) = bulk.payload else {
        unreachable!()
    };
    assert_eq!(bulk.unread_count, 0);
    assert_eq!(bulk.read_revision, after.unread_revision);
    assert_eq!(bulk.unread_revision, after.unread_revision);

    let updated_row = next_designers_row(&mut sync).await;
    assert_eq!(updated_row.mention_count, 0);

    // Calling mark-all-read again when nothing is unread is an idempotent no-op.
    let repeat = david
        .write(json_body(Method::POST, "/api/v1/activity/read", &json!({})))
        .await;
    assert_eq!(repeat.status, StatusCode::OK, "{}", repeat.text());
    let repeat: api::ActivityUnreadCount = parse(&repeat);
    assert_eq!(repeat.unread_count, 0);
    assert_eq!(repeat.unread_revision, after.unread_revision);
    server.abort();
}

#[tokio::test]
async fn reading_room_and_thread_auto_clears_matching_message_activity_items() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;

    let other_msg: i64 = a
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT m.id FROM messages m \
                 JOIN memberships ms ON ms.room_id = m.room_id \
                 WHERE ms.user_id = ?1 AND m.room_id != ?2 AND m.thread_id IS NULL \
                 ORDER BY m.id DESC LIMIT 1",
                rusqlite::params![DAVID, DESIGNERS],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();

    let root_ping = designers_message(&a, None, false, 10).await;
    let thread_ping_msg = designers_message(&a, Some(THREAD), false, 20).await;
    let root_item = item(&a, DAVID, ("Message", root_ping), "mention", 5).await;
    let thread_item = item(&a, DAVID, ("Message", thread_ping_msg), "reply", 4).await;
    let other_item = item(&a, DAVID, ("Message", other_msg), "mention", 3).await;
    unread_from(&a, root_ping).await;
    thread_unread(&a, true).await;

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;

    // Reading the room clears ONLY the Designers root message activity item.
    let room_read = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/rooms/{DESIGNERS}/read"),
            &json!({}),
        ))
        .await;
    assert_eq!(room_read.status, StatusCode::OK, "{}", room_read.text());

    let room_ev = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::ActivityRead(r) if r.item_ids.as_deref() == Some(&[root_item])),
            |_| false,
        )
        .await;
    let api::SyncPayload::ActivityRead(room_ev) = room_ev.payload else {
        unreachable!()
    };
    assert_eq!(room_ev.unread_count, 2);

    let mid_list: api::ActivityList =
        parse(&david.send(get("/api/v1/activity?status=unread")).await);
    let mid_ids: Vec<i64> = mid_list.items.iter().map(|it| it.id).collect();
    assert!(!mid_ids.contains(&root_item), "{mid_ids:?}");
    assert!(mid_ids.contains(&thread_item), "{mid_ids:?}");
    assert!(mid_ids.contains(&other_item), "{mid_ids:?}");

    // Reading the thread clears ONLY that thread's message activity item.
    let thread_read = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/threads/{THREAD}/read"),
            &json!({}),
        ))
        .await;
    assert_eq!(thread_read.status, StatusCode::OK, "{}", thread_read.text());

    let thread_ev = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::ActivityRead(r) if r.item_ids.as_deref() == Some(&[thread_item])),
            |_| false,
        )
        .await;
    let api::SyncPayload::ActivityRead(thread_ev) = thread_ev.payload else {
        unreachable!()
    };
    assert_eq!(thread_ev.unread_count, 1);

    let end_list: api::ActivityList =
        parse(&david.send(get("/api/v1/activity?status=unread")).await);
    let end_ids: Vec<i64> = end_list.items.iter().map(|it| it.id).collect();
    assert_eq!(end_ids, vec![other_item]);
    server.abort();
}

#[tokio::test]
async fn bulk_rooms_read_clears_root_threads_and_activity_items_atomically() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;

    let (second_room, second_msg): (i64, i64) = a
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT m.room_id, m.id FROM messages m \
                 JOIN memberships ms ON ms.room_id = m.room_id \
                 WHERE ms.user_id = ?1 AND m.room_id != ?2 AND m.thread_id IS NULL \
                 ORDER BY m.id DESC LIMIT 1",
                rusqlite::params![DAVID, DESIGNERS],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();

    // Seed unread root + unread thread + root/thread activity items in Designers, and unread + mention in second_room.
    let root_ping = designers_message(&a, None, false, 10).await;
    let thread_ping_msg = designers_message(&a, Some(THREAD), false, 20).await;
    let root_item = item(&a, DAVID, ("Message", root_ping), "mention", 5).await;
    let thread_item = item(&a, DAVID, ("Message", thread_ping_msg), "mention", 4).await;
    let second_item = item(&a, DAVID, ("Message", second_msg), "mention", 3).await;
    unread_from(&a, root_ping).await;
    thread_unread(&a, true).await;
    exec(
        &a,
        "UPDATE memberships SET unread_at = datetime('now'), last_read_message_id = NULL WHERE user_id = ?1 AND room_id = ?2",
        vec![DAVID.into(), second_room.into()],
    )
    .await;

    // Validation bounds & membership scope checks: empty list is a clean 200 no-op,
    // >1000 rooms fails validation, and inaccessible room IDs are skipped cleanly.
    let empty = david
        .write(json_body(
            Method::POST,
            "/api/v1/rooms/read",
            &json!({"roomIds": []}),
        ))
        .await;
    assert_eq!(empty.status, StatusCode::OK, "{}", empty.text());
    assert_eq!(parse::<api::RoomsRead>(&empty).room_ids, Vec::<i64>::new());

    let too_many: Vec<i64> = (1..=1001).collect();
    let over = david
        .write(json_body(
            Method::POST,
            "/api/v1/rooms/read",
            &json!({"roomIds": too_many}),
        ))
        .await;
    assert_eq!(validation_fields(&over), vec!["roomIds"]);

    let missing = david
        .write(json_body(
            Method::POST,
            "/api/v1/rooms/read",
            &json!({"roomIds": [i64::MAX]}),
        ))
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.text());

    // Now mark both rooms read atomically (including a non-existent id to prove partial skip).
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;

    let response = david
        .write(json_body(
            Method::POST,
            "/api/v1/rooms/read",
            &json!({"roomIds": [DESIGNERS, i64::MAX, second_room]}),
        ))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let bulk: api::RoomsRead = parse(&response);
    assert_eq!(bulk.room_ids, vec![DESIGNERS, second_room]);

    // Designers root, Designers thread, and second_room are all read and all 3 activity items cleared!
    let designers = designers_row(&mut david).await;
    assert_eq!(
        (counts(&designers), designers.mention_count),
        ((0, 0, 0), 0)
    );
    let thread_unread_at: Option<String> = a
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT unread_at FROM thread_memberships WHERE thread_id = ?1 AND user_id = ?2",
                [THREAD, DAVID],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(thread_unread_at, None);

    let list: api::ActivityList = parse(&david.send(get("/api/v1/activity?status=unread")).await);
    assert!(list.items.is_empty(), "{:?}", list.items);

    let ev = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::ActivityRead(r) if r.unread_count == 0),
            |_| false,
        )
        .await;
    let api::SyncPayload::ActivityRead(ev) = ev.payload else {
        unreachable!()
    };
    let cleared = ev.item_ids.expect("bulk room read lists cleared item ids");
    assert!(cleared.contains(&root_item), "{cleared:?}");
    assert!(cleared.contains(&thread_item), "{cleared:?}");
    assert!(cleared.contains(&second_item), "{cleared:?}");
    server.abort();
}

#[tokio::test]
async fn connected_viewer_receiving_mention_is_recorded_read_in_activity() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    quiet_designers(&a, "mentions").await;

    // Mark David connected and actively watching Designers (unread_at IS NULL, connected_at = now).
    let now = a.booted.app.db.env().now();
    exec(
        &a,
        "UPDATE memberships SET connected_at = ?, connections = 1 WHERE room_id = ? AND user_id = ?",
        vec![now.to_db().into(), DESIGNERS.into(), DAVID.into()],
    )
    .await;

    // Jason posts a root mention while David is watching the room.
    let live_msg = post_in(
        &mut jason,
        DESIGNERS,
        "connected-mention-1",
        &format!("Hey <@{DAVID}> look here"),
    )
    .await;

    // David's room membership stayed read and advanced to live_msg, and the mention is recorded
    // already read in Activity (badge 0, Unread empty, Read has it, sidebar mentionCount 0).
    let (unread_at, last_read): (Option<String>, Option<i64>) = a
        .db()
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT unread_at, last_read_message_id FROM memberships WHERE room_id = ? AND user_id = ?",
                [DESIGNERS, DAVID],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(unread_at, None);
    assert_eq!(last_read, Some(live_msg.id));

    let unread_count: api::ActivityUnreadCount =
        parse(&david.send(get("/api/v1/activity/unread_count")).await);
    assert_eq!(unread_count.unread_count, 0);

    let unread_list: api::ActivityList =
        parse(&david.send(get("/api/v1/activity?status=unread")).await);
    assert!(unread_list.items.is_empty(), "{:?}", unread_list.items);

    let read_list: api::ActivityList =
        parse(&david.send(get("/api/v1/activity?status=read")).await);
    assert!(
        read_list
            .items
            .iter()
            .any(|it| it.source.message_id == Some(live_msg.id)),
        "{:?}",
        read_list.items
    );
    assert_eq!(designers_row(&mut david).await.mention_count, 0);

    // Once David disconnects, a subsequent mention arrives unread as normal.
    exec(
        &a,
        "UPDATE memberships SET connected_at = NULL, connections = 0 WHERE room_id = ? AND user_id = ?",
        vec![DESIGNERS.into(), DAVID.into()],
    )
    .await;
    let offline_msg = post_in(
        &mut jason,
        DESIGNERS,
        "disconnected-mention-2",
        &format!("Ping <@{DAVID}> while away"),
    )
    .await;

    let unread_count: api::ActivityUnreadCount =
        parse(&david.send(get("/api/v1/activity/unread_count")).await);
    assert_eq!(unread_count.unread_count, 1);
    let unread_list: api::ActivityList =
        parse(&david.send(get("/api/v1/activity?status=unread")).await);
    assert!(
        unread_list
            .items
            .iter()
            .any(|it| it.source.message_id == Some(offline_msg.id)),
        "{:?}",
        unread_list.items
    );
    assert_eq!(designers_row(&mut david).await.mention_count, 1);
}

#[tokio::test]
async fn mark_all_activity_read_dismisses_active_huddle_ring() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let _jason = a.sign_in(JASON).await;
    quiet_designers(&a, "mentions").await;

    let (direct_room_id, grant_id): (i64, i64) = a
        .db()
        .write(|tx| {
            let direct = campfire_db::Room::find_or_create_direct_for(tx, &[JASON, DAVID], JASON)?;
            let session_id: i64 = tx.conn().query_row(
                "SELECT id FROM sessions WHERE user_id = ? ORDER BY id DESC LIMIT 1",
                [JASON],
                |row| row.get(0),
            )?;
            let membership_id: i64 = tx.conn().query_row(
                "SELECT id FROM memberships WHERE room_id = ? AND user_id = ?",
                [direct.id, JASON],
                |row| row.get(0),
            )?;
            let now = tx.now();
            let grant_id: i64 = tx.conn().query_row(
                "INSERT INTO huddle_grants (identity, room_name, session_id, user_id, membership_id, room_id, last_issued_at, last_seen_at, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
                rusqlite::params![
                    format!("huddle-test-s12-{}", direct.id),
                    format!("room-{}", direct.id),
                    session_id,
                    JASON,
                    membership_id,
                    direct.id,
                    now,
                    now,
                    now,
                    now
                ],
                |row| row.get(0),
            )?;
            Ok((direct.id, grant_id))
        })
        .await
        .unwrap();

    let ring_item_id = item(&a, DAVID, ("HuddleGrant", grant_id), "huddle_started", 5).await;

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;

    let response = david
        .write(json_body(Method::POST, "/api/v1/activity/read", &json!({})))
        .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let after: api::ActivityUnreadCount = parse(&response);
    assert_eq!(after.unread_count, 0);

    let mut saw_read = false;
    let mut saw_ring_dismiss = false;
    while !saw_read || !saw_ring_dismiss {
        let event = sync
            .until(
                |event| {
                    matches!(
                        &event.payload,
                        api::SyncPayload::ActivityRead(_) | api::SyncPayload::HuddleRing(_)
                    )
                },
                |_| false,
            )
            .await;
        match event.payload {
            api::SyncPayload::ActivityRead(read) => {
                assert_eq!(read.item_ids, None);
                assert_eq!(read.read_revision, after.unread_revision);
                saw_read = true;
            }
            api::SyncPayload::HuddleRing(ring) => {
                assert_eq!(ring.room_id, direct_room_id);
                assert_eq!(ring.activity_item_id, Some(ring_item_id));
                assert_eq!(ring.state, api::HuddleRingState::Read);
                saw_ring_dismiss = true;
            }
            _ => {}
        }
    }
    server.abort();
}

#[tokio::test]
async fn activity_read_carries_write_transaction_revision_separately_from_later_count_snapshot() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let david = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;

    let first_msg = designers_message(&a, None, false, 10).await;
    let second_msg = designers_message(&a, None, false, 20).await;
    item(&a, DAVID, ("Message", first_msg), "mention", 5).await;

    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;

    // Emit an ActivityItemsRead from a transaction at write_revision R, then immediately commit a
    // newer mention at revision R + 1 so the deferred renderer observes unread_revision > write_revision.
    let (write_revision, later_revision) = a
        .db()
        .write(move |tx| {
            let before_rev: i64 = tx.conn().query_row(
                "SELECT activity_revision FROM users WHERE id = ?",
                [DAVID],
                |row| row.get(0),
            )?;
            let read_rev = before_rev + 1;
            tx.conn().execute(
                "UPDATE users SET activity_revision = ? WHERE id = ?",
                [read_rev, DAVID],
            )?;
            let now = tx.now();
            tx.emit_after_commit(campfire_db::Event::broadcast(
                &campfire_db::models::activity_item::ActivityItemsRead {
                    user_id: DAVID,
                    item_ids: None,
                    read_at: now.to_wire(),
                    write_revision: read_rev,
                    room_ids: Vec::new(),
                },
            ));
            Ok((read_rev, read_rev + 1))
        })
        .await
        .unwrap();

    // Commit a newer unread mention right after (bumps activity_revision to later_revision).
    a.db()
        .write(move |tx| {
            campfire_db::ActivityItem::refresh_unread(tx, DAVID, "Message", second_msg, "mention")?;
            Ok(())
        })
        .await
        .unwrap();

    let ev = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::ActivityRead(r) if r.item_ids.is_none()),
            |_| false,
        )
        .await;
    let api::SyncPayload::ActivityRead(ev) = ev.payload else {
        unreachable!()
    };
    assert_eq!(ev.read_revision, write_revision);
    assert!(
        ev.unread_revision >= write_revision && ev.unread_revision <= later_revision,
        "read_revision={} unread_revision={} later={}",
        ev.read_revision,
        ev.unread_revision,
        later_revision
    );
    server.abort();
}

#[tokio::test]
async fn activity_list_and_item_reads_use_single_sqlite_snapshot() {
    let Some(a) = app(true).await else { return };
    let mut david_reader = a.sign_in(DAVID).await;
    let mut david_writer = a.sign_in(DAVID).await;
    quiet_designers(&a, "mentions").await;

    let msg_a = designers_message(&a, None, false, 10).await;
    item(&a, DAVID, ("Message", msg_a), "mention", 5).await;

    let before: api::ActivityUnreadCount = parse(
        &david_writer
            .send(get("/api/v1/activity/unread_count"))
            .await,
    );
    assert_eq!(before.unread_count, 1);

    // Part A: hold GET /api/v1/activity?status=unread after rows are read and commit POST /activity/read
    // concurrently. The GET response must report rows, unread_count, and unread_revision from one snapshot.
    let list_hold = campfire_api::test_hooks::hold_after_activity_rows(a.db().path(), DAVID);
    let concurrent_mark_all = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), list_hold.reached)
            .await
            .expect("GET /api/v1/activity paused after reading rows")
            .unwrap();
        let read_all = david_writer
            .write(json_body(Method::POST, "/api/v1/activity/read", &json!({})))
            .await;
        assert_eq!(read_all.status, StatusCode::OK, "{}", read_all.text());
        let after_all: api::ActivityUnreadCount = parse(&read_all);
        assert_eq!(after_all.unread_count, 0);
        assert!(after_all.unread_revision > before.unread_revision);
        list_hold.release.send(()).unwrap();
    };
    let (list_reply, ()) = tokio::join!(
        david_reader.send(get("/api/v1/activity?status=unread")),
        concurrent_mark_all
    );
    assert_eq!(list_reply.status, StatusCode::OK, "{}", list_reply.text());
    let list: api::ActivityList = parse(&list_reply);
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].state, api::ActivityState::Unread);
    assert_eq!(
        list.unread_count, 1,
        "unread_count must come from the same snapshot as items"
    );
    assert_eq!(
        list.unread_revision, before.unread_revision,
        "unread_revision must match the pre-commit snapshot that produced the unread row"
    );

    // Part B: hold PATCH /api/v1/activity/:id read-back after reading the item and concurrently read
    // a second item. The PATCH reply must pair its item with the same snapshot's count and revision.
    quiet_designers(&a, "mentions").await;
    let msg_b = designers_message(&a, None, false, 20).await;
    let msg_c = designers_message(&a, None, false, 30).await;
    let item_b = item(&a, DAVID, ("Message", msg_b), "mention", 5).await;
    let item_c = item(&a, DAVID, ("Message", msg_c), "mention", 6).await;

    let before_patch: api::ActivityUnreadCount = parse(
        &david_writer
            .send(get("/api/v1/activity/unread_count"))
            .await,
    );
    assert_eq!(before_patch.unread_count, 2);

    let patch_hold = campfire_api::test_hooks::hold_after_activity_rows(a.db().path(), DAVID);
    let concurrent_second_patch = async {
        tokio::time::timeout(std::time::Duration::from_secs(5), patch_hold.reached)
            .await
            .expect("PATCH /api/v1/activity/:id paused after reading item")
            .unwrap();
        let second = david_writer
            .write(json_body(
                Method::PATCH,
                &format!("/api/v1/activity/{item_c}"),
                &json!({"action": "read"}),
            ))
            .await;
        assert_eq!(second.status, StatusCode::OK, "{}", second.text());
        patch_hold.release.send(()).unwrap();
    };
    let (first_reply, ()) = tokio::join!(
        david_reader.write(json_body(
            Method::PATCH,
            &format!("/api/v1/activity/{item_b}"),
            &json!({"action": "read"}),
        )),
        concurrent_second_patch
    );
    assert_eq!(first_reply.status, StatusCode::OK, "{}", first_reply.text());
    let first: api::ActivityItemChanged = parse(&first_reply);
    let first_item = first.item.as_ref().expect("item returned");
    assert_eq!(first_item.id, item_b);
    assert_eq!(first_item.state, api::ActivityState::Read);
    assert_eq!(
        first.unread_count, 1,
        "PATCH read-back count must come from the same snapshot as the item read"
    );
    assert_eq!(
        first.unread_revision,
        before_patch.unread_revision + 1,
        "PATCH read-back revision must not advance to a concurrent later commit"
    );
}

#[tokio::test]
async fn board_sla_nudge_exposes_thread_creator_id_for_ignore_filtering() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let room_id = 2_950_000_001_i64;
    let thread_id = 2_950_000_002_i64;
    let nudge_id = 2_950_000_003_i64;

    a.db()
        .write(move |tx| {
            let now = tx.now();
            tx.conn().execute_batch("DELETE FROM activity_items")?;
            tx.conn().execute(
                "INSERT INTO rooms (id, creator_id, name, type, created_at, updated_at) VALUES (?, ?, 'SLA Board', 'Rooms::Board', ?, ?)",
                rusqlite::params![room_id, JASON, now, now],
            )?;
            tx.conn().execute(
                "INSERT INTO memberships (room_id, user_id, involvement, created_at, updated_at) VALUES (?, ?, 'everything', ?, ?)",
                rusqlite::params![room_id, DAVID, now, now],
            )?;
            tx.conn().execute(
                "INSERT INTO channel_threads (id, room_id, creator_id, name, work_status, created_at, updated_at, last_activity_at) VALUES (?, ?, ?, 'SLA Thread', 'planned', ?, ?, ?)",
                rusqlite::params![thread_id, room_id, JASON, now, now, now],
            )?;
            tx.conn().execute(
                "INSERT INTO board_sla_nudges (id, room_id, channel_thread_id, recipient_id, work_status, stage, status_entered_at, created_at, updated_at) VALUES (?, ?, ?, ?, 'planned', 'nudge', '2026-03-02 14:00:00', ?, ?)",
                rusqlite::params![nudge_id, room_id, thread_id, DAVID, now, now],
            )?;
            tx.conn().execute(
                "INSERT INTO activity_items (user_id, source_type, source_id, event_type, created_at, updated_at) VALUES (?, 'BoardSlaNudge', ?, 'work_sla', ?, ?)",
                rusqlite::params![DAVID, nudge_id, now, now],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let reply = david.send(get("/api/v1/activity?status=unread")).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let list: api::ActivityList = parse(&reply);
    assert_eq!(list.items.len(), 1);
    assert_eq!(
        list.items[0].source.source_type,
        api::ActivitySourceType::BoardSlaNudge
    );
    assert_eq!(
        list.items[0].source.creator_id,
        Some(JASON),
        "BoardSlaNudge wire creator_id must match SQL activity_author_sql (thread.creator_id)"
    );
    assert!(
        list.users.iter().any(|user| user.id == JASON),
        "thread creator should be included in activity users"
    );

    // Ignoring the thread creator hides the BoardSlaNudge row from GET /api/v1/activity.
    let block = david
        .write(json_body(
            Method::PUT,
            &format!("/api/v1/people/{JASON}/block"),
            &json!({}),
        ))
        .await;
    assert_eq!(block.status, StatusCode::OK, "{}", block.text());

    let hidden_reply = david.send(get("/api/v1/activity?status=unread")).await;
    assert_eq!(
        hidden_reply.status,
        StatusCode::OK,
        "{}",
        hidden_reply.text()
    );
    let hidden: api::ActivityList = parse(&hidden_reply);
    assert!(
        hidden.items.is_empty(),
        "BoardSlaNudge from ignored thread creator must be filtered out"
    );
}

#[tokio::test]
async fn listing_current_activity_batches_excerpts_without_a_writer() {
    let Some(a) = app(true).await else { return };
    let a = a.without_job_runner().await;
    let mut david = a.sign_in(DAVID).await;
    item(&a, DAVID, ("Message", JASONS_REPLY), "mention", 60).await;
    item(&a, DAVID, ("Message", ROOT_MESSAGE), "reply", 30).await;
    a.booted.app.broadcasts.settle_sync().await;
    let before = a.db().write_generation();
    let queries = a.db().capture_read_queries();
    let response = david.send(get("/api/v1/activity")).await;
    a.db().stop_capturing_read_queries();
    let page: api::ActivityList = parse(&response);
    assert!(page.items.len() >= 2);
    assert_eq!(before, a.db().write_generation());
    let queries = queries.lock().unwrap();
    assert_eq!(
        queries
            .iter()
            .filter(|sql| sql
                .to_ascii_lowercase()
                .contains("from action_text_rich_texts"))
            .count(),
        1
    );
}
