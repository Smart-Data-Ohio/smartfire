//! Room management over the frozen app: classic writes and JSON writes leave identical rows,
//! audit records, jobs and publications. Missing seeds fail rather than silently skip.
use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use campfire_db::{CachedStatements, Membership, Room, RoomType, StageRole};
use serde_json::{Value, json};

use super::admin_tests::{
    app, assert_parity, audits, classic, dump, error, get, nothing, parse, write,
};
use crate::controllers::presenters::test_support::{
    BENDER_KEY, Browser, DAVID, JASON, KEVIN, Req, TestApp,
};

const RITA: i64 = 773523954;
const LOU: i64 = 773523958;

#[tokio::test]
async fn spa_api_room_management_voice_user_limit_reads_updates_and_reuses_settings_permissions() {
    let a = app().await.expect("frozen seeds required");
    let mut admin = a.sign_in(DAVID).await;
    let mut creator = a.sign_in(KEVIN).await;
    let mut member = a.sign_in(LOU).await;
    let mut outsider = a.sign_in(RITA).await;
    for kind in ["open", "closed", "board", "voice", "stage"] {
        let created = created(&mut creator, kind, &[KEVIN, LOU, DAVID]).await;
        let path = format!("/api/v1/rooms/{}", created.room.id);
        assert_eq!(created.room.voice_user_limit, None);
        let edit = format!("{path}/edit");
        assert_eq!(
            parse::<Value>(&creator.send(get(&edit)).await)["voiceUserLimit"],
            json!(null)
        );
        let mut body = json!({"type":kind,"voiceUserLimit":99});
        if kind != "open" {
            body["userIds"] = json!([KEVIN, LOU, DAVID]);
        }
        let before = dump(&a).await;
        let denied = write(&mut member, Method::PATCH, &path, body.clone()).await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text());
        if kind != "open" {
            let denied = write(&mut outsider, Method::PATCH, &path, body.clone()).await;
            assert_eq!(denied.status, StatusCode::NOT_FOUND, "{}", denied.text());
            assert_eq!(
                outsider.send(get(&edit)).await.status,
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(dump(&a).await, before);
        for limit in [1, 5, 99] {
            body["voiceUserLimit"] = json!(limit);
            let saved = write(&mut creator, Method::PATCH, &path, body.clone()).await;
            assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
            assert_eq!(
                parse::<api::RoomMutation>(&saved).room.voice_user_limit,
                Some(limit)
            );
            assert_eq!(
                parse::<Value>(&member.send(get(&edit)).await)["voiceUserLimit"],
                json!(limit)
            );
            assert_eq!(
                parse::<Value>(&creator.send(get(&path)).await)["room"]["voiceUserLimit"],
                json!(limit)
            );
        }
        body.as_object_mut().unwrap().remove("voiceUserLimit");
        let retained = write(&mut creator, Method::PATCH, &path, body.clone()).await;
        assert_eq!(retained.status, StatusCode::OK, "{}", retained.text());
        assert_eq!(
            parse::<api::RoomMutation>(&retained).room.voice_user_limit,
            Some(99)
        );
        body["voiceUserLimit"] = json!(null);
        let cleared = write(&mut admin, Method::PATCH, &path, body).await;
        assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
        assert_eq!(
            parse::<api::RoomMutation>(&cleared).room.voice_user_limit,
            None
        );
    }
}

#[tokio::test]
async fn spa_api_room_management_voice_user_limit_validation_is_atomic() {
    let a = app().await.expect("frozen seeds required");
    let mut creator = a.sign_in(KEVIN).await;
    let capture = a.booted.app.cable.capture_every_publication();
    for kind in ["open", "closed", "board", "voice", "stage"] {
        let created = created(&mut creator, kind, &[KEVIN, DAVID]).await;
        let path = format!("/api/v1/rooms/{}", created.room.id);
        super::admin_tests::settle(&capture).await;
        let before = dump(&a).await;
        for limit in [json!(-1), json!(0), json!(100), json!("5"), json!(1.5)] {
            let mut body = json!({"type":kind,"name":"Must not persist","voiceUserLimit":limit});
            if kind != "open" {
                body["userIds"] = json!([KEVIN]);
            }
            let invalid = write(&mut creator, Method::PATCH, &path, body).await;
            assert_eq!(
                invalid.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{}",
                invalid.text()
            );
            assert_eq!(error(&invalid)["_tag"], json!("Validation"));
            if limit.is_i64() {
                assert_eq!(
                    error(&invalid)["fields"]["voiceUserLimit"],
                    json!(["must be between 1 and 99"])
                );
            }
            assert_eq!(dump(&a).await, before);
            assert!(super::admin_tests::settle(&capture).await.is_empty());
        }
    }
}

#[tokio::test]
async fn spa_api_room_management_voice_bitrate_reads_updates_and_reuses_settings_permissions() {
    let a = app().await.expect("frozen seeds required");
    let mut admin = a.sign_in(DAVID).await;
    let mut creator = a.sign_in(KEVIN).await;
    let mut member = a.sign_in(LOU).await;
    let mut outsider = a.sign_in(RITA).await;
    for kind in ["open", "closed", "board", "voice", "stage"] {
        let created = created(&mut creator, kind, &[KEVIN, LOU, DAVID]).await;
        let path = format!("/api/v1/rooms/{}", created.room.id);
        assert_eq!(created.room.voice_bitrate, None);
        let edit = format!("{path}/edit");
        assert_eq!(
            parse::<Value>(&creator.send(get(&edit)).await)["voiceBitrate"],
            json!(null)
        );
        let mut body = json!({"type":kind,"voiceBitrate":384_000});
        if kind != "open" {
            body["userIds"] = json!([KEVIN, LOU, DAVID]);
        }
        let before = dump(&a).await;
        let denied = write(&mut member, Method::PATCH, &path, body.clone()).await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text());
        if kind != "open" {
            let denied = write(&mut outsider, Method::PATCH, &path, body.clone()).await;
            assert_eq!(denied.status, StatusCode::NOT_FOUND, "{}", denied.text());
            assert_eq!(
                outsider.send(get(&edit)).await.status,
                StatusCode::NOT_FOUND
            );
        }
        assert_eq!(dump(&a).await, before);
        for bitrate in [48_000, 64_000, 96_000, 128_000, 256_000, 384_000] {
            body["voiceBitrate"] = json!(bitrate);
            let saved = write(&mut creator, Method::PATCH, &path, body.clone()).await;
            assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
            assert_eq!(
                parse::<api::RoomMutation>(&saved).room.voice_bitrate,
                Some(bitrate)
            );
            assert_eq!(
                parse::<Value>(&member.send(get(&edit)).await)["voiceBitrate"],
                json!(bitrate)
            );
            assert_eq!(
                parse::<Value>(&creator.send(get(&path)).await)["room"]["voiceBitrate"],
                json!(bitrate)
            );
        }
        body.as_object_mut().unwrap().remove("voiceBitrate");
        let retained = write(&mut creator, Method::PATCH, &path, body.clone()).await;
        assert_eq!(retained.status, StatusCode::OK, "{}", retained.text());
        assert_eq!(
            parse::<api::RoomMutation>(&retained).room.voice_bitrate,
            Some(384_000)
        );
        body["voiceBitrate"] = json!(null);
        let cleared = write(&mut admin, Method::PATCH, &path, body).await;
        assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
        assert_eq!(
            parse::<api::RoomMutation>(&cleared).room.voice_bitrate,
            None
        );
    }
}

#[tokio::test]
async fn spa_api_room_management_voice_bitrate_validation_is_atomic() {
    let a = app().await.expect("frozen seeds required");
    let mut creator = a.sign_in(KEVIN).await;
    let capture = a.booted.app.cable.capture_every_publication();
    for kind in ["open", "closed", "board", "voice", "stage"] {
        let created = created(&mut creator, kind, &[KEVIN, DAVID]).await;
        let path = format!("/api/v1/rooms/{}", created.room.id);
        super::admin_tests::settle(&capture).await;
        let before = dump(&a).await;
        for bitrate in [
            json!(-1),
            json!(0),
            json!(64),
            json!(48_001),
            json!(192_000),
            json!(384_001),
            json!("384000"),
            json!(96_000.5),
        ] {
            let mut body = json!({"type":kind,"name":"Must not persist","voiceBitrate":bitrate});
            if kind != "open" {
                body["userIds"] = json!([KEVIN]);
            }
            let invalid = write(&mut creator, Method::PATCH, &path, body).await;
            assert_eq!(
                invalid.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{}",
                invalid.text()
            );
            assert_eq!(error(&invalid)["_tag"], json!("Validation"));
            if bitrate.is_i64() {
                assert_eq!(
                    error(&invalid)["fields"]["voiceBitrate"],
                    json!(["is not included in the list"])
                );
            }
            assert_eq!(dump(&a).await, before);
            assert!(super::admin_tests::settle(&capture).await.is_empty());
        }
    }
}

#[tokio::test]
async fn spa_api_rooms_creation_replays_without_any_side_effects() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    david.authenticity_token().await;
    let capture = a.booted.app.cable.capture_every_publication();
    for name in ["open", "closed", "board", "voice", "stage"] {
        let key = format!("room-replay-{name}");
        let mut body =
            json!({"type":name,"clientRoomId":key,"name":" Once ","iconName":" :SMILE: "});
        if name != "open" {
            body["userIds"] = json!([KEVIN, RITA]);
        }
        let first = write(&mut david, Method::POST, "/api/v1/rooms", body.clone()).await;
        assert_eq!(first.status, StatusCode::CREATED, "{}", first.text());
        let first: api::RoomMutation = parse(&first);
        super::admin_tests::settle(&capture).await;
        let before = dump(&a).await;
        body["iconName"] = json!("smile");
        body["clientRoomId"] = json!(format!(" {key} "));
        if name != "open" {
            body["userIds"] = if name == "stage" {
                json!([RITA, DAVID, KEVIN, KEVIN])
            } else {
                json!([RITA, KEVIN, KEVIN])
            };
        }
        let replay = write(&mut david, Method::POST, "/api/v1/rooms", body).await;
        assert_eq!(replay.status, StatusCode::OK, "{}", replay.text());
        assert_eq!(parse::<api::RoomMutation>(&replay), first);
        assert_eq!(
            dump(&a).await,
            before,
            "rooms, memberships, audits and jobs"
        );
        assert!(super::admin_tests::settle(&capture).await.is_empty());
    }
}

