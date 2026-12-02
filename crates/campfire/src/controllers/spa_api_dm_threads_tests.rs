//! Threads in direct messages on `/api/v1`: a one-to-one or group conversation takes public
//! threads that every member follows for everything, so a reply reaches the others as unread,
//! Activity and a sidebar badge without an `@`-mention. Only the conversation's members can
//! see them.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use serde_json::{Value, json};

use super::api_tests::{app, get, json_body, parse};
use crate::controllers::presenters::test_support::{
    DAVID, DIRECT_DAVID_JASON, JASON, KEVIN, Reply, TestApp,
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
