//! The S2 directory endpoints on `/api/v1` (`campfire_api::directory`): direct messages, a
//! room's members and files, stars and the switcher. Each answers in the contract's shape; the
//! direct room changes and new messages publish `sidebar.row.upserted`, and the classic frames of
//! the broadcasts these touch are byte-for-byte the same with the sync engine on.

use std::time::Duration;

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use serde_json::json;

use super::api_tests::{ALL_PETS, Sync, app, get, json_body, parse, serve, tag};
use crate::controllers::presenters::test_support::{
    BENDER, DAVID, DIRECT_DAVID_JASON, JASON, KEVIN, Reply,
};

/// A closed room of David, Jason, Kevin, JZ, Mallory (banned) and Deploy Bot, with five files.
const DESIGNERS: i64 = 654632876;
/// David, Jason, Kevin and JZ's group direct message.
const GROUP: i64 = 699448329;
const JZ: i64 = 773523953;
const DEPLOY_BOT: i64 = 773523956;
const LONELY_LOU: i64 = 773523958;
const NEW_MEMBER: i64 = 773523959;
/// Deactivated.
const RITA: i64 = 773523954;

fn status_and_tag(reply: &Reply) -> (StatusCode, String) {
    (reply.status, tag(reply))
}

fn upserted(user_topic: bool, room_id: i64) -> impl Fn(&api::SyncEvent) -> bool {
    move |event| {
        matches!(&event.payload, api::SyncPayload::SidebarRowUpserted(row) if row.room.id == room_id)
            && (!user_topic || event.topic.starts_with("user"))
    }
}

fn row_of(event: &api::SyncEvent) -> &api::SidebarRow {
    let api::SyncPayload::SidebarRowUpserted(row) = &event.payload else {
        unreachable!()
    };
    row
}

