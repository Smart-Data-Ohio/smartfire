use super::*;
use crate::models::agent_service::ServiceResult;
use crate::models::channel_thread::ThreadVisibility;
use crate::models::room::PostingMode;
use crate::models::task_item::notice::{self, TaskNoticeJob};
use crate::models::task_item::{
    ActionKind, ActionOutcome, Refusal, TaskAction, TaskChange, TaskItem, TaskPosition, TaskSort,
    TaskState, proposal,
};
use crate::models::user_block::UserBlock;
use crate::{
    AgentGrant, ChannelThread, Error, Message, NewChannelThread, NewGrant, NewMessage, Room,
};
use rusqlite::params;
use serde_json::{Value, json};

const AGENT: &str = "bender_agent";

/// Bender is David's personal agent, with David and Bender both in the watercooler and Designers.
fn personal() -> TestDb {
    setup("personal")
}
/// Bender is a workspace agent with no DM permission, reading and posting in the same rooms.
fn workspace() -> TestDb {
    setup("workspace")
}
fn setup(kind: &'static str) -> TestDb {
    let t = super::channel_thread_test::frozen();
    t.write(move |tx| {
        tx.conn()
            .execute("DELETE FROM agent_grants WHERE agent_id=?", [id(AGENT)])?;
        tx.conn().execute(
            "UPDATE agents SET kind=?,owner_id=?,daily_message_cap=NULL WHERE id=?",
            params![kind, id("david"), id(AGENT)],
        )?;
        for room in ["watercooler", "designers"] {
            Room::find(tx.conn(), id(room))?.grant_to(tx, &[id("bender"), id("david")])?;
            for capability in ["read_messages", "post_messages"] {
                grant(tx, capability, Some(id(room)))?;
            }
        }
        Ok(())
    });
    t.sink.take();
    t
}
fn grant(tx: &Tx<'_>, capability: &str, room_id: Option<i64>) -> Result<AgentGrant> {
    AgentGrant::create(
        tx,
        NewGrant {
            agent_id: id(AGENT),
            granted_by_id: id("david"),
            capability: capability.into(),
            room_id,
            ..Default::default()
        },
    )
}
fn put(tx: &mut Tx<'_>, key: &str, request: Value) -> Result<ServiceResult> {
    proposal::put(tx, id(AGENT), key, request)
}
/// Puts an item that must be accepted, and reads it back.
fn proposed(tx: &mut Tx<'_>, key: &str, request: Value) -> Result<TaskItem> {
    let result = put(tx, key, request)?;
    assert!(result.is_ok(), "{result:?}");
    let payload = result.payload.unwrap();
    TaskItem::find_owned(
        tx.conn(),
        payload["target_user_id"].as_i64().unwrap(),
        payload["id"].as_i64().unwrap(),
    )
}
fn status(tx: &mut Tx<'_>, key: &str, request: Value) -> Result<u16> {
    Ok(put(tx, key, request)?.status)
}
fn post(tx: &mut Tx<'_>, by: &str, room: &str, text: &str) -> Result<Message> {
    Message::create(
        tx,
        NewMessage {
            room_id: id(room),
            creator_id: id(by),
            markdown_source: Some(text.into()),
            ..Default::default()
        },
    )
}
fn thread_on(
    tx: &mut Tx<'_>,
    parent: &Message,
    visibility: ThreadVisibility,
) -> Result<ChannelThread> {
    ChannelThread::create(
        tx,
        NewChannelThread {
            room_id: parent.room_id,
            creator_id: parent.creator_id,
            parent_message_id: Some(parent.id),
            visibility,
            ..Default::default()
        },
    )
}
fn action(kind: ActionKind, version: i64) -> TaskAction {
    TaskAction {
        kind,
        version,
        option_ids: Vec::new(),
        body: None,
    }
}
fn answer(version: i64, options: &[&str], body: Option<&str>) -> TaskAction {
    TaskAction {
        option_ids: options.iter().map(|id| (*id).to_owned()).collect(),
        body: body.map(str::to_owned),
        ..action(ActionKind::Answer, version)
    }
}
fn act(tx: &mut Tx<'_>, item: &TaskItem, key: &str, action: &TaskAction) -> Result<ActionOutcome> {
    TaskItem::act(tx, item.owner_id, item.id, key, action)
}
fn committed(outcome: ActionOutcome) -> (TaskItem, Option<i64>) {
    match outcome {
        ActionOutcome::Committed {
            item, message_id, ..
        } => (*item, message_id),
        ActionOutcome::Refused(refusal) => panic!("refused: {refusal:?}"),
    }
}
fn conflict(outcome: ActionOutcome) -> String {
    match outcome {
        ActionOutcome::Refused(Refusal::Conflict(message)) => message,
        other => panic!("expected a conflict: {other:?}"),
    }
}
fn invalid(outcome: ActionOutcome) -> String {
    match outcome {
        ActionOutcome::Refused(Refusal::Invalid(errors)) => errors.full_messages().join(", "),
        other => panic!("expected invalid: {other:?}"),
    }
}
fn count(tx: &Tx<'_>, table: &str) -> Result<i64> {
    crate::sql::count(tx.conn(), &format!("SELECT COUNT(*) FROM {table}"), [])
}
fn notice_jobs(t: &TestDb) -> Vec<i64> {
    t.events()
        .iter()
        .filter_map(|event| event.as_job::<TaskNoticeJob>())
        .map(|job| job.notice_id)
        .collect()
}
fn changes(t: &TestDb) -> usize {
    let change = crate::Event::broadcast(&TaskChange {
        owner_id: id("david"),
    });
    t.events().iter().filter(|event| **event == change).count()
}

