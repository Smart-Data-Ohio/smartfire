//! Threads in direct messages on `/api/v1`: a one-to-one or group conversation takes public
//! threads that every member follows for everything, so a reply reaches the others as unread,
//! Activity and a sidebar badge without an `@`-mention. Only the conversation's members can
//! see them.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use serde_json::{Value, json};

use super::api_tests::{Sync, app, get, json_body, parse, serve};
use crate::controllers::presenters::test_support::{
    DAVID, DIRECT_DAVID_JASON, JASON, KEVIN, Reply, Req, TestApp,
};

/// JZ: a plain member who isn't in David and Jason's conversation.
const JZ: i64 = 773523953;

fn message(client_message_id: &str, markdown: &str) -> Value {
    json!({"clientMessageId": client_message_id, "markdownSource": markdown})
}

async fn post_root(a: &TestApp, user: i64, room: i64, client: &str, text: &str) -> api::MessageDTO {
    let mut browser = a.sign_in(user).await;
    let path = format!("/api/v1/rooms/{room}/messages");
    let reply = browser
        .write(json_body(Method::POST, &path, &message(client, text)))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    parse(&reply)
}

async fn start_thread(a: &TestApp, user: i64, room: i64, body: &Value) -> Reply {
    let mut browser = a.sign_in(user).await;
    let path = format!("/api/v1/rooms/{room}/threads");
    browser.write(json_body(Method::POST, &path, body)).await
}

async fn read<T: serde::de::DeserializeOwned>(a: &TestApp, user: i64, path: &str) -> T {
    let reply = a.sign_in(user).await.send(get(path)).await;
    assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
    parse(&reply)
}

