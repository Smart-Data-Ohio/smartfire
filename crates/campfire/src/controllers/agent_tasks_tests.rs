//! Tasks over HTTP and MCP: what agents put in a person's inbox, and what only that person may
//! see and do there. The rules themselves are tested with the model (`task_item_test`).

use super::agent_http_tests::setup;
use super::presenters::test_support::{
    ALL_TALK, Browser, DAVID, DIRECT_DAVID_JASON, JASON, KEVIN, Reply, Req, TestApp,
};
use super::spa::settings_tests::Sync;
use campfire_api_types::{ServerFrame, SyncPayload, TasksChanged};
use campfire_cable::sync::Audience;
use campfire_db::models::channel_thread::ThreadVisibility;
use campfire_db::models::task_item::notice::TaskNoticeJob;
use campfire_db::{
    Agent, AgentApproval, AgentCredential, AgentGrant, AgentKind, ChannelThread, Job, Message,
    NewAgent, NewApproval, NewChannelThread, NewCredential, NewGrant, NewMessage, Room, User,
};
use campfire_kit::{FrozenClock, Method};
use jiff::SignedDuration;
use rusqlite::params;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// A closed room of David and Jason (administrators) and Kevin (a member).
const DESIGNERS: i64 = 654632876;

/// An agent and the secret it signs in with.
#[derive(Clone, Copy)]
struct Bot {
    agent: i64,
    user: i64,
    secret: &'static str,
}

/// An agent in Designers, granted `caps` there or, with no room, everywhere it is.
async fn make_bot(
    a: &TestApp,
    secret: &'static str,
    kind: AgentKind,
    owner: i64,
    caps: &'static [(&'static str, Option<i64>)],
) -> Bot {
    let (agent, user) = a
        .db()
        .write(move |tx| {
            let bot = User::create_bot(tx, secret, None)?;
            let agent = Agent::create(
                tx,
                NewAgent {
                    user_id: bot.id,
                    owner_id: Some(owner),
                    kind,
                    ..Default::default()
                },
            )?;
            Room::find(tx.conn(), DESIGNERS)?.grant_to(tx, &[bot.id])?;
            for (capability, room_id) in caps {
                AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id: agent.id,
                        granted_by_id: owner,
                        capability: (*capability).into(),
                        room_id: *room_id,
                        ..Default::default()
                    },
                )?;
            }
            let digest = format!("{:x}", Sha256::digest(secret));
            AgentCredential::create(
                tx,
                NewCredential {
                    agent_id: agent.id,
                    created_by_id: owner,
                    name: "test".into(),
                    token_last_four: digest[..4].into(),
                    token_digest: digest,
                    ..Default::default()
                },
            )?;
            Ok((agent.id, bot.id))
        })
        .await
        .unwrap();
    Bot {
        agent,
        user,
        secret,
    }
}

/// Kevin's own agent, which may read and post in Designers.
async fn kevins(a: &TestApp) -> Bot {
    make_bot(
        a,
        "kevins-agent",
        AgentKind::Personal,
        KEVIN,
        &[
            ("read_messages", Some(DESIGNERS)),
            ("post_messages", Some(DESIGNERS)),
        ],
    )
    .await
}

async fn app() -> TestApp {
    setup().await.without_job_runner().await
}

async fn agent(a: &TestApp, bot: Bot, method: Method, path: &str, body: Value) -> Reply {
    a.anonymous()
        .send(
            Req::new(method, path)
                .header("authorization", &format!("Bearer {}", bot.secret))
                .json_body(&body),
        )
        .await
}

async fn put(a: &TestApp, bot: Bot, key: &str, body: Value) -> Reply {
    let path = format!("/agents/tasks/by-key/{key}");
    agent(a, bot, Method::PUT, &path, body).await
}

/// Puts an item that must be new and answers its id.
async fn propose(a: &TestApp, bot: Bot, key: &str, body: Value) -> i64 {
    let reply = put(a, bot, key, body).await;
    assert_eq!(reply.status.as_u16(), 201, "{}", reply.text());
    reply.json()["id"].as_i64().unwrap()
}

/// A tool call's result: whether it failed, and its structured content.
async fn tool(a: &TestApp, bot: Bot, name: &str, arguments: Value) -> (bool, Value) {
    let call = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let reply = agent(a, bot, Method::POST, "/agents/mcp", call).await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    let result = &reply.json()["result"];
    (
        result["isError"].as_bool().unwrap(),
        result["structuredContent"].clone(),
    )
}

async fn get(person: &mut Browser<'_>, path: &str) -> Value {
    let reply = person
        .send(Req::new(Method::GET, path).header("accept", "application/json"))
        .await;
    assert_eq!(reply.status.as_u16(), 200, "{path}: {}", reply.text());
    reply.json()
}