#[tokio::test]
async fn spa_api_rooms_creation_rejects_changed_parameters_without_side_effects() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    david.authenticity_token().await;
    let capture = a.booted.app.cable.capture_every_publication();
    for name in ["open", "closed", "board", "voice", "stage"] {
        let mut body = json!({"type":name,"clientRoomId":format!("room-conflict-{name}"),"name":"Once","iconName":"smile"});
        if name != "open" {
            body["userIds"] = json!([DAVID, KEVIN]);
        }
        let first = write(&mut david, Method::POST, "/api/v1/rooms", body.clone()).await;
        assert_eq!(first.status, StatusCode::CREATED, "{}", first.text());
        let first: api::RoomMutation = parse(&first);
        super::admin_tests::settle(&capture).await;
        let before = dump(&a).await;
        let mut changed_name = body.clone();
        changed_name["name"] = json!("Different");
        let mut changed_icon = body.clone();
        changed_icon["iconName"] = json!("fire");
        let mut invalid_icon = body.clone();
        invalid_icon["iconName"] = json!("missing_icon_s8");
        let mut changed_type = body.clone();
        if name == "open" {
            changed_type["type"] = json!("closed");
            changed_type["userIds"] = json!([DAVID, KEVIN]);
        } else {
            changed_type["type"] = json!("open");
            changed_type.as_object_mut().unwrap().remove("userIds");
        }
        let mut retries = vec![changed_name, changed_icon, invalid_icon, changed_type];
        if name == "open" {
            let mut with_member = body.clone();
            with_member["userIds"] = json!([DAVID, JASON]);
            let mut with_everyone = body.clone();
            with_everyone["addEveryone"] = json!(true);
            retries.push(with_member);
            retries.push(with_everyone);
        } else {
            let mut changed_members = body.clone();
            changed_members["userIds"] = json!([DAVID, JASON]);
            retries.push(changed_members);
        }
        for retry in retries {
            let reply = write(&mut david, Method::POST, "/api/v1/rooms", retry).await;
            assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
            assert_eq!(
                error(&reply),
                json!({"_tag":"Conflict","message":"clientRoomId was already used with different room parameters"})
            );
            assert_eq!(
                dump(&a).await,
                before,
                "{name}: rooms, memberships, audits and jobs"
            );
            assert!(super::admin_tests::settle(&capture).await.is_empty());
        }
        let replay = write(&mut david, Method::POST, "/api/v1/rooms", body).await;
        assert_eq!(replay.status, StatusCode::OK, "{}", replay.text());
        assert_eq!(parse::<api::RoomMutation>(&replay), first);
    }
}

#[tokio::test]
async fn spa_api_rooms_concurrent_creation_rejects_changed_parameters() {
    let a = app().await.expect("frozen seeds required");
    let mut first = a.sign_in(DAVID).await;
    let mut second = a.sign_in(DAVID).await;
    first.authenticity_token().await;
    second.authenticity_token().await;
    let capture = a.booted.app.cable.capture_every_publication();
    let body = json!({"type":"closed","clientRoomId":"room-conflict-control","name":"Once","userIds":[DAVID,KEVIN]});
    let before = dump(&a).await;
    let control = write(&mut first, Method::POST, "/api/v1/rooms", body.clone()).await;
    assert_eq!(control.status, StatusCode::CREATED, "{}", control.text());
    let after = dump(&a).await;
    let frames = super::admin_tests::settle(&capture).await;
    let mut one = body;
    one["clientRoomId"] = json!("room-conflict-race");
    let mut two = one.clone();
    two["name"] = json!("Different");
    campfire_api::test_hooks::hold_after_duplicate_check("room-conflict-race", 2);
    let (one, two) = tokio::join!(
        write(&mut first, Method::POST, "/api/v1/rooms", one),
        write(&mut second, Method::POST, "/api/v1/rooms", two),
    );
    let mut statuses = [one.status, two.status];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::CREATED, StatusCode::CONFLICT],
        "{} / {}",
        one.text(),
        two.text()
    );
    let refused = if one.status == StatusCode::CONFLICT {
        &one
    } else {
        &two
    };
    assert_eq!(error(refused)["_tag"], "Conflict");
    let raced = dump(&a).await;
    for table in ["rooms", "memberships", "audit_logs", "background_jobs"] {
        let count = |rows: &Value| rows[table].as_array().unwrap().len();
        assert_eq!(
            count(&raced) - count(&after),
            count(&after) - count(&before),
            "{table}"
        );
    }
    assert_eq!(
        super::admin_tests::settle(&capture).await.len(),
        frames.len()
    );
}

#[tokio::test]
async fn spa_api_rooms_creation_keys_are_viewer_scoped() {
    async fn revisions(a: &TestApp) -> [i64; 2] {
        a.db()
            .read(|conn| {
                let revision = |user| {
                    conn.query_row(
                        "SELECT activity_revision FROM users WHERE id=?",
                        [user],
                        |row| row.get(0),
                    )
                };
                Ok([revision(DAVID)?, revision(KEVIN)?])
            })
            .await
            .unwrap()
    }

    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let before = revisions(&a).await;
    let body = json!({"type":"closed","clientRoomId":"shared-room-key","name":"Once","userIds":[DAVID,KEVIN]});
    let first = write(&mut david, Method::POST, "/api/v1/rooms", body.clone()).await;
    let after_first = revisions(&a).await;
    assert_eq!(after_first, before.map(|revision| revision + 1));
    let second = write(&mut kevin, Method::POST, "/api/v1/rooms", body.clone()).await;
    let after_second = revisions(&a).await;
    assert_eq!(after_second, after_first.map(|revision| revision + 1));
    assert_eq!(first.status, StatusCode::CREATED, "{}", first.text());
    assert_eq!(second.status, StatusCode::CREATED, "{}", second.text());
    let first: api::RoomMutation = parse(&first);
    let second: api::RoomMutation = parse(&second);
    assert_ne!(first.room.id, second.room.id);
    assert_eq!(first.room.creator_id, DAVID);
    assert_eq!(second.room.creator_id, KEVIN);
    assert_eq!(first.row.as_ref().unwrap().revision, after_first[0]);
    assert_eq!(second.row.as_ref().unwrap().revision, after_second[1]);
    for (viewer, mut expected, revision) in [
        (&mut david, first, after_second[0]),
        (&mut kevin, second, after_second[1]),
    ] {
        // A replay reads the current viewer-wide revision, advanced by either room's membership.
        expected.row.as_mut().unwrap().revision = revision;
        let replay = write(viewer, Method::POST, "/api/v1/rooms", body.clone()).await;
        assert_eq!(replay.status, StatusCode::OK);
        assert_eq!(parse::<api::RoomMutation>(&replay), expected);
        assert_eq!(revisions(&a).await, after_second);
    }
}

#[tokio::test]
async fn spa_api_rooms_concurrent_creation_retries_create_once() {
    let a = app().await.expect("frozen seeds required");
    let mut first = a.sign_in(DAVID).await;
    let mut second = a.sign_in(DAVID).await;
    first.authenticity_token().await;
    second.authenticity_token().await;
    let capture = a.booted.app.cable.capture_every_publication();
    for name in ["open", "closed", "board", "voice", "stage"] {
        let mut body =
            json!({"type":name,"clientRoomId":format!("room-control-{name}"),"name":"Once"});
        if name != "open" {
            body["userIds"] = json!([DAVID, KEVIN]);
        }
        let before = dump(&a).await;
        let control = write(&mut first, Method::POST, "/api/v1/rooms", body.clone()).await;
        assert_eq!(control.status, StatusCode::CREATED, "{}", control.text());
        let after = dump(&a).await;
        let frames = super::admin_tests::settle(&capture).await;
        let key = format!("room-race-{name}");
        body["clientRoomId"] = json!(key);
        campfire_api::test_hooks::hold_after_duplicate_check(&key, 2);
        let (one, two) = tokio::join!(
            write(&mut first, Method::POST, "/api/v1/rooms", body.clone()),
            write(&mut second, Method::POST, "/api/v1/rooms", body),
        );
        let mut statuses = [one.status, two.status];
        statuses.sort();
        assert_eq!(
            statuses,
            [StatusCode::OK, StatusCode::CREATED],
            "{} / {}",
            one.text(),
            two.text()
        );
        assert_eq!(
            parse::<api::RoomMutation>(&one).room.id,
            parse::<api::RoomMutation>(&two).room.id
        );
        let raced = dump(&a).await;
        for table in ["rooms", "memberships", "audit_logs", "background_jobs"] {
            let count = |rows: &Value| rows[table].as_array().unwrap().len();
            assert_eq!(
                count(&raced) - count(&after),
                count(&after) - count(&before),
                "{name}: {table}"
            );
        }
        assert_eq!(
            super::admin_tests::settle(&capture).await.len(),
            frames.len(),
            "{name}: broadcasts"
        );
    }
}

#[tokio::test]
async fn spa_api_rooms_creation_requires_a_nonblank_key() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    david.authenticity_token().await;
    let before = dump(&a).await;
    let capture = a.booted.app.cable.capture_every_publication();
    for key in [None, Some(json!("")), Some(json!(" \t\n "))] {
        let mut body = json!({"type":"open","name":"Never"});
        if let Some(key) = key {
            body["clientRoomId"] = key;
        }
        let reply = write(&mut david, Method::POST, "/api/v1/rooms", body).await;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(error(&reply)["_tag"], "Validation");
        assert_eq!(
            error(&reply)["fields"]["clientRoomId"],
            json!(["can't be blank"])
        );
    }
    assert_eq!(dump(&a).await, before);
    assert!(super::admin_tests::settle(&capture).await.is_empty());
}

fn kind(name: &str) -> RoomType {
    match name {
        "open" => RoomType::Open,
        "closed" => RoomType::Closed,
        "direct" => RoomType::Direct,
        "voice" => RoomType::Voice,
        "stage" => RoomType::Stage,
        "board" => RoomType::Board,
        _ => unreachable!(),
    }
}

