//! The lengths and counts `/api/v1` and the agent endpoints accept. A request over one is refused
//! before its write takes the only writer.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use campfire_db::{Agent, AgentGrant, AgentKind, NewAgent, NewGrant, Room, User};
use serde_json::{Value, json};

use super::api_tests::{BOOSTED, app, get, json_body, parse};
use crate::controllers::agent_http_tests::{AGENT, SECRET, initialize};
use crate::controllers::presenters::test_support::{
    ALL_TALK, BENDER, Browser, DAVID, JASON, Reply, Req, SEED_NOW, SETUP_CODE, TestApp,
};

const DESIGNERS: i64 = 654632876;
const BOARD: i64 = 699448332;
/// A work thread on the board.
const PLANNED: i64 = 4;
const OPEN_POLL: i64 = 1;
const LAUNCH: i64 = 390339825;

/// Refused with `message` on `field`, with nothing sent to the writer.
async fn refused(
    a: &TestApp,
    b: &mut Browser<'_>,
    method: Method,
    path: &str,
    body: Value,
    (field, message): (&str, &str),
) {
    b.authenticity_token().await;
    let before = a.booted.app.db.write_generation();
    let reply = b.write(json_body(method, path, &body)).await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{path} {field}: {}",
        reply.text()
    );
    let error = parse::<api::ApiErrorResponse>(&reply).error;
    let api::ApiError::Validation { fields, .. } = &error else {
        panic!("{path} {field}: {error:?}")
    };
    assert_eq!(
        fields.get(field),
        Some(&vec![message.to_string()]),
        "{path}: {fields:?}"
    );
    assert_eq!(
        a.booted.app.db.write_generation(),
        before,
        "{path} {field}: refused before the writer"
    );
}

async fn accepted(b: &mut Browser<'_>, method: Method, path: &str, body: Value) -> Value {
    let reply = b.write(json_body(method, path, &body)).await;
    assert!(reply.status.is_success(), "{path}: {}", reply.text());
    parse(&reply)
}

async fn boot() -> TestApp {
    app(true)
        .await
        .expect("frozen seeds required")
        .without_job_runner()
        .await
}

fn numbered(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|n| format!("{prefix}{n}")).collect()
}

const TOO_MANY_TAGS: &str = "are limited to 5 per post";

#[tokio::test]
async fn work_lists_are_limited_before_the_write() {
    let a = boot().await;
    initialize(&a).await;
    let mut david = a.sign_in(DAVID).await;
    let work = format!("/api/v1/threads/{PLANNED}/work");
    let posts = format!("/api/v1/rooms/{BOARD}/posts");
    let post = |tags: Value| {
        json!({
            "name": "Tagged", "status": "planned", "tags": tags,
            "message": {"clientMessageId": "limits-tagged-post", "markdownSource": "Text"},
        })
    };
    for tags in [json!(numbered("tag", 6)), json!(numbered("tag", 20_000))] {
        let error = ("tags", TOO_MANY_TAGS);
        refused(
            &a,
            &mut david,
            Method::PATCH,
            &work,
            json!({"tags": tags}),
            error,
        )
        .await;
        refused(&a, &mut david, Method::POST, &posts, post(tags), error).await;
    }
    // Repeats count once, and keep the order they first appeared in.
    let repeated = json!([
        "ops", "Rust", "ops", "rust", "beta", "ops", "rust", "alpha", "ops"
    ]);
    accepted(&mut david, Method::PATCH, &work, json!({"tags": repeated})).await;

    let handoff = format!("{work}/handoff");
    let package = |summary: String, links: Value, questions: Value| {
        json!({
            "receiverAgentId": AGENT, "summary": summary,
            "links": links, "openQuestions": questions,
        })
    };
    for (body, error) in [
        (
            package("a".repeat(2001), json!([]), json!([])),
            ("summary", "is too long (maximum is 2000 characters)"),
        ),
        (
            package(
                "Over".into(),
                json!(numbered("https://example.com/", 11)),
                json!([]),
            ),
            ("links", "are limited to 10 per handoff"),
        ),
        (
            package(
                "Over".into(),
                json!([]),
                json!(numbered("Question ", 20_000)),
            ),
            ("openQuestions", "are limited to 10 per handoff"),
        ),
    ] {
        refused(&a, &mut david, Method::POST, &handoff, body, error).await;
    }
}

