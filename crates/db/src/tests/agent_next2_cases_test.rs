use super::*;
use crate::Timestamp;
use crate::models::agent_posting as budgets;
use crate::{ActivityItem, Agent, AgentChanges, Message, NewMessage, Room, User};
use serde_json::{Value, json};
fn gold(name: &str) -> Value {
    let v: Value =
        serde_json::from_str(include_str!("../../../../vectors/agents_next2_models.json")).unwrap();
    v["results"][name].clone()
}
fn setup() -> TestDb {
    let t = super::channel_thread_test::frozen();
    t.clock
        .travel_to(Timestamp::parse_db("2026-03-02 16:00:00").unwrap());
    t.write(|tx| {
        tx.conn().execute("DELETE FROM agent_events", [])?;
        tx.conn().execute("DELETE FROM agent_grants", [])?;
        Room::find(tx.conn(), id("watercooler"))?.grant_to(tx, &[id("bender")])?;
        tx.conn().execute(
            "UPDATE sqlite_sequence SET seq=1901820000 WHERE name='channel_threads'",
            [],
        )?;
        Ok(())
    });
    t.sink.take();
    t
}
fn bot(tx: &mut Tx<'_>, user: i64, name: &str) -> Result<User> {
    tx.conn().execute(
        "UPDATE sqlite_sequence SET seq=? WHERE name='users'",
        [user - 1],
    )?;
    let bot = User::create_bot(tx, name, None)?;
    assert_eq!(bot.id, user);
    Ok(bot)
}
fn factory(reset: bool) {
    let t = setup();
    let result=t.write(move|tx|{
    let (created,calls)=crate::sql::with_fixture_alphanumeric(&["5M0aLYwQyBXOXa5Wsz6NZb11EE4tW2","R4kme9anwWRuz3sSoBXiB8Li8ioZPP"],||->Result<_>{let mut created=bot(tx,1901800001,"Bender")?;let first=created.bot_key();let second=if reset{Some(created.reset_bot_key(tx)?)}else{None};Ok((created,first,second))});
    let (created,first,second)=created?;
    let stored=User::find(tx.conn(),created.id)?;let plaintext:Option<String>=tx.conn().query_row("SELECT bot_token FROM users WHERE id=?",[created.id],|r|r.get(0))?;
    Ok(json!({"id":created.id,"name":stored.name,"role":stored.role.name(),"status":stored.status.name(),"first":first,"second":second,
        "plaintext":plaintext,"digest":stored.bot_token_digest,"stored_key":stored.bot_key(),"first_auth":User::authenticate_bot(tx.conn(),&first)?.map(|u|u.id),
        "second_auth":second.as_ref().map(|key|User::authenticate_bot(tx.conn(),key)).transpose()?.flatten().map(|u|u.id),"entropy_calls":calls}))
});
    assert_eq!(result, gold(if reset { "reset_key" } else { "create_bot" }));
}
#[test]
fn ws11_next2_bot_factory_fixed_entropy() {
    factory(false);
}
#[test]
fn ws11_next2_bot_reset_fixed_entropy() {
    factory(true);
}
fn expire_usage(tx: &Tx<'_>) -> Result<()> {
    for table in ["messages", "channel_threads"] {
        tx.conn().execute(
            &format!("UPDATE {table} SET created_at='2000-01-01 00:00:00' WHERE creator_id=?"),
            [id("bender")],
        )?;
    }
    tx.conn().execute("DELETE FROM agent_approvals", [])?;
    tx.conn().execute("DELETE FROM agent_budget_notices", [])?;
    Ok(())
}
fn one_message(tx: &mut Tx<'_>, key: &str) -> Result<()> {
    Message::create(
        tx,
        NewMessage {
            room_id: id("watercooler"),
            creator_id: id("bender"),
            markdown_source: Some("One".into()),
            client_message_id: Some(key.into()),
            ..Default::default()
        },
    )?;
    Ok(())
}
#[test]
fn ws11_next2_budget_stranger_cannot_read_owner_item() {
    let t = setup();
    let actual=t.write(|tx|{expire_usage(tx)?;Agent::find(tx.conn(),id("bender_agent"))?.unwrap().update(tx,AgentChanges{daily_message_cap:Some(Some(1)),..Default::default()})?;one_message(tx,"budget-stranger")?;let denial=budgets::check_budget(tx,id("bender_agent"),budgets::Cap::Messages)?.unwrap();
    let count=|user|->Result<usize>{Ok(ActivityItem::accessible_to(tx.conn(),&User::find(tx.conn(),user)?)?.iter().filter(|item|item.event_type=="agent_budget_exceeded").count())};
    Ok(json!({"status":"too_many_requests","error":denial["error"],"stranger":count(id("jason"))?,"owner":count(id("david"))?}))});
    assert_eq!(actual, gold("budget_viewer"));
}