#[test]
fn a_key_names_one_item_and_an_edit_needs_its_version() {
    let t = personal();
    let first = json!({"title": " Ship it? ", "options": [{"id": "y", "label": "Yes"}]});
    let request = first.clone();
    let item = t.write(move |tx| {
        let result = put(tx, "ship", request)?;
        assert_eq!(result.status, 201);
        let other = proposed(tx, "other", json!({"title": "Other"}))?;
        let item = TaskItem::find_owned(tx.conn(), id("david"), other.id - 1)?;
        assert_eq!(item.title, "Ship it?");
        assert_eq!((item.version, item.unread), (1, true));
        assert!(item.rank < other.rank);
        TaskItem::mark_read(tx, id("david"), &[item.id])?;
        Ok(item)
    });

    // A retry changes nothing, whatever base_version it carries.
    t.sink.take();
    let retry = first.clone();
    t.write(move |tx| {
        for base in [json!(null), json!(1), json!(7)] {
            let mut request = retry.clone();
            request["base_version"] = base;
            let result = put(tx, "ship", request)?;
            assert_eq!(result.status, 200);
            assert_eq!(result.payload.unwrap()["version"], 1);
        }
        Ok(())
    });
    assert!(t.events().is_empty(), "{:?}", t.events());

    t.write(move |tx| {
        for base in [json!(null), json!(0), json!(2)] {
            let result = put(
                tx,
                "ship",
                json!({"title": "Changed", "base_version": base}),
            )?;
            assert_eq!(result.status, 409);
            assert_eq!(result.payload.unwrap()["version"], 1);
        }
        assert_eq!(
            status(tx, "new", json!({"title": "New", "base_version": 1}))?,
            409
        );
        act(tx, &item, "close", &action(ActionKind::Done, 1))?;
        let edited = proposed(tx, "ship", json!({"title": "Changed", "base_version": 2}))?;
        assert_eq!((edited.id, edited.version), (item.id, 3));
        assert_eq!(edited.title, "Changed");
        assert_eq!(edited.rank, item.rank);
        assert_eq!(edited.state, TaskState::Closed);
        assert!(!edited.unread, "an edit isn't a new arrival");
        Ok(())
    });
}

#[test]
fn each_agent_can_propose_up_to_200_open_tasks_per_person() {
    let t = workspace();
    t.write(|tx| {
        let ask = |owner: &str| {
            json!({
                "title": "A", "room_id": id("watercooler"),
                "target_user_id": id(owner), "notify": false
            })
        };
        let first = proposed(tx, "first", ask("david"))?;
        for i in 1..200 {
            assert_eq!(status(tx, &i.to_string(), ask("david"))?, 201);
        }
        assert_eq!(status(tx, "extra", ask("david"))?, 422);
        assert_eq!(status(tx, "extra", ask("jason"))?, 201);
        let mut edit = ask("david");
        edit["base_version"] = json!(1);
        edit["title"] = json!("Changed");
        assert_eq!(status(tx, "first", edit)?, 200);
        committed(act(tx, &first, "done", &action(ActionKind::Done, 2))?);
        assert_eq!(status(tx, "extra", ask("david"))?, 201);
        Ok(())
    });
}

#[test]
fn content_has_bounds() {
    let t = personal();
    t.write(|tx| {
        let long = "x".repeat(201);
        let many = |n: usize| {
            (0..n)
                .map(|i| json!({"id": format!("o{i}"), "label": format!("Option {i}")}))
                .collect::<Vec<_>>()
        };
        let text = |n: usize| json!({"type": "text", "text": "é".repeat(n)});
        let mut messages = Vec::new();
        for i in 0..21 {
            messages.push(post(tx, "david", "watercooler", &format!("Message {i}"))?.id);
        }
        for refused in [
            json!({}),
            json!({"title": "  "}),
            json!({"title": long}),
            json!({"title": "Two\nlines"}),
            json!({"title": "A", "channel_id": 4}),
            json!({"title": "A", "blocks": vec![text(1); 41]}),
            json!({"title": "A", "blocks": [text(0)]}),
            json!({"title": "A", "blocks": [{"type": "image", "url": "x"}]}),
            json!({"title": "A", "description": "é".repeat(8_001), "blocks": [text(8_000)]}),
            json!({"title": "A", "sources": messages}),
            json!({"title": "A", "options": many(21)}),
            json!({"title": "A", "options": [{"id": "", "label": "Yes"}]}),
            json!({"title": "A", "options": [{"id": "y", "label": " "}]}),
            json!({"title": "A", "options": [{"id": "y", "label": "Yes"}, {"id": "y", "label": "No"}]}),
            json!({"title": "A", "options": [{"id": "y", "label": "Yes"}, {"id": "n", "label": "Yes"}]}),
        ] {
            assert_eq!(status(tx, "key", refused.clone())?, 422, "{refused}");
        }
        for key in ["", "two words", "tab\t", &"k".repeat(129)] {
            assert_eq!(status(tx, key, json!({"title": "A"}))?, 422, "{key:?}");
        }
        assert_eq!(count(tx, "task_items")?, 0);

        let item = proposed(
            tx,
            &"k".repeat(128),
            json!({
                "title": "x".repeat(200),
                "description": "é".repeat(8_000),
                "blocks": [text(8_000), {"type": "quote", "message_id": messages[2]},
                           {"type": "quote", "message_id": messages[1]},
                           {"type": "quote", "message_id": messages[2]}],
                "sources": [messages[1], messages[5]],
                "options": many(20),
            }),
        )?;
        assert_eq!(item.sources, [messages[2], messages[1], messages[5]]);
        Ok(())
    });
}