#[tokio::test]
async fn ballots_boosts_and_drive_files_are_limited_before_the_write() {
    let a = boot().await;
    let mut david = a.sign_in(DAVID).await;
    let vote = format!("/api/v1/rooms/{DESIGNERS}/polls/{OPEN_POLL}/vote");
    refused(
        &a,
        &mut david,
        Method::POST,
        &vote,
        json!({"optionIds": (1..=20_000).collect::<Vec<i64>>()}),
        ("optionIds", "aren't all options of this poll"),
    )
    .await;
    let twice = json!({"optionIds": vec![1; 50]});
    accepted(&mut david, Method::POST, &vote, twice).await;

    let boosts = format!("/api/v1/messages/{BOOSTED}/boosts");
    for (content, message) in [
        ("a".repeat(17), "is too long (maximum is 16 characters)"),
        (
            format!(":{}:", "a".repeat(101)),
            "is too long (maximum is 16 characters)",
        ),
    ] {
        let body = json!({"content": content});
        refused(
            &a,
            &mut david,
            Method::POST,
            &boosts,
            body,
            ("content", message),
        )
        .await;
    }
    accepted(
        &mut david,
        Method::POST,
        &boosts,
        json!({"content": "a".repeat(16)}),
    )
    .await;

    let files = numbered("1limitsDriveFile", 20_000);
    let removal = json!({"markdownSource": "Edited", "removeDriveFileIds": files});
    let posted = accepted(
        &mut david,
        Method::POST,
        &format!("/api/v1/rooms/{ALL_TALK}/messages"),
        json!({"clientMessageId": "limits-drive-files", "markdownSource": "Text"}),
    )
    .await;
    refused(
        &a,
        &mut david,
        Method::PATCH,
        &format!("/api/v1/messages/{}", posted["id"]),
        removal,
        ("removeDriveFileIds", "are limited to 10 per message"),
    )
    .await;
}