fn namespace(name: &str) -> &str {
    match name {
        "open" => "opens",
        "closed" => "closeds",
        "direct" => "directs",
        "voice" => "voices",
        "stage" => "stages",
        "board" => "boards",
        _ => unreachable!(),
    }
}

async fn room(a: &TestApp, name: &str) -> Room {
    let kind = kind(name);
    a.db()
        .write(move |tx| Room::create_for(tx, kind, Some("Before"), DAVID, &[DAVID, JASON, KEVIN]))
        .await
        .unwrap()
}

async fn created(b: &mut Browser<'_>, name: &str, ids: &[i64]) -> api::RoomMutation {
    let mut body = json!({"type":name,"name":"API room","iconName":"smile","userIds":ids});
    body["clientRoomId"] = json!(uuid::Uuid::new_v4().to_string());
    let reply = write(b, Method::POST, "/api/v1/rooms", body).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    parse(&reply)
}

async fn create_parity(name: &str) {
    let outcome = assert_parity(
        nothing,
        async |b, _| {
            let path = format!("/rooms/{}", namespace(name));
            let mut fields = vec![("room[name]", "API room"), ("room[icon_name]", "smile")];
            let david = DAVID.to_string();
            let kevin = KEVIN.to_string();
            let rita = RITA.to_string();
            if name != "open" {
                fields.extend([
                    ("user_ids[]", david.as_str()),
                    ("user_ids[]", &kevin),
                    ("user_ids[]", &rita),
                ]);
            }
            classic(b, Method::POST, &path, &fields).await;
        },
        async |b, _| {
            let result = if name == "open" {
                let body = json!({
                    "type": "open",
                    "clientRoomId": uuid::Uuid::new_v4().to_string(),
                    "name": "API room",
                    "iconName": "smile",
                    "addEveryone": true,
                });
                let reply = write(b, Method::POST, "/api/v1/rooms", body).await;
                assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
                parse(&reply)
            } else {
                created(b, name, &[DAVID, KEVIN, RITA]).await
            };
            assert_eq!(serde_json::to_value(result.room.kind).unwrap(), name);
            assert_eq!(result.room.name.as_deref(), Some("API room"));
            assert_eq!(result.room.icon_name.as_deref(), Some("smile"));
            assert!(result.detail.is_some());
            assert!(result.row.is_some());
        },
    )
    .await
    .expect("frozen seeds required");
    assert!(audits(&outcome).contains("room.create"));
}

async fn update_parity(name: &str) {
    let outcome = assert_parity(
        async |a, _| json!(room(a, name).await.id),
        async |b, id| {
            let path = format!("/rooms/{}/{}", namespace(name), id.as_i64().unwrap());
            let david = DAVID.to_string();
            let jason = JASON.to_string();
            let rita = RITA.to_string();
            let mut fields = vec![("room[name]", "After"), ("room[icon_name]", "github")];
            if name != "open" {
                fields.extend([
                    ("user_ids[]", david.as_str()),
                    ("user_ids[]", &jason),
                    ("user_ids[]", &rita),
                ]);
            }
            classic(b, Method::PATCH, &path, &fields).await;
        },
        async |b, id| {
            let mut body = json!({"type":name,"name":"After","iconName":"github"});
            if name != "open" {
                body["userIds"] = json!([DAVID, JASON, RITA]);
            }
            let reply = write(b, Method::PATCH, &format!("/api/v1/rooms/{id}"), body).await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
            let result: api::RoomMutation = parse(&reply);
            assert_eq!(result.room.name.as_deref(), Some("After"));
            if name != "open" {
                assert_eq!(result.detail.unwrap().member_count, 3);
            }
        },
    )
    .await
    .expect("frozen seeds required");
    if name != "open" {
        assert!(audits(&outcome).contains("room.membership"));
    }
}

async fn delete_parity(name: &str) {
    let outcome = assert_parity(
        async |a, _| json!(room(a, name).await.id),
        async |b, id| {
            let path = if name == "direct" {
                format!("/rooms/directs/{id}")
            } else {
                format!("/rooms/{id}")
            };
            classic(b, Method::DELETE, &path, &[]).await;
        },
        async |b, id| {
            let reply = write(b, Method::DELETE, &format!("/api/v1/rooms/{id}"), json!({})).await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
            let result: api::RoomRemoved = parse(&reply);
            assert_eq!(result.room_id, id.as_i64().unwrap());
            assert!(result.deleted);
        },
    )
    .await
    .expect("frozen seeds required");
    assert!(audits(&outcome).contains("room.destroy"));
}

macro_rules! parity_tests {
    ($create:ident, $update:ident, $delete:ident, $name:literal) => {
        #[tokio::test]
        async fn $create() {
            create_parity($name).await;
        }
        #[tokio::test]
        async fn $update() {
            update_parity($name).await;
        }
        #[tokio::test]
        async fn $delete() {
            delete_parity($name).await;
        }
    };
}
parity_tests!(
    spa_api_rooms_open_create_matches_classic,
    spa_api_rooms_open_update_matches_classic,
    spa_api_rooms_open_delete_matches_classic,
    "open"
);
parity_tests!(
    spa_api_rooms_closed_create_matches_classic,
    spa_api_rooms_closed_update_matches_classic,
    spa_api_rooms_closed_delete_matches_classic,
    "closed"
);
parity_tests!(
    spa_api_rooms_board_create_matches_classic,
    spa_api_rooms_board_update_matches_classic,
    spa_api_rooms_board_delete_matches_classic,
    "board"
);
parity_tests!(
    spa_api_rooms_voice_create_matches_classic,
    spa_api_rooms_voice_update_matches_classic,
    spa_api_rooms_voice_delete_matches_classic,
    "voice"
);
parity_tests!(
    spa_api_rooms_stage_create_matches_classic,
    spa_api_rooms_stage_update_matches_classic,
    spa_api_rooms_stage_delete_matches_classic,
    "stage"
);