#[test]
fn a_personal_agent_writes_only_to_its_owner() {
    let t = personal();
    t.write(|tx| {
        assert_eq!(
            status(
                tx,
                "a",
                json!({"title": "A", "target_user_id": id("jason")})
            )?,
            403
        );
        let item = proposed(
            tx,
            "a",
            json!({"title": "A", "target_user_id": id("david")}),
        )?;
        assert_eq!(item.owner_id, id("david"));
        // Somewhere the agent can't read is as missing as somewhere that doesn't exist.
        let hidden = post(tx, "david", "hq", "Hidden")?;
        for request in [
            json!({"title": "B", "room_id": id("hq")}),
            json!({"title": "B", "anchor_id": hidden.id}),
            json!({"title": "B", "sources": [hidden.id]}),
            json!({"title": "B", "blocks": [{"type": "quote", "message_id": hidden.id}]}),
            json!({"title": "B", "sources": [0]}),
        ] {
            assert_eq!(status(tx, "b", request.clone())?, 404, "{request}");
        }
        for change in [
            "UPDATE agents SET paused_at='2026-01-01 00:00:00' WHERE id=?1",
            "UPDATE agents SET paused_at=NULL,suspended_at='2026-01-01 00:00:00' WHERE id=?1",
        ] {
            tx.conn().execute(change, [id(AGENT)])?;
            assert_eq!(status(tx, "c", json!({"title": "C"}))?, 403);
        }
        Ok(())
    });
}

#[test]
fn a_workspace_agent_needs_a_way_to_the_person() {
    let t = workspace();
    t.write(|tx| {
        let to = |name: &str, more: Value| {
            let mut request = json!({"title": "A", "target_user_id": id(name)});
            request
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            request
        };
        assert_eq!(status(tx, "a", json!({"title": "A"}))?, 422);
        assert_eq!(status(tx, "a", to("bender", json!({})))?, 404);
        assert_eq!(status(tx, "a", to("jason", json!({})))?, 403);
        // Kevin isn't in the watercooler.
        let room = json!({"room_id": id("watercooler")});
        assert_eq!(status(tx, "a", to("kevin", room.clone()))?, 422);
        assert_eq!(status(tx, "a", to("jason", room.clone()))?, 201);

        tx.conn().execute(
            "UPDATE agent_grants SET revoked_at='2026-01-01 00:00:00' WHERE agent_id=? AND capability='post_messages' AND room_id=?",
            [id(AGENT), id("watercooler")],
        )?;
        assert_eq!(status(tx, "b", to("jason", room))?, 403);
        grant(tx, "dm_anyone", None)?;
        assert_eq!(status(tx, "c", to("jason", json!({})))?, 201);

        UserBlock::set(tx, id("jason"), id("bender"), true)?;
        assert_eq!(status(tx, "d", to("jason", json!({})))?, 404);
        Ok(())
    });
}

#[test]
fn an_anchor_answers_in_its_thread() {
    let t = personal();
    t.write(|tx| {
        let root = post(tx, "david", "watercooler", "Root")?;
        let ask = |key: &str, anchor: i64| json!({"title": key, "anchor_id": anchor, "options": [{"id": "y", "label": "Yes"}, {"id": "n", "label": "No"}]});
        let first = proposed(tx, "first", ask("first", root.id))?;
        assert_eq!(first.room_id, Some(root.room_id));
        assert_eq!(first.anchor_thread_id, None);
        let (closed, message) =
            committed(act(tx, &first, "k1", &answer(1, &["n"], Some(" Not yet ")))?);
        let message = Message::find(tx.conn(), message.unwrap())?;
        let thread = ChannelThread::find_by_parent_message(tx.conn(), root.id)?.unwrap();
        assert_eq!(message.thread_id, Some(thread.id));
        assert_eq!(message.creator_id, id("david"));
        assert_eq!(message.markdown_source.as_deref(), Some("No\n\nNot yet"));
        assert_eq!(closed.anchor_thread_id, Some(thread.id));
        assert_eq!(closed.answer_message_id, Some(message.id));
        assert_eq!((closed.version, closed.state), (2, TaskState::Closed));
        assert_eq!(closed.answer_option_ids, ["n"]);
        assert!(!closed.unread && closed.answered());

        let replay = act(tx, &first, "k1", &answer(1, &["n"], Some("Not yet")))?;
        assert!(matches!(replay, ActionOutcome::Committed { created_thread_id: None, .. }));

        // The thread that's there now, and a message inside it, are the same place.
        for (key, anchor) in [("second", root.id), ("third", message.id)] {
            let item = proposed(tx, key, ask(key, anchor))?;
            assert_eq!(item.anchor_thread_id, Some(thread.id));
            let (_, reply) = committed(act(tx, &item, key, &answer(1, &["y"], None))?);
            let reply = Message::find(tx.conn(), reply.unwrap())?;
            assert_eq!(reply.thread_id, Some(thread.id));
        }
        assert_eq!(
            status(
                tx,
                "fourth",
                json!({"title": "x", "anchor_id": root.id, "room_id": id("designers")})
            )?,
            422
        );
        Ok(())
    });
}