#[tokio::test]
async fn full_name_sidebar_rows_follow_a_members_profile_rename() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;

    let reply = jason
        .write(json_body(
            Method::PATCH,
            "/api/v1/settings/profile",
            &json!({"name": "Jason Full Name", "nickname": null}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let event = sync
        .until(upserted(true, DIRECT_DAVID_JASON), |_| false)
        .await;
    assert_eq!(row_of(&event).sidebar_display_name, "Jason Full Name");
    assert_eq!(row_of(&event).display_name, "Jason Full Name");

    let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
    let row = sidebar
        .rows
        .iter()
        .find(|row| row.room.id == DIRECT_DAVID_JASON)
        .unwrap();
    assert_eq!(row.sidebar_display_name, "Jason Full Name");
    assert_eq!(row.display_name, "Jason Full Name");
    let detail: api::RoomDetail = parse(
        &david
            .send(get(&format!("/api/v1/rooms/{DIRECT_DAVID_JASON}")))
            .await,
    );
    assert_eq!(detail.display_name, "Jason Full Name");
    let reply = david
        .write(json_body(
            Method::POST,
            "/api/v1/directs",
            &json!({"userIds": [JASON]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let row: api::SidebarRow = parse(&reply);
    assert_eq!(row.sidebar_display_name, "Jason Full Name");
    assert_eq!(row.display_name, "Jason Full Name");

    server.abort();
}

#[tokio::test]
async fn direct_candidates_and_stars() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let list: api::DirectCandidateList =
        parse(&david.send(get("/api/v1/directs/candidates")).await);
    let ids: Vec<i64> = list.candidates.iter().map(|c| c.user_id).collect();
    assert_eq!(ids[0], DAVID, "the viewer leads, for their note-to-self");
    assert!(!ids.contains(&RITA), "{ids:?}");
    for id in [JASON, KEVIN, JZ, BENDER, DEPLOY_BOT, LONELY_LOU, NEW_MEMBER] {
        assert!(ids.contains(&id), "{id}: {ids:?}");
    }
    let bender = list
        .candidates
        .iter()
        .find(|c| c.user_id == BENDER)
        .unwrap();
    assert!(bender.agent);
    assert!(list.candidates.iter().all(|c| !c.starred));
    let mut listed: Vec<i64> = list.users.iter().map(|user| user.id).collect();
    listed.sort();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(listed, sorted);

    let star = format!("/api/v1/users/{KEVIN}/star");
    for _ in 0..2 {
        let reply = david.write(json_body(Method::PUT, &star, &json!({}))).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(
            parse::<api::StarState>(&reply),
            api::StarState {
                user_id: KEVIN,
                starred: true
            }
        );
    }
    let list: api::DirectCandidateList =
        parse(&david.send(get("/api/v1/directs/candidates")).await);
    assert_eq!(list.candidates[1].user_id, KEVIN, "starred next");
    assert!(list.candidates[1].starred);
    let members: api::MemberList = parse(
        &david
            .send(get(&format!("/api/v1/rooms/{DESIGNERS}/members")))
            .await,
    );
    assert!(
        members
            .members
            .iter()
            .any(|m| m.user_id == KEVIN && m.starred)
    );

    let reply = david
        .write(json_body(Method::DELETE, &star, &json!({})))
        .await;
    assert_eq!(
        parse::<api::StarState>(&reply),
        api::StarState {
            user_id: KEVIN,
            starred: false
        }
    );
    let reply = david
        .write(json_body(
            Method::PUT,
            &format!("/api/v1/users/{DAVID}/star"),
            &json!({}),
        ))
        .await;
    assert_eq!(
        status_and_tag(&reply),
        (StatusCode::UNPROCESSABLE_ENTITY, "Validation".into())
    );
    let reply = david
        .write(json_body(
            Method::PUT,
            "/api/v1/users/999999/star",
            &json!({}),
        ))
        .await;
    assert_eq!(
        status_and_tag(&reply),
        (StatusCode::NOT_FOUND, "NotFound".into())
    );
}

#[tokio::test]
async fn opening_a_direct_room_answers_its_sidebar_row() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let kevin = a.sign_in(KEVIN).await;
    let mut sync = Sync::connect(addr, &kevin.cookie_header(), &[]).await;
    sync.welcome().await;

    // The one with Jason exists.
    let reply = david
        .write(json_body(
            Method::POST,
            "/api/v1/directs",
            &json!({"userIds": [JASON]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let row: api::SidebarRow = parse(&reply);
    assert_eq!(row.room.id, DIRECT_DAVID_JASON);
    assert_eq!(row.direct_member_ids, [JASON]);

    // A new group; inactive people are left out.
    let reply = david
        .write(json_body(
            Method::POST,
            "/api/v1/directs",
            &json!({"userIds": [KEVIN, LONELY_LOU, RITA]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let row: api::SidebarRow = parse(&reply);
    let mut members = row.direct_member_ids.clone();
    members.sort();
    assert_eq!(members, [KEVIN, LONELY_LOU]);
    let event = sync.until(upserted(true, row.room.id), |_| false).await;
    assert_eq!(event.topic, "user");
    let mut members = row_of(&event).direct_member_ids.clone();
    members.sort();
    assert_eq!(members, [DAVID, LONELY_LOU]);
    // The same people get the same room.
    let reply = david
        .write(json_body(
            Method::POST,
            "/api/v1/directs",
            &json!({"userIds": [LONELY_LOU, KEVIN]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(parse::<api::SidebarRow>(&reply).room.id, row.room.id);

    // Missing people refuse the whole selection, including a mixed group.
    let reply = david
        .write(json_body(
            Method::POST,
            "/api/v1/directs",
            &json!({"userIds": [JASON, KEVIN, JZ, BENDER, DEPLOY_BOT, LONELY_LOU, NEW_MEMBER, 1, 2, 3]}),
        ))
        .await;
    assert_eq!(
        status_and_tag(&reply),
        (StatusCode::NOT_FOUND, "NotFound".into())
    );
    // Only the first ten ids count, and only active people among them.
    let reply = david
        .write(json_body(
            Method::POST,
            "/api/v1/directs",
            &json!({"userIds": [JASON, KEVIN, JZ, BENDER, DEPLOY_BOT, LONELY_LOU, NEW_MEMBER, JASON, JZ, RITA, 999999999]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    assert_eq!(parse::<api::SidebarRow>(&reply).direct_member_ids.len(), 7);
    server.abort();
}

#[tokio::test]
async fn growing_and_renaming_a_group_publishes_each_members_row() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let jason = a.sign_in(JASON).await;
    let mut sync = Sync::connect(addr, &jason.cookie_header(), &[]).await;
    sync.welcome().await;

    let members = format!("/api/v1/directs/{GROUP}/members");
    let reply = david
        .write(json_body(
            Method::POST,
            &members,
            &json!({"userIds": [LONELY_LOU, JZ]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let detail: api::RoomDetail = parse(&reply);
    assert!(detail.direct_member_ids.contains(&LONELY_LOU), "{detail:?}");
    assert_eq!(detail.member_count, 5);
    let event = sync.until(upserted(true, GROUP), |_| false).await;
    assert_eq!(event.topic, "user");
    assert!(row_of(&event).direct_member_ids.contains(&LONELY_LOU));

    // Nobody new is a no-op: the room as it is, and no event.
    let reply = david
        .write(json_body(Method::POST, &members, &json!({"userIds": [JZ]})))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(parse::<api::RoomDetail>(&reply).member_count, 5);
    // A one-to-one room, and a room Kevin isn't in.
    let reply = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/directs/{DIRECT_DAVID_JASON}/members"),
            &json!({"userIds": [KEVIN]}),
        ))
        .await;
    assert_eq!(
        status_and_tag(&reply),
        (StatusCode::UNPROCESSABLE_ENTITY, "Validation".into())
    );
    for path in [
        format!("/api/v1/directs/{DIRECT_DAVID_JASON}/members"),
        format!("/api/v1/directs/{DESIGNERS}/members"),
    ] {
        let reply = kevin
            .write(json_body(Method::POST, &path, &json!({"userIds": [JZ]})))
            .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{path}");
    }

    let rename = format!("/api/v1/directs/{GROUP}");
    let reply = david
        .write(json_body(
            Method::PATCH,
            &rename,
            &json!({"name": "  Launch crew "}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let detail: api::RoomDetail = parse(&reply);
    assert_eq!(detail.display_name, "Launch crew");
    sync.until(
        |event| upserted(true, GROUP)(event) && row_of(event).display_name == "Launch crew",
        |_| false,
    )
    .await;
    let reply = david
        .write(json_body(
            Method::PATCH,
            &rename,
            &json!({"name": "x".repeat(101)}),
        ))
        .await;
    assert_eq!(
        status_and_tag(&reply),
        (StatusCode::UNPROCESSABLE_ENTITY, "Validation".into())
    );
    let reply = david
        .write(json_body(Method::PATCH, &rename, &json!({"name": null})))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_ne!(parse::<api::RoomDetail>(&reply).display_name, "Launch crew");
    let reply = david
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/directs/{DIRECT_DAVID_JASON}"),
            &json!({"name": "Us"}),
        ))
        .await;
    assert_eq!(
        status_and_tag(&reply),
        (StatusCode::UNPROCESSABLE_ENTITY, "Validation".into())
    );
    server.abort();
}

#[tokio::test]
async fn members_files_and_the_switcher() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let list: api::MemberList = parse(
        &david
            .send(get(&format!("/api/v1/rooms/{DESIGNERS}/members")))
            .await,
    );
    let ids: Vec<i64> = list.members.iter().map(|m| m.user_id).collect();
    assert_eq!(
        ids,
        [DAVID, DEPLOY_BOT, JASON, JZ, KEVIN],
        "active, by name"
    );
    assert_eq!(list.users.iter().map(|u| u.id).collect::<Vec<_>>(), ids);
    let bot = list
        .members
        .iter()
        .find(|m| m.user_id == DEPLOY_BOT)
        .unwrap();
    assert_eq!(bot.presence, api::Presence::Offline);
    let reply = kevin
        .send(get(&format!("/api/v1/rooms/{ALL_PETS}/members")))
        .await;
    assert_eq!(
        status_and_tag(&reply),
        (StatusCode::NOT_FOUND, "NotFound".into())
    );

    let files: api::FileList = parse(
        &david
            .send(get(&format!("/api/v1/rooms/{DESIGNERS}/files")))
            .await,
    );
    assert_eq!(files.files.len(), 5, "{files:?}");
    assert_eq!(files.next_page, None);
    for pair in files.files.windows(2) {
        assert!(pair[0].created_at >= pair[1].created_at);
    }
    let names = |list: &api::FileList| {
        let mut names: Vec<String> = list
            .files
            .iter()
            .map(|file| file.attachment.filename.clone())
            .collect();
        names.sort();
        names
    };
    let images: api::FileList = parse(
        &david
            .send(get(&format!("/api/v1/rooms/{DESIGNERS}/files?type=images")))
            .await,
    );
    assert_eq!(names(&images), ["black_hole.jpg", "moon.jpg", "pixel.bmp"]);
    let moon: api::FileList = parse(
        &david
            .send(get(&format!(
                "/api/v1/rooms/{DESIGNERS}/files?filename=MOON&page=1"
            )))
            .await,
    );
    assert_eq!(names(&moon), ["moon.jpg"]);
    let creator = moon.files[0].creator_id;
    assert!(moon.users.iter().any(|user| user.id == creator));
    let beyond: api::FileList = parse(
        &david
            .send(get(&format!("/api/v1/rooms/{DESIGNERS}/files?page=2")))
            .await,
    );
    assert!(beyond.files.is_empty() && beyond.next_page.is_none());
    let reply = kevin
        .send(get(&format!("/api/v1/rooms/{ALL_PETS}/files")))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);

    let switcher: api::Switcher = parse(&david.send(get("/api/v1/switcher")).await);
    let room = |id: i64| switcher.rooms.iter().find(|room| room.room_id == id);
    assert_eq!(
        room(DESIGNERS).map(|r| r.kind),
        Some(api::SwitcherRoomKind::Channel)
    );
    assert_eq!(
        room(DIRECT_DAVID_JASON).map(|r| r.kind),
        Some(api::SwitcherRoomKind::Dm)
    );
    assert_eq!(
        room(DIRECT_DAVID_JASON).map(|r| r.name.as_str()),
        Some("Jason")
    );
    assert_eq!(
        room(GROUP).map(|r| r.kind),
        Some(api::SwitcherRoomKind::Group)
    );
    let jason = switcher
        .people
        .iter()
        .find(|person| person.user_id == JASON)
        .unwrap();
    assert_eq!(jason.direct_room_id, Some(DIRECT_DAVID_JASON));
    assert!(
        switcher
            .people
            .iter()
            .all(|person| ![DAVID, BENDER, DEPLOY_BOT, RITA].contains(&person.user_id))
    );
    let lou = switcher
        .people
        .iter()
        .find(|person| person.user_id == LONELY_LOU)
        .unwrap();
    assert_eq!(lou.direct_room_id, None);
    let mut people: Vec<i64> = switcher.people.iter().map(|p| p.user_id).collect();
    people.sort();
    assert_eq!(
        switcher.users.iter().map(|u| u.id).collect::<Vec<_>>(),
        people
    );
    assert!(!switcher.threads.is_empty() && switcher.threads.len() <= 15);
}

#[tokio::test]
async fn switcher_keeps_two_member_groups_separate_from_the_people_shortcut() {
    let Some(a) = app(true).await else { return };
    let group = a
        .db()
        .write(|tx| {
            Ok(campfire_db::Room::create_named_direct_for(
                tx,
                "Slack group",
                DAVID,
                &[DAVID, LONELY_LOU],
            )?
            .id)
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    let direct_room = |switcher: &api::Switcher| {
        switcher
            .people
            .iter()
            .find(|person| person.user_id == LONELY_LOU)
            .unwrap()
            .direct_room_id
    };

    for (name, key) in [
        (Some("Slack group"), Some(format!("group:{group}"))),
        (None, Some(format!("group:{group}"))),
        (None, Some(format!("dm:legacy#{group}"))),
        (Some("Legacy group"), None),
    ] {
        a.db()
            .write(move |tx| {
                tx.conn().execute(
                    "UPDATE rooms SET name=?, direct_member_key=? WHERE id=?",
                    rusqlite::params![name, key, group],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let switcher: api::Switcher = parse(&david.send(get("/api/v1/switcher")).await);
        assert_eq!(direct_room(&switcher), None, "name: {name:?}");
        assert!(switcher.rooms.iter().any(|row| row.room_id == group));
    }

    let reply = david
        .write(json_body(
            Method::POST,
            "/api/v1/directs",
            &json!({"userIds":[LONELY_LOU]}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let pair = parse::<api::SidebarRow>(&reply).room.id;
    assert_ne!(pair, group);
    let switcher: api::Switcher = parse(&david.send(get("/api/v1/switcher")).await);
    assert_eq!(direct_room(&switcher), Some(pair));
    assert!(switcher.rooms.iter().any(|row| row.room_id == group));
}

#[tokio::test]
async fn a_new_message_upserts_each_unread_members_row() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let jason = a.sign_in(JASON).await;
    let mut sync = Sync::connect(addr, &jason.cookie_header(), &[]).await;
    sync.welcome().await;
    let body = json!({"clientMessageId": "row-ping", "markdownSource": "Counting rows"});
    let reply = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/rooms/{DESIGNERS}/messages"),
            &body,
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let unread = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::RoomUnread(unread) if unread.room_id == DESIGNERS),
            |_| false,
        )
        .await;
    assert_eq!(unread.topic, "user");
    let event = sync.until(upserted(true, DESIGNERS), |_| false).await;
    let row = row_of(&event);
    assert!(row.unread_count >= 1, "{event:?}");
    assert!(row.membership.unread_at.is_some(), "{event:?}");
    // Only once: `message_create` publishes it, and the sink's unread ping doesn't again. Give a
    // second copy time to come, then mark the end with an event published at once.
    tokio::time::sleep(Duration::from_millis(300)).await;
    a.booted.app.broadcasts.sync_row_removed(JASON, 1);
    sync.until(
        |event| matches!(&event.payload, api::SyncPayload::SidebarRowRemoved(removed) if removed.room_id == 1),
        upserted(false, DESIGNERS),
    )
    .await;
    server.abort();
}

#[tokio::test]
async fn the_note_to_self_is_offered_first_and_never_goes_unread() {
    let Some(a) = app(true).await else { return };
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    // David's other device.
    let phone = a.sign_in(DAVID).await;
    let mut sync = Sync::connect(addr, &phone.cookie_header(), &[]).await;
    sync.welcome().await;

    // Before it exists, the sidebar offers it first, and so does the picker.
    let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
    assert_eq!(sidebar.direct_placeholder_user_ids.first(), Some(&DAVID));
    assert!(sidebar.users.iter().any(|user| user.id == DAVID));
    assert!(
        !sidebar
            .rows
            .iter()
            .any(|row| row.direct_member_ids == [DAVID])
    );
    let list: api::DirectCandidateList =
        parse(&david.send(get("/api/v1/directs/candidates")).await);
    assert_eq!(list.candidates[0].user_id, DAVID);

    // Opening it with nobody creates it; naming only yourself opens the same room.
    let open = |ids: serde_json::Value| {
        json_body(Method::POST, "/api/v1/directs", &json!({"userIds": ids}))
    };
    let reply = david.write(open(json!([]))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let row: api::SidebarRow = parse(&reply);
    let room = row.room.id;
    assert_eq!(row.direct_member_ids, [DAVID]);
    assert_eq!(row.note_to_self, Some(true));
    let detail: api::RoomDetail = parse(&david.send(get(&format!("/api/v1/rooms/{room}"))).await);
    assert_eq!(detail.note_to_self, Some(true));
    let event = sync.until(upserted(true, room), |_| false).await;
    assert_eq!(row_of(&event).direct_member_ids, [DAVID]);
    let reply = david.write(open(json!([DAVID]))).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(parse::<api::SidebarRow>(&reply).room.id, room);
    // Yourself and someone else is just the conversation with them.
    let reply = david.write(open(json!([DAVID, JASON]))).await;
    assert_eq!(parse::<api::SidebarRow>(&reply).room.id, DIRECT_DAVID_JASON);

    let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
    assert!(
        !sidebar.direct_placeholder_user_ids.contains(&DAVID),
        "{sidebar:?}"
    );
    assert!(sidebar.rows.iter().any(|row| row.room.id == room));
    assert_eq!(sidebar.note_to_self_room_id, Some(room));
    let others: Vec<_> = sidebar
        .rows
        .iter()
        .filter(|row| row.note_to_self.is_some())
        .collect();
    assert_eq!(others.len(), 1, "{others:?}");

    // Your own messages, a mention of yourself included, never make it unread or notify you on
    // any device, and push nothing.
    let posts = format!("/api/v1/rooms/{room}/messages");
    for (n, text) in [
        "Buy milk".to_owned(),
        format!("Remind <@{DAVID}> about the report"),
    ]
    .into_iter()
    .enumerate()
    {
        let body = json!({"clientMessageId": format!("note-{n}"), "markdownSource": text});
        let reply = david.write(json_body(Method::POST, &posts, &body)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
        let message: api::MessageDTO = parse(&reply);
        let rich_text = a.booted.app.db.env().rich_text.clone();
        let now = a.booted.app.db.env().now();
        let pushes = a
            .db()
            .read(move |conn| {
                let message = campfire_db::Message::find(conn, message.id)?;
                Ok(campfire_db::PushSubscription::pushes_for(conn, &*rich_text, &message, now)?.1)
            })
            .await
            .unwrap();
        assert!(pushes.is_empty(), "{pushes:?}");
    }
    let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
    let row = sidebar.rows.iter().find(|row| row.room.id == room).unwrap();
    assert_eq!(row.membership.unread_at, None, "{row:?}");
    assert_eq!(
        (
            row.unread_count,
            row.mention_count,
            row.notification_count,
            row.thread_notification_count
        ),
        (0, 0, 0, 0),
        "{row:?}"
    );
    assert_eq!(
        row.last_message.as_ref().map(|last| last.creator_id),
        Some(DAVID)
    );
    // The other device hears no unread for it; a removal published at once marks the end.
    tokio::time::sleep(Duration::from_millis(300)).await;
    a.booted.app.broadcasts.sync_row_removed(DAVID, 1);
    sync.until(
        |event| matches!(&event.payload, api::SyncPayload::SidebarRowRemoved(removed) if removed.room_id == 1),
        |event| match &event.payload {
            api::SyncPayload::RoomUnread(unread) => unread.room_id == room,
            api::SyncPayload::SidebarRowUpserted(row) => {
                row.room.id == room && (row.membership.unread_at.is_some() || row.notification_count > 0)
            }
            _ => false,
        },
    )
    .await;

    // Hidden, it's offered again, and opening it shows it again.
    let reply = david
        .write(json_body(
            Method::PUT,
            &format!("/api/v1/rooms/{room}/involvement"),
            &json!({"involvement": "invisible"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
    assert_eq!(sidebar.direct_placeholder_user_ids.first(), Some(&DAVID));
    // Hidden, it is still known, so its labels elsewhere still say "(you)".
    assert_eq!(sidebar.note_to_self_room_id, Some(room));
    let reply = david.write(open(json!([]))).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let row: api::SidebarRow = parse(&reply);
    assert_eq!(
        (row.room.id, row.membership.involvement),
        (room, api::Involvement::Everything)
    );
    server.abort();
}

/// A group whose other members all left keeps its own key, so it is never the note-to-self:
/// the sidebar still offers that, opening it makes a separate room, and the group keeps its name.
#[tokio::test]
async fn a_group_everyone_else_left_is_not_the_note_to_self() {
    let Some(a) = app(true).await else { return };
    let (_addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let open = |ids: serde_json::Value| {
        json_body(Method::POST, "/api/v1/directs", &json!({"userIds": ids}))
    };

    // A named group, then an unnamed one, that both empty out around David.
    let reply = david.write(open(json!([JASON, KEVIN, NEW_MEMBER]))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let named = parse::<api::SidebarRow>(&reply).room.id;
    let reply = david
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/directs/{named}"),
            &json!({"name": "Road trip"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let reply = david.write(open(json!([JASON, KEVIN]))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let unnamed = parse::<api::SidebarRow>(&reply).room.id;
    let leave = |room: i64| {
        json_body(
            Method::DELETE,
            &format!("/api/v1/rooms/{room}/membership"),
            &json!({}),
        )
    };
    for room in [named, unnamed] {
        for person in [&mut jason, &mut kevin] {
            let reply = person.write(leave(room)).await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        }
    }
    let reply = a.sign_in(NEW_MEMBER).await.write(leave(named)).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());

    // The named group is David's alone now, but it is still the group.
    let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
    let row = sidebar
        .rows
        .iter()
        .find(|row| row.room.id == named)
        .unwrap();
    assert_eq!(
        (row.direct_member_ids.as_slice(), row.note_to_self),
        (&[DAVID][..], None)
    );
    assert_eq!(row.display_name, "Road trip");
    let detail: api::RoomDetail = parse(&david.send(get(&format!("/api/v1/rooms/{named}"))).await);
    assert_eq!(detail.note_to_self, None);
    // The unnamed one emptied first, so it took the key for just David: that's what opening
    // the note-to-self finds, so it is the note-to-self, and the sidebar stops offering one.
    let row = sidebar
        .rows
        .iter()
        .find(|row| row.room.id == unnamed)
        .unwrap();
    assert_eq!(row.note_to_self, Some(true));
    assert_eq!(sidebar.note_to_self_room_id, Some(unnamed));
    assert!(
        !sidebar.direct_placeholder_user_ids.contains(&DAVID),
        "{sidebar:?}"
    );
    let reply = david.write(open(json!([]))).await;
    assert_eq!(
        (reply.status, parse::<api::SidebarRow>(&reply).room.id),
        (StatusCode::OK, unnamed)
    );
    server.abort();
}

/// With the note-to-self already open, a named group that empties out stays a group: the
/// sidebar marks only the real one, and opening "only you" never lands in the group.
#[tokio::test]
async fn an_emptied_named_group_beside_the_note_to_self_stays_a_group() {
    let Some(a) = app(true).await else { return };
    let (_addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut jason = a.sign_in(JASON).await;
    let open = |ids: serde_json::Value| {
        json_body(Method::POST, "/api/v1/directs", &json!({"userIds": ids}))
    };

    let reply = david.write(open(json!([JASON, KEVIN]))).await;
    let group = parse::<api::SidebarRow>(&reply).room.id;
    let reply = david
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/directs/{group}"),
            &json!({"name": "Ops"}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let leave = json_body(
        Method::DELETE,
        &format!("/api/v1/rooms/{group}/membership"),
        &json!({}),
    );
    assert_eq!(jason.write(leave).await.status, StatusCode::OK);
    let leave = json_body(
        Method::DELETE,
        &format!("/api/v1/rooms/{group}/membership"),
        &json!({}),
    );
    assert_eq!(
        a.sign_in(KEVIN).await.write(leave).await.status,
        StatusCode::OK
    );

    // Emptied before any note-to-self existed, the named group still isn't one.
    let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
    assert_eq!(sidebar.direct_placeholder_user_ids.first(), Some(&DAVID));
    assert_eq!(sidebar.note_to_self_room_id, None);
    let reply = david.write(open(json!([]))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let notes: api::SidebarRow = parse(&reply);
    assert_ne!(notes.room.id, group);
    assert_eq!(notes.note_to_self, Some(true));

    let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
    let marked: Vec<i64> = sidebar
        .rows
        .iter()
        .filter(|row| row.note_to_self == Some(true))
        .map(|row| row.room.id)
        .collect();
    assert_eq!(marked, [notes.room.id]);
    assert_eq!(sidebar.note_to_self_room_id, Some(notes.room.id));
    let group_row = sidebar
        .rows
        .iter()
        .find(|row| row.room.id == group)
        .unwrap();
    assert_eq!(group_row.display_name, "Ops");
    server.abort();
}
