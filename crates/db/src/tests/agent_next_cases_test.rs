//! Deferred delivery-hop and kill-switch cases using WS12's installed producers.
use super::*;
use crate::models::agent_delivery;
use crate::{Message, NewMessage, Room};
use serde_json::{Value, json};

fn oracle(key: &str) -> Value {
    let value: Value =
        serde_json::from_str(include_str!("../../../../vectors/agents_next_named.json")).unwrap();
    value["results"][key].clone()
}
fn setup() -> TestDb {
    let t = super::channel_thread_test::frozen();
    t.clock
        .travel_to(crate::Timestamp::parse_db("2026-03-02 16:00:00").unwrap());
    t.write(|tx| {
        tx.conn().execute("DELETE FROM agent_events", [])?;
        tx.conn().execute("DELETE FROM agent_grants", [])?;
        Room::find(tx.conn(), id("watercooler"))?.grant_to(tx, &[id("bender")])?;
        Ok(())
    });
    t
}
fn post(tx: &mut Tx<'_>, actor: i64, markdown: &str, key: &str) -> Result<()> {
    Message::create(
        tx,
        NewMessage {
            room_id: id("watercooler"),
            creator_id: actor,
            markdown_source: Some(markdown.into()),
            client_message_id: Some(key.into()),
            ..Default::default()
        },
    )?;
    Ok(())
}
#[test]
fn ws11_next_delivery_rate_check_and_insert_share_writer_lock() {
    let t = setup();
    t.write(|tx| {
        for _ in 0..19 {
            agent_delivery::AgentEvent::create(
                tx,
                agent_delivery::NewEvent {
                    agent_id: id("bender_agent"),
                    room_id: Some(id("watercooler")),
                    actor_id: Some(id("david")),
                    event_type: "mention".into(),
                    outcome: Some("delivered".into()),
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    });
    t.sink.take();
    let other = t.another_process();
    let (first, second) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::join!(
                t.db.write(|tx| {
                    let locked = !tx.conn().is_autocommit();
                    post(tx, id("david"), "Hey @[Bender Bot]", "next-rate-lock-0")?;
                    Ok(locked && !tx.conn().is_autocommit())
                }),
                other.write(|tx| {
                    let locked = !tx.conn().is_autocommit();
                    post(tx, id("david"), "Hey @[Bender Bot]", "next-rate-lock-1")?;
                    Ok(locked && !tx.conn().is_autocommit())
                })
            )
        });
    let locked = first.unwrap() && second.unwrap();
    let jobs = t
        .events()
        .iter()
        .filter(|event| event.as_job::<agent_delivery::DeliveryJob>().is_some())
        .count();
    let result = t.read(move |conn| Ok(json!({
        "checks": 2, "locked": locked, "jobs": jobs,
        "eligible": conn.query_row("SELECT COUNT(*) FROM agent_events WHERE agent_id=? AND event_type='mention' AND outcome IN ('pending','delivered','acknowledged')", [id("bender_agent")], |row| row.get::<_,i64>(0))?,
        "suppressed": conn.query_row("SELECT COUNT(*) FROM agent_events WHERE agent_id=? AND event_type='delivery_suppressed_rate_limit'", [id("bender_agent")], |row| row.get::<_,i64>(0))?
    })));
    assert_eq!(result, oracle("rate_lock"));
}
