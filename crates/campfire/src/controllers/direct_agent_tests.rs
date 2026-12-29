//! A person's agent taking part in their 1:1 with someone else.

use super::agent_http_tests::{AGENT, SECRET};
use super::personal_agent_tests::{personal, tool};
use super::presenters::test_support::{
    BENDER, Browser, DAVID, DIRECT_KEVIN_BENDER, JASON, KEVIN, Reply, Req, TestApp,
};
use campfire_db::models::{agent_access, mcp_events};
use campfire_db::{ChannelThread, NewChannelThread, Room};
use campfire_kit::Method;
use rusqlite::params;
use serde_json::{Value, json};

const DESIGNERS: i64 = 654632876;

/// The personal-agent setup, plus David's 1:1 with Kevin (who isn't an administrator).
async fn pair() -> (TestApp, i64) {
    let a = personal().await;
    let room = a
        .db()
        .write(|tx| Ok(Room::find_or_create_direct_for(tx, &[DAVID, KEVIN], DAVID)?.id))
        .await
        .unwrap();
    (a, room)
}

async fn say(person: &mut Browser<'_>, path: &str, body: &str, extra: Value) -> i64 {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut input = json!({
        "clientMessageId": format!("00000000-0000-7000-8000-{next:012}"),
        "markdownSource": body,
    });
    if let Some(extra) = extra.as_object() {
        input.as_object_mut().unwrap().extend(extra.clone());
    }
    let reply = person
        .write(Req::new(Method::POST, path).json_body(&input))
        .await;
    assert!(reply.status.is_success(), "{}", reply.text());
    reply.json()["id"].as_i64().unwrap()
}