async fn post(person: &mut Browser<'_>, path: &str, body: Value) -> Reply {
    person
        .write(Req::new(Method::POST, path).json_body(&body))
        .await
}

async fn act(person: &mut Browser<'_>, task: i64, key: &str, body: Value) -> Reply {
    person
        .write(
            Req::new(Method::POST, &format!("/api/v1/tasks/{task}/actions"))
                .header("idempotency-key", key)
                .json_body(&body),
        )
        .await
}

fn status(reply: &Reply, expected: u16, what: &str) {
    assert_eq!(reply.status.as_u16(), expected, "{what}: {}", reply.text());
}

fn ids(list: &Value) -> Vec<i64> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|each| each["id"].as_i64().unwrap())
        .collect()
}

async fn messages(a: &TestApp) -> i64 {
    a.db()
        .read(|conn| Ok(conn.query_row("SELECT count(*) FROM messages", [], |r| r.get(0))?))
        .await
        .unwrap()
}

async fn message(a: &TestApp, id: i64) -> Message {
    a.db()
        .read(move |conn| Message::find(conn, id))
        .await
        .unwrap()
}

/// A message of David's in `room`.
async fn said(a: &TestApp, room: i64, text: &'static str) -> i64 {
    a.db()
        .write(move |tx| {
            Ok(Message::create(
                tx,
                NewMessage {
                    room_id: room,
                    creator_id: DAVID,
                    markdown_source: Some(text.into()),
                    ..Default::default()
                },
            )?
            .id)
        })
        .await
        .unwrap()
}

async fn leave(a: &TestApp, room: i64, user: i64) {
    a.db()
        .write(move |tx| Room::find(tx.conn(), room)?.revoke_from(tx, &[user]))
        .await
        .unwrap();
}

#[tokio::test]
async fn an_inbox_is_its_owners_alone_administrators_included() {
    let a = app().await;
    let bot = kevins(&a).await;
    let task = propose(&a, bot, "limit", json!({"title": "Which limit?"})).await;
    let path = format!("/api/v1/tasks/{task}");

    // David administers the workspace. Kevin's inbox isn't his to see or touch.
    let mut david = a.sign_in(DAVID).await;
    assert_eq!(get(&mut david, "/api/v1/tasks").await["items"], json!([]));
    assert_eq!(get(&mut david, "/api/v1/tasks/unread").await["unread"], 0);
    status(&david.get(&path).await, 404, "read");
    for action in ["answer", "done", "dismiss", "restore"] {
        let body = json!({"action": action, "version": 1, "body": "Mine now"});
        status(&act(&mut david, task, action, body).await, 404, action);
    }
    let moved = post(
        &mut david,
        &format!("{path}/move"),
        json!({"orderVersion": 1}),
    )
    .await;
    status(&moved, 404, "move");
    let read = post(&mut david, "/api/v1/tasks/read", json!({"ids": [task]})).await;
    status(&read, 200, "mark read");

    let mut kevin = a.sign_in(KEVIN).await;
    let list = get(&mut kevin, "/api/v1/tasks").await;
    assert_eq!(ids(&list["items"]), [task]);
    assert_eq!(list["items"][0]["unread"], true, "David marked nothing");
    assert_eq!(
        get(&mut kevin, &path).await["item"]["title"],
        "Which limit?"
    );
    assert_eq!(
        get(&mut kevin, "/api/v1/tasks/unread").await,
        json!({"unread": 1, "open": 1, "pendingApprovals": 0})
    );

    // Neither a visitor nor an agent's credential opens the person's side.
    let visitor = a
        .anonymous()
        .send(Req::new(Method::GET, "/api/v1/tasks").header("accept", "application/json"))
        .await;
    status(&visitor, 401, "signed out");
    let own = agent(&a, bot, Method::GET, "/api/v1/tasks", json!({})).await;
    assert!(matches!(own.status.as_u16(), 401 | 403), "{}", own.text());
}

