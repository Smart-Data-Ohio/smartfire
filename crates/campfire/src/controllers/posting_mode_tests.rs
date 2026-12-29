//! A channel's posting mode, held at every write surface people, agents and bots have.

use super::agent_http_tests::{SECRET, setup};
use super::presenters::test_support::{
    BENDER, BENDER_KEY, Browser, DAVID, DIRECT_DAVID_JASON, KEVIN, Reply, Req, TestApp,
};
use campfire_db::Room;
use campfire_kit::Method;
use serde_json::{Value, json};

/// A closed room of David and Jason (administrators) and Kevin (a member), with thread 1.
const DESIGNERS: i64 = 654632876;
const THREAD: i64 = 1;

async fn app() -> TestApp {
    let a = setup().await.without_job_runner().await;
    a.db()
        .write(|tx| {
            Room::find(tx.conn(), DESIGNERS)?.grant_to(tx, &[BENDER])?;
            tx.conn().execute(
                "UPDATE agents SET daily_message_cap=NULL WHERE user_id=?",
                [BENDER],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    a
}

async fn agent(a: &TestApp, method: Method, path: &str, body: Value) -> Reply {
    a.anonymous()
        .send(
            Req::new(method, path)
                .header("authorization", &["Bearer", SECRET].join(" "))
                .header("accept", "application/json")
                .json_body(&body),
        )
        .await
}

async fn tool(a: &TestApp, name: &str, args: Value) -> Value {
    let reply = agent(
        a,
        Method::POST,
        "/agents/mcp",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}}),
    )
    .await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    reply.json()
}

async fn bot(a: &TestApp, method: Method, suffix: &str, body: &str) -> Reply {
    let path = format!("/rooms/{DESIGNERS}/{BENDER_KEY}/messages{suffix}");
    a.anonymous()
        .send(
            Req::new(method, &path)
                .header("accept", "application/json")
                .header("content-type", "text/plain")
                .body(body.to_owned()),
        )
        .await
}

async fn set_mode(admin: &mut Browser<'_>, mode: &str) {
    let reply = admin
        .write(
            Req::new(Method::PATCH, &format!("/api/v1/rooms/{DESIGNERS}"))
                .json_body(&json!({"type":"closed","postingMode":mode})),
        )
        .await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    assert_eq!(reply.json()["room"]["postingMode"], mode);
}

fn client_id(next: &mut u32) -> String {
    *next += 1;
    format!("00000000-0000-7000-8000-{next:012}")
}

async fn say(person: &mut Browser<'_>, path: &str, next: &mut u32) -> Reply {
    person
        .write(Req::new(Method::POST, path).json_body(&json!({
            "clientMessageId": client_id(next),
            "markdownSource": "Hello",
        })))
        .await
}

fn allowed(reply: &Reply, may: bool, what: &str) {
    if may {
        assert!(reply.status.is_success(), "{what}: {}", reply.text());
    } else {
        assert_eq!(reply.status.as_u16(), 403, "{what}: {}", reply.text());
    }
}

fn tool_allowed(result: &Value, may: bool, what: &str) {
    assert_eq!(result["result"]["isError"], !may, "{what}: {result}");
}

fn latest_message(value: &Value) -> i64 {
    value["result"]["structuredContent"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("no message id: {value}"))
}