#[tokio::test]
async fn a_one_to_one_thread_reaches_the_other_person_without_a_mention() {
    let Some(a) = app(true).await else { return };
    let root = post_root(&a, JASON, DIRECT_DAVID_JASON, "dm-root", "Lunch plans?").await;

    // A private thread makes no sense in a conversation that is already private.
    let secret = json!({
        "parentMessageId": root.id,
        "visibility": "private",
        "name": null,
        "message": message("dm-secret", "Just us"),
    });
    let reply = start_thread(&a, DAVID, DIRECT_DAVID_JASON, &secret).await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );

    let body = json!({
        "parentMessageId": root.id,
        "name": null,
        "message": message("dm-first", "Tacos at noon"),
    });
    let reply = start_thread(&a, DAVID, DIRECT_DAVID_JASON, &body).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let created: api::ThreadCreated = parse(&reply);
    let thread = created.detail.thread;
    assert_eq!(thread.visibility, api::ThreadVisibility::Public);
    assert_eq!(
        created.detail.membership.map(|m| m.involvement),
        Some(api::ThreadInvolvement::Everything)
    );

    // Jason follows it and has it unread, though nobody mentioned him.
    let list: api::ThreadList = read(
        &a,
        JASON,
        &format!("/api/v1/rooms/{DIRECT_DAVID_JASON}/threads"),
    )
    .await;
    let row = list
        .threads
        .iter()
        .find(|row| row.thread.id == thread.id)
        .expect("the DM thread is listed");
    let membership = row.membership.as_ref().expect("Jason follows it");
    assert_eq!(membership.involvement, api::ThreadInvolvement::Everything);
    assert!(membership.unread_at.is_some());

    let activity: api::ActivityList = read(&a, JASON, "/api/v1/activity").await;
    assert!(
        activity.items.iter().any(|item| {
            item.event_type == api::ActivityEventType::ThreadActivity
                && item.source.thread_id == Some(thread.id)
        }),
        "{:?}",
        activity.items
    );

    let sidebar: api::Sidebar = read(&a, JASON, "/api/v1/sidebar").await;
    let row = sidebar
        .rows
        .iter()
        .find(|row| row.room.id == DIRECT_DAVID_JASON)
        .expect("the conversation's row");
    assert!(row.thread_notification_count >= 1, "{row:?}");
    // The conversation's preview stays on its root message, not the thread reply.
    assert_eq!(
        row.last_message.as_ref().map(|last| last.excerpt.as_str()),
        Some("Lunch plans?")
    );

    // Jason answers in the thread, and its replies list both.
    let mut jason = a.sign_in(JASON).await;
    let path = format!("/api/v1/threads/{}/messages", thread.id);
    let reply = jason
        .write(json_body(
            Method::POST,
            &path,
            &message("dm-answer", "Sounds good"),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let page: api::MessagePage = read(&a, DAVID, &path).await;
    assert_eq!(page.messages.len(), 2);

    // David, who started it, may rename and close it.
    let detail: api::ThreadDetail =
        read(&a, DAVID, &format!("/api/v1/threads/{}", thread.id)).await;
    assert!(detail.permissions.can_rename && detail.permissions.can_close);
}

#[tokio::test]
async fn outsiders_cannot_see_or_post_in_a_direct_thread() {
    let Some(a) = app(true).await else { return };
    let root = post_root(&a, JASON, DIRECT_DAVID_JASON, "dm-root", "Just between us").await;
    let body = json!({
        "parentMessageId": root.id,
        "name": "Private chat",
        "message": message("dm-first", "Agreed"),
    });
    let reply = start_thread(&a, DAVID, DIRECT_DAVID_JASON, &body).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let thread = parse::<api::ThreadCreated>(&reply).detail.thread.id;

    let mut kevin = a.sign_in(KEVIN).await;
    for path in [
        format!("/api/v1/rooms/{DIRECT_DAVID_JASON}/threads"),
        format!("/api/v1/threads/{thread}"),
        format!("/api/v1/threads/{thread}/messages"),
    ] {
        let reply = kevin.send(get(&path)).await;
        assert_eq!(
            reply.status,
            StatusCode::NOT_FOUND,
            "{path}: {}",
            reply.text()
        );
    }
    let path = format!("/api/v1/threads/{thread}/messages");
    let reply = kevin
        .write(json_body(Method::POST, &path, &message("intrude", "Hi")))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    let reply = start_thread(&a, KEVIN, DIRECT_DAVID_JASON, &body).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());

    let switcher: api::Switcher = read(&a, KEVIN, "/api/v1/switcher").await;
    assert!(switcher.threads.iter().all(|row| row.thread_id != thread));
}