#[tokio::test]
async fn agents_propose_only_within_their_reach() {
    let a = app().await;
    let personal = kevins(&a).await;
    let workspace = make_bot(
        &a,
        "workspace-agent",
        AgentKind::Workspace,
        DAVID,
        &[("read_messages", None), ("post_messages", None)],
    )
    .await;
    let title = |more: Value| {
        let mut body = json!({"title": "Which limit?"});
        body.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        body
    };

    let others = put(&a, personal, "k", title(json!({"target_user_id": DAVID}))).await;
    status(&others, 403, "a personal agent and someone else");
    let nobody = put(&a, workspace, "k", title(json!({"room_id": DESIGNERS}))).await;
    status(&nobody, 422, "a workspace agent without a person");
    let direct = put(&a, workspace, "k", title(json!({"target_user_id": KEVIN}))).await;
    status(&direct, 403, "a DM without dm_anyone");
    let elsewhere = title(json!({"target_user_id": KEVIN, "room_id": ALL_TALK}));
    status(
        &put(&a, workspace, "k", elsewhere).await,
        404,
        "a room the agent isn't in",
    );
    leave(&a, DESIGNERS, JASON).await;
    let outsider = title(json!({"target_user_id": JASON, "room_id": DESIGNERS}));
    status(
        &put(&a, workspace, "k", outsider).await,
        422,
        "a person who isn't in the room",
    );

    let task = propose(
        &a,
        workspace,
        "k",
        title(json!({"target_user_id": KEVIN, "room_id": DESIGNERS})),
    )
    .await;
    // The same key is another item for another agent, and neither sees the other's.
    let own = propose(&a, personal, "k", title(json!({}))).await;
    assert_ne!(task, own);
    let path = format!("/agents/tasks/{task}");
    status(
        &agent(&a, personal, Method::GET, &path, json!({})).await,
        404,
        "another agent's item",
    );
    let shown = agent(&a, workspace, Method::GET, &path, json!({})).await;
    status(&shown, 200, "its own item");
    assert_eq!(shown.json()["target_user_id"], KEVIN);

    let mut kevin = a.sign_in(KEVIN).await;
    status(
        &act(
            &mut kevin,
            own,
            "done",
            json!({"action": "done", "version": 1}),
        )
        .await,
        200,
        "done",
    );
    for (state, expected) in [("open", vec![]), ("closed", vec![own]), ("", vec![own])] {
        let path = format!("/agents/tasks?state={state}");
        let list = agent(&a, personal, Method::GET, &path, json!({})).await;
        status(&list, 200, state);
        assert_eq!(ids(&list.json()["tasks"]), expected, "{state}");
    }
    let odd = agent(
        &a,
        personal,
        Method::GET,
        "/agents/tasks?state=late",
        json!({}),
    )
    .await;
    status(&odd, 422, "an unknown state");

    a.db()
        .write(move |tx| {
            let sql = "UPDATE agents SET suspended_at=? WHERE id=?";
            tx.conn().execute(sql, params![tx.now(), workspace.agent])?;
            Ok(())
        })
        .await
        .unwrap();
    let suspended = put(&a, workspace, "k2", title(json!({"target_user_id": KEVIN}))).await;
    assert!(!suspended.status.is_success(), "{}", suspended.text());
}

#[tokio::test]
async fn rest_and_mcp_share_one_contract_and_its_bounds() {
    let a = app().await;
    let bot = kevins(&a).await;
    let option = |id: usize| json!({"id": format!("o{id}"), "label": format!("Option {id}")});
    let text = |size: usize| json!({"type": "text", "text": "x".repeat(size)});
    let options = |count: usize| (0..count).map(option).collect::<Vec<_>>();

    for (what, body) in [
        ("no title", json!({})),
        ("a long title", json!({"title": "x".repeat(201)})),
        (
            "41 blocks",
            json!({"title": "t", "blocks": vec![text(1); 41]}),
        ),
        (
            "too much text",
            json!({"title": "t", "description": "é".repeat(8_000), "blocks": [text(8_001)]}),
        ),
        ("21 options", json!({"title": "t", "options": options(21)})),
        (
            "one id twice",
            json!({"title": "t", "options": [option(1), option(1)]}),
        ),
        (
            "an unreadable quote",
            json!({"title": "t", "blocks": [{"type": "quote", "message_id": 1}]}),
        ),
    ] {
        let reply = put(&a, bot, "bounds", body.clone()).await;
        assert!(
            matches!(reply.status.as_u16(), 404 | 422),
            "{what}: {} {}",
            reply.status,
            reply.text()
        );
        let mut arguments = body;
        arguments["key"] = json!("bounds");
        let (failed, content) = tool(&a, bot, "put_task", arguments).await;
        assert!(failed, "{what}");
        // A 404 has no body. A 422 has the same sentence, or each field's messages from it.
        if reply.status.as_u16() == 422 {
            let refusal = reply.json();
            let sentence = content["error"].as_str().unwrap();
            let Some(fields) = refusal["errors"].as_object() else {
                assert_eq!(refusal["error"], sentence, "{what}");
                continue;
            };
            for message in fields.values().flat_map(|each| each.as_array().unwrap()) {
                let message = message.as_str().unwrap();
                assert!(sentence.contains(message), "{what}: {sentence}: {message}");
            }
        }
    }
    status(
        &put(&a, bot, &"k".repeat(129), json!({"title": "t"})).await,
        422,
        "a long key",
    );
    let unreadable = a
        .anonymous()
        .send(
            Req::new(Method::PUT, "/agents/tasks/by-key/k")
                .header("authorization", &format!("Bearer {}", bot.secret))
                .header("content-type", "application/json")
                .body("{"),
        )
        .await;
    status(&unreadable, 422, "a body that isn't JSON");

    let largest = json!({
        "title": "x".repeat(200),
        "description": "é".repeat(8_000),
        "blocks": [text(8_000)],
        "options": options(20),
        "multiple": true,
    });
    let mut arguments = largest.clone();
    arguments["key"] = json!("largest");
    let (failed, made) = tool(&a, bot, "put_task", arguments).await;
    assert!(!failed, "{made}");
    assert_eq!(made["version"], 1);

    // The same request over REST names the same item and changes nothing.
    let again = put(&a, bot, "largest", largest).await;
    status(&again, 200, "a retry");
    assert_eq!(again.json(), made);
    let (_, listed) = tool(&a, bot, "list_tasks", json!({"state": "open"})).await;
    assert_eq!(listed["tasks"], json!([made]));
}