#[tokio::test]
async fn each_mode_gates_every_write_surface() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut next = 0;
    let room = format!("/api/v1/rooms/{DESIGNERS}/messages");
    let thread = format!("/api/v1/threads/{THREAD}/messages");

    // Written while everyone may post, to edit and react to later.
    let note = say(&mut kevin, &room, &mut next).await;
    allowed(&note, true, "first message");
    let note = note.json()["id"].as_i64().unwrap();
    let posted = bot(&a, Method::POST, "", "From the bot").await;
    assert_eq!(posted.status.as_u16(), 201, "{}", posted.text());
    let bot_note = a
        .db()
        .read(
            |conn| Ok(conn.query_row("SELECT MAX(id) FROM messages", [], |r| r.get::<_, i64>(0))?),
        )
        .await
        .unwrap();

    for (mode, member, admin, agents) in [
        ("normal", true, true, true),
        ("human_only", true, true, false),
        ("agent_only", false, false, true),
        ("admin_only", false, true, false),
    ] {
        set_mode(&mut david, mode).await;
        let what = |surface: &str| format!("{mode}: {surface}");

        allowed(
            &say(&mut kevin, &room, &mut next).await,
            member,
            &what("member message"),
        );
        allowed(
            &say(&mut david, &room, &mut next).await,
            admin,
            &what("administrator message"),
        );
        allowed(
            &say(&mut kevin, &thread, &mut next).await,
            member,
            &what("member thread reply"),
        );
        let destinations = kevin
            .send(Req::new(
                Method::GET,
                &format!("/api/v1/forward_destinations?roomId={DESIGNERS}"),
            ))
            .await;
        assert_eq!(destinations.status.as_u16(), 200, "{}", destinations.text());
        assert_eq!(
            !destinations.json()["destinations"]
                .as_array()
                .unwrap()
                .is_empty(),
            member,
            "{mode}"
        );
        let edited = kevin
            .write(
                Req::new(Method::PATCH, &format!("/api/v1/messages/{note}"))
                    .json_body(&json!({"markdownSource":"Edited"})),
            )
            .await;
        allowed(&edited, member, &what("member edit"));
        let scheduled = kevin
            .write(
                Req::new(
                    Method::POST,
                    &format!("/api/v1/rooms/{DESIGNERS}/scheduled_messages"),
                )
                .json_body(&json!({
                    "markdownSource":"Later",
                    "sendAt":"2026-03-03T16:00:00Z",
                    "threadId":null,
                    "replyToMessageId":null,
                })),
            )
            .await;
        allowed(&scheduled, member, &what("member scheduled message"));
        let poll = kevin
            .write(
                Req::new(Method::POST, &format!("/api/v1/rooms/{DESIGNERS}/polls")).json_body(
                    &json!({
                        "clientMessageId":client_id(&mut next),
                        "threadId":null,
                        "question":"Lunch?",
                        "options":["Yes","No"],
                        "multiple":false,
                        "anonymous":false,
                        "closesAt":null,
                    }),
                ),
            )
            .await;
        allowed(&poll, member, &what("member poll"));

        let posted = tool(
            &a,
            "post_message",
            json!({"room_id":DESIGNERS,"body":"From the agent"}),
        )
        .await;
        tool_allowed(&posted, agents, &what("agent post_message"));
        let replied = tool(
            &a,
            "post_message",
            json!({"room_id":DESIGNERS,"thread_id":THREAD,"body":"In the thread"}),
        )
        .await;
        tool_allowed(&replied, agents, &what("agent thread reply"));
        let rest = agent(
            &a,
            Method::POST,
            &format!("/rooms/{DESIGNERS}/agents/messages"),
            json!({"message":{"markdown_source":"Over REST","client_message_id":client_id(&mut next)}}),
        )
        .await;
        allowed(&rest, agents, &what("agent REST message"));
        let poll = tool(
            &a,
            "create_poll",
            json!({"room_id":DESIGNERS,"question":"Ship?","options":["Yes","No"]}),
        )
        .await;
        tool_allowed(&poll, agents, &what("agent create_poll"));
        let stream = tool(
            &a,
            "start_stream",
            json!({"room_id":DESIGNERS,"markdown_source":"Thinking"}),
        )
        .await;
        tool_allowed(&stream, agents, &what("agent start_stream"));
        if agents {
            let message = latest_message(&stream);
            let appended = tool(
                &a,
                "append_stream",
                json!({"message_id":message,"append":" done"}),
            )
            .await;
            tool_allowed(&appended, true, &what("agent append_stream"));
            let finalized = tool(&a, "finalize_stream", json!({"message_id":message})).await;
            tool_allowed(&finalized, true, &what("agent finalize_stream"));
        }
        let rest_stream = agent(
            &a,
            Method::POST,
            &format!("/rooms/{DESIGNERS}/agents/streaming_messages"),
            json!({"message":{"markdown_source":"REST stream"}}),
        )
        .await;
        allowed(&rest_stream, agents, &what("agent REST stream"));

        allowed(
            &bot(&a, Method::POST, "", "Bot again").await,
            agents,
            &what("bot message"),
        );
        allowed(
            &bot(&a, Method::PATCH, &format!("/{bot_note}"), "Bot edit").await,
            agents,
            &what("bot edit"),
        );

        // Reading and reacting stay open.
        let reaction = kevin
            .write(
                Req::new(Method::POST, &format!("/api/v1/messages/{note}/boosts"))
                    .json_body(&json!({"content":"👍"})),
            )
            .await;
        allowed(&reaction, true, &what("reaction"));
        let read = kevin.send(Req::new(Method::GET, &room)).await;
        allowed(&read, true, &what("read"));
    }
}

