//! What an agent that may post, but not read, gets back from its own posts.
use super::agent_http_tests::{AGENT, SECRET, setup};
use super::presenters::test_support::{ALL_TALK, BENDER, DAVID, Req, TestApp};
use campfire_db::{
    AgentGrant, ChannelThread, Message, NewChannelThread, NewGrant, NewMessage, NewPoll, Poll,
};
use campfire_kit::Method;
use serde_json::{Value, json};

const SOURCE_BODY: &str = "Withheld source body";
const THREAD_NAME: &str = "Withheld thread name";

/// A workspace agent in the room with only the given grants.
async fn granted(capabilities: &'static [&'static str]) -> TestApp {
    let app = setup().await.without_job_runner().await;
    app.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE agents SET daily_message_cap=NULL WHERE id=?",
                [AGENT],
            )?;
            campfire_db::Room::find(tx.conn(), ALL_TALK)?.grant_to(tx, &[BENDER])?;
            for capability in capabilities {
                AgentGrant::create(
                    tx,
                    NewGrant {
                        agent_id: AGENT,
                        room_id: Some(ALL_TALK),
                        capability: (*capability).into(),
                        granted_by_id: DAVID,
                        ..Default::default()
                    },
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    app
}

/// A message by a person and a thread started from it.
async fn source_and_thread(app: &TestApp) -> (i64, i64) {
    app.db()
        .write(|tx| {
            let source = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    markdown_source: Some(SOURCE_BODY.into()),
                    ..Default::default()
                },
            )?;
            let thread = ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    parent_message_id: Some(source.id),
                    name: Some(THREAD_NAME.into()),
                    ..Default::default()
                },
            )?;
            Ok((source.id, thread.id))
        })
        .await
        .unwrap()
}

async fn tool(app: &TestApp, name: &str, args: Value) -> Value {
    let reply = app
        .anonymous()
        .send(
            Req::new(Method::POST, "/agents/mcp")
                .header("authorization", &["Bearer", SECRET].join(" "))
                .header("accept", "application/json")
                .json_body(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})),
        )
        .await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    serde_json::from_slice::<Value>(&reply.body).unwrap()["result"].clone()
}

async fn rest(app: &TestApp, body: Value) -> Value {
    let reply = app
        .anonymous()
        .send(
            Req::new(Method::POST, &format!("/rooms/{ALL_TALK}/agents/messages"))
                .header("authorization", &["Bearer", SECRET].join(" "))
                .header("accept", "application/json")
                .json_body(&body),
        )
        .await;
    assert_eq!(reply.status.as_u16(), 201, "{}", reply.text());
    serde_json::from_slice(&reply.body).unwrap()
}

#[tokio::test]
async fn workspace_agent_that_only_posts_gets_no_source_or_thread_content() {
    let app = granted(&["post_messages"]).await;
    let (source, thread) = source_and_thread(&app).await;
    let mut replies = vec![
        rest(
            &app,
            json!({"message":{"markdown_source":"Reply","reply_to_message_id":source}}),
        )
        .await,
        rest(
            &app,
            json!({"thread_id":thread,"message":{"markdown_source":"In thread"}}),
        )
        .await,
    ];
    for (name, target) in [
        ("post_message", json!({"reply_to_message_id":source})),
        ("post_message", json!({"thread_id":thread})),
        ("start_stream", json!({"reply_to_message_id":source})),
        ("start_stream", json!({"thread_id":thread})),
    ] {
        let mut args = target;
        args["room_id"] = json!(ALL_TALK);
        args["markdown_source"] = json!("Mine");
        let result = tool(&app, name, args).await;
        assert_eq!(result["isError"], false, "{name}: {result}");
        if name == "start_stream" {
            let id = result["structuredContent"]["id"].clone();
            let result = tool(&app, "finalize_stream", json!({"message_id":id})).await;
            assert_eq!(result["isError"], false, "{result}");
            replies.push(result);
        }
        replies.push(result);
    }
    for reply in &replies {
        let text = reply.to_string();
        assert!(!text.contains(SOURCE_BODY), "{text}");
        assert!(!text.contains(THREAD_NAME), "{text}");
    }
    assert_eq!(replies[0]["reply_to"]["deleted"], true);
    assert_eq!(replies[1]["thread_id"], thread);
}

#[tokio::test]
async fn workspace_agent_that_reads_keeps_source_and_thread_content() {
    for capabilities in [&["post_messages", "read_messages"][..], &[]] {
        let app = granted(capabilities).await;
        let (source, thread) = source_and_thread(&app).await;
        let reply = rest(
            &app,
            json!({"message":{"markdown_source":"Reply","reply_to_message_id":source}}),
        )
        .await;
        assert_eq!(reply["reply_to"]["body"]["plain_text"], SOURCE_BODY);
        let reply = rest(
            &app,
            json!({"thread_id":thread,"message":{"markdown_source":"In thread"}}),
        )
        .await;
        assert_eq!(reply["thread_context"]["name"], THREAD_NAME);
    }
}

#[tokio::test]
async fn agent_that_only_posts_reads_only_its_own_polls() {
    let app = granted(&["post_messages"]).await;
    let own = tool(
        &app,
        "create_poll",
        json!({"room_id":ALL_TALK,"question":"Lunch?","options":["Yes","No"]}),
    )
    .await;
    let own = own["structuredContent"]["id"].clone();
    let other = app
        .db()
        .write(|tx| {
            let message = Message::create(
                tx,
                NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    markdown_source: Some(SOURCE_BODY.into()),
                    ..Default::default()
                },
            )?;
            let poll = Poll::create_for_message(
                tx,
                &message,
                NewPoll {
                    labels: vec!["Yes".into(), "No".into()],
                    ..Default::default()
                },
            )?;
            Ok(poll.id)
        })
        .await
        .unwrap();
    let result = tool(&app, "get_poll", json!({"room_id":ALL_TALK,"poll_id":own})).await;
    assert_eq!(
        result["structuredContent"]["question"], "Lunch?",
        "{result}"
    );
    let result = tool(
        &app,
        "get_poll",
        json!({"room_id":ALL_TALK,"poll_id":other}),
    )
    .await;
    assert_eq!(result["isError"], true, "{result}");
    assert!(!result.to_string().contains(SOURCE_BODY), "{result}");
}