#[tokio::test]
async fn retries_change_nothing_and_an_edit_names_its_version() {
    let a = app().await;
    let bot = kevins(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let task = propose(&a, bot, "limit", json!({"title": "Which limit?"})).await;
    let seen = post(&mut kevin, "/api/v1/tasks/read", json!({"ids": [task]})).await;
    assert_eq!(
        seen.json(),
        json!({"unread": 0, "open": 1, "pendingApprovals": 0})
    );

    for base in [json!({}), json!({"base_version": 1})] {
        let mut same = json!({"title": "Which limit?"});
        same.as_object_mut()
            .unwrap()
            .extend(base.as_object().unwrap().clone());
        let reply = put(&a, bot, "limit", same).await;
        status(&reply, 200, "a retry");
        assert_eq!(reply.json()["version"], 1);
    }
    let edit = json!({"title": "Which limit, by Friday?"});
    let blind = put(&a, bot, "limit", edit.clone()).await;
    status(&blind, 409, "an edit without a version");
    assert_eq!(blind.json()["version"], 1);

    let named = |version: i64, title: &str| json!({"title": title, "base_version": version});
    let edited = put(&a, bot, "limit", named(1, "Which limit, by Friday?")).await;
    status(&edited, 200, "an edit");
    assert_eq!(edited.json()["version"], 2);
    status(
        &put(&a, bot, "limit", named(1, "Which one?")).await,
        409,
        "a stale edit",
    );

    let item = &get(&mut kevin, "/api/v1/tasks").await["items"][0];
    assert_eq!(item["title"], "Which limit, by Friday?");
    assert_eq!(item["unread"], false, "an edit isn't a new item");

    // What Kevin saw before the edit isn't what he'd answer now.
    let before = messages(&a).await;
    let stale = json!({"action": "answer", "version": 1, "body": "100"});
    status(
        &act(&mut kevin, task, "a", stale).await,
        409,
        "a stale answer",
    );
    assert_eq!(messages(&a).await, before);
}

#[tokio::test]
async fn an_answer_goes_where_the_item_points_once() {
    let a = app().await;
    let bot = kevins(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let root = said(&a, DESIGNERS, "Which limit do we want?").await;
    let options = json!([{"id": "low", "label": "100 a minute"}, {"id": "high", "label": "300"}]);

    // A root message: the answer starts its thread.
    let threaded = propose(
        &a,
        bot,
        "thread",
        json!({"title": "Which limit?", "anchor_id": root, "options": options}),
    )
    .await;
    let body = json!({"action": "answer", "version": 1, "optionIds": ["low"], "body": "For now."});
    let before = messages(&a).await;
    let mut sync = super::spa::api_tests::Sync::in_process(
        &a,
        &kevin.cookie_header(),
        &[format!("room:{DESIGNERS}")],
        Value::Null,
    )
    .await;
    sync.welcome().await;
    let first = act(&mut kevin, threaded, "one", body.clone()).await;
    status(&first, 200, "an answer");
    let answered = first.json();
    assert_eq!(answered["item"]["state"], "closed");
    assert_eq!(answered["item"]["closureReason"], "answered");
    assert_eq!(answered["item"]["version"], 2);
    assert_eq!(answered["item"]["answer"]["optionIds"], json!(["low"]));
    let posted = message(&a, answered["message"]["id"].as_i64().unwrap()).await;
    assert_eq!(posted.creator_id, KEVIN);
    assert_eq!(
        posted.markdown_source.as_deref(),
        Some("100 a minute\n\nFor now.")
    );
    let thread = a
        .db()
        .read(move |conn| ChannelThread::find_by_parent_message(conn, root))
        .await
        .unwrap()
        .expect("the answer started a thread");
    assert_eq!(posted.thread_id, Some(thread.id));
    assert_eq!(answered["message"]["threadId"], thread.id);
    let created = sync.until(
        |event| matches!(&event.payload, SyncPayload::ThreadCreated(created) if created.id == thread.id),
        |_| false,
    ).await;
    assert_eq!(created.topic, format!("room:{DESIGNERS}"));

    // The same request again gets the same reply and posts nothing.
    let again = act(&mut kevin, threaded, "one", body).await;
    status(&again, 200, "a replay");
    assert_eq!(again.json(), answered);
    assert_eq!(messages(&a).await, before + 1);
    let reused = json!({"action": "answer", "version": 1, "optionIds": ["high"]});
    status(
        &act(&mut kevin, threaded, "one", reused).await,
        409,
        "a key used for something else",
    );
    assert_eq!(messages(&a).await, before + 1);

    // A second question on the root answers in the thread that's there now.
    let second = propose(
        &a,
        bot,
        "second",
        json!({"title": "And the burst?", "anchor_id": root}),
    )
    .await;
    let reply = json!({"action": "answer", "version": 1, "body": "Double."});
    let reply = act(&mut kevin, second, "two", reply).await.json();
    assert_eq!(reply["message"]["threadId"], thread.id);

    let topical = propose(
        &a,
        bot,
        "room",
        json!({"title": "Announce it?", "room_id": DESIGNERS}),
    )
    .await;
    let reply = json!({"action": "answer", "version": 1, "body": "Yes."});
    let reply = act(&mut kevin, topical, "three", reply).await.json();
    assert_eq!(reply["message"]["roomId"], DESIGNERS);
    assert_eq!(reply["message"]["threadId"], Value::Null);

    // With no place named it's a DM, which wakes the agent as any DM does.
    let direct = propose(&a, bot, "dm", json!({"title": "Ship it?"})).await;
    let reply = json!({"action": "answer", "version": 1, "body": "Ship it."});
    let reply = act(&mut kevin, direct, "four", reply).await;
    status(&reply, 200, "an answer by DM");
    let id = reply.json()["message"]["id"].as_i64().unwrap();
    let room = message(&a, id).await.room_id;
    let (dm, woken) = a
        .db()
        .read(move |conn| {
            let dm = Room::find_direct_for(conn, &[bot.user, KEVIN])?;
            let sql = "SELECT count(*) FROM agent_events WHERE agent_id=? AND message_id=?";
            let woken: i64 = conn.query_row(sql, [bot.agent, id], |r| r.get(0))?;
            Ok((dm, woken))
        })
        .await
        .unwrap();
    assert_eq!(dm.map(|room| room.id), Some(room));
    assert_eq!(woken, 1);

    // The agent reads the answers from its own side.
    let shown = agent(
        &a,
        bot,
        Method::GET,
        &format!("/agents/tasks/{direct}"),
        json!({}),
    )
    .await
    .json();
    assert_eq!(
        shown["answer"],
        json!({"option_ids": [], "body": "Ship it.", "message_id": id})
    );
}

#[tokio::test]
async fn an_answer_that_cannot_be_posted_changes_nothing() {
    let a = app().await;
    let bot = kevins(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut david = a.sign_in(DAVID).await;
    let root = said(&a, DESIGNERS, "Which limit do we want?").await;
    let here = json!({"title": "Announce it?", "room_id": DESIGNERS});
    let room = propose(&a, bot, "room", here).await;
    let there = json!({"title": "Which limit?", "anchor_id": root});
    let thread = propose(&a, bot, "thread", there).await;
    let answer = json!({"action": "answer", "version": 1, "body": "Yes."});
    let before = messages(&a).await;

    let keyless = post(
        &mut kevin,
        &format!("/api/v1/tasks/{room}/actions"),
        answer.clone(),
    )
    .await;
    status(&keyless, 422, "no Idempotency-Key");

    let mode = david
        .write(
            Req::new(Method::PATCH, &format!("/api/v1/rooms/{DESIGNERS}"))
                .json_body(&json!({"type": "closed", "postingMode": "admin_only"})),
        )
        .await;
    status(&mode, 200, "admin_only");
    for task in [room, thread] {
        let refused = act(&mut kevin, task, "posting-mode", answer.clone()).await;
        status(&refused, 403, "a room Kevin can't post in");
    }
    let threads = a
        .db()
        .read(move |conn| ChannelThread::find_by_parent_message(conn, root))
        .await
        .unwrap();
    assert!(threads.is_none(), "no thread is left behind");

    // Out of the room, there's nowhere to post: never a DM instead.
    leave(&a, DESIGNERS, KEVIN).await;
    for task in [room, thread] {
        let lost = act(&mut kevin, task, "lost-room", answer.clone()).await;
        status(&lost, 409, "a room Kevin left");
        let item = &get(&mut kevin, &format!("/api/v1/tasks/{task}")).await["item"];
        assert_eq!(item["destination"]["available"], false);
        assert_eq!(item["destination"]["roomId"], Value::Null);
        assert_eq!(item["destination"]["roomName"], Value::Null);
        assert_eq!(item["state"], "open");
        assert_eq!(item["version"], 1);
    }
    assert_eq!(messages(&a).await, before);

    // It can still be closed, and reopened, without a message.
    let done = act(
        &mut kevin,
        room,
        "done",
        json!({"action": "done", "version": 1}),
    )
    .await;
    status(&done, 200, "done");
    let restored = json!({"action": "restore", "version": 2});
    let restored = act(&mut kevin, room, "restore", restored).await;
    status(&restored, 200, "restore");
    assert_eq!(restored.json()["item"]["unread"], false);
    assert_eq!(restored.json()["item"]["version"], 3);
    assert_eq!(messages(&a).await, before);
}

#[tokio::test]
async fn deleting_a_private_thread_never_makes_the_answer_public() {
    let a = app().await;
    let bot = kevins(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let root = said(&a, DESIGNERS, "Which limit do we want?").await;
    let thread = a
        .db()
        .write(move |tx| {
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: DESIGNERS,
                    creator_id: KEVIN,
                    parent_message_id: Some(root),
                    visibility: ThreadVisibility::Private,
                    ..Default::default()
                },
            )?;
            thread.add_access_member(tx, KEVIN, bot.user)?;
            Ok(thread)
        })
        .await
        .unwrap();
    let task = propose(
        &a,
        bot,
        "private",
        json!({"title": "Limit?", "anchor_id": root, "notify": false}),
    )
    .await;
    a.db().write(move |tx| thread.destroy(tx)).await.unwrap();
    let before = messages(&a).await;
    let answer = json!({"action": "answer", "version": 1, "body": "Keep this private"});
    status(
        &act(&mut kevin, task, "private", answer).await,
        409,
        "deleted private thread",
    );
    assert_eq!(messages(&a).await, before);
    assert!(
        a.db()
            .read(move |conn| ChannelThread::find_by_parent_message(conn, root))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_locked_thread_takes_no_answer() {
    let a = app().await;
    let bot = kevins(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let root = said(&a, DESIGNERS, "Which limit do we want?").await;
    a.db()
        .write(move |tx| {
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: DESIGNERS,
                    creator_id: DAVID,
                    parent_message_id: Some(root),
                    ..Default::default()
                },
            )?;
            let sql = "UPDATE channel_threads SET locked_at=? WHERE id=?";
            tx.conn().execute(sql, params![tx.now(), thread.id])?;
            Ok(())
        })
        .await
        .unwrap();
    let task = propose(
        &a,
        bot,
        "thread",
        json!({"title": "Which limit?", "anchor_id": root}),
    )
    .await;
    let before = messages(&a).await;
    let answer = json!({"action": "answer", "version": 1, "body": "100"});
    status(&act(&mut kevin, task, "a", answer).await, 409, "locked");
    assert_eq!(messages(&a).await, before);
}

/// The DMs `bot` sent Kevin, oldest first.
async fn notices(a: &TestApp, bot: Bot) -> Vec<String> {
    a.db()
        .read(move |conn| {
            let sql = "SELECT m.id FROM messages m JOIN rooms r ON r.id=m.room_id
              WHERE m.creator_id=? AND r.type='Rooms::Direct' ORDER BY m.id";
            let ids: Vec<i64> = conn
                .prepare(sql)?
                .query_map([bot.user], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            ids.into_iter()
                .map(|id| Ok(Message::find(conn, id)?.markdown_source.unwrap_or_default()))
                .collect()
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_burst_of_changes_sends_one_dm_five_seconds_later() {
    let clock = Arc::new(FrozenClock::new("2026-03-02T16:00:00Z".parse().unwrap()));
    let a = TestApp::boot_with_clock(clock.clone()).await.unwrap();
    let bot = kevins(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;

    let limit = propose(&a, bot, "limit", json!({"title": "Which limit?"})).await;
    clock.advance(SignedDuration::from_secs(2));
    propose(&a, bot, "ship", json!({"title": "Ship it?"})).await;
    let quiet = json!({"title": "Whenever", "notify": false});
    propose(&a, bot, "quiet", quiet).await;
    let edit = json!({"title": "Which limit, by Friday?", "base_version": 1});
    status(&put(&a, bot, "limit", edit).await, 200, "an edit");

    let wake = || {
        a.booted.app.jobs.queue.wake(TaskNoticeJob::CLASS);
    };
    wake();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(notices(&a, bot).await, [""; 0], "still gathering");

    clock.advance(SignedDuration::from_secs(4));
    wake();
    let sent = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let sent = notices(&a, bot).await;
            if !sent.is_empty() {
                return sent;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the notice arrives");
    let [notice] = sent.as_slice() else {
        panic!("one DM, not {sent:?}");
    };
    assert!(notice.contains("Which limit, by Friday?"), "{notice}");
    assert!(notice.contains("Ship it?"), "{notice}");
    assert!(!notice.contains("Whenever"), "{notice}");

    // A retry, closing the task and editing it after closure all stay quiet.
    let same = json!({"title": "Which limit, by Friday?"});
    status(&put(&a, bot, "limit", same).await, 200, "a retry");
    let done = act(
        &mut kevin,
        limit,
        "done",
        json!({"action": "done", "version": 2}),
    )
    .await;
    status(&done, 200, "done");
    let edit = json!({"title": "Limit confirmed", "base_version": 3});
    status(&put(&a, bot, "limit", edit).await, 200, "edit after close");
    let pending: i64 = a
        .db()
        .read(|conn| {
            let sql = "SELECT count(*) FROM task_notices WHERE delivered_at IS NULL";
            Ok(conn.query_row(sql, [], |row| row.get(0))?)
        })
        .await
        .unwrap();
    assert_eq!(pending, 0);
}

#[tokio::test]
async fn moving_an_item_leaves_the_items_versions_alone() {
    let a = app().await;
    let bot = kevins(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut tasks = Vec::new();
    for key in ["a", "b", "c"] {
        tasks.push(propose(&a, bot, key, json!({"title": key})).await);
    }
    let [first, second, third] = tasks[..] else {
        unreachable!()
    };
    let list = get(&mut kevin, "/api/v1/tasks").await;
    assert_eq!(ids(&list["items"]), [first, second, third]);
    let version = list["orderVersion"].as_i64().unwrap();

    let path = format!("/api/v1/tasks/{third}/move");
    let to_top = json!({"orderVersion": version, "beforeId": first});
    let moved = post(&mut kevin, &path, to_top.clone()).await;
    status(&moved, 200, "a move");
    let next = moved.json()["orderVersion"].as_i64().unwrap();
    assert!(next > version);
    status(&post(&mut kevin, &path, to_top).await, 409, "a stale order");
    let both = json!({"orderVersion": next, "beforeId": first, "afterId": second});
    status(&post(&mut kevin, &path, both).await, 422, "two places");

    let list = get(&mut kevin, "/api/v1/tasks?sort=manual").await;
    assert_eq!(ids(&list["items"]), [third, first, second]);
    for item in list["items"].as_array().unwrap() {
        assert_eq!(item["version"], 1);
    }
    let end = json!({"orderVersion": next});
    status(&post(&mut kevin, &path, end).await, 200, "to the end");
    let list = get(&mut kevin, "/api/v1/tasks?sort=manual&direction=desc").await;
    assert_eq!(ids(&list["items"]), [third, second, first]);
    let odd = kevin.get("/api/v1/tasks?sort=size").await;
    status(&odd, 422, "an unknown sort");
}

#[tokio::test]
async fn previews_show_only_what_the_person_can_read_now() {
    let a = app().await;
    let bot = kevins(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let kept = said(&a, DESIGNERS, "The kept words").await;
    let deleted = said(&a, DESIGNERS, "The deleted words").await;
    let task = propose(
        &a,
        bot,
        "quotes",
        json!({
            "title": "Which of these?",
            "blocks": [
                {"type": "quote", "message_id": kept},
                {"type": "text", "text": "or"},
                {"type": "quote", "message_id": deleted},
            ],
        }),
    )
    .await;
    let path = format!("/api/v1/tasks/{task}");
    let sources = &get(&mut kevin, &path).await["item"]["sources"];
    assert_eq!(sources[0]["preview"]["body"], "The kept words");
    assert_eq!(sources[0]["preview"]["creatorId"], DAVID);
    assert_eq!(sources[1]["preview"]["body"], "The deleted words");

    a.db()
        .write(move |tx| Message::find(tx.conn(), deleted)?.destroy(tx))
        .await
        .unwrap();
    let gone = |id: i64| json!({"messageId": id, "available": false, "preview": null});
    let detail = get(&mut kevin, &path).await;
    assert_eq!(detail["item"]["sources"][0]["available"], true);
    let blocks = detail["item"]["blocks"].as_array().unwrap();
    assert_eq!(blocks.len(), 3, "the quote keeps its place");
    assert!(!detail.to_string().contains("The deleted words"));

    leave(&a, DESIGNERS, KEVIN).await;
    for path in [path.as_str(), "/api/v1/tasks"] {
        let reply = get(&mut kevin, path).await;
        let item = if path.ends_with("tasks") {
            &reply["items"][0]
        } else {
            &reply["item"]
        };
        assert_eq!(item["sources"][0], gone(kept));
        let text = reply.to_string();
        assert!(!text.contains("The kept words"), "{text}");
        assert!(!text.contains("Designers"), "{text}");
        assert!(!ids(&reply["users"]).contains(&DAVID), "{text}");
    }
}

#[tokio::test]
async fn pending_approvals_wait_beside_the_items() {
    let a = app().await;
    let bot = kevins(&a).await;
    let ask = |agent_id: i64, summary: &'static str| {
        a.db().write(move |tx| {
            Ok(AgentApproval::create(
                tx,
                NewApproval {
                    agent_id,
                    action: "deploy.production".into(),
                    summary: summary.into(),
                    ..Default::default()
                },
            )?
            .id)
        })
    };
    let workspace = make_bot(
        &a,
        "workspace-agent",
        AgentKind::Workspace,
        DAVID,
        &[("read_messages", None)],
    )
    .await;
    let mine = ask(bot.agent, "Deploy it").await.unwrap();
    let theirs = ask(workspace.agent, "Deploy theirs").await.unwrap();

    let mut kevin = a.sign_in(KEVIN).await;
    let list = get(&mut kevin, "/api/v1/tasks").await;
    assert_eq!(ids(&list["approvals"]), [mine], "Kevin decides for his own");
    assert_eq!(list["approvals"][0]["approvable"], true);
    assert_eq!(
        list["counts"],
        json!({"open": 0, "archived": 0, "pendingApprovals": 1})
    );

    // An administrator decides for every agent, and sees those requests here too.
    let mut david = a.sign_in(DAVID).await;
    let all = ids(&get(&mut david, "/api/v1/tasks").await["approvals"]);
    assert!(all.contains(&mine) && all.contains(&theirs), "{all:?}");

    let decided = kevin
        .write(
            Req::new(Method::PATCH, &format!("/api/v1/agent_approvals/{mine}"))
                .json_body(&json!({"decision": "approved"})),
        )
        .await;
    status(&decided, 200, "approve");
    assert_eq!(
        get(&mut kevin, "/api/v1/tasks/unread").await,
        json!({"unread": 0, "open": 0, "pendingApprovals": 0})
    );
}

/// Whose inboxes `tab` hears about up to now.
async fn told(a: &TestApp, tab: &mut Sync) -> Vec<i64> {
    let marker = SyncPayload::TasksChanged(TasksChanged { owner_id: 0 });
    campfire_app::cable::sync::publish(&a.booted.app.cable, Audience::Everyone, &marker);
    let mut owners = Vec::new();
    loop {
        let ServerFrame::Batch { events } = tab.next().await else {
            continue;
        };
        for event in events {
            match event.payload {
                SyncPayload::TasksChanged(TasksChanged { owner_id: 0 }) => return owners,
                SyncPayload::TasksChanged(changed) => owners.push(changed.owner_id),
                _ => {}
            }
        }
    }
}

#[tokio::test]
async fn every_change_tells_the_owners_tabs_and_no_one_elses() {
    let a = app().await;
    let bot = kevins(&a).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let david = a.sign_in(DAVID).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut kevins_tab = Sync::connect(addr, &kevin.cookie_header()).await;
    let mut davids_tab = Sync::connect(addr, &david.cookie_header()).await;

    let task = propose(&a, bot, "limit", json!({"title": "Which limit?"})).await;
    assert_eq!(told(&a, &mut kevins_tab).await, [KEVIN], "a new item");
    put(&a, bot, "limit", json!({"title": "Which limit?"})).await;
    assert!(told(&a, &mut kevins_tab).await.is_empty(), "a retry");
    post(&mut kevin, "/api/v1/tasks/read", json!({"ids": [task]})).await;
    assert_eq!(told(&a, &mut kevins_tab).await, [KEVIN], "seeing it");
    post(&mut kevin, "/api/v1/tasks/read", json!({"ids": [task]})).await;
    assert!(
        told(&a, &mut kevins_tab).await.is_empty(),
        "seeing it again"
    );
    let done = json!({"action": "done", "version": 1});
    status(&act(&mut kevin, task, "done", done).await, 200, "done");
    assert_eq!(told(&a, &mut kevins_tab).await, [KEVIN], "closing it");

    // The administrator's tab got the same five markers, with nothing between them.
    for _ in 0..5 {
        let heard = told(&a, &mut davids_tab).await;
        assert!(heard.is_empty(), "an administrator's tab: {heard:?}");
    }
    server.abort();
}

#[tokio::test]
async fn a_message_the_agent_cannot_read_cannot_be_cited() {
    let a = app().await;
    let bot = kevins(&a).await;
    let private = said(&a, DIRECT_DAVID_JASON, "Between us").await;
    for body in [
        json!({"title": "t", "anchor_id": private}),
        json!({"title": "t", "room_id": DIRECT_DAVID_JASON}),
        json!({"title": "t", "sources": [private]}),
        json!({"title": "t", "blocks": [{"type": "quote", "message_id": private}]}),
    ] {
        let reply = put(&a, bot, "peek", body.clone()).await;
        assert!(!reply.status.is_success(), "{body}");
        assert!(!reply.text().contains("Between us"), "{}", reply.text());
    }
}