/// The agent's events for a message, by type.
async fn woken_by(a: &TestApp, message: i64) -> Vec<String> {
    a.db()
        .read(move |conn| {
            Ok(conn
                .prepare("SELECT event_type FROM agent_events WHERE agent_id=?1 AND message_id=?2")?
                .query_map(params![AGENT, message], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?)
        })
        .await
        .unwrap()
}

/// The room's members and `direct_member_key`, and the agents recorded as taking part.
async fn shape(a: &TestApp, room: i64) -> (Vec<i64>, Option<String>, Vec<i64>) {
    a.db()
        .read(move |conn| {
            let ids = |sql: &str| -> campfire_db::Result<Vec<i64>> {
                Ok(conn
                    .prepare(sql)?
                    .query_map([room], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?)
            };
            let key = conn.query_row(
                "SELECT direct_member_key FROM rooms WHERE id=?",
                [room],
                |row| row.get(0),
            )?;
            Ok((
                ids("SELECT user_id FROM memberships WHERE room_id=? ORDER BY user_id")?,
                key,
                ids("SELECT agent_id FROM direct_room_agents WHERE room_id=? AND removed_at IS NULL")?,
            ))
        })
        .await
        .unwrap()
}

async fn add(person: &mut Browser<'_>, room: i64, agent: i64) -> Reply {
    person
        .write(
            Req::new(Method::POST, &format!("/api/v1/rooms/{room}/dm_agents"))
                .json_body(&json!({"agentId":agent})),
        )
        .await
}

async fn remove(person: &mut Browser<'_>, room: i64) -> Reply {
    person
        .write(Req::new(
            Method::DELETE,
            &format!("/api/v1/rooms/{room}/dm_agents/{AGENT}"),
        ))
        .await
}

async fn suggested(person: &mut Browser<'_>, room: i64) -> Option<bool> {
    let reply = person
        .send(Req::new(
            Method::GET,
            &format!("/api/v1/autocomplete/users?roomId={room}"),
        ))
        .await;
    assert_eq!(reply.status.as_u16(), 200, "{}", reply.text());
    reply.json()["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|suggestion| suggestion["user"]["id"] == BENDER)
        .map(|suggestion| suggestion["joinsOnMention"].as_bool().unwrap_or(false))
}

#[tokio::test]
async fn paused_agents_can_be_removed_but_cannot_join_by_request_or_mention() {
    let (a, room) = pair().await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    assert_eq!(add(&mut david, room, AGENT).await.status.as_u16(), 200);
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE agents SET paused_at=? WHERE id=?",
                params![tx.now(), AGENT],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(suggested(&mut kevin, room).await, Some(false));
    assert_eq!(remove(&mut kevin, room).await.status.as_u16(), 200);
    assert_eq!(add(&mut david, room, AGENT).await.status.as_u16(), 422);
    assert_eq!(suggested(&mut david, room).await, None);
    let path = format!("/api/v1/rooms/{room}/messages");
    let id = say(&mut david, &path, &format!("<@{BENDER}>"), json!({})).await;
    assert!(shape(&a, room).await.2.is_empty());
    assert!(woken_by(&a, id).await.is_empty());
}

#[tokio::test]
async fn mcp_events_require_a_current_pair_and_read_access() {
    let (a, room) = pair().await;
    let mut david = a.sign_in(DAVID).await;
    assert_eq!(add(&mut david, room, AGENT).await.status.as_u16(), 200);
    a.db()
        .write(move |tx| {
            tx.conn()
                .execute("DELETE FROM memberships WHERE user_id=?", [BENDER])?;
            let scoped = mcp_events::Arguments::parse(&json!({"roomIds":[room]})).unwrap();
            assert!(mcp_events::can_subscribe(tx.conn(), AGENT, &scoped)?);
            assert!(agent_access::receives_events(tx.conn(), AGENT)?);
            tx.conn()
                .execute("UPDATE rooms SET name='Group' WHERE id=?", [room])?;
            assert!(!mcp_events::can_subscribe(tx.conn(), AGENT, &scoped)?);
            assert!(!agent_access::receives_events(tx.conn(), AGENT)?);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_participant_polls_and_reports_the_one_to_one_it_takes_part_in() {
    let (a, room) = pair().await;
    let get = |path: &str| {
        Req::new(Method::GET, path).header("authorization", &["Bearer", SECRET].join(" "))
    };
    let (mut david, mut bot) = (a.sign_in(DAVID).await, a.anonymous());
    let joined = "/agents/events?mode=joined&since=0&envelope=1";
    let only = format!("/agents/events?channel_ids={room}&since=0&envelope=1");
    bot.send(get(&only)).await;
    let before = bot.send(get("/agents/me")).await.json();
    assert_eq!(before["presence"]["listens"]["channel_ids"], json!([]));

    assert_eq!(add(&mut david, room, AGENT).await.status.as_u16(), 200);
    let path = format!("/api/v1/rooms/{room}/messages");
    let message = say(&mut david, &path, &format!("<@{BENDER}> hello"), json!({})).await;
    for path in [joined, &only] {
        let page = bot.send(get(path)).await;
        assert_eq!(page.status.as_u16(), 200, "{}", page.text());
        let page = page.json();
        assert_eq!(page["events"][0]["message"]["id"], message, "{path}");
        for own in ["/agents/me", "/agents/presence"] {
            let reply = bot.send(get(own)).await.json();
            let agent = reply["agents"].get(0).unwrap_or(&reply);
            let listens = &agent["presence"]["listens"]["channel_ids"];
            assert!(
                listens.as_array().unwrap().contains(&json!(room)),
                "{own} {path}: {listens}"
            );
        }
    }
    let listeners = david
        .send(Req::new(Method::GET, "/api/v1/agents/presence"))
        .await
        .json();
    let agent = listeners["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["id"] == AGENT)
        .unwrap();
    assert_eq!(agent["presence"]["listens"]["channelIds"], json!([room]));

    assert_eq!(remove(&mut david, room).await.status.as_u16(), 200);
    let after = bot.send(get("/agents/me")).await.json();
    assert_eq!(after["presence"]["listens"]["channel_ids"], json!([]));
    let page = bot.send(get(&only)).await.json();
    assert_eq!(page["events"], json!([]));
}

#[tokio::test]
async fn a_participant_without_read_messages_gets_no_event() {
    let (a, room) = pair().await;
    let mut david = a.sign_in(DAVID).await;
    assert_eq!(add(&mut david, room, AGENT).await.status.as_u16(), 200);
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE agents SET chosen_capabilities='[]' WHERE id=?",
                [AGENT],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let path = format!("/api/v1/rooms/{room}/messages");
    let id = say(&mut david, &path, &format!("<@{BENDER}>"), json!({})).await;
    assert!(woken_by(&a, id).await.is_empty());
}

#[tokio::test]
async fn only_the_owner_can_mention_an_unjoined_agent_and_only_on_create() {
    let (a, room) = pair().await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let path = format!("/api/v1/rooms/{room}/messages");
    let mention = format!("<@{BENDER}>");
    let other = say(&mut kevin, &path, &mention, json!({})).await;
    let edit = say(&mut david, &path, "Hi", json!({})).await;
    let edited = david
        .write(
            Req::new(Method::PATCH, &format!("/api/v1/messages/{edit}"))
                .json_body(&json!({"markdownSource":mention})),
        )
        .await;
    assert!(edited.status.is_success(), "{}", edited.text());
    assert!(shape(&a, room).await.2.is_empty());
    let sent = say(
        &mut david,
        &path,
        &format!("{mention} @myagents"),
        json!({}),
    )
    .await;
    a.db()
        .write(move |tx| {
            for id in [other, edit, sent] {
                let html = campfire_db::Message::find(tx.conn(), id)?
                    .body_html(tx.conn())?
                    .unwrap();
                assert_eq!(
                    tx.rich_text()
                        .mentioned_user_ids(tx.conn(), &html)
                        .contains(&BENDER),
                    id == sent,
                    "{html}"
                );
            }
            let recipient: i64 = tx.conn().query_row(
                "SELECT user_id FROM message_group_mentions WHERE message_id=? AND kind='myagents'",
                [sent],
                |row| row.get(0),
            )?;
            assert_eq!(recipient, BENDER);
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(woken_by(&a, sent).await, ["mention"]);
}

#[tokio::test]
async fn tagging_your_own_agent_brings_it_in_and_it_wakes_only_when_addressed() {
    let (a, room) = pair().await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let path = format!("/api/v1/rooms/{room}/messages");
    let mention = format!("<@{BENDER}> can you help?");
    let (members, key, _) = shape(&a, room).await;
    assert_eq!(suggested(&mut david, room).await, Some(true));
    assert_eq!(suggested(&mut kevin, room).await, None);

    // Someone else's agent isn't yours to bring in.
    let ignored = say(&mut kevin, &path, &mention, json!({})).await;
    assert_eq!(shape(&a, room).await.2, Vec::<i64>::new());
    assert!(woken_by(&a, ignored).await.is_empty());

    let tagged = say(&mut david, &path, &mention, json!({})).await;
    assert_eq!(shape(&a, room).await, (members, key, vec![AGENT]));
    assert_eq!(woken_by(&a, tagged).await, ["mention"]);
    assert_eq!(suggested(&mut kevin, room).await, Some(false));
    let detail = kevin
        .send(Req::new(Method::GET, &format!("/api/v1/rooms/{room}")))
        .await
        .json();
    assert_eq!(detail["dmAgents"]["participating"][0]["agentId"], AGENT);
    assert_eq!(detail["memberCount"], 2);

    let events = tool(&a, "poll_events", json!({})).await;
    assert!(
        events.to_string().contains("can you help?"),
        "the guest reads its event: {events}"
    );
    let rooms = tool(&a, "list_rooms", json!({})).await;
    assert!(
        rooms["result"]["structuredContent"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == room),
        "{rooms}"
    );
    for (name, args) in [
        ("read_messages", json!({"room_id":room})),
        ("get_context", json!({"message_id":tagged})),
        ("react", json!({"message_id":tagged,"content":"👍"})),
    ] {
        let result = tool(&a, name, args).await;
        assert_eq!(result["result"]["isError"], false, "{name}: {result}");
    }
    let answered = tool(&a, "post_message", json!({"room_id":room,"body":"Yes"})).await;
    let answered = answered["result"]["structuredContent"]["id"]
        .as_i64()
        .unwrap();

    let chatter = say(&mut david, &path, "Unrelated", json!({})).await;
    assert!(woken_by(&a, chatter).await.is_empty());
    let replied = say(
        &mut david,
        &path,
        "About that",
        json!({"replyToMessageId":answered}),
    )
    .await;
    assert_eq!(woken_by(&a, replied).await, ["reply"]);
    let called = say(&mut david, &path, "@agents status?", json!({})).await;
    assert_eq!(woken_by(&a, called).await, ["mention"]);
    let owned = say(&mut david, &path, "@myagents again", json!({})).await;
    assert_eq!(woken_by(&a, owned).await, ["mention"]);

    // A thread it hasn't spoken in stays quiet until it has.
    let thread = a
        .db()
        .write(move |tx| {
            Ok(ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: room,
                    creator_id: DAVID,
                    parent_message_id: Some(chatter),
                    ..Default::default()
                },
            )?
            .id)
        })
        .await
        .unwrap();
    let replies = format!("/api/v1/threads/{thread}/messages");
    let before = say(&mut david, &replies, "Side note", json!({})).await;
    assert!(woken_by(&a, before).await.is_empty());
    let joined = tool(
        &a,
        "post_message",
        json!({"room_id":room,"thread_id":thread,"body":"Here too"}),
    )
    .await;
    assert_eq!(joined["result"]["isError"], false, "{joined}");
    let after = say(&mut david, &replies, "Thanks", json!({})).await;
    assert_eq!(woken_by(&a, after).await, ["reply"]);
}

#[tokio::test]
async fn either_person_removes_it_and_its_access_ends_at_once() {
    let (a, room) = pair().await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut jason = a.sign_in(JASON).await;
    let path = format!("/api/v1/rooms/{room}/messages");

    assert_eq!(add(&mut kevin, room, AGENT).await.status.as_u16(), 403);
    for elsewhere in [DESIGNERS, DIRECT_KEVIN_BENDER] {
        let refused = add(&mut david, elsewhere, AGENT).await;
        assert!(
            [404, 422].contains(&refused.status.as_u16()),
            "{}",
            refused.text()
        );
    }

    let added = add(&mut david, room, AGENT).await;
    assert_eq!(added.status.as_u16(), 200, "{}", added.text());
    assert_eq!(shape(&a, room).await.2, [AGENT]);
    let stream = tool(
        &a,
        "start_stream",
        json!({"room_id":room,"markdown_source":"Thinking"}),
    )
    .await;
    let stream = stream["result"]["structuredContent"]["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("{stream}"));
    let note = say(&mut david, &path, "Before removal", json!({})).await;

    let removed = remove(&mut kevin, room).await;
    assert_eq!(removed.status.as_u16(), 200, "{}", removed.text());
    assert_eq!(shape(&a, room).await.2, Vec::<i64>::new());
    for (name, args) in [
        ("read_messages", json!({"room_id":room})),
        ("post_message", json!({"room_id":room,"body":"Still here?"})),
        ("react", json!({"message_id":note,"content":"👍"})),
        ("append_stream", json!({"message_id":stream,"append":"."})),
    ] {
        let result = tool(&a, name, args).await;
        assert_eq!(result["result"]["isError"], true, "{name}: {result}");
    }
    let rooms = tool(&a, "list_rooms", json!({})).await;
    assert!(
        !rooms["result"]["structuredContent"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == room),
        "{rooms}"
    );
    let unheard = say(&mut david, &path, "@agents anyone?", json!({})).await;
    assert!(woken_by(&a, unheard).await.is_empty());

    // Adding it again restores it; an administrator outside the DM can take it out.
    assert_eq!(add(&mut david, room, AGENT).await.status.as_u16(), 200);
    let read = tool(&a, "read_messages", json!({"room_id":room})).await;
    assert_eq!(read["result"]["isError"], false, "{read}");
    let removed: Value = json!(remove(&mut jason, room).await.status.as_u16());
    assert_eq!(removed, 204);
    assert_eq!(shape(&a, room).await.2, Vec::<i64>::new());
}

#[tokio::test]
async fn preview_renders_unjoined_personal_agent_only_for_its_owner_without_joining() {
    let (a, room) = pair().await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let path = format!("/api/v1/rooms/{room}/messages/preview");
    let body = json!({"markdownSource": format!("Check <@{BENDER}>")});

    let owner = david
        .write(Req::new(Method::POST, &path).json_body(&body))
        .await;
    assert_eq!(owner.status.as_u16(), 200, "{}", owner.text());
    let owner_html = owner.json()["bodyHtml"].as_str().unwrap().to_owned();
    assert!(
        owner_html.contains(&format!("data-user-id=\"{BENDER}\"")),
        "{owner_html}"
    );
    assert!(shape(&a, room).await.2.is_empty());

    let other = kevin
        .write(Req::new(Method::POST, &path).json_body(&body))
        .await;
    assert_eq!(other.status.as_u16(), 200, "{}", other.text());
    let other_html = other.json()["bodyHtml"].as_str().unwrap().to_owned();
    assert!(
        !other_html.contains(&format!("data-user-id=\"{BENDER}\"")),
        "{other_html}"
    );
}