#[tokio::test]
async fn an_open_stream_stops_and_an_upload_is_refused_once_the_channel_closes() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let stream = tool(
        &a,
        "start_stream",
        json!({"room_id":DESIGNERS,"markdown_source":"Thinking"}),
    )
    .await;
    let stream = latest_message(&stream);
    let uploaded = kevin
        .write(Req::new(Method::POST, "/api/v1/uploads").json_body(&json!({
            "filename":"notes.txt",
            "contentType":"text/plain",
            "byteSize":4,
            "checksum":campfire_storage::key::checksum(b"test"),
        })))
        .await;
    assert_eq!(uploaded.status.as_u16(), 201, "{}", uploaded.text());
    let upload = uploaded.json();
    let stored = kevin
        .send(
            Req::new(Method::PUT, upload["uploadUrl"].as_str().unwrap())
                .header("content-type", "text/plain")
                .header("content-length", "4")
                .body(b"test".as_slice()),
        )
        .await;
    assert_eq!(stored.status.as_u16(), 204, "{}", stored.text());

    set_mode(&mut david, "human_only").await;
    for (name, args) in [
        ("append_stream", json!({"message_id":stream,"append":"."})),
        ("finalize_stream", json!({"message_id":stream})),
    ] {
        let result = tool(&a, name, args).await;
        tool_allowed(&result, false, name);
        assert!(
            result.to_string().contains("Only people can post"),
            "{result}"
        );
    }

    set_mode(&mut david, "agent_only").await;
    let attached = kevin
        .write(
            Req::new(Method::POST, &format!("/api/v1/rooms/{DESIGNERS}/messages")).json_body(
                &json!({
                    "clientMessageId":client_id(&mut 0),
                    "markdownSource":"",
                    "attachmentSignedId":upload["signedId"],
                }),
            ),
        )
        .await;
    allowed(&attached, false, "upload");
    assert!(
        attached.text().contains("Only agents can post"),
        "{}",
        attached.text()
    );
}