#[test]
fn a_room_or_nothing_answers_on_a_timeline() {
    let t = personal();
    t.write(|tx| {
        let item = proposed(
            tx,
            "room",
            json!({"title": "A", "room_id": id("watercooler"), "multiple": true, "options": [
                {"id": "z", "label": "Apples"}, {"id": "b", "label": "Bread"}, {"id": "c", "label": "Corn"}]}),
        )?;
        // Labels come out in the item's order.
        let (closed, message) = committed(act(tx, &item, "k1", &answer(1, &["c", "z"], None))?);
        assert_eq!(closed.answer_option_ids, ["z", "c"]);
        let message = Message::find(tx.conn(), message.unwrap())?;
        assert_eq!((message.room_id, message.thread_id), (id("watercooler"), None));
        assert_eq!(message.markdown_source.as_deref(), Some("- Apples\n- Corn"));

        assert!(Room::find_direct_for(tx.conn(), &[id("bender"), id("david")])?.is_none());
        let item = proposed(tx, "dm", json!({"title": "B"}))?;
        let (_, message) = committed(act(tx, &item, "k2", &answer(1, &[], Some("Fine")))?);
        let message = Message::find(tx.conn(), message.unwrap())?;
        let dm = Room::find_direct_for(tx.conn(), &[id("bender"), id("david")])?.unwrap();
        assert_eq!((message.room_id, message.thread_id), (dm.id, None));
        Ok(())
    });
}

#[test]
fn a_lost_destination_fails_instead_of_moving_the_answer() {
    let t = personal();
    t.write(|tx| {
        let root = post(tx, "david", "watercooler", "Root")?;
        let locked = post(tx, "david", "watercooler", "Locked")?;
        let private = post(tx, "jason", "watercooler", "Private")?;
        let hidden = proposed(
            tx,
            "hidden",
            json!({"title": "Hidden", "anchor_id": private.id}),
        )?;
        tx.conn()
            .execute("UPDATE users SET role=0 WHERE id=?", [id("david")])?;
        thread_on(tx, &private, ThreadVisibility::Private)?;

        let parent = post(tx, "david", "watercooler", "Private thread")?;
        let original = thread_on(tx, &parent, ThreadVisibility::Private)?;
        original.add_access_member(tx, id("david"), id("bender"))?;
        let deleted = proposed(
            tx,
            "deleted",
            json!({"title": "Private", "anchor_id": parent.id}),
        )?;
        assert_eq!(deleted.anchor_thread_id, Some(original.id));
        original.destroy(tx)?;

        let anchored = proposed(tx, "gone", json!({"title": "A", "anchor_id": root.id}))?;
        let stuck = proposed(tx, "locked", json!({"title": "B", "anchor_id": locked.id}))?;
        let left = proposed(
            tx,
            "left",
            json!({"title": "C", "room_id": id("designers")}),
        )?;
        root.destroy_with_conversation(tx)?;
        let thread = thread_on(tx, &locked, ThreadVisibility::Public)?;
        tx.conn().execute(
            "UPDATE channel_threads SET locked_at=? WHERE id=?",
            params![tx.now(), thread.id],
        )?;
        tx.conn().execute(
            "DELETE FROM memberships WHERE room_id=? AND user_id=?",
            [id("designers"), id("david")],
        )?;
        let before = count(tx, "messages")?;
        let unavailable = "The place this answer goes to is no longer available";
        for (item, why) in [
            (&anchored, unavailable),
            (&left, unavailable),
            (&hidden, unavailable),
            (&deleted, unavailable),
            (&stuck, "This thread is locked"),
        ] {
            let outcome = act(tx, item, &item.stable_key, &answer(1, &[], Some("Yes")))?;
            assert_eq!(conflict(outcome), why);
            let now = TaskItem::find_owned(tx.conn(), item.owner_id, item.id)?;
            assert_eq!((now.state, now.version), (TaskState::Open, 1));
        }
        assert_eq!(count(tx, "messages")?, before);
        assert_eq!(count(tx, "task_receipts")?, 0);
        assert!(Room::find_direct_for(tx.conn(), &[id("bender"), id("david")])?.is_none());

        assert!(ChannelThread::find_by_parent_message(tx.conn(), parent.id)?.is_none());

        // Even an edit on the same anchor cannot redirect an answer to a public replacement.
        thread_on(tx, &parent, ThreadVisibility::Public)?;
        let edited = proposed(
            tx,
            "deleted",
            json!({"title": "Still private", "anchor_id": parent.id, "base_version": 1}),
        )?;
        assert_eq!(edited.anchor_thread_id, Some(original.id));
        assert!(edited.place(tx.conn())?.is_none());

        // A private thread on the anchor that the agent can't see is no place to propose.
        assert_eq!(
            status(tx, "p", json!({"title": "D", "anchor_id": private.id}))?,
            404
        );
        Ok(())
    });
}

