//! Named Rails controller ports plus real middleware, transaction and presentation checks.
use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use campfire_db::{ChannelThread, Message, NewChannelThread};
async fn app() -> TestApp {
    TestApp::boot_with_test_clock(std::sync::Arc::new(campfire_kit::clock::FrozenClock::new(
        SEED_NOW.parse().unwrap(),
    )))
    .await
    .expect("WS8bm2 requires default seed")
}
fn path(room: i64) -> String {
    format!("/api/v1/rooms/{room}/slash_commands")
}
async fn slash(b: &mut Browser<'_>, room: i64, text: &str) -> Reply {
    b.write(Req::new(Method::POST, &path(room)).json(serde_json::json!({"text":text})))
        .await
}
#[tokio::test]
async fn shrug_posts_through_the_dispatcher() {
    let app = app().await;
    let r = slash(&mut app.david(), ALL_TALK, "/shrug ship it").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["status"], "posted");
    let id = r.json()["messageId"].as_i64().unwrap();
    let m = app.db().read(move |c| Message::find(c, id)).await.unwrap();
    assert_eq!(m.markdown_source.as_deref(), Some(r"ship it ¯\\\_(ツ)\_/¯"));
    // The arm renders (classic dropped it: `¯_(ツ)_/¯`).
    let body = app.db().read(move |c| m.body_html(c)).await.unwrap();
    assert_eq!(body.as_deref(), Some(r"<p>ship it ¯\_(ツ)_/¯</p>"));
}
#[tokio::test]
async fn unknown_commands_answer_an_error_without_posting() {
    let app = app().await;
    let r = slash(&mut app.david(), ALL_TALK, "/frobnicate").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["status"], "error");
    assert!(
        r.json()["message"]
            .as_str()
            .unwrap()
            .contains("Unknown command")
    );
}
#[tokio::test]
async fn status_answers_ephemeral_confirmation() {
    let app = app().await;
    let r = slash(&mut app.david(), ALL_TALK, "/status 🚂 On a train").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["status"], "ephemeral");
    assert_eq!(
        app.db()
            .read(|c| Ok(c.query_row(
                "SELECT custom_status_emoji FROM users WHERE id=?",
                [DAVID],
                |r| r.get::<_, String>(0)
            )?))
            .await
            .unwrap(),
        "🚂"
    );
}
#[tokio::test]
async fn event_answers_an_open_url() {
    let app = app().await;
    let r = slash(&mut app.david(), ALL_TALK, "/event Launch party").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["status"], "open_url");
    assert!(r.json()["url"].as_str().unwrap().contains("Launch"));
}
#[tokio::test]
async fn bare_event_opens_the_blank_form() {
    let app = app().await;
    let r = slash(&mut app.david(), ALL_TALK, "/event").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["url"], format!("/rooms/{ALL_TALK}/events/new"));
}
#[tokio::test]
async fn poll_answers_open_poll() {
    let app = app().await;
    let r = slash(&mut app.david(), ALL_TALK, "/poll").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json(), serde_json::json!({"status":"open_poll"}));
}
#[tokio::test]
async fn thread_commands_dispatch_with_the_thread() {
    let app = app().await;
    let t = app
        .db()
        .write(|tx| {
            ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    name: Some("Side chat".into()),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let r = app
        .david()
        .write(
            Req::new(Method::POST, &path(ALL_TALK))
                .json(serde_json::json!({"text":"/poll","threadId":t.id})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["status"], "error");
    assert!(
        r.json()["message"]
            .as_str()
            .unwrap()
            .contains("not in threads")
    );
}
#[tokio::test]
async fn non_members_get_404() {
    let app = app().await;
    assert_eq!(
        slash(&mut app.david(), DIRECT_KEVIN_BENDER, "/shrug hi")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}
#[tokio::test]
async fn bots_are_forbidden() {
    let app = app().await;
    assert_eq!(
        slash(&mut app.sign_in(BENDER).await, ALL_TALK, "/shrug hi")
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn agent_commands_invoke_through_the_room_and_persist_the_rails_event() {
    let oracle: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../vectors/messaging/agent_command.json"
    ))
    .unwrap();
    let app = app().await.without_job_runner().await;
    app.db()
        .write(|tx| {
            let agent_id =
                tx.conn()
                    .query_row("SELECT id FROM agents WHERE user_id=?", [BENDER], |r| {
                        r.get(0)
                    })?;
            campfire_db::AgentSlashCommand::create(
                tx,
                campfire_db::NewAgentSlashCommand {
                    agent_id,
                    room_id: ALL_TALK,
                    name: "deploy".into(),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let response = slash(&mut app.david(), ALL_TALK, "/deploy staging").await;
    assert_eq!(
        response.status.as_u16(),
        oracle["status"].as_u64().unwrap() as u16
    );
    assert_eq!(
        response.json(),
        serde_json::from_str::<serde_json::Value>(oracle["body"].as_str().unwrap()).unwrap()
    );
    let event = app.db().read(|conn| {
        Ok(conn.query_row("SELECT agent_id,room_id,actor_id,event_type,outcome,metadata FROM agent_events WHERE event_type='slash_command' ORDER BY id DESC LIMIT 1", [], |r| {
            Ok(serde_json::json!({"agent_id":r.get::<_,i64>(0)?,"room_id":r.get::<_,i64>(1)?,"actor_id":r.get::<_,i64>(2)?,"event_type":r.get::<_,String>(3)?,"outcome":r.get::<_,String>(4)?,"metadata":serde_json::from_str::<serde_json::Value>(&r.get::<_,String>(5)?).unwrap()}))
        })?)
    }).await.unwrap();
    assert_eq!(event, oracle["event"]);
}
#[tokio::test]
async fn slash_writes_require_csrf_and_scope_threads() {
    let app = app().await;
    let r = app
        .david()
        .send(Req::new(Method::POST, &path(ALL_TALK)).json(serde_json::json!({"text":"/shrug hi"})))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let r = app
        .david()
        .write(
            Req::new(Method::POST, &path(ALL_TALK))
                .json(serde_json::json!({"text":"/shrug hi","threadId":-1})),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}
trait JsonRequest {
    fn json(self, value: serde_json::Value) -> Self;
}
impl JsonRequest for Req {
    fn json(self, value: serde_json::Value) -> Self {
        self.header("content-type", "application/json")
            .header("accept", "application/json")
            .body(value.to_string())
    }
}

async fn commands(b: &mut Browser<'_>) -> Reply {
    b.send(Req::new(Method::GET, &path(ALL_TALK)).header("accept", "application/json"))
        .await
}
#[tokio::test]
async fn picker_exposes_takes_arguments_for_immediate_and_argument_commands() {
    let app = app().await;
    let r = commands(&mut app.david()).await;
    let rows = r.json();
    let c = |name| {
        rows["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap()
    };
    for name in ["huddle", "event", "poll"] {
        assert_eq!(c(name)["takesArguments"], false);
    }
    for name in ["remind", "shrug"] {
        assert_eq!(c(name)["takesArguments"], true);
    }
    assert_eq!(c("remind")["argHint"], "<when> <text>");
}
async fn registration(app: &TestApp, takes: bool, description: Option<&str>) -> i64 {
    let description = description.map(str::to_owned);
    app.db().write(move|tx| {
        let agent:i64=tx.conn().query_row("SELECT id FROM agents LIMIT 1",[],|r|r.get(0))?;
        tx.conn().execute("INSERT INTO agent_slash_commands(agent_id,room_id,name,description,takes_arguments,created_at,updated_at) VALUES(?,?,'deploy',?,?,?,?)",(agent,ALL_TALK,description,takes,tx.now(),tx.now()))?;Ok(agent)
    }).await.unwrap()
}
#[tokio::test]
async fn picker_includes_the_rooms_agent_commands() {
    let app = app().await;
    let agent = registration(&app, true, Some("Ship it")).await;
    let expected=app.db().read(move|c|Ok(c.query_row("SELECT users.name FROM agents JOIN users ON users.id=agents.user_id WHERE agents.id=?",[agent],|r|r.get::<_,String>(0))?)).await.unwrap();
    let r = commands(&mut app.david()).await;
    assert_eq!(r.status, StatusCode::OK);
    let rows = r.json();
    let deploy = rows["commands"].as_array().unwrap().last().unwrap();
    assert_eq!(deploy["description"], "Ship it");
    assert_eq!(deploy["agentName"], expected);
    assert_eq!(deploy["takesArguments"], true);
}
#[tokio::test]
async fn picker_agent_commands_registered_without_arguments_run_immediately() {
    let app = app().await;
    registration(&app, false, None).await;
    let r = commands(&mut app.david()).await;
    assert_eq!(r.status, StatusCode::OK);
    let rows = r.json();
    let deploy = rows["commands"].as_array().unwrap().last().unwrap();
    assert_eq!(deploy["takesArguments"], false);
    assert_eq!(deploy["description"], "Custom command");
}
#[tokio::test]
async fn slash_remind_rolls_back_post_save_and_index_when_job_insert_fails() {
    let app = app().await;
    let count = || {
        app.db().read(|conn| {
            Ok((
                conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))?,
                conn.query_row("SELECT COUNT(*) FROM saved_items", [], |r| {
                    r.get::<_, i64>(0)
                })?,
                conn.query_row("SELECT COUNT(*) FROM message_search_index", [], |r| {
                    r.get::<_, i64>(0)
                })?,
            ))
        })
    };
    let before = count().await.unwrap();
    app.db().write(|tx|{tx.conn().execute_batch("CREATE TRIGGER slash_reject_job BEFORE INSERT ON background_jobs BEGIN SELECT RAISE(ABORT,'job rejected'); END;")?;Ok(())}).await.unwrap();
    assert_eq!(
        slash(
            &mut app.david(),
            ALL_TALK,
            "/remind in 20 minutes review deploy"
        )
        .await
        .status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(count().await.unwrap(), before);
}

#[tokio::test]
async fn slash_commands_deny_removed_private_creators() {
    let app = app().await;
    let thread_id = app
        .db()
        .write(|tx| {
            if campfire_db::Membership::find_by_room_and_user(tx.conn(), ALL_TALK, KEVIN)?.is_none()
            {
                campfire_db::Membership::create_default(tx, ALL_TALK, KEVIN)?;
            }
            Ok(ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: KEVIN,
                    visibility: campfire_db::models::channel_thread::ThreadVisibility::Private,
                    ..Default::default()
                },
            )?
            .id)
        })
        .await
        .unwrap();
    let mut browser = app.sign_in(KEVIN).await;
    let path = path(ALL_TALK);
    let request = || {
        Req::new(Method::POST, &path)
            .json(serde_json::json!({"text":"/shrug private","threadId":thread_id}))
    };
    assert_eq!(browser.write(request()).await.status, StatusCode::OK);
    app.db()
        .write(move |tx| {
            ChannelThread::find(tx.conn(), thread_id)?.remove_access_member(tx, KEVIN, KEVIN)
        })
        .await
        .unwrap();
    for text in ["/shrug denied", "/status denied"] {
        let reply = browser
            .write(
                Req::new(Method::POST, &path)
                    .json(serde_json::json!({"text":text,"threadId":thread_id})),
            )
            .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
    }
    assert_eq!(
        browser
            .get(&format!("{path}?threadId={thread_id}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    app.db()
        .read(move |conn| {
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM messages WHERE thread_id=? AND system_note=0",
                    [thread_id],
                    |row| row.get::<_, i64>(0)
                )?,
                1
            );
            Ok(())
        })
        .await
        .unwrap();
}