#[tokio::test]
async fn room_names_are_limited_on_create_and_update() {
    let a = boot().await;
    let mut david = a.sign_in(DAVID).await;
    let long = ("name", "is too long (maximum is 100 characters)");
    let over = "é".repeat(101);
    for kind in ["open", "closed", "board", "voice", "stage"] {
        let body = |key: &str, name: &str| json!({"type": kind, "clientRoomId": key, "name": name, "userIds": [DAVID]});
        let refusal = body("limits-over", &over);
        refused(&a, &mut david, Method::POST, "/api/v1/rooms", refusal, long).await;
        let key = "k".repeat(256);
        refused(
            &a,
            &mut david,
            Method::POST,
            "/api/v1/rooms",
            body(&key, "Keyed"),
            ("clientRoomId", "is too long (maximum is 255 characters)"),
        )
        .await;
        let created = accepted(
            &mut david,
            Method::POST,
            "/api/v1/rooms",
            body(&format!("limits-{kind}"), &"é".repeat(100)),
        )
        .await;
        let id = created["room"]["id"].as_i64().unwrap();
        let path = format!("/api/v1/rooms/{id}");
        let mut change = json!({"type": kind, "name": over});
        if kind != "open" {
            change["userIds"] = json!([DAVID]);
        }
        refused(&a, &mut david, Method::PATCH, &path, change.clone(), long).await;

        // A longer name stored earlier can stay while something else changes.
        let stored = "é".repeat(150);
        let name = stored.clone();
        a.db()
            .write(move |tx| {
                tx.conn().execute(
                    "UPDATE rooms SET name=? WHERE id=?",
                    rusqlite::params![name, id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        change["name"] = json!(stored);
        change["topic"] = json!("A new topic");
        accepted(&mut david, Method::PATCH, &path, change).await;
    }
}

#[tokio::test]
async fn event_texts_are_limited_on_create_and_update() {
    let a = boot().await;
    let mut david = a.sign_in(DAVID).await;
    let events = format!("/api/v1/rooms/{DESIGNERS}/events");
    let launch = format!("{events}/{LAUNCH}");
    let body = |title: &str, description: &str| {
        json!({
            "title": title, "description": description, "startsAt": "2027-03-10T09:00",
            "endsAt": null, "timeZone": "UTC", "venueRoomId": null, "recurrenceRule": null,
            "recurrenceUntil": null, "meetLinkRequested": false,
        })
    };
    let over = body(&"a".repeat(256), "Fine");
    let error = ("title", "is too long (maximum is 255 characters)");
    refused(&a, &mut david, Method::POST, &events, over.clone(), error).await;
    refused(&a, &mut david, Method::PATCH, &launch, over, error).await;
    let over = body("Fine", &"a".repeat(10_001));
    let error = ("description", "is too long (maximum is 10000 characters)");
    refused(&a, &mut david, Method::POST, &events, over.clone(), error).await;
    refused(&a, &mut david, Method::PATCH, &launch, over, error).await;
    let longest = body(&"a".repeat(255), &"a".repeat(10_000));
    accepted(&mut david, Method::POST, &events, longest).await;
}

#[tokio::test]
async fn search_queries_are_limited_before_they_are_parsed() {
    let a = boot().await;
    let mut david = a.sign_in(DAVID).await;
    let message = "is too long (maximum is 500 characters)";
    let over = "from:@a ".repeat(63);
    for query in [&over, &"a".repeat(501)] {
        let path = format!("/api/v1/search?q={}", query.replace(' ', "%20"));
        let reply = david.send(get(&path)).await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        let api::ApiError::Validation { fields, .. } = parse::<api::ApiErrorResponse>(&reply).error
        else {
            panic!("{}", reply.text())
        };
        assert_eq!(fields["q"], [message]);
        let body = json!({"query": query});
        let error = ("query", message);
        refused(
            &a,
            &mut david,
            Method::POST,
            "/api/v1/search/recents",
            body,
            error,
        )
        .await;
    }
    let longest = "a".repeat(500);
    accepted(
        &mut david,
        Method::POST,
        "/api/v1/search/recents",
        json!({"query": longest}),
    )
    .await;
    let reply = david
        .send(get(&format!("/api/v1/search?q={longest}")))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn an_agents_rooms_are_limited_and_counted_once() {
    let a = boot().await;
    let mut david = a.sign_in(DAVID).await;
    david.grant_sudo().await;
    let agents = "/api/v1/me/agents";
    let body = |rooms: Value| json!({"name": "Helper", "roomIds": rooms, "capabilities": ["read_messages"]});
    let too_many = json!((1..=20_000).collect::<Vec<i64>>());
    let error = ("roomIds", "has too many rooms (maximum is 1000)");
    refused(
        &a,
        &mut david,
        Method::POST,
        agents,
        body(too_many.clone()),
        error,
    )
    .await;
    // The same room, many times over, is one room.
    let created = accepted(
        &mut david,
        Method::POST,
        agents,
        body(json!(vec![ALL_TALK; 5000])),
    )
    .await;
    let id = created["agent"]["id"].as_i64().expect("the agent");
    let access = format!("{agents}/{id}/access");
    refused(
        &a,
        &mut david,
        Method::PUT,
        &access,
        body_access(too_many),
        error,
    )
    .await;
    let grants: i64 = a
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM agent_grants WHERE agent_id=? AND room_id=?",
                [id, ALL_TALK],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(grants, 1);
}

fn body_access(rooms: Value) -> Value {
    json!({"roomIds": rooms, "capabilities": ["read_messages"]})
}

/// `name`'s refusal by an agent tool.
async fn tool_refusal(a: &TestApp, name: &str, args: Value) -> String {
    let call = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": args},
    });
    let reply: Reply = a
        .anonymous()
        .send(
            Req::new(Method::POST, "/agents/mcp")
                .header("authorization", &["Bearer", SECRET].join(" "))
                .header("accept", "application/json")
                .json_body(&call),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let result = parse::<Value>(&reply)["result"].clone();
    assert_eq!(result["isError"], true, "{name}: {result}");
    result.to_string()
}

#[tokio::test]
async fn agent_tools_limit_lists_and_reactions() {
    let a = boot().await;
    initialize(&a).await;
    let receiver = a
        .db()
        .write(|tx| {
            let bot = User::create_bot(tx, "Receiver", None)?;
            let receiver = Agent::create(
                tx,
                NewAgent {
                    user_id: bot.id,
                    owner_id: Some(DAVID),
                    kind: AgentKind::Workspace,
                    ..Default::default()
                },
            )?;
            for room in [BOARD, ALL_TALK] {
                Room::find(tx.conn(), room)?.grant_to(tx, &[BENDER, bot.id])?;
            }
            for agent_id in [AGENT, receiver.id] {
                for capability in ["read_messages", "post_messages", "manage_threads", "react"] {
                    AgentGrant::create(
                        tx,
                        NewGrant {
                            agent_id,
                            capability: capability.into(),
                            granted_by_id: DAVID,
                            ..Default::default()
                        },
                    )?;
                }
            }
            tx.conn().execute(
                "UPDATE channel_threads SET work_owner_id=? WHERE id=?",
                [BENDER, PLANNED],
            )?;
            Ok(receiver.id)
        })
        .await
        .unwrap();
    let tags = json!(numbered("tag", 20_000));
    for (name, args, message) in [
        (
            "create_board_post",
            json!({"room_id": BOARD, "title": "Tagged", "tags": tags}),
            TOO_MANY_TAGS,
        ),
        (
            "update_work",
            json!({"work_id": PLANNED, "tags": tags}),
            TOO_MANY_TAGS,
        ),
        (
            "handoff_work",
            json!({
                "work_id": PLANNED, "receiver_agent_id": receiver, "summary": "Over",
                "links": numbered("https://example.com/", 20_000),
            }),
            "are limited to 10 per handoff",
        ),
        (
            "react",
            json!({"message_id": BOOSTED, "content": "a".repeat(17)}),
            "is too long (maximum is 16 characters)",
        ),
    ] {
        let refusal = tool_refusal(&a, name, args).await;
        assert!(refusal.contains(message), "{name}: {refusal}");
    }
}

#[tokio::test]
async fn first_run_refuses_a_long_name_and_stays_available() {
    let clock = campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap());
    let a = TestApp::boot_seed_with_env("first_run", std::sync::Arc::new(clock), &[])
        .await
        .expect("frozen seeds required");
    let mut visitor = a.anonymous();
    let fields = |name: String| json!({"name": name, "emailAddress": "first@example.com", "password": "secret123456", "setupCode": SETUP_CODE});
    let over = fields("a".repeat(101));
    let reply = visitor
        .write(json_body(Method::POST, "/api/v1/first_run", &over))
        .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert_eq!(
        parse::<Value>(&reply)["fieldErrors"]["name"],
        json!(["Name is too long (maximum is 100 characters)"])
    );
    let longest = fields("a".repeat(100));
    let reply = visitor
        .write(json_body(Method::POST, "/api/v1/first_run", &longest))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn joining_refuses_a_long_name() {
    let a = boot().await;
    let code: String = a
        .db()
        .read(|conn| Ok(conn.query_row("SELECT join_code FROM accounts", [], |row| row.get(0))?))
        .await
        .unwrap();
    let path = format!("/api/v1/join/{code}");
    let mut visitor = a.anonymous();
    for (name, status) in [
        ("a".repeat(101), StatusCode::UNPROCESSABLE_ENTITY),
        ("a".repeat(100), StatusCode::OK),
    ] {
        let fields = json!({
            "name": name, "emailAddress": "limits@example.com", "password": "secret123456",
        });
        let reply = visitor.write(json_body(Method::POST, &path, &fields)).await;
        assert_eq!(reply.status, status, "{}", reply.text());
        if status == StatusCode::UNPROCESSABLE_ENTITY {
            assert_eq!(
                parse::<Value>(&reply)["fieldErrors"]["name"],
                json!(["Name is too long (maximum is 100 characters)"])
            );
        }
    }
}

#[tokio::test]
async fn a_profile_keeps_a_stored_long_name_but_refuses_a_longer_one() {
    let a = boot().await;
    let stored = "n".repeat(150);
    let name = stored.clone();
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE users SET name=? WHERE id=?",
                rusqlite::params![name, JASON],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut jason = a.sign_in(JASON).await;
    let path = "/api/v1/settings/profile";
    let message = "is too long (maximum is 100 characters)";
    for (name, status) in [
        ("n".repeat(151), StatusCode::UNPROCESSABLE_ENTITY),
        (stored, StatusCode::OK),
        ("n".repeat(120), StatusCode::OK),
    ] {
        let body = json!({"name": name, "bio": "Still me"});
        let reply = jason.write(json_body(Method::PATCH, path, &body)).await;
        assert_eq!(reply.status, status, "{}", reply.text());
        if status == StatusCode::OK {
            assert_eq!(parse::<Value>(&reply)["profile"]["name"], json!(name));
        } else {
            assert_eq!(
                parse::<Value>(&reply)["error"]["fields"]["name"],
                json!([message])
            );
        }
    }
}

#[tokio::test]
async fn a_workspace_name_is_limited() {
    let a = boot().await;
    let mut david = a.sign_in(DAVID).await;
    let path = "/api/v1/admin/workspace";
    for (length, status) in [
        (101, StatusCode::UNPROCESSABLE_ENTITY),
        (100, StatusCode::OK),
    ] {
        let body = json!({"name": "w".repeat(length)});
        let reply = david.write(json_body(Method::PATCH, path, &body)).await;
        assert_eq!(reply.status, status, "{}", reply.text());
    }
}