#[test]
fn an_answer_the_room_refuses_leaves_no_trace() {
    let t = workspace();
    let (item, before) = t.write(|tx| {
        // Jason isn't an administrator here, and the channel takes posts from administrators only.
        tx.conn()
            .execute("UPDATE users SET role=0 WHERE id=?", [id("jason")])?;
        let root = post(tx, "david", "watercooler", "Root")?;
        let item = proposed(
            tx,
            "a",
            json!({"title": "A", "target_user_id": id("jason"), "anchor_id": root.id}),
        )?;
        Room::find(tx.conn(), id("watercooler"))?
            .update_posting_mode(tx, PostingMode::AdminOnly)?;
        let before = (count(tx, "messages")?, count(tx, "channel_threads")?);
        Ok((item, before))
    });
    let refused = item.clone();
    let error = t
        .try_write(move |tx| act(tx, &refused, "k", &answer(1, &[], Some("Yes"))))
        .unwrap_err();
    assert!(matches!(error, Error::PostingRestricted(_)), "{error:?}");
    t.write(move |tx| {
        let after = (count(tx, "messages")?, count(tx, "channel_threads")?);
        assert_eq!(after, before);
        assert_eq!(count(tx, "task_receipts")?, 0);
        let now = TaskItem::find_owned(tx.conn(), item.owner_id, item.id)?;
        assert_eq!((now.state, now.version), (TaskState::Open, 1));
        Ok(())
    });
}

#[test]
fn an_idempotency_key_names_one_action() {
    let t = personal();
    t.write(|tx| {
        let item = proposed(
            tx,
            "a",
            json!({"title": "A", "options": [{"id": "y", "label": "Yes"}]}),
        )?;
        let yes = answer(1, &["y"], None);
        let (closed, message) = committed(act(tx, &item, "k", &yes)?);
        let sent = count(tx, "messages")?;
        // The agent's later edit doesn't change what the first request was answered with.
        proposed(tx, "a", json!({"title": "Edited", "base_version": 2}))?;
        let (replayed, again) = committed(act(tx, &item, "k", &yes)?);
        assert_eq!((&replayed, again), (&closed, message));

        let different = answer(1, &["y"], Some("More"));
        assert!(conflict(act(tx, &item, "k", &different)?).contains("Idempotency-Key"));
        let competing = act(tx, &item, "other", &yes)?;
        assert_eq!(conflict(competing), "This task has changed");
        let late = act(tx, &item, "late", &answer(3, &["y"], None))?;
        assert_eq!(conflict(late), "This task is already closed");
        assert_eq!(count(tx, "messages")?, sent);
        assert_eq!(count(tx, "task_receipts")?, 1);
        Ok(())
    });
}

#[test]
fn done_dismiss_and_restore_send_nothing() {
    let t = personal();
    let item = t.write(|tx| proposed(tx, "a", json!({"title": "A", "notify": false})));
    t.sink.take();
    t.write(move |tx| {
        let sent = count(tx, "messages")?;
        let mut version = 1;
        for (kind, reason) in [
            (ActionKind::Done, "done"),
            (ActionKind::Dismiss, "dismissed"),
        ] {
            let (closed, message) = committed(act(tx, &item, reason, &action(kind, version))?);
            assert_eq!(closed.closure_reason.unwrap().name(), reason);
            assert!(closed.closed_at.is_some() && !closed.unread && message.is_none());
            let restore = action(ActionKind::Restore, version + 1);
            let (open, _) = committed(act(tx, &item, &format!("re{reason}"), &restore)?);
            assert_eq!((open.state, open.version), (TaskState::Open, version + 2));
            assert!(open.closed_at.is_none() && open.closure_reason.is_none() && !open.unread);
            let again = act(
                tx,
                &item,
                "again",
                &action(ActionKind::Restore, version + 2),
            )?;
            assert_eq!(conflict(again), "This task is already open");
            version += 2;
        }
        assert_eq!(count(tx, "messages")?, sent);
        assert_eq!(count(tx, "task_notices")?, 0);
        Ok(())
    });
    assert!(notice_jobs(&t).is_empty());
    assert!(changes(&t) > 0);
}

#[test]
fn an_answer_chooses_among_the_options_or_says_something() {
    let t = personal();
    t.write(|tx| {
        let options = json!([{"id": "y", "label": "Yes"}, {"id": "n", "label": "No"}]);
        let item = proposed(tx, "a", json!({"title": "A", "options": options}))?;
        for (attempt, why) in [
            (answer(1, &["y", "n"], None), "only one option"),
            (answer(1, &["z"], None), "unknown option"),
            (answer(1, &[], Some("  \n")), "can't be blank"),
        ] {
            let message = invalid(act(tx, &item, "k", &attempt)?);
            assert!(message.contains(why), "{message}");
        }
        assert_eq!(count(tx, "task_receipts")?, 0);
        Ok(())
    });
}

#[test]
fn a_label_never_mentions_anyone_in_the_owners_name() {
    let t = personal();
    t.write(|tx| {
        let label = "[**Ask**](https://example.com) @everyone @[David]";
        let item = proposed(
            tx,
            "a",
            json!({"title": "A", "room_id": id("watercooler"), "options": [{"id": "y", "label": label}]}),
        )?;
        let (_, message) = committed(act(tx, &item, "k", &answer(1, &["y"], Some("**Now** @channel")))?);
        let message = Message::find(tx.conn(), message.unwrap())?;
        use campfire_richtext::markdown::{self, GroupMention, IconCatalog};
        let source = message.markdown_source.as_deref().unwrap();
        let html = markdown::render(source, &|_: &str| None, &IconCatalog::default()).unwrap();
        assert!(html.contains(label), "{html}");
        assert!(html.contains("<strong>Now</strong>"), "{html}");
        assert_eq!(markdown::group_mentions(source).unwrap(), [GroupMention::Channel]);

        let prose = "Ship v2.1 (canary).";
        let plain = proposed(
            tx,
            "plain",
            json!({"title": "Plain", "room_id": id("watercooler"), "options": [{"id": "s", "label": prose}]}),
        )?;
        let (_, plain_message) = committed(act(tx, &plain, "k2", &answer(1, &["s"], None))?);
        let plain_message = Message::find(tx.conn(), plain_message.unwrap())?;
        assert_eq!(plain_message.markdown_source.as_deref(), Some(prose));
        Ok(())
    });
}

