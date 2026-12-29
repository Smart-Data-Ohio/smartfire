use crate::app::App;
use crate::controllers::presenters::test_support::{SEED_NOW, TestApp};
use crate::integrations::test_support::{FakeResolver, FakeServer, MappingDialer, Route, network};
use crate::queue::Registry;
use campfire_channels::jobs::integrations as jobs;
use campfire_db::Room;
use campfire_db::User;
use campfire_jobs::Execution;
use serde_json::{Value, json};
use std::time::Duration;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};
const ROOM: i64 = 486777696;
const BOT: i64 = 394959859;
fn gold(name: &str) -> Value {
    let v: Value = serde_json::from_str(include_str!(
        "../../../../../vectors/agents_next2_jobs.json"
    ))
    .unwrap();
    v["results"][name].clone()
}
async fn ledger(app: &App) -> Value {
    app.db.read(|conn|{
    let mut query=conn.prepare("SELECT id,event_type,outcome,actor_id,webhook_status,metadata FROM agent_events ORDER BY id")?;
    let rows=query.query_map([],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"event_type":r.get::<_,String>(1)?,"outcome":r.get::<_,Option<String>>(2)?,"actor_id":r.get::<_,Option<i64>>(3)?,"webhook_status":r.get::<_,String>(4)?,"metadata":r.get::<_,Value>(5)?})))?.collect::<std::result::Result<Vec<_>,_>>()?;
    Ok(json!(rows))
}).await.unwrap()
}
async fn case(paused: bool) {
    let (app, _dir) = TestApp::boot_with_clock(Arc::new(campfire_kit::FrozenClock::new(
        SEED_NOW.parse().unwrap(),
    )))
    .await
    .expect("default seed")
    .stop_jobs()
    .await;
    let crypto = app.ar_encryption.clone();
    app.db.write(move|tx|{
        tx.conn().execute("DELETE FROM agent_events",[])?;tx.conn().execute("DELETE FROM agent_grants",[])?;tx.conn().execute("DELETE FROM background_jobs",[])?;
        Room::find(tx.conn(),ROOM)?.grant_to(tx,&[BOT])?;
        let secret=crypto.encrypt("ws11-next-2-public-signing-material");
        tx.conn().execute("UPDATE webhooks SET url='http://93.184.216.34:8080/hook',signing_secret=? WHERE user_id=?",rusqlite::params![secret,BOT])?;
        tx.conn().execute("UPDATE agents SET webhook_signing_secret=? WHERE user_id=?",rusqlite::params![secret,BOT])?;
        Ok(())
    }).await.unwrap();
    app.db
        .write(|tx| User::find(tx.conn(), BOT)?.deliver_webhook_later(tx, 935961918))
        .await
        .unwrap();
    if paused {
        app.db
            .write(|tx| {
                tx.conn().execute(
                    "UPDATE agents SET paused_at=? WHERE user_id=?",
                    rusqlite::params![tx.now(), BOT],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }
    let _before = ledger(&app).await;
    let jobs=app.db.read(move|conn|{
        let class="Bot::WebhookJob";let mut query=conn.prepare("SELECT arguments FROM background_jobs WHERE job_class=? ORDER BY id")?;
        let rows=query.query_map([class],|r|{let a:Value=r.get(0)?;Ok(json!({"class":class,"args":json!([format!("gid://campfire/User/{}",a["bot_id"]),format!("gid://campfire/Message/{}",a["message_id"])])}))})?.collect::<std::result::Result<Vec<_>,_>>()?;Ok(json!(rows))
    }).await.unwrap();
    let server = FakeServer::start(vec![Route::new("POST", "*", "/hook", 200)]).await;
    let net = network(
        Arc::new(FakeResolver::new([])),
        Arc::new(MappingDialer {
            public: HashSet::from(["93.184.216.34".parse().unwrap()]),
            to: server.addr,
            dialed: Mutex::new(vec![]),
        }),
    );
    assert!(server.received().is_empty());
    // The durable runner decodes/claims the committed class and arguments. The wrappers
    // replace only Network::system(), as Rails replaces Net::HTTP.start at the dial boundary.
    let mut registry = Registry::new();
    registry.register(
        move |app: App, job: crate::queue::WebhookJob, _: Execution| {
            let net = net.clone();
            async move { jobs::deliver_webhook_with_network(&app, job, &net).await }
        },
    );
    let runner = campfire_jobs::start(
        app.db.clone(),
        app.jobs.queue.clone(),
        registry,
        app.clone(),
        crate::queue::runner_config(&app.config),
    );
    let watched = "Bot::WebhookJob";
    crate::test_support::eventually("queued webhook acknowledged", || async {
        app.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT count(*)=0 FROM background_jobs WHERE job_class=?",
                    [watched],
                    |r| r.get::<_, bool>(0),
                )?)
            })
            .await
            .unwrap()
    })
    .await;
    runner.shutdown(Duration::from_secs(2)).await;
    let requests=server.received().into_iter().map(|r|json!({"body":String::from_utf8(r.body.clone()).unwrap(),"timestamp":r.header("X-Smartfire-Timestamp"),"signature":r.header("X-Smartfire-Signature"),"content_type":r.header("Content-Type")})).collect::<Vec<_>>();
    if paused {
        assert!(
            requests.is_empty(),
            "a legacy queued agent webhook must not send while paused"
        );
        app.db
            .write(|tx| {
                tx.conn()
                    .execute("UPDATE agents SET paused_at=NULL WHERE user_id=?", [BOT])?;
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            app.db
                .read(|c| Ok(c.query_row(
                    "SELECT COUNT(*) FROM background_jobs WHERE job_class='Bot::WebhookJob'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?))
                .await
                .unwrap(),
            0,
            "the discarded job cannot restart after resume"
        );
        return;
    }
    assert_eq!(json!({"jobs":jobs,"requests":requests}), gold("queued_bot"));
}
#[tokio::test]
async fn ws11_next2_bot_actual_queued_delivery() {
    case(false).await;
}

#[tokio::test]
async fn pause_regression_legacy_queued_agent_webhook_does_not_send() {
    case(true).await;
}