#[tokio::test]
async fn restricted_posts_at_the_daily_cap_return_forbidden_without_a_budget_notice() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let path = format!("/rooms/{DESIGNERS}/agents/messages");
    let body =
        json!({"message":{"markdown_source":"Before","client_message_id":client_id(&mut 0)}});
    allowed(
        &agent(&a, Method::POST, &path, body.clone()).await,
        true,
        "first post",
    );
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE agents SET daily_message_cap=1 WHERE user_id=?",
                [BENDER],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    set_mode(&mut david, "human_only").await;
    allowed(&agent(&a, Method::POST, &path, body).await, true, "replay");
    for endpoint in ["messages", "streaming_messages"] {
        let path = format!("/rooms/{DESIGNERS}/agents/{endpoint}");
        let reply = agent(
            &a,
            Method::POST,
            &path,
            json!({"message":{"markdown_source":"After"}}),
        )
        .await;
        allowed(&reply, false, endpoint);
    }
    allowed(&bot(&a, Method::POST, "", "After").await, false, "bot");
    let poll = tool(
        &a,
        "create_poll",
        json!({"room_id":DESIGNERS,"question":"Ship?","options":["Yes","No"]}),
    )
    .await;
    assert!(poll.to_string().contains("Only people can post"), "{poll}");
    a.db()
        .read(|conn| {
            let notices: i64 = conn.query_row(
                "SELECT COUNT(*) FROM activity_items WHERE event_type='agent_budget_exceeded'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(notices, 0);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn github_discussions_can_reopen_an_existing_thread_but_cannot_start_one() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    set_mode(&mut david, "agent_only").await;
    let path = format!("/api/v1/rooms/{DESIGNERS}/github/pull_requests/1/discussion");
    let discuss = || Req::new(Method::POST, &path).json_body(&json!({"messageId":935962053}));
    let existing = david.write(discuss()).await;
    assert_eq!(existing.status.as_u16(), 200, "{}", existing.text());
    assert_eq!(existing.json()["threadId"], 8);
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "DELETE FROM github_pull_request_threads WHERE channel_thread_id=8",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    allowed(
        &david.write(discuss()).await,
        false,
        "new GitHub discussion",
    );
}

#[tokio::test]
async fn incoming_channel_webhooks_follow_posting_mode() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let created = david
        .write(
            Req::new(Method::POST, &format!("/api/v1/rooms/{DESIGNERS}/webhooks"))
                .json_body(&json!({"name":"Deploys"})),
        )
        .await;
    assert_eq!(created.status.as_u16(), 201, "{}", created.text());
    let hook = created.json();
    let id = hook["webhook"]["id"].as_i64().unwrap();
    let token = hook["token"].as_str().unwrap();
    let execute = format!("/api/webhooks/{id}/{token}?wait=true");
    let test_path = format!("/api/v1/rooms/{DESIGNERS}/webhooks/{id}/test");

    set_mode(&mut david, "agent_only").await;
    let posted = a
        .anonymous()
        .send(Req::new(Method::POST, &execute).json_body(&json!({"content":"Build green"})))
        .await;
    allowed(&posted, true, "webhook in agent_only");
    let tested = david.write(Req::new(Method::POST, &test_path)).await;
    allowed(&tested, true, "webhook test in agent_only");

    set_mode(&mut david, "human_only").await;
    let refused = a
        .anonymous()
        .send(Req::new(Method::POST, &execute).json_body(&json!({"content":"Blocked"})))
        .await;
    allowed(&refused, false, "webhook in human_only");
    assert!(refused.text().contains("Only people can post"), "{}", refused.text());
    let refused_test = david.write(Req::new(Method::POST, &test_path)).await;
    allowed(&refused_test, false, "webhook test in human_only");

    set_mode(&mut david, "admin_only").await;
    let refused_admin = a
        .anonymous()
        .send(Req::new(Method::POST, &execute).json_body(&json!({"content":"Blocked"})))
        .await;
    allowed(&refused_admin, false, "webhook in admin_only");
    assert!(
        refused_admin.text().contains("Only administrators can post"),
        "{}",
        refused_admin.text()
    );
}

#[tokio::test]
async fn a_direct_message_takes_no_posting_mode() {
    let a = app().await;
    let mut david = a.sign_in(DAVID).await;
    let reply = david
        .write(
            Req::new(
                Method::PATCH,
                &format!("/api/v1/rooms/{DIRECT_DAVID_JASON}"),
            )
            .json_body(&json!({"type":"closed","postingMode":"admin_only"})),
        )
        .await;
    assert_eq!(reply.status.as_u16(), 422, "{}", reply.text());
    assert!(reply.text().contains("postingMode"), "{}", reply.text());
}