#[test]
fn an_inbox_is_its_owners_alone() {
    let t = workspace();
    t.write(|tx| {
        let item = proposed(
            tx,
            "a",
            json!({"title": "A", "target_user_id": id("kevin"), "room_id": id("designers")}),
        )?;
        // David is an administrator, and owns the agent.
        for other in ["david", "jason"] {
            let other = id(other);
            let conn = tx.conn();
            assert!(
                TaskItem::list(conn, other, TaskState::Open, TaskSort::Manual, false)?.is_empty()
            );
            assert_eq!(TaskItem::counts(conn, other)?.open, 0);
            let missing = |error| matches!(error, Error::RecordNotFound(_));
            assert!(missing(
                TaskItem::find_owned(conn, other, item.id).unwrap_err()
            ));
            let done = action(ActionKind::Done, 1);
            assert!(missing(
                TaskItem::act(tx, other, item.id, "k", &done).unwrap_err()
            ));
            let moved = TaskItem::move_to(tx, other, item.id, 1, TaskPosition::End);
            assert!(missing(moved.unwrap_err()));
            TaskItem::mark_read(tx, other, &[item.id])?;
        }
        let kept = TaskItem::find_owned(tx.conn(), id("kevin"), item.id)?;
        assert_eq!(kept, item);
        Ok(())
    });
}

#[test]
fn moving_revises_the_order_and_no_item() {
    let t = personal();
    t.write(|tx| {
        let david = id("david");
        let mut ids = Vec::new();
        for key in ["a", "b", "c", "d"] {
            ids.push(proposed(tx, key, json!({"title": key}))?.id);
        }
        let titles = |tx: &Tx<'_>, sort, descending| {
            let items = TaskItem::list(tx.conn(), david, TaskState::Open, sort, descending)?;
            Ok::<_, Error>(items.into_iter().map(|item| item.title).collect::<String>())
        };
        for (step, (moved, position, order)) in [
            (3, TaskPosition::Before(ids[0]), "dabc"),
            (0, TaskPosition::After(ids[2]), "dbca"),
            (3, TaskPosition::End, "bcad"),
            (1, TaskPosition::Before(ids[1]), "bcad"),
            (2, TaskPosition::After(ids[3]), "badc"),
        ]
        .into_iter()
        .enumerate()
        {
            let version = step as i64 + 1;
            let stale = TaskItem::move_to(tx, david, ids[moved], version + 1, position)?;
            assert_eq!(stale, None);
            let next = TaskItem::move_to(tx, david, ids[moved], version, position)?;
            assert_eq!(next, Some(version + 1));
            assert_eq!(titles(tx, TaskSort::Manual, false)?, order);
        }
        assert_eq!(titles(tx, TaskSort::Manual, true)?, "cdab");
        let items = TaskItem::list(tx.conn(), david, TaskState::Open, TaskSort::Latest, true)?;
        assert!(items.iter().all(|item| item.version == 1));
        Ok(())
    });
}

#[test]
fn lists_sort_by_channel_and_agent() {
    let t = personal();
    t.write(|tx| {
        for (key, more) in [
            ("dm", json!({})),
            ("talk", json!({"room_id": id("watercooler")})),
            ("design", json!({"room_id": id("designers")})),
        ] {
            let mut request = json!({"title": key});
            request
                .as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            proposed(tx, key, request)?;
        }
        let order = |tx: &Tx<'_>, sort, descending| {
            let items = TaskItem::list(tx.conn(), id("david"), TaskState::Open, sort, descending)?;
            Ok::<_, Error>(
                items
                    .into_iter()
                    .map(|i| i.title)
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        };
        assert_eq!(order(tx, TaskSort::Channel, false)?, "talk design dm");
        assert_eq!(order(tx, TaskSort::Channel, true)?, "design talk dm");
        assert_eq!(order(tx, TaskSort::Agent, false)?, "dm talk design");
        Ok(())
    });
}

#[test]
fn seeing_an_item_only_clears_its_unread_mark() {
    let t = personal();
    let item = t.write(|tx| proposed(tx, "a", json!({"title": "A"})));
    t.sink.take();
    t.write(move |tx| {
        let david = id("david");
        assert_eq!(TaskItem::counts(tx.conn(), david)?.unread, 1);
        TaskItem::mark_read(tx, david, &[item.id, 0])?;
        TaskItem::mark_read(tx, david, &[item.id])?;
        let seen = TaskItem::find_owned(tx.conn(), david, item.id)?;
        assert_eq!(
            seen,
            TaskItem {
                unread: false,
                ..item
            }
        );
        let counts = TaskItem::counts(tx.conn(), david)?;
        assert_eq!((counts.unread, counts.open, counts.archived), (0, 1, 0));
        Ok(())
    });
    assert_eq!(changes(&t), 1);
}