#[tokio::test]
async fn spa_api_rooms_direct_create_matches_classic() {
    let outcome = assert_parity(
        nothing,
        async |b, _| {
            classic(
                b,
                Method::POST,
                "/rooms/directs",
                &[
                    ("user_ids[]", &KEVIN.to_string()),
                    ("user_ids[]", &LOU.to_string()),
                    ("user_ids[]", &RITA.to_string()),
                ],
            )
            .await;
        },
        async |b, _| {
            let reply = write(
                b,
                Method::POST,
                "/api/v1/directs",
                json!({"userIds":[KEVIN,LOU,RITA]}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
            let row: api::SidebarRow = parse(&reply);
            assert_eq!(row.direct_member_ids.len(), 2);
            assert!(!row.direct_member_ids.contains(&RITA));
        },
    )
    .await
    .expect("frozen seeds required");
    assert!(audits(&outcome).contains("room.create"));
}

#[tokio::test]
async fn spa_api_rooms_direct_rename_and_add_matches_classic() {
    assert_parity(
        async |a, _| json!(room(a, "direct").await.id),
        async |b, id| {
            classic(
                b,
                Method::PATCH,
                &format!("/rooms/directs/{id}"),
                &[("room[name]", "  Group  ")],
            )
            .await;
            classic(
                b,
                Method::POST,
                &format!("/rooms/directs/{id}/add_members"),
                &[
                    ("user_ids[]", &LOU.to_string()),
                    ("user_ids[]", &RITA.to_string()),
                ],
            )
            .await;
        },
        async |b, id| {
            let reply = write(
                b,
                Method::PATCH,
                &format!("/api/v1/directs/{id}"),
                json!({"name":"  Group  "}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
            assert_eq!(
                Some(parse::<api::RoomDetail>(&reply).display_name.as_str()),
                Some("Group")
            );
            let reply = write(
                b,
                Method::POST,
                &format!("/api/v1/directs/{id}/members"),
                json!({"userIds":[LOU,RITA]}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
            assert_eq!(parse::<api::RoomDetail>(&reply).member_count, 4);
        },
    )
    .await
    .expect("frozen seeds required");
}

#[tokio::test]
async fn spa_api_rooms_direct_delete_matches_classic() {
    delete_parity("direct").await;
}

#[tokio::test]
async fn spa_api_rooms_direct_leave_matches_classic() {
    let outcome = assert_parity(
        async |a, _| json!(room(a, "direct").await.id),
        async |b, id| {
            classic(
                b,
                Method::DELETE,
                &format!("/rooms/directs/{id}/leave"),
                &[],
            )
            .await
        },
        async |b, id| {
            let reply = write(
                b,
                Method::DELETE,
                &format!("/api/v1/rooms/{id}/membership"),
                json!({}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
            let result: api::RoomLeft = parse(&reply);
            assert!(!result.deleted);
        },
    )
    .await
    .expect("frozen seeds required");
    assert!(audits(&outcome).contains("room.membership"));
}

#[tokio::test]
async fn spa_api_room_management_leave_preserves_channels_and_allows_open_rejoin() {
    use std::{cell::Cell, time::Duration};

    use super::api_tests::Sync;

    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    for name in ["stage", "open", "closed", "board", "voice"] {
        let room_type = kind(name);
        let id = a
            .db()
            .write(move |tx| {
                let room = Room::create_for_atomically(
                    tx,
                    room_type,
                    Some(&format!("Leave {name} room")),
                    DAVID,
                    &[DAVID, KEVIN],
                )?;
                if room_type == RoomType::Open {
                    // Open rooms grant access to active users on creation. Set up two members.
                    tx.conn().execute_cached(
                        "DELETE FROM memberships WHERE room_id=? AND user_id NOT IN (?, ?)",
                        (room.id, DAVID, KEVIN),
                    )?;
                }
                Ok(room.id)
            })
            .await
            .unwrap();
        david.absorb_cookie_header(&format!("last_room={id}"));
        let cookie = david.cookie_header();
        let topic = format!("room:{id}");
        let mut kevin_sync = Sync::in_process(
            &a,
            &kevin.cookie_header(),
            std::slice::from_ref(&topic),
            Value::Null,
        )
        .await;
        kevin_sync.welcome().await;
        let mut sync = Sync::in_process(&a, &cookie, &[], Value::Null).await;
        let Some(api::ServerFrame::Welcome { epoch, seq, .. }) = sync.next().await else {
            panic!("expected welcome for {name}");
        };
        let me: api::Me = parse(&david.send(get("/api/v1/me")).await);
        assert_eq!(me.last_room_id, Some(id), "{name}");
        let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
        assert!(sidebar.rows.iter().any(|row| row.room.id == id), "{name}");

        let path = format!("/api/v1/rooms/{id}/membership");
        let reply = write(&mut david, Method::DELETE, &path, json!({})).await;
        assert_eq!(reply.status, StatusCode::OK, "{name}: {}", reply.text());
        assert_eq!(reply.json(), json!({"roomId": id, "deleted": false}));
        let refreshed = Cell::new(false);
        let received_roster = Cell::new(false);
        tokio::time::timeout(
            Duration::from_secs(5),
            kevin_sync.until(
                |event| {
                    match &event.payload {
                        api::SyncPayload::SidebarRowUpserted(row)
                            if row.room.id == id && row.refresh_room == Some(true) =>
                        {
                            assert_eq!(event.topic, "user");
                            assert_eq!(row.membership.user_id, KEVIN);
                            refreshed.set(true);
                        }
                        api::SyncPayload::StageUpdated(roster) if roster.room_id == id => {
                            assert_eq!(event.topic, topic);
                            assert_eq!(roster.members.len(), 1);
                            assert_eq!(roster.members[0].user_id, KEVIN);
                            assert_eq!(roster.members[0].role, api::StageRole::Host);
                            received_roster.set(true);
                        }
                        _ => {}
                    }
                    refreshed.get() && (room_type != RoomType::Stage || received_roster.get())
                },
                |_| false,
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{name}: received sidebar management refresh = {}, stage roster = {}",
                refreshed.get(),
                received_roster.get()
            )
        });
        // Leaving resets David's connections. Resume from his cursor before the leave.
        let mut sync =
            Sync::in_process(&a, &cookie, &[], json!({"epoch": epoch, "seq": seq})).await;
        assert!(matches!(
            sync.next().await,
            Some(api::ServerFrame::Welcome { resumed: true, .. })
        ));
        let removed = sync
            .until(
                |event| {
                    matches!(&event.payload, api::SyncPayload::SidebarRowRemoved(row)
                    if row.room_id == id && row.refresh_room == Some(true))
                },
                |_| false,
            )
            .await;
        assert_eq!(removed.topic, "user");
        let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
        assert!(!sidebar.rows.iter().any(|row| row.room.id == id), "{name}");
        let me: api::Me = parse(&david.send(get("/api/v1/me")).await);
        assert_ne!(me.last_room_id, Some(id), "{name}");
        a.db()
            .read(move |conn| {
                let room = Room::find(conn, id)?;
                assert!(room.deleted_at.is_none());
                assert_eq!(room.user_ids(conn)?, [KEVIN]);
                if room.stage() {
                    let kevin = Membership::find_by_room_and_user(conn, id, KEVIN)?.unwrap();
                    assert_eq!(kevin.stage_role, Some(StageRole::Host));
                }
                Ok(())
            })
            .await
            .unwrap();

        let reply = write(&mut david, Method::DELETE, &path, json!({})).await;
        assert_eq!(
            reply.status,
            StatusCode::NOT_FOUND,
            "{name}: {}",
            reply.text()
        );
        let reply = write(&mut kevin, Method::DELETE, &path, json!({})).await;
        assert_eq!(reply.status, StatusCode::OK, "{name}: {}", reply.text());
        assert_eq!(reply.json(), json!({"roomId": id, "deleted": false}));
        a.db()
            .read(move |conn| {
                let room = Room::find(conn, id)?;
                assert!(room.deleted_at.is_none());
                assert!(room.user_ids(conn)?.is_empty());
                Ok(())
            })
            .await
            .unwrap();

        if room_type == RoomType::Open {
            let reply = david.send(get("/api/v1/rooms/browse?joinable=1")).await;
            let directory: api::ChannelDirectory = parse(&reply);
            assert!(
                directory
                    .channels
                    .iter()
                    .any(|channel| channel.room_id == id && !channel.joined)
            );
            let reply = write(
                &mut david,
                Method::POST,
                &format!("/api/v1/rooms/{id}/join"),
                json!({}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
            let joined: api::RoomJoin = parse(&reply);
            assert_eq!(joined.detail.membership.user_id, DAVID);
            assert_eq!(joined.row.unwrap().room.id, id);
            let sidebar: api::Sidebar = parse(&david.send(get("/api/v1/sidebar")).await);
            assert!(sidebar.rows.iter().any(|row| row.room.id == id));
        }
    }
}

#[tokio::test]
async fn spa_api_room_management_rejoin_restores_shared_workspace_category() {
    use super::api_tests::Sync;

    let a = app().await.expect("frozen seeds required");
    let id = room(&a, "open").await.id;
    let category_id = a
        .db()
        .write(move |tx| {
            let category = campfire_db::WorkspaceCategory::create(tx, "Shared channels")?;
            campfire_db::WorkspaceCategory::move_room(tx, id, Some(category.id), 0)?;
            Ok(category.id)
        })
        .await
        .unwrap();
    let mut kevin = a.sign_in(KEVIN).await;
    let has_placement = |layout: &api::WorkspaceLayout| {
        layout.rooms.iter().any(|placement| {
            placement.room_id == id && placement.workspace_category_id == Some(category_id)
        })
    };
    let sidebar: api::Sidebar = parse(&kevin.send(get("/api/v1/sidebar")).await);
    assert!(has_placement(&sidebar.workspace_layout));
    let left = write(
        &mut kevin,
        Method::DELETE,
        &format!("/api/v1/rooms/{id}/membership"),
        json!({}),
    )
    .await;
    assert_eq!(left.status, StatusCode::OK, "{}", left.text());
    let sidebar: api::Sidebar = parse(&kevin.send(get("/api/v1/sidebar")).await);
    assert!(!has_placement(&sidebar.workspace_layout));

    a.booted.app.broadcasts.settle_sync().await;
    let mut sync = Sync::in_process(&a, &kevin.cookie_header(), &[], Value::Null).await;
    sync.welcome().await;
    let path = format!("/api/v1/rooms/{id}/join");
    let joined = write(&mut kevin, Method::POST, &path, json!({})).await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.text());
    let event = sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::WorkspaceLayoutUpdated(layout)
                if has_placement(layout) && layout.categories.iter().any(|category| category.id == category_id)),
            |_| false,
        )
        .await;
    assert_eq!(event.topic, "user");

    let retry = write(&mut kevin, Method::POST, &path, json!({})).await;
    assert_eq!(retry.status, StatusCode::OK, "{}", retry.text());
    a.booted.app.broadcasts.settle_sync().await;
    let read = write(
        &mut kevin,
        Method::POST,
        &format!("/api/v1/rooms/{id}/read"),
        json!({}),
    )
    .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text());
    sync.until(
        |event| matches!(&event.payload, api::SyncPayload::RoomRead(read) if read.room_id == id),
        |event| matches!(&event.payload, api::SyncPayload::WorkspaceLayoutUpdated(_)),
    )
    .await;

    // Classic POST /rooms/:id/join shares `join_open_room` and must restore the same placement.
    let left_again = write(
        &mut kevin,
        Method::DELETE,
        &format!("/api/v1/rooms/{id}/membership"),
        json!({}),
    )
    .await;
    assert_eq!(left_again.status, StatusCode::OK, "{}", left_again.text());
    a.booted.app.broadcasts.settle_sync().await;
    let mut classic_sync = Sync::in_process(&a, &kevin.cookie_header(), &[], Value::Null).await;
    classic_sync.welcome().await;
    let classic_path = format!("/rooms/{id}/join");
    let classic_join = write(&mut kevin, Method::POST, &classic_path, json!({})).await;
    assert_eq!(
        classic_join.status,
        StatusCode::FOUND,
        "{}",
        classic_join.text()
    );
    let event = classic_sync
        .until(
            |event| matches!(&event.payload, api::SyncPayload::WorkspaceLayoutUpdated(layout)
                if has_placement(layout) && layout.categories.iter().any(|category| category.id == category_id)),
            |_| false,
        )
        .await;
    assert_eq!(event.topic, "user");
}

#[tokio::test]
async fn spa_api_room_management_metadata_patch_preserves_memberships_after_leave() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    for kind in ["closed", "board", "voice", "stage"] {
        let room = room(&a, kind).await;
        let path = format!("/api/v1/rooms/{}", room.id);
        let left = write(
            &mut kevin,
            Method::DELETE,
            &format!("{path}/membership"),
            json!({}),
        )
        .await;
        assert_eq!(left.status, StatusCode::OK, "{kind}: {}", left.text());
        let patched = write(
            &mut david,
            Method::PATCH,
            &path,
            json!({"type":kind,"name":"Renamed","topic":"New topic"}),
        )
        .await;
        assert_eq!(patched.status, StatusCode::OK, "{kind}: {}", patched.text());
        let patched: api::RoomMutation = parse(&patched);
        assert_eq!(patched.room.name.as_deref(), Some("Renamed"));
        assert_eq!(patched.room.topic.as_deref(), Some("New topic"));
        let detail = patched.detail.unwrap();
        assert_eq!(detail.member_count, 2);
        assert_eq!(detail.member_preview_ids, [DAVID, JASON]);
        assert_eq!(kevin.send(get(&path)).await.status, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn spa_api_room_management_open_to_closed_requires_explicit_members() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    let room = room(&a, "open").await;
    let path = format!("/api/v1/rooms/{}", room.id);
    let before = dump(&a).await;
    let reply = write(
        &mut david,
        Method::PATCH,
        &path,
        json!({"type":"closed","name":"Must not persist"}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error(&reply)["_tag"], "Validation");
    assert!(
        error(&reply)["fields"]["userIds"].is_array(),
        "{}",
        reply.text()
    );
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn spa_api_rooms_form_defaults_and_member_permissions_match_classic() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    for (name, default) in [
        ("open", "New room"),
        ("closed", "New room"),
        ("board", "New board"),
        ("voice", "New voice channel"),
        ("stage", "New stage channel"),
        ("direct", ""),
    ] {
        let reply = david
            .send(get(&format!("/api/v1/rooms/new?type={name}")))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let form: api::RoomForm = parse(&reply);
        assert_eq!(form.display_name, default);
        assert!(form.can_submit && !form.can_delete && !form.can_leave);
        assert_eq!(form.allowed_types.len(), 6);
        assert!(!form.candidate_ids.contains(&RITA));
        if name == "direct" {
            assert!(!form.candidate_ids.contains(&DAVID));
        } else {
            assert!(form.user_ids.contains(&DAVID));
        }
        if name == "stage" {
            assert_eq!(form.stage_roles[0].role, api::StageRole::Host);
        }
        let room = room(&a, name).await;
        let path = format!("/api/v1/rooms/{}/edit", room.id);
        let form: api::RoomForm = parse(&kevin.send(get(&path)).await);
        assert_eq!(form.can_submit, name == "direct");
        assert!(!form.can_delete);
        assert!(form.can_leave);
        assert!(form.candidate_ids.contains(&LOU));
        if name != "direct" {
            let body = if name == "open" {
                json!({"type":name,"name":"Denied"})
            } else {
                json!({"type":name,"name":"Denied","userIds":[DAVID,KEVIN]})
            };
            let denied = write(
                &mut kevin,
                Method::PATCH,
                &format!("/api/v1/rooms/{}", room.id),
                body,
            )
            .await;
            assert_eq!(denied.status, StatusCode::FORBIDDEN);
            assert_eq!(error(&denied)["_tag"], "Forbidden");
            let denied = write(
                &mut kevin,
                Method::DELETE,
                &format!("/api/v1/rooms/{}", room.id),
                json!({}),
            )
            .await;
            assert_eq!(denied.status, StatusCode::FORBIDDEN);
        }
    }
}

#[tokio::test]
async fn spa_api_rooms_creation_restriction_and_access_match_classic() {
    let a = app().await.expect("frozen seeds required");
    a.db()
        .write(|tx| {
            tx.conn().execute_cached(
                "UPDATE accounts SET settings=?",
                [json!({"restrict_room_creation_to_administrators":true}).to_string()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut kevin = a.sign_in(KEVIN).await;
    for name in ["open", "closed", "board", "voice", "stage"] {
        let reply = kevin
            .send(get(&format!("/api/v1/rooms/new?type={name}")))
            .await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        let denied = write(
            &mut kevin,
            Method::POST,
            "/api/v1/rooms",
            json!({"type":name,"name":"Denied","userIds":[KEVIN]}),
        )
        .await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN);
    }
    let form: api::RoomForm = parse(&kevin.send(get("/api/v1/rooms/new?type=direct")).await);
    assert_eq!(form.allowed_types, [api::RoomKind::Direct]);
    let reply = write(
        &mut kevin,
        Method::POST,
        "/api/v1/directs",
        json!({"userIds":[LOU]}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED);
    let mut david = a.sign_in(DAVID).await;
    for name in ["open", "closed", "board", "voice", "stage"] {
        created(&mut david, name, &[DAVID, KEVIN]).await;
    }
    let other = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Closed, Some("Other"), KEVIN, &[KEVIN]))
        .await
        .unwrap();
    let before = dump(&a).await;
    for path in [
        format!("/api/v1/rooms/{}/edit", other.id),
        format!("/api/v1/rooms/{}", other.id),
    ] {
        let reply = david.send(get(&path)).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    let denied = write(
        &mut david,
        Method::DELETE,
        &format!("/api/v1/rooms/{}", other.id),
        json!({}),
    )
    .await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn spa_api_rooms_icon_errors_match_classic_without_writes() {
    for name in ["open", "closed", "board", "voice", "stage"] {
        let outcome = assert_parity(
            async |a, _| json!(room(a, name).await.id),
            async |b, id| {
                for (method, path) in [
                    (Method::POST, format!("/rooms/{}", namespace(name))),
                    (Method::PATCH, format!("/rooms/{}/{id}", namespace(name))),
                ] {
                    let reply = b
                        .write(Req::new(method, &path).form(&[
                            ("room[name]", "Attempted"),
                            ("room[icon_name]", "not_an_icon_s8"),
                            ("user_ids[]", &DAVID.to_string()),
                        ]))
                        .await;
                    assert_eq!(
                        reply.status,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "{}",
                        reply.text()
                    );
                }
            },
            async |b, id| {
                let mut body = json!({"type":name,"name":"Attempted","iconName":"not_an_icon_s8"});
                if name != "open" {
                    body["userIds"] = json!([DAVID]);
                }
                for (method, path) in [
                    (Method::POST, "/api/v1/rooms".to_string()),
                    (Method::PATCH, format!("/api/v1/rooms/{id}")),
                ] {
                    let mut request = body.clone();
                    if method == Method::POST {
                        request["clientRoomId"] = json!(uuid::Uuid::new_v4().to_string());
                    }
                    let reply = write(b, method, &path, request).await;
                    assert_eq!(
                        reply.status,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "{}",
                        reply.text()
                    );
                    let failure = error(&reply);
                    assert_eq!(failure["_tag"], "Validation");
                    assert_eq!(failure["message"], "Icon name is not a known icon");
                    assert!(failure["fields"]["iconName"].is_array());
                }
            },
        )
        .await
        .expect("frozen seeds required");
        assert_eq!(outcome.before, outcome.rows);
        assert!(outcome.frames.is_empty());
    }
}

#[tokio::test]
async fn spa_api_rooms_stage_host_guard_matches_classic_atomically() {
    let outcome = assert_parity(
        async |a, _| json!(room(a, "stage").await.id),
        async |b, id| {
            let reply = b
                .write(
                    Req::new(Method::PATCH, &format!("/rooms/stages/{id}")).form(&[
                        ("room[name]", "Stranded"),
                        ("user_ids[]", &JASON.to_string()),
                    ]),
                )
                .await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        },
        async |b, id| {
            let reply = write(
                b,
                Method::PATCH,
                &format!("/api/v1/rooms/{id}"),
                json!({"type":"stage","name":"Stranded","userIds":[JASON]}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
            let failure = error(&reply);
            assert_eq!(
                failure["message"],
                "Promote another host before removing David"
            );
            assert!(failure["fields"]["userIds"].is_array());
        },
    )
    .await
    .expect("frozen seeds required");
    assert_eq!(outcome.before, outcome.rows);
    assert!(outcome.frames.is_empty());
}

#[tokio::test]
async fn spa_api_rooms_self_removal_and_creator_omission_still_succeed() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    for name in ["closed", "board", "voice"] {
        let result = created(&mut david, name, &[KEVIN]).await;
        assert!(result.detail.is_none() && result.row.is_none());
        assert_eq!(
            david
                .send(get(&format!("/api/v1/rooms/{}/edit", result.room.id)))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    }
    let stage = created(&mut david, "stage", &[KEVIN]).await;
    assert!(stage.detail.is_some(), "stage always grants creator host");
    for name in ["closed", "board", "voice", "stage"] {
        let room = room(&a, name).await;
        let ids = if name == "stage" { vec![] } else { vec![KEVIN] };
        let reply = write(
            &mut david,
            Method::PATCH,
            &format!("/api/v1/rooms/{}", room.id),
            json!({"type":name,"name":"Removed","userIds":ids}),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let result: api::RoomMutation = parse(&reply);
        assert!(result.detail.is_none() && result.row.is_none());
        assert_eq!(
            david
                .send(get(&format!("/api/v1/rooms/{}/edit", room.id)))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    }
}

#[tokio::test]
async fn spa_api_rooms_nullable_patches_and_only_open_closed_conversion() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    for name in ["open", "closed", "board", "voice", "stage"] {
        let room = room(&a, name).await;
        let path = format!("/api/v1/rooms/{}", room.id);
        let mut body = json!({"type":name});
        if name != "open" {
            body["userIds"] = json!([DAVID, JASON, KEVIN]);
        }
        let reply = write(&mut david, Method::PATCH, &path, body.clone()).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(
            parse::<api::RoomMutation>(&reply).room.name.as_deref(),
            Some("Before")
        );
        body["name"] = Value::Null;
        body["iconName"] = Value::Null;
        let reply = write(&mut david, Method::PATCH, &path, body).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(parse::<api::RoomMutation>(&reply).room.name, None);
        if !matches!(name, "open" | "closed") {
            let before = dump(&a).await;
            let reply = write(
                &mut david,
                Method::PATCH,
                &path,
                json!({"type":"open","name":"Wrong"}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(
                error(&reply)["fields"]["type"],
                json!(["cannot convert this room to that type"])
            );
            assert_eq!(dump(&a).await, before);
        }
    }
    let room = room(&a, "closed").await;
    let path = format!("/api/v1/rooms/{}", room.id);
    let reply = write(&mut david, Method::PATCH, &path, json!({"type":"open"})).await;
    let opened: api::RoomMutation = parse(&reply);
    assert_eq!(opened.room.kind, api::RoomKind::Open);
    // Converting private -> public keeps existing members without force-adding everyone else.
    assert_eq!(opened.detail.unwrap().member_count, 3);
    let mut lou = a.sign_in(LOU).await;
    assert_eq!(lou.send(get(&path)).await.status, StatusCode::NOT_FOUND);
    let preview = lou.send(get(&format!("{path}/preview"))).await;
    assert_eq!(preview.status, StatusCode::OK);
    let browse: api::ChannelDirectory =
        parse(&lou.send(get("/api/v1/rooms/browse?joinable=1")).await);
    assert!(
        browse
            .channels
            .iter()
            .any(|c| c.room_id == room.id && !c.joined)
    );
    let reply = write(
        &mut david,
        Method::PATCH,
        &path,
        json!({"type":"closed","userIds":[DAVID,KEVIN]}),
    )
    .await;
    let result: api::RoomMutation = parse(&reply);
    assert_eq!(result.room.kind, api::RoomKind::Closed);
    assert_eq!(result.detail.unwrap().member_count, 2);
}

#[tokio::test]
async fn spa_api_rooms_direct_delete_matches_visible_form_permissions() {
    let a = app().await.expect("frozen seeds required");
    let pair = a
        .db()
        .write(|tx| Room::create_for(tx, RoomType::Direct, None, DAVID, &[DAVID, KEVIN]))
        .await
        .unwrap();
    let mut kevin = a.sign_in(KEVIN).await;
    let form: api::RoomForm = parse(
        &kevin
            .send(get(&format!("/api/v1/rooms/{}/edit", pair.id)))
            .await,
    );
    assert!(form.can_delete && form.can_leave && !form.can_submit);
    let reply = write(
        &mut kevin,
        Method::DELETE,
        &format!("/api/v1/rooms/{}", pair.id),
        json!({}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK);
    let group = room(&a, "direct").await;
    let before = dump(&a).await;
    let reply = write(
        &mut kevin,
        Method::DELETE,
        &format!("/api/v1/rooms/{}", group.id),
        json!({}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn spa_api_rooms_reject_non_session_auth_and_invalid_contract_inputs() {
    let a = app().await.expect("frozen seeds required");
    let mut anonymous = a.anonymous();
    assert_eq!(
        anonymous
            .send(get("/api/v1/rooms/new?type=open"))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let bot = anonymous
        .send(get(&format!(
            "/api/v1/rooms/new?type=open&bot_key={BENDER_KEY}"
        )))
        .await;
    assert_eq!(bot.status, StatusCode::FORBIDDEN);
    let mut david = a.sign_in(DAVID).await;
    let before = dump(&a).await;
    for body in [
        json!({"type":"direct","clientRoomId":"invalid-room","userIds":[KEVIN]}),
        json!({"type":"closed","clientRoomId":"invalid-room","userIds":["773523952"]}),
        json!({"type":"open","clientRoomId":"invalid-room","userIds":["773523952"]}),
        json!({"type":"open","clientRoomId":"invalid-room","userIds":null}),
        json!({"type":"open","clientRoomId":"invalid-room","addEveryone":"yes"}),
        json!({"type":"stage","clientRoomId":"invalid-room","userIds":[],"stageRoles":[]}),
    ] {
        let reply = write(&mut david, Method::POST, "/api/v1/rooms", body).await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        assert_eq!(error(&reply)["_tag"], "Validation");
    }
    assert_eq!(dump(&a).await, before);
}

#[tokio::test]
async fn spa_api_rooms_non_admin_creators_can_create_edit_and_delete_each_type() {
    let a = app().await.expect("frozen seeds required");
    let mut kevin = a.sign_in(KEVIN).await;
    for name in ["open", "closed", "board", "voice", "stage"] {
        let result = created(&mut kevin, name, &[KEVIN, JASON]).await;
        let id = result.room.id;
        let form: api::RoomForm =
            parse(&kevin.send(get(&format!("/api/v1/rooms/{id}/edit"))).await);
        assert!(form.can_submit && form.can_delete);
        let mut body = json!({"type": name, "name": "Creator edit"});
        if name != "open" {
            body["userIds"] = json!([KEVIN, JASON]);
        }
        let reply = write(
            &mut kevin,
            Method::PATCH,
            &format!("/api/v1/rooms/{id}"),
            body,
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(
            parse::<api::RoomMutation>(&reply).room.name.as_deref(),
            Some("Creator edit")
        );
        let reply = write(
            &mut kevin,
            Method::DELETE,
            &format!("/api/v1/rooms/{id}"),
            json!({}),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }
}

#[tokio::test]
async fn spa_api_rooms_direct_name_validation_matches_classic_unicode_length() {
    let outcome = assert_parity(
        async |a, _| json!(room(a, "direct").await.id),
        async |b, id| {
            let name = "界".repeat(101);
            let reply = b
                .write(
                    Req::new(Method::PATCH, &format!("/rooms/directs/{id}"))
                        .form(&[("room[name]", &name)]),
                )
                .await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        },
        async |b, id| {
            let reply = write(
                b,
                Method::PATCH,
                &format!("/api/v1/directs/{id}"),
                json!({"name":"界".repeat(101)}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(
                error(&reply)["message"],
                "Name is too long (maximum is 100 characters)"
            );
            assert!(error(&reply)["fields"]["name"].is_array());
        },
    )
    .await
    .expect("frozen seeds required");
    assert_eq!(outcome.before, outcome.rows);
    assert!(outcome.frames.is_empty());
}

#[tokio::test]
async fn spa_api_rooms_management_changes_publish_refreshes_to_the_real_sync_socket() {
    use super::api_tests::{Sync, serve};
    let a = app().await.expect("frozen seeds required");
    let (addr, server) = serve(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let mut sync = Sync::connect(addr, &david.cookie_header(), &[]).await;
    sync.welcome().await;
    for name in ["open", "closed", "board", "voice", "stage"] {
        let result = created(&mut david, name, &[DAVID, KEVIN]).await;
        let id = result.room.id;
        let event = sync.until(|event| matches!(&event.payload, api::SyncPayload::SidebarRowUpserted(row) if row.room.id == id), |_| false).await;
        let api::SyncPayload::SidebarRowUpserted(row) = event.payload else {
            unreachable!()
        };
        assert_eq!(row.refresh_room, Some(true));
        assert_eq!(row.room.name.as_deref(), Some("API room"));
        let mut body = json!({"type":name,"name":"Live edit","topic":" Live topic "});
        if name != "open" {
            body["userIds"] = json!([DAVID, JASON]);
        }
        let reply = write(
            &mut david,
            Method::PATCH,
            &format!("/api/v1/rooms/{id}"),
            body,
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let event=sync.until(|event| matches!(&event.payload, api::SyncPayload::SidebarRowUpserted(row) if row.room.id == id && row.room.name.as_deref() == Some("Live edit")), |_| false).await;
        let api::SyncPayload::SidebarRowUpserted(row) = event.payload else {
            unreachable!()
        };
        assert_eq!(row.refresh_room, Some(true));
        assert_eq!(
            serde_json::to_value(&row.room).unwrap()["topic"],
            json!("Live topic")
        );
        let mut body = json!({"type":name,"topic":"Topic only"});
        if name != "open" {
            body["userIds"] = json!([DAVID, JASON]);
        }
        let reply = write(
            &mut david,
            Method::PATCH,
            &format!("/api/v1/rooms/{id}"),
            body,
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let event=sync.until(|event| matches!(&event.payload, api::SyncPayload::SidebarRowUpserted(row) if row.room.id == id && row.room.topic.as_deref() == Some("Topic only")), |_| false).await;
        let api::SyncPayload::SidebarRowUpserted(row) = event.payload else {
            unreachable!()
        };
        assert_eq!(row.refresh_room, Some(true));
        assert_eq!(row.room.name.as_deref(), Some("Live edit"));

        let reply = write(
            &mut david,
            Method::DELETE,
            &format!("/api/v1/rooms/{id}"),
            json!({}),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK);
        let event=sync.until(|event| matches!(&event.payload, api::SyncPayload::SidebarRowRemoved(row) if row.room_id == id), |_| false).await;
        let api::SyncPayload::SidebarRowRemoved(row) = event.payload else {
            unreachable!()
        };
        assert_eq!(row.refresh_room, Some(true));
    }
    server.abort();
}

/// Classic board edit: a nonmember cannot see the room, a member who cannot administer can read
/// the form and cannot write, and an unknown icon or a type change leaves the board as it was.
#[tokio::test]
async fn spa_api_board_settings_authorization_and_validation() {
    let a = app().await.expect("frozen seeds required");
    let room = a
        .db()
        .write(|tx| {
            Room::create_for(
                tx,
                RoomType::Board,
                Some("Release board"),
                DAVID,
                &[DAVID, KEVIN],
            )
        })
        .await
        .unwrap();
    let id = room.id;
    let edit = format!("/api/v1/rooms/{id}/edit");
    let path = format!("/api/v1/rooms/{id}");
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut jason = a.sign_in(JASON).await;

    let form: api::RoomForm = parse(&kevin.send(get(&edit)).await);
    assert_eq!(form.kind, api::RoomKind::Board);
    assert!(!form.can_submit && !form.can_delete);
    assert!(form.user_ids.contains(&DAVID) && form.user_ids.contains(&KEVIN));
    let denied = write(
        &mut kevin,
        Method::PATCH,
        &path,
        json!({"type":"board","name":"Taken","userIds":[DAVID,KEVIN]}),
    )
    .await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert_eq!(error(&denied)["_tag"], "Forbidden");
    let denied = write(&mut kevin, Method::DELETE, &path, json!({})).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);

    assert_eq!(jason.send(get(&edit)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        write(
            &mut jason,
            Method::PATCH,
            &path,
            json!({"type":"board","name":"Taken","userIds":[JASON]}),
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        write(&mut jason, Method::DELETE, &path, json!({}))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let before = a
        .db()
        .read(move |conn| Ok(Room::find(conn, id)?.name))
        .await
        .unwrap();
    let invalid = write(
        &mut david,
        Method::PATCH,
        &path,
        json!({"type":"board","name":"Attempted","iconName":"not_an_icon_s8","userIds":[DAVID,KEVIN]}),
    )
    .await;
    assert_eq!(invalid.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error(&invalid)["_tag"], "Validation");
    assert!(error(&invalid)["fields"]["iconName"].is_array());
    let converted = write(
        &mut david,
        Method::PATCH,
        &path,
        json!({"type":"open","name":"Wrong"}),
    )
    .await;
    assert_eq!(converted.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        error(&converted)["fields"]["type"],
        json!(["cannot convert this room to that type"])
    );
    assert_eq!(
        a.db()
            .read(move |conn| Ok(Room::find(conn, id)?.name))
            .await
            .unwrap(),
        before
    );

    let saved = write(
        &mut david,
        Method::PATCH,
        &path,
        json!({"type":"board","name":"Shipped","iconName":"smile","userIds":[DAVID]}),
    )
    .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    let saved: api::RoomMutation = parse(&saved);
    assert_eq!(saved.room.kind, api::RoomKind::Board);
    assert_eq!(saved.room.name.as_deref(), Some("Shipped"));
    let form: api::RoomForm = parse(&david.send(get(&edit)).await);
    assert_eq!(form.name.as_deref(), Some("Shipped"));
    assert_eq!(form.user_ids, vec![DAVID]);
    assert_eq!(
        kevin.send(get(&edit)).await.status,
        StatusCode::NOT_FOUND,
        "leaving the board removes it from a member"
    );
}

#[tokio::test]
async fn spa_api_room_topics_round_trip_validate_and_reuse_name_permissions() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut member = a.sign_in(LOU).await;
    let capture = a.booted.app.cable.capture_every_publication();
    for kind in ["open", "closed", "board", "voice", "stage"] {
        let created = created(&mut kevin, kind, &[KEVIN, LOU, DAVID]).await;
        let path = format!("/api/v1/rooms/{}", created.room.id);
        let mut body =
            json!({"type":kind,"topic":"  Plans <b>literally</b>\nhttps://example.com  "});
        if kind != "open" {
            body["userIds"] = json!([KEVIN, LOU, DAVID]);
        }
        super::admin_tests::settle(&capture).await;
        let before = dump(&a).await;
        let denied = write(&mut member, Method::PATCH, &path, body.clone()).await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN);
        assert_eq!(dump(&a).await, before);
        assert_eq!(
            parse::<Value>(&kevin.send(get(&path)).await)["room"]["topic"],
            json!(null)
        );
        assert!(super::admin_tests::settle(&capture).await.is_empty());
        let saved = write(&mut kevin, Method::PATCH, &path, body.clone()).await;
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
        let expected = json!("Plans <b>literally</b>\nhttps://example.com");
        assert_eq!(parse::<Value>(&saved)["room"]["topic"], expected);
        assert_eq!(
            parse::<Value>(&kevin.send(get(&path)).await)["room"]["topic"],
            expected
        );
        assert_eq!(
            parse::<Value>(&kevin.send(get(&format!("{path}/edit"))).await)["topic"],
            expected
        );
        body.as_object_mut().unwrap().remove("topic");
        let omitted = write(&mut kevin, Method::PATCH, &path, body.clone()).await;
        assert_eq!(parse::<Value>(&omitted)["room"]["topic"], expected);
        super::admin_tests::settle(&capture).await;
        let before = dump(&a).await;
        body["name"] = json!("Must not persist");
        body["topic"] = json!("界".repeat(1025));
        let invalid = write(&mut kevin, Method::PATCH, &path, body.clone()).await;
        assert_eq!(
            invalid.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            invalid.text()
        );
        assert_eq!(
            error(&invalid)["fields"]["topic"],
            json!(["is too long (maximum is 1024 characters)"])
        );
        assert_eq!(dump(&a).await, before);
        assert_eq!(
            parse::<Value>(&kevin.send(get(&path)).await)["room"]["topic"],
            expected
        );
        assert!(super::admin_tests::settle(&capture).await.is_empty());
        body.as_object_mut().unwrap().remove("name");
        body["topic"] = json!("🦀".repeat(1024));
        let limit = write(&mut david, Method::PATCH, &path, body.clone()).await;
        assert_eq!(limit.status, StatusCode::OK, "{}", limit.text());
        assert_eq!(parse::<Value>(&limit)["room"]["topic"], body["topic"]);
        for blank in [json!(" \n "), json!(null)] {
            body["topic"] = blank;
            let cleared = write(&mut david, Method::PATCH, &path, body.clone()).await;
            assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
            assert_eq!(parse::<Value>(&cleared)["room"]["topic"], json!(null));
        }
    }
}

#[tokio::test]
async fn spa_api_open_channel_creation_defaults_to_creator_only_with_optional_members_and_add_everyone()
 {
    use std::time::Duration;

    use super::api_tests::Sync;

    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut lou = a.sign_in(LOU).await;

    let mut david_sync = Sync::in_process(&a, &david.cookie_header(), &[], Value::Null).await;
    let mut kevin_sync = Sync::in_process(&a, &kevin.cookie_header(), &[], Value::Null).await;
    let mut lou_sync = Sync::in_process(&a, &lou.cookie_header(), &[], Value::Null).await;
    david_sync.welcome().await;
    kevin_sync.welcome().await;
    lou_sync.welcome().await;

    // 1. Default open channel starts with only the creator; non-members get no sidebar row,
    //    and can still discover, preview, and join via Browse channels.
    let solo_reply = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({"type":"open","clientRoomId":"open-solo","name":"test","iconName":null}),
    )
    .await;
    assert_eq!(
        solo_reply.status,
        StatusCode::CREATED,
        "{}",
        solo_reply.text()
    );
    let solo: api::RoomMutation = parse(&solo_reply);
    let solo_id = solo.room.id;
    assert_eq!(solo.detail.as_ref().unwrap().member_count, 1);
    assert_eq!(
        a.db()
            .read(move |conn| Room::find(conn, solo_id)?.user_ids(conn))
            .await
            .unwrap(),
        vec![DAVID]
    );

    let edit_form: api::RoomForm = parse(
        &david
            .send(get(&format!("/api/v1/rooms/{solo_id}/edit")))
            .await,
    );
    assert_eq!(edit_form.user_ids, vec![DAVID]);

    tokio::time::timeout(
        Duration::from_secs(5),
        david_sync.until(
            |event| {
                matches!(
                    &event.payload,
                    api::SyncPayload::SidebarRowUpserted(row) if row.room.id == solo_id
                )
            },
            |_| false,
        ),
    )
    .await
    .expect("creator receives sidebar row");

    a.booted.app.broadcasts.settle_sync().await;
    let kevin_sidebar: api::Sidebar = parse(&kevin.send(get("/api/v1/sidebar")).await);
    assert!(!kevin_sidebar.rows.iter().any(|row| row.room.id == solo_id));

    let browse: api::ChannelDirectory =
        parse(&kevin.send(get("/api/v1/rooms/browse?joinable=1")).await);
    assert!(
        browse
            .channels
            .iter()
            .any(|channel| channel.room_id == solo_id
                && !channel.joined
                && channel.member_count == 1)
    );
    let preview = kevin
        .send(get(&format!("/api/v1/rooms/{solo_id}/preview")))
        .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.text());
    let joined = write(
        &mut kevin,
        Method::POST,
        &format!("/api/v1/rooms/{solo_id}/join"),
        json!({}),
    )
    .await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.text());

    // 2. Explicit userIds grants creator plus valid active non-personal users only.
    let picked_reply = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "open-picked",
            "name": "picked-open",
            "iconName": null,
            "userIds": [KEVIN, RITA, 999_999_999]
        }),
    )
    .await;
    assert_eq!(
        picked_reply.status,
        StatusCode::CREATED,
        "{}",
        picked_reply.text()
    );
    let picked: api::RoomMutation = parse(&picked_reply);
    let picked_id = picked.room.id;
    let mut picked_members = a
        .db()
        .read(move |conn| Room::find(conn, picked_id)?.user_ids(conn))
        .await
        .unwrap();
    picked_members.sort();
    let mut expected_picked = vec![DAVID, KEVIN];
    expected_picked.sort();
    assert_eq!(picked_members, expected_picked);

    tokio::time::timeout(
        Duration::from_secs(5),
        kevin_sync.until(
            |event| {
                matches!(
                    &event.payload,
                    api::SyncPayload::SidebarRowUpserted(row) if row.room.id == picked_id
                )
            },
            |_| false,
        ),
    )
    .await
    .expect("selected member receives sidebar row");

    a.booted.app.broadcasts.settle_sync().await;
    let lou_sidebar: api::Sidebar = parse(&lou.send(get("/api/v1/sidebar")).await);
    assert!(!lou_sidebar.rows.iter().any(|row| row.room.id == picked_id));

    // 3. addEveryone: true grants all active non-personal users and broadcasts to them.
    let everyone_reply = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "open-everyone",
            "name": "all-hands",
            "iconName": null,
            "addEveryone": true
        }),
    )
    .await;
    assert_eq!(
        everyone_reply.status,
        StatusCode::CREATED,
        "{}",
        everyone_reply.text()
    );
    let everyone: api::RoomMutation = parse(&everyone_reply);
    let everyone_id = everyone.room.id;
    let (mut members, mut active) = a
        .db()
        .read(move |conn| {
            Ok((
                Room::find(conn, everyone_id)?.user_ids(conn)?,
                Room::active_open_room_user_ids(conn)?,
            ))
        })
        .await
        .unwrap();
    members.sort();
    active.sort();
    assert_eq!(members, active);

    tokio::time::timeout(
        Duration::from_secs(5),
        lou_sync.until(
            |event| {
                matches!(
                    &event.payload,
                    api::SyncPayload::SidebarRowUpserted(row) if row.room.id == everyone_id
                )
            },
            |event| {
                matches!(
                    &event.payload,
                    api::SyncPayload::SidebarRowUpserted(row)
                        if row.room.id == solo_id || row.room.id == picked_id
                )
            },
        ),
    )
    .await
    .expect("workspace member receives sidebar row when addEveryone is true");

    // Verify Lou never received sidebar rows for solo_id or picked_id before everyone_id.
    // (lou_sync.until discarded earlier events; also verify Lou is still not in picked_id.)
    assert_eq!(
        lou.send(get(&format!("/api/v1/rooms/{picked_id}")))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        lou.send(get(&format!("/api/v1/rooms/{solo_id}")))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn spa_api_open_channel_replay_uses_recorded_intent_not_live_roster() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;

    // (a1) Identical creator-only retry succeeds after another user joins the channel.
    let solo_body = json!({
        "type": "open",
        "clientRoomId": "open-replay-after-join",
        "name": "replay-solo",
        "iconName": null
    });
    let created_solo = write(&mut david, Method::POST, "/api/v1/rooms", solo_body.clone()).await;
    assert_eq!(
        created_solo.status,
        StatusCode::CREATED,
        "{}",
        created_solo.text()
    );
    let solo: api::RoomMutation = parse(&created_solo);
    let joined = write(
        &mut kevin,
        Method::POST,
        &format!("/api/v1/rooms/{}/join", solo.room.id),
        json!({}),
    )
    .await;
    assert_eq!(joined.status, StatusCode::OK, "{}", joined.text());

    let replay_solo = write(&mut david, Method::POST, "/api/v1/rooms", solo_body).await;
    assert_eq!(replay_solo.status, StatusCode::OK, "{}", replay_solo.text());
    assert_eq!(
        parse::<api::RoomMutation>(&replay_solo).room.id,
        solo.room.id
    );

    // (a2) Identical addEveryone retry succeeds even after a member leaves or a new user joins the workspace.
    let everyone_body = json!({
        "type": "open",
        "clientRoomId": "open-replay-everyone-drift",
        "name": "replay-everyone",
        "iconName": null,
        "addEveryone": true
    });
    let created_everyone = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        everyone_body.clone(),
    )
    .await;
    assert_eq!(
        created_everyone.status,
        StatusCode::CREATED,
        "{}",
        created_everyone.text()
    );
    let everyone: api::RoomMutation = parse(&created_everyone);
    let left = write(
        &mut kevin,
        Method::DELETE,
        &format!("/api/v1/rooms/{}/membership", everyone.room.id),
        json!({}),
    )
    .await;
    assert_eq!(left.status, StatusCode::OK, "{}", left.text());
    a.db()
        .write(|tx| {
            campfire_db::User::create(
                tx,
                campfire_db::NewUser {
                    name: "Late Joiner".into(),
                    email_address: Some("late@example.com".into()),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let replay_everyone = write(&mut david, Method::POST, "/api/v1/rooms", everyone_body).await;
    assert_eq!(
        replay_everyone.status,
        StatusCode::OK,
        "{}",
        replay_everyone.text()
    );
    assert_eq!(
        parse::<api::RoomMutation>(&replay_everyone).room.id,
        everyone.room.id
    );

    // (b1) Switching addEveryone: true -> matching explicit userIds returns 409 Conflict.
    let all_open_ids = a.db().read(Room::active_open_room_user_ids).await.unwrap();
    let flip_from_everyone = json!({
        "type": "open",
        "clientRoomId": "open-flip-from-everyone",
        "name": "flip-1",
        "iconName": null,
        "addEveryone": true
    });
    let created_flip_1 = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        flip_from_everyone,
    )
    .await;
    assert_eq!(
        created_flip_1.status,
        StatusCode::CREATED,
        "{}",
        created_flip_1.text()
    );
    let flipped_to_explicit = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "open-flip-from-everyone",
            "name": "flip-1",
            "iconName": null,
            "addEveryone": false,
            "userIds": all_open_ids
        }),
    )
    .await;
    assert_eq!(
        flipped_to_explicit.status,
        StatusCode::CONFLICT,
        "{}",
        flipped_to_explicit.text()
    );

    // (b2) Switching explicit userIds (matching all active users) -> addEveryone: true returns 409 Conflict.
    let created_flip_2 = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "open-flip-to-everyone",
            "name": "flip-2",
            "iconName": null,
            "addEveryone": false,
            "userIds": all_open_ids
        }),
    )
    .await;
    assert_eq!(
        created_flip_2.status,
        StatusCode::CREATED,
        "{}",
        created_flip_2.text()
    );
    let flipped_to_everyone = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "open-flip-to-everyone",
            "name": "flip-2",
            "iconName": null,
            "addEveryone": true
        }),
    )
    .await;
    assert_eq!(
        flipped_to_everyone.status,
        StatusCode::CONFLICT,
        "{}",
        flipped_to_everyone.text()
    );
}

#[tokio::test]
async fn spa_api_open_channel_new_form_excludes_personal_agents() {
    let a = app().await.expect("frozen seeds required");
    let (personal_id, workspace_id) = a
        .db()
        .write(|tx| {
            let personal_user = campfire_db::User::create_bot(tx, "Personal Scout", None)?;
            campfire_db::Agent::create(
                tx,
                campfire_db::NewAgent {
                    user_id: personal_user.id,
                    owner_id: Some(DAVID),
                    kind: campfire_db::AgentKind::Personal,
                    ..Default::default()
                },
            )?;
            let workspace_user = campfire_db::User::create_bot(tx, "Workspace Atlas", None)?;
            campfire_db::Agent::create(
                tx,
                campfire_db::NewAgent {
                    user_id: workspace_user.id,
                    owner_id: Some(DAVID),
                    kind: campfire_db::AgentKind::Workspace,
                    ..Default::default()
                },
            )?;
            Ok((personal_user.id, workspace_user.id))
        })
        .await
        .unwrap();

    let mut david = a.sign_in(DAVID).await;
    let form: api::RoomForm = parse(&david.send(get("/api/v1/rooms/new?type=open")).await);
    assert!(
        !form.candidate_ids.contains(&personal_id),
        "personal agent should not be offered as open-channel candidate"
    );
    assert!(
        !form.users.iter().any(|user| user.id == personal_id),
        "personal agent should not be included in open-channel form users"
    );
    assert!(form.candidate_ids.contains(&workspace_id));
    assert!(form.candidate_ids.contains(&KEVIN));
}

#[tokio::test]
async fn spa_api_open_channel_replay_accepts_legacy_pre_deploy_fieldless_retry() {
    use campfire_db::models::audit_log::{AuditLog, Context, NewAuditLog};

    let a = app().await.expect("frozen seeds required");
    let legacy_id = a
        .db()
        .write(|tx| {
            let room = Room::create_for_atomically(
                tx,
                RoomType::Open,
                Some("legacy-open"),
                DAVID,
                &[DAVID],
            )?;
            tx.conn().execute_cached(
                "UPDATE rooms SET client_room_id=? WHERE id=?",
                rusqlite::params!["legacy-pre-deploy-open", room.id],
            )?;
            let david = campfire_db::User::find(tx.conn(), DAVID)?;
            AuditLog::record(
                tx,
                NewAuditLog {
                    action: "room.create".into(),
                    target: Some((&room).into()),
                    changes: Some(json!({"name": room.name})),
                    ..Default::default()
                },
                &Context {
                    actor: Some((&david).into()),
                    ..Default::default()
                },
            )?;
            Ok(room.id)
        })
        .await
        .unwrap();

    let mut david = a.sign_in(DAVID).await;

    // Pre-deploy field-less retry (no addEveryone, no userIds) succeeds against legacy audit row.
    let fieldless = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "legacy-pre-deploy-open",
            "name": "legacy-open",
            "iconName": null
        }),
    )
    .await;
    assert_eq!(fieldless.status, StatusCode::OK, "{}", fieldless.text());
    assert_eq!(parse::<api::RoomMutation>(&fieldless).room.id, legacy_id);

    // Explicit addEveryone: true also succeeds against the legacy audit row.
    let explicit_true = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "legacy-pre-deploy-open",
            "name": "legacy-open",
            "iconName": null,
            "addEveryone": true
        }),
    )
    .await;
    assert_eq!(
        explicit_true.status,
        StatusCode::OK,
        "{}",
        explicit_true.text()
    );

    // Explicit addEveryone: false or non-empty userIds must conflict against the legacy audit row.
    for conflicting in [
        json!({
            "type": "open",
            "clientRoomId": "legacy-pre-deploy-open",
            "name": "legacy-open",
            "iconName": null,
            "addEveryone": false
        }),
        json!({
            "type": "open",
            "clientRoomId": "legacy-pre-deploy-open",
            "name": "legacy-open",
            "iconName": null,
            "userIds": [KEVIN]
        }),
        json!({
            "type": "open",
            "clientRoomId": "legacy-pre-deploy-open",
            "name": "legacy-open",
            "iconName": null,
            "addEveryone": true,
            "userIds": [KEVIN]
        }),
    ] {
        let reply = write(&mut david, Method::POST, "/api/v1/rooms", conflicting).await;
        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
    }

    // By contrast, a new post-deploy addEveryone: true create must reject a field-less retry.
    let new_everyone = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "post-deploy-everyone-no-downgrade",
            "name": "new-everyone",
            "iconName": null,
            "addEveryone": true
        }),
    )
    .await;
    assert_eq!(
        new_everyone.status,
        StatusCode::CREATED,
        "{}",
        new_everyone.text()
    );
    let downgraded = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "post-deploy-everyone-no-downgrade",
            "name": "new-everyone",
            "iconName": null
        }),
    )
    .await;
    assert_eq!(
        downgraded.status,
        StatusCode::CONFLICT,
        "{}",
        downgraded.text()
    );
}

#[tokio::test]
async fn spa_api_open_channel_replay_rejects_closed_room_converted_to_open() {
    let a = app().await.expect("frozen seeds required");
    let mut david = a.sign_in(DAVID).await;

    // Closed room converted to open must conflict on open-room replay (both field-less and addEveryone).
    let closed_created = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "closed",
            "clientRoomId": "closed-converted-to-open",
            "name": "converted-channel",
            "iconName": null,
            "userIds": [DAVID]
        }),
    )
    .await;
    assert_eq!(
        closed_created.status,
        StatusCode::CREATED,
        "{}",
        closed_created.text()
    );
    let closed_id = parse::<api::RoomMutation>(&closed_created).room.id;
    let converted = write(
        &mut david,
        Method::PATCH,
        &format!("/api/v1/rooms/{closed_id}"),
        json!({"type": "open"}),
    )
    .await;
    assert_eq!(converted.status, StatusCode::OK, "{}", converted.text());

    for open_replay in [
        json!({
            "type": "open",
            "clientRoomId": "closed-converted-to-open",
            "name": "converted-channel",
            "iconName": null
        }),
        json!({
            "type": "open",
            "clientRoomId": "closed-converted-to-open",
            "name": "converted-channel",
            "iconName": null,
            "addEveryone": true
        }),
    ] {
        let reply = write(&mut david, Method::POST, "/api/v1/rooms", open_replay).await;
        assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
    }

    // Reverse: open room converted to closed must conflict on closed-room replay.
    let open_created = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "open",
            "clientRoomId": "open-converted-to-closed",
            "name": "converted-private",
            "iconName": null
        }),
    )
    .await;
    assert_eq!(
        open_created.status,
        StatusCode::CREATED,
        "{}",
        open_created.text()
    );
    let open_id = parse::<api::RoomMutation>(&open_created).room.id;
    let made_closed = write(
        &mut david,
        Method::PATCH,
        &format!("/api/v1/rooms/{open_id}"),
        json!({"type": "closed", "userIds": [DAVID]}),
    )
    .await;
    assert_eq!(made_closed.status, StatusCode::OK, "{}", made_closed.text());

    let closed_replay = write(
        &mut david,
        Method::POST,
        "/api/v1/rooms",
        json!({
            "type": "closed",
            "clientRoomId": "open-converted-to-closed",
            "name": "converted-private",
            "iconName": null,
            "userIds": [DAVID]
        }),
    )
    .await;
    assert_eq!(
        closed_replay.status,
        StatusCode::CONFLICT,
        "{}",
        closed_replay.text()
    );
}