#[tokio::test]
async fn a_group_thread_takes_forwards_and_shows_in_the_switcher_by_member_names() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let reply = david
        .write(json_body(
            Method::POST,
            "/api/v1/directs",
            &json!({"userIds": [JASON, JZ]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let group = parse::<api::SidebarRow>(&reply).room.id;

    let root = post_root(&a, JZ, group, "group-root", "Offsite agenda").await;
    let body = json!({
        "parentMessageId": root.id,
        "name": "Agenda",
        "message": message("group-first", "First draft"),
    });
    let reply = start_thread(&a, DAVID, group, &body).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let thread = parse::<api::ThreadCreated>(&reply).detail.thread.id;
    for member in [JASON, JZ] {
        let detail: api::ThreadDetail =
            read(&a, member, &format!("/api/v1/threads/{thread}")).await;
        let membership = detail.membership.expect("every member follows it");
        assert_eq!(membership.involvement, api::ThreadInvolvement::Everything);
        assert!(membership.unread_at.is_some());
    }

    let list: api::ForwardDestinationList = read(&a, DAVID, "/api/v1/forward_destinations").await;
    let destination = list
        .destinations
        .iter()
        .find(|row| row.room_id == group)
        .expect("the group is a destination");
    assert!(destination.direct);
    assert_eq!(
        destination.threads.iter().map(|t| t.id).collect::<Vec<_>>(),
        [thread]
    );
    let path = format!("/api/v1/messages/{}/forwards", root.id);
    let forward = json!({"note": null, "destinations": [{"roomId": group, "threadId": thread}]});
    let reply = david.write(json_body(Method::POST, &path, &forward)).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let forwarded: api::ForwardResult = parse(&reply);
    assert_eq!(forwarded.forwards[0].thread_id, Some(thread));

    let switcher: api::Switcher = read(&a, DAVID, "/api/v1/switcher").await;
    let row = switcher
        .threads
        .iter()
        .find(|row| row.thread_id == thread)
        .expect("the group thread is in the switcher");
    let name = row
        .room_name
        .as_deref()
        .expect("an unnamed group is named by its members");
    assert!(name.contains(" and "), "{name}");
}

/// A group conversation `creator` starts with `others`.
async fn group(a: &TestApp, creator: i64, others: &[i64]) -> i64 {
    let mut browser = a.sign_in(creator).await;
    let reply = browser
        .write(json_body(
            Method::POST,
            "/api/v1/directs",
            &json!({"userIds": others}),
        ))
        .await;
    // A note to self may already exist, so it's found rather than created.
    assert!(reply.status.is_success(), "{}", reply.text());
    parse::<api::SidebarRow>(&reply).room.id
}

/// A thread `starter` opens in `room` on a fresh root message.
async fn thread_in(a: &TestApp, starter: i64, room: i64, name: &str) -> i64 {
    let root = post_root(a, starter, room, &format!("{name}-root"), name).await;
    let body = json!({
        "parentMessageId": root.id,
        "name": name,
        "message": message(&format!("{name}-first"), "First"),
    });
    let reply = start_thread(a, starter, room, &body).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    parse::<api::ThreadCreated>(&reply).detail.thread.id
}

async fn reply_in(a: &TestApp, user: i64, thread: i64, client: &str) {
    let mut browser = a.sign_in(user).await;
    let path = format!("/api/v1/threads/{thread}/messages");
    let reply = browser
        .write(json_body(Method::POST, &path, &message(client, "More")))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
}

async fn involvement(a: &TestApp, user: i64, thread: i64) -> Option<api::ThreadInvolvement> {
    let detail: api::ThreadDetail = read(a, user, &format!("/api/v1/threads/{thread}")).await;
    detail.membership.map(|membership| membership.involvement)
}

#[tokio::test]
async fn leaving_a_direct_thread_sticks_through_later_replies() {
    let Some(a) = app(true).await else { return };
    let room = group(&a, DAVID, &[JASON, KEVIN]).await;
    let thread = thread_in(&a, DAVID, room, "Leaving").await;

    // Jason leaves on `/api/v1`, Kevin on the classic route.
    let mut jason = a.sign_in(JASON).await;
    let reply = jason
        .write(
            Req::new(Method::DELETE, &format!("/api/v1/threads/{thread}/join"))
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    let mut kevin = a.sign_in(KEVIN).await;
    let reply = kevin
        .write(
            Req::new(
                Method::DELETE,
                &format!("/rooms/{room}/threads/{thread}/leave"),
            )
            .header("accept", "application/json"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());

    reply_in(&a, DAVID, thread, "after-leave").await;
    assert_eq!(involvement(&a, JASON, thread).await, None);
    assert_eq!(involvement(&a, KEVIN, thread).await, None);

    // Joining again, or replying, follows it for everything once more.
    let reply = jason
        .write(Req::new(
            Method::POST,
            &format!("/api/v1/threads/{thread}/join"),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        involvement(&a, JASON, thread).await,
        Some(api::ThreadInvolvement::Everything)
    );
    reply_in(&a, KEVIN, thread, "kevin-back").await;
    assert_eq!(
        involvement(&a, KEVIN, thread).await,
        Some(api::ThreadInvolvement::Everything)
    );
}

#[tokio::test]
async fn people_added_to_a_group_follow_its_threads() {
    let Some(a) = app(true).await else { return };
    let room = group(&a, DAVID, &[JASON, JZ]).await;
    let thread = thread_in(&a, DAVID, room, "Added").await;
    let mut david = a.sign_in(DAVID).await;
    let reply = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/directs/{room}/members"),
            &json!({"userIds": [KEVIN]}),
        ))
        .await;
    assert!(reply.status.is_success(), "{}", reply.text());
    assert_eq!(
        involvement(&a, KEVIN, thread).await,
        Some(api::ThreadInvolvement::Everything)
    );
    reply_in(&a, DAVID, thread, "welcome").await;
    let detail: api::ThreadDetail = read(&a, KEVIN, &format!("/api/v1/threads/{thread}")).await;
    assert!(detail.membership.and_then(|m| m.unread_at).is_some());
}

/// The person who happened to send a conversation's first message (the room's creator) gets no
/// say over the other person's threads; the thread's creator and administrators do.
#[tokio::test]
async fn direct_threads_are_moderated_by_their_creator_and_administrators() {
    let Some(a) = app(true).await else { return };
    // Kevin starts the group, so he is its room creator; Jason is an administrator.
    let room = group(&a, KEVIN, &[JZ, JASON]).await;
    let thread = thread_in(&a, JZ, room, "Moderation").await;
    let detail_path = format!("/api/v1/threads/{thread}");

    let detail: api::ThreadDetail = read(&a, KEVIN, &detail_path).await;
    let permissions = detail.permissions;
    assert!(!permissions.can_delete && !permissions.can_lock && !permissions.can_rename);
    let mut kevin = a.sign_in(KEVIN).await;
    let reply = kevin
        .write(json_body(
            Method::PATCH,
            &detail_path,
            &json!({"status": "locked"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
    let reply = kevin
        .write(Req::new(Method::DELETE, &detail_path).header("accept", "application/json"))
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
    let reply = kevin
        .write(
            Req::new(Method::DELETE, &format!("/rooms/{room}/threads/{thread}"))
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());

    // JZ started it: she may lock and unlock it.
    let detail: api::ThreadDetail = read(&a, JZ, &detail_path).await;
    assert!(detail.permissions.can_delete && detail.permissions.can_lock);
    let mut jz = a.sign_in(JZ).await;
    for status in ["locked", "active"] {
        let reply = jz
            .write(json_body(
                Method::PATCH,
                &detail_path,
                &json!({"status": status}),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{status}: {}", reply.text());
    }

    // Jason, an administrator in the conversation, may delete it.
    let detail: api::ThreadDetail = read(&a, JASON, &detail_path).await;
    assert!(detail.permissions.can_delete && detail.permissions.can_lock);
    let mut jason = a.sign_in(JASON).await;
    let reply = jason
        .write(Req::new(Method::DELETE, &detail_path).header("accept", "application/json"))
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
}

/// An administrator outside a conversation can't see its threads either, on either route.
#[tokio::test]
async fn administrators_outside_a_conversation_get_not_found() {
    let Some(a) = app(true).await else { return };
    let room = group(&a, KEVIN, &[JZ]).await;
    let thread = thread_in(&a, KEVIN, room, "Isolated").await;
    let mut david = a.sign_in(DAVID).await;
    for path in [
        format!("/api/v1/rooms/{room}/threads"),
        format!("/api/v1/threads/{thread}"),
        format!("/api/v1/threads/{thread}/messages"),
    ] {
        let reply = david.send(get(&path)).await;
        assert_eq!(
            reply.status,
            StatusCode::NOT_FOUND,
            "{path}: {}",
            reply.text()
        );
    }
    let path = format!("/api/v1/threads/{thread}");
    let reply = david
        .write(Req::new(Method::DELETE, &path).header("accept", "application/json"))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    // A visibility change is refused only after the lookup, so it's a 404 here too.
    let reply = david
        .write(
            Req::new(Method::PATCH, &format!("/rooms/{room}/threads/{thread}"))
                .header("accept", "application/json")
                .form(&[("thread[visibility]", "private")]),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
}

#[tokio::test]
async fn a_note_to_self_takes_threads() {
    let Some(a) = app(true).await else { return };
    let room = group(&a, DAVID, &[]).await;
    let thread = thread_in(&a, DAVID, room, "Reminders").await;
    reply_in(&a, DAVID, thread, "note-reply").await;

    let list: api::ThreadList = read(&a, DAVID, &format!("/api/v1/rooms/{room}/threads")).await;
    let row = list
        .threads
        .iter()
        .find(|row| row.thread.id == thread)
        .expect("the note's thread is listed");
    assert_eq!(row.thread.name, "Reminders");
    let membership = row.membership.as_ref().expect("David follows it");
    assert_eq!(membership.involvement, api::ThreadInvolvement::Everything);
    // Nobody else writes in a note to self, so it never goes unread.
    assert!(membership.unread_at.is_none());
    let page: api::MessagePage =
        read(&a, DAVID, &format!("/api/v1/threads/{thread}/messages")).await;
    assert_eq!(page.messages.len(), 2);

    let switcher: api::Switcher = read(&a, DAVID, "/api/v1/switcher").await;
    let row = switcher
        .threads
        .iter()
        .find(|row| row.thread_id == thread)
        .expect("the note's thread is in the switcher");
    assert_eq!(row.room_name.as_deref(), Some("David"));
}

/// A legacy hidden conversation (`involvement = 'invisible'`) is left out of the switcher's
/// rooms, but its threads are still listed, so each carries its room's kind.
#[tokio::test]
async fn the_switcher_types_threads_in_a_hidden_conversation_as_direct() {
    let Some(a) = app(true).await else { return };
    let thread = thread_in(&a, JASON, DIRECT_DAVID_JASON, "Hidden").await;
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE memberships SET involvement = 'invisible' WHERE room_id = ? AND user_id = ?",
                [DIRECT_DAVID_JASON, DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let switcher: api::Switcher = read(&a, DAVID, "/api/v1/switcher").await;
    assert!(
        switcher
            .rooms
            .iter()
            .all(|room| room.room_id != DIRECT_DAVID_JASON)
    );
    let row = switcher
        .threads
        .iter()
        .find(|row| row.thread_id == thread)
        .expect("the hidden conversation's thread is in the switcher");
    assert_eq!(row.room_kind, api::RoomKind::Direct);
}

#[tokio::test]
async fn closing_a_conversation_reads_its_threads() {
    let Some(a) = app(true).await else { return };
    let thread = thread_in(&a, DAVID, DIRECT_DAVID_JASON, "Closing").await;
    let detail: api::ThreadDetail = read(&a, JASON, &format!("/api/v1/threads/{thread}")).await;
    assert!(detail.membership.and_then(|m| m.unread_at).is_some());

    let mut jason = a.sign_in(JASON).await;
    let (addr, server) = serve(&a).await;
    let mut sync = Sync::connect(addr, &jason.cookie_header(), &[]).await;
    sync.welcome().await;
    let reply = jason
        .write(Req::new(
            Method::POST,
            &format!("/api/v1/directs/{DIRECT_DAVID_JASON}/close"),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    // Jason's other tabs drop the thread's unread badge too.
    let event = sync
        .until(
            |event| matches!(event.payload, api::SyncPayload::ThreadRead(_)),
            |_| false,
        )
        .await;
    assert_eq!(
        (event.topic.as_str(), event.payload),
        (
            "user",
            api::SyncPayload::ThreadRead(api::ThreadRead {
                thread_id: thread,
                room_id: DIRECT_DAVID_JASON,
            })
        )
    );
    server.abort();
    let detail: api::ThreadDetail = read(&a, JASON, &format!("/api/v1/threads/{thread}")).await;
    assert!(
        detail
            .membership
            .expect("still following")
            .unread_at
            .is_none()
    );
    let activity: api::ActivityList = read(&a, JASON, "/api/v1/activity").await;
    assert!(
        activity
            .items
            .iter()
            .filter(|item| item.source.thread_id == Some(thread))
            .all(|item| item.read_at.is_some()),
        "{:?}",
        activity.items
    );
}