#[test]
fn sources_are_readable_only_where_the_viewer_can_read() {
    let t = personal();
    t.write(|tx| {
        let david = id("david");
        let kept = post(tx, "jason", "watercooler", "Kept")?;
        let gone = post(tx, "david", "watercooler", "Gone")?;
        let elsewhere = post(tx, "jason", "designers", "Elsewhere")?;
        let cited = [kept.id, gone.id, elsewhere.id];
        let item = proposed(tx, "a", json!({"title": "A", "sources": cited}))?;
        let readable = |tx: &Tx<'_>| {
            let found = TaskItem::readable_sources(tx.conn(), david, std::slice::from_ref(&item))?;
            let mut ids: Vec<_> = found.into_keys().collect();
            ids.sort_unstable();
            Ok::<_, Error>(ids)
        };
        assert_eq!(readable(tx)?, cited);
        gone.destroy_with_conversation(tx)?;
        assert_eq!(readable(tx)?, [kept.id, elsewhere.id]);
        tx.conn().execute(
            "DELETE FROM memberships WHERE room_id=? AND user_id=?",
            [id("designers"), david],
        )?;
        assert_eq!(readable(tx)?, [kept.id]);
        UserBlock::set(tx, david, id("jason"), true)?;
        assert!(readable(tx)?.is_empty());

        // The item still says what it cited, and an edit may keep citing it.
        let edited = proposed(
            tx,
            "a",
            json!({"title": "B", "sources": cited, "base_version": 1}),
        )?;
        assert_eq!(edited.sources, cited);
        Ok(())
    });
}

#[test]
fn a_burst_of_changes_sends_one_dm() {
    let t = personal();
    t.write(|tx| {
        proposed(tx, "a", json!({"title": "First"}))?;
        proposed(tx, "quiet", json!({"title": "Quiet", "notify": false}))?;
        Ok(())
    });
    t.travel(3);
    t.write(|tx| {
        proposed(tx, "b", json!({"title": "Second"}))?;
        proposed(tx, "a", json!({"title": "First, again", "base_version": 1}))?;
        proposed(tx, "a", json!({"title": "First, again"}))?;
        Ok(())
    });
    let jobs = notice_jobs(&t);
    assert_eq!(jobs.len(), 1, "one job for the burst");
    let notice = jobs[0];
    let left = t.write(move |tx| notice::deliver(tx, notice));
    assert_eq!(left, Some(std::time::Duration::from_secs(2)));

    t.travel(2);
    t.write(move |tx| {
        let sent = count(tx, "messages")?;
        assert_eq!(notice::deliver(tx, notice)?, None);
        assert_eq!(
            notice::deliver(tx, notice)?,
            None,
            "a second run sends nothing"
        );
        assert_eq!(count(tx, "messages")?, sent + 1);
        let dm = Room::find_direct_for(tx.conn(), &[id("bender"), id("david")])?.unwrap();
        let (creator, text): (i64, String) = tx.conn().query_row(
            "SELECT creator_id,markdown_source FROM messages WHERE room_id=?",
            [dm.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(creator, id("bender"));
        assert_eq!(text, "- New task: Second\n- New task: First, again");
        // The next change starts another.
        proposed(tx, "c", json!({"title": "Third"}))?;
        assert_eq!(count(tx, "task_notices")?, 1);
        Ok(())
    });
    assert_eq!(notice_jobs(&t).len(), 2);
}

#[test]
fn a_notice_is_dropped_when_it_no_longer_applies() {
    type Change = fn(&mut Tx<'_>, &TaskItem) -> Result<()>;
    let changes: [(&str, Change); 4] = [
        ("paused", |tx, _| {
            tx.conn().execute(
                "UPDATE agents SET paused_at='2026-01-01 00:00:00' WHERE id=?",
                [id(AGENT)],
            )?;
            Ok(())
        }),
        ("suspended", |tx, _| {
            tx.conn().execute(
                "UPDATE agents SET suspended_at='2026-01-01 00:00:00' WHERE id=?",
                [id(AGENT)],
            )?;
            Ok(())
        }),
        ("inactive owner", |tx, _| {
            tx.conn()
                .execute("UPDATE users SET status=1 WHERE id=?", [id("david")])?;
            Ok(())
        }),
        ("handled then edited", |tx, item| {
            act(tx, item, "k", &action(ActionKind::Done, 1))?;
            proposed(tx, "a", json!({"title": "B", "base_version": 2})).map(drop)
        }),
    ];
    for (why, change) in changes {
        let t = personal();
        t.write(move |tx| {
            let item = proposed(tx, "a", json!({"title": "A"}))?;
            change(tx, &item)
        });
        let notice = notice_jobs(&t)[0];
        t.travel(5);
        t.write(move |tx| {
            let sent = count(tx, "messages")?;
            assert_eq!(notice::deliver(tx, notice)?, None);
            assert_eq!(count(tx, "messages")?, sent, "{why}");
            assert_eq!(count(tx, "task_notices")?, 0, "{why}");
            Ok(())
        });
    }
}

#[test]
fn a_stranded_notice_gets_another_job() {
    let t = personal();
    t.write(|tx| proposed(tx, "a", json!({"title": "A"})).map(drop));
    t.travel(60);
    t.write(|tx| proposed(tx, "b", json!({"title": "B"})).map(drop));
    let jobs = notice_jobs(&t);
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0], jobs[1]);
}

#[test]
fn an_agent_sees_its_own_items_for_its_present_owner() {
    let t = personal();
    t.write(|tx| {
        let item = proposed(tx, "a", json!({"title": "A"}))?;
        proposed(tx, "b", json!({"title": "B"}))?;
        act(tx, &item, "k", &answer(1, &[], Some("Fine")))?;
        let titles = |tx: &Tx<'_>, state| {
            let listed = proposal::list(tx.conn(), id(AGENT), state)?
                .payload
                .unwrap();
            let tasks = listed["tasks"].as_array().unwrap().clone();
            Ok::<_, Error>(
                tasks
                    .iter()
                    .map(|task| task["title"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(titles(tx, Some("open"))?, ["B"]);
        assert_eq!(titles(tx, Some("closed"))?, ["A"]);
        assert_eq!(titles(tx, None)?.len(), 2);
        assert_eq!(
            proposal::list(tx.conn(), id(AGENT), Some("done"))?.status,
            422
        );
        let shown = proposal::show(tx.conn(), id(AGENT), item.id)?
            .payload
            .unwrap();
        assert_eq!(shown["answer"]["body"], "Fine");
        assert!(shown.get("unread").is_none());
        let mut message =
            Message::find(tx.conn(), shown["answer"]["message_id"].as_i64().unwrap())?;
        message.edit(
            tx,
            crate::MessageChanges {
                markdown_source: Some("Actually, wait".into()),
                ..Default::default()
            },
        )?;
        let edited = proposal::show(tx.conn(), id(AGENT), item.id)?
            .payload
            .unwrap();
        assert_eq!(edited["answer"]["body"], "Actually, wait");
        message.destroy(tx)?;
        let shown = proposal::show(tx.conn(), id(AGENT), item.id)?
            .payload
            .unwrap();
        let listed = proposal::list(tx.conn(), id(AGENT), Some("closed"))?
            .payload
            .unwrap();
        let retry = put(tx, "a", json!({"title": "A"}))?.payload.unwrap();
        for task in [&shown, &listed["tasks"][0], &retry] {
            assert_eq!(
                task["answer"],
                json!({"message_id": null, "body": null, "option_ids": []})
            );
        }
        assert_eq!(proposal::show(tx.conn(), 0, item.id)?.status, 404);

        tx.conn().execute(
            "UPDATE agents SET owner_id=? WHERE id=?",
            [id("jason"), id(AGENT)],
        )?;
        assert!(titles(tx, None)?.is_empty());
        assert_eq!(proposal::show(tx.conn(), id(AGENT), item.id)?.status, 404);
        Ok(())
    });
}

#[test]
fn agent_answer_body_preserves_option_replies_and_gates_edits() {
    let t = personal();
    t.write(|tx| {
        let with_options = proposed(
            tx,
            "opts",
            json!({
                "title": "Priority",
                "room_id": id("watercooler"),
                "options": [{"id": "low", "label": "Low priority (now?)"}],
            }),
        )?;
        let (_, opt_msg_id) = committed(act(
            tx,
            &with_options,
            "k-opts",
            &answer(1, &["low"], Some("For now.")),
        )?);
        let shown_opts = proposal::show(tx.conn(), id(AGENT), with_options.id)?
            .payload
            .unwrap();
        assert_eq!(
            shown_opts["answer"],
            json!({"option_ids": ["low"], "body": "For now.", "message_id": opt_msg_id})
        );

        let option_only = proposed(
            tx,
            "opt-only",
            json!({
                "title": "Only choice",
                "room_id": id("watercooler"),
                "options": [{"id": "low", "label": "Low priority (now?)"}],
            }),
        )?;
        let (_, only_msg_id) =
            committed(act(tx, &option_only, "k-only", &answer(1, &["low"], None))?);
        let shown_only = proposal::show(tx.conn(), id(AGENT), option_only.id)?
            .payload
            .unwrap();
        assert_eq!(
            shown_only["answer"],
            json!({"option_ids": ["low"], "body": null, "message_id": only_msg_id})
        );

        // Edited messages appear while readable; revoking read access falls back to stored body;
        // soft-deleting the room hides both message_id and body.
        let mut opt_msg = Message::find(tx.conn(), opt_msg_id.unwrap())?;
        opt_msg.edit(
            tx,
            crate::MessageChanges {
                markdown_source: Some("Revised in room".into()),
                ..Default::default()
            },
        )?;
        let edited_readable = proposal::show(tx.conn(), id(AGENT), with_options.id)?
            .payload
            .unwrap();
        assert_eq!(edited_readable["answer"]["body"], "Revised in room");
        Room::find(tx.conn(), id("watercooler"))?.revoke_from(tx, &[id("bender")])?;
        let edited_revoked = proposal::show(tx.conn(), id(AGENT), with_options.id)?
            .payload
            .unwrap();
        assert_eq!(edited_revoked["answer"]["body"], "For now.");
        tx.conn().execute(
            "UPDATE rooms SET deleted_at=? WHERE id=?",
            rusqlite::params![tx.now(), id("watercooler")],
        )?;
        let soft_deleted = proposal::show(tx.conn(), id(AGENT), with_options.id)?
            .payload
            .unwrap();
        assert_eq!(
            soft_deleted["answer"],
            json!({"option_ids": ["low"], "body": null, "message_id": null})
        );
        Ok(())
    });
}
