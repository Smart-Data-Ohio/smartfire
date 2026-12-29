use super::*;
use crate::models::summary::{
    CancelSummaryOutcome, CreateSummaryInput, CreateSummaryOutcome, MAX_SOURCE_BYTES,
    SubmitResultOutcome, SummaryRequest, SummaryScope, SummaryStatus, ThreadSummariesChanged,
    UserSummaryPreference, eligible_agents, live_sources_for_request, validate_idempotency_key,
    validate_workspace_default_agent,
};
use crate::{
    Agent, AgentGrant, AgentKind, ChannelThread, Message, NewAgent, NewChannelThread, NewGrant,
    NewMessage, NewUser, Role, Room, User,
};

fn create_workspace_agent(t: &TestDb, name: &str, room_id: i64) -> (User, Agent) {
    let name = name.to_owned();
    t.write(move |tx| {
        let bot = User::create_with_open_room_grant(
            tx,
            NewUser {
                name,
                role: Role::Bot,
                ..Default::default()
            },
            false,
        )?;
        let agent = Agent::create(
            tx,
            NewAgent {
                user_id: bot.id,
                owner_id: Some(id("david")),
                kind: AgentKind::Workspace,
                ..Default::default()
            },
        )?;
        Room::find(tx.conn(), room_id)?.grant_to(tx, &[bot.id])?;
        for (cap, room_id) in [("read_messages", None), ("post_messages", Some(room_id))] {
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: agent.id,
                    room_id,
                    capability: cap.into(),
                    granted_by_id: id("david"),
                    ..Default::default()
                },
            )?;
        }
        Ok((bot, agent))
    })
}

fn create_personal_agent(t: &TestDb, owner_id: i64, name: &str, room_id: i64) -> (User, Agent) {
    let name = name.to_owned();
    t.write(move |tx| {
        let bot = User::create_with_open_room_grant(
            tx,
            NewUser {
                name,
                role: Role::Bot,
                ..Default::default()
            },
            false,
        )?;
        let agent = Agent::create(
            tx,
            NewAgent {
                user_id: bot.id,
                owner_id: Some(owner_id),
                kind: AgentKind::Personal,
                ..Default::default()
            },
        )?;
        Room::find(tx.conn(), room_id)?.grant_to(tx, &[bot.id])?;
        for cap in ["read_messages", "post_messages"] {
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: agent.id,
                    room_id: Some(room_id),
                    capability: cap.into(),
                    granted_by_id: owner_id,
                    ..Default::default()
                },
            )?;
        }
        Ok((bot, agent))
    })
}

fn seed_thread(t: &TestDb, room_id: i64, author_id: i64) -> (Message, ChannelThread, Message) {
    t.write(move |tx| {
        let root = Message::create(
            tx,
            NewMessage {
                room_id,
                creator_id: author_id,
                markdown_source: Some("Root topic".into()),
                ..Default::default()
            },
        )?;
        let mut thread = ChannelThread::create(
            tx,
            NewChannelThread {
                room_id,
                creator_id: author_id,
                parent_message_id: Some(root.id),
                name: Some("Summary test thread".into()),
                ..Default::default()
            },
        )?;
        let reply = thread.post_message(
            tx,
            author_id,
            NewMessage {
                room_id,
                creator_id: author_id,
                thread_id: Some(thread.id),
                markdown_source: Some("First reply".into()),
                ..Default::default()
            },
        )?;
        Ok((root, thread, reply))
    })
}

fn set_workspace_default(t: &TestDb, agent_id: i64) {
    t.write(move |tx| {
        let mut account = crate::Account::first_in(tx)?;
        account.update(
            tx,
            None,
            None,
            Some(&[("default_summary_agent_id", &agent_id.to_string())]),
        )?;
        Ok(())
    });
}

fn request_thread_summary(
    t: &TestDb,
    thread: &ChannelThread,
    requester_id: i64,
) -> CreateSummaryOutcome {
    let (room_id, thread_id) = (thread.room_id, thread.id);
    t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id,
                requester_id,
                scope: SummaryScope::Thread,
                message_ids: Vec::new(),
                through_message_id: None,
                refresh: true,
                idempotency_key: None,
                scope_key_override: None,
                instructions_override: None,
            },
        )
    })
}

fn requested(outcome: CreateSummaryOutcome) -> SummaryRequest {
    match outcome {
        CreateSummaryOutcome::Created(req) => req,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn submit(t: &TestDb, req: &SummaryRequest, body: &'static str) -> SubmitResultOutcome {
    let (id, agent_id) = (req.id, req.agent_id);
    t.write(move |tx| SummaryRequest::submit_result(tx, id, agent_id, Some(body), None, None))
}

fn reply_in(t: &TestDb, thread: &ChannelThread, creator_id: i64, text: &'static str) -> Message {
    let (room_id, thread_id) = (thread.room_id, thread.id);
    t.write(move |tx| {
        ChannelThread::find(tx.conn(), thread_id)?.post_message(
            tx,
            creator_id,
            NewMessage {
                room_id,
                creator_id,
                markdown_source: Some(text.into()),
                ..Default::default()
            },
        )
    })
}

fn edit(t: &TestDb, message_id: i64, text: &'static str) {
    t.write(move |tx| {
        Message::find(tx.conn(), message_id)?.update(
            tx,
            crate::MessageChanges {
                markdown_source: Some(text.into()),
                ..Default::default()
            },
        )
    });
}

/// How often the thread's panes were told to read their summaries again, after `seen` events.
fn summary_broadcasts(t: &TestDb, seen: usize) -> usize {
    t.events()
        .iter()
        .skip(seen)
        .filter(|event| {
            matches!(event, crate::Event::Broadcast(request)
                if request.kind == <ThreadSummariesChanged as crate::events::Broadcast>::KIND)
        })
        .count()
}

#[test]
fn new_replies_leave_a_summary_current_and_covered_changes_invalidate_it() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");
    create_personal_agent(&t, david, "DavidHelper", room_id);
    let (root, thread, reply) = seed_thread(&t, room_id, david);

    let req = requested(request_thread_summary(&t, &thread, david));
    assert_eq!(req.source_ids, vec![root.id, reply.id]);
    assert_eq!(req.through_message_id, Some(reply.id));

    // A reply posted while the agent works stays out of its snapshot and doesn't refuse its result.
    let seen = t.events().len();
    let later = reply_in(&t, &thread, david, "Posted meanwhile");
    assert_eq!(summary_broadcasts(&t, seen), 1);
    t.read(|conn| {
        let live = live_sources_for_request(conn, t.db.env().rich_text.as_ref(), &req)?.unwrap();
        assert_eq!(live.root.unwrap().id, root.id);
        let ids: Vec<i64> = live.sources.iter().map(|source| source.id).collect();
        assert_eq!(ids, vec![reply.id]);
        Ok(())
    });
    assert!(matches!(
        submit(&t, &req, "Covers one reply"),
        SubmitResultOutcome::Completed(_)
    ));
    let entry = |t: &TestDb| {
        let mut entries =
            t.read(|conn| SummaryRequest::list_shared_for_thread(conn, thread.id, t.now()));
        assert_eq!(entries.len(), 1);
        entries.remove(0)
    };
    let shared = entry(&t);
    assert_eq!(shared.latest_effective_status, SummaryStatus::Ready);
    assert_eq!(
        shared.ready.unwrap().body.as_deref(),
        Some("Covers one reply")
    );
    assert_eq!(shared.newer_count, 1);

    // Editing a reply it doesn't cover changes nothing; the root and covered replies do.
    let seen = t.events().len();
    edit(&t, later.id, "Edited meanwhile");
    assert_eq!(summary_broadcasts(&t, seen), 1);
    assert!(entry(&t).ready.is_some());
    edit(&t, root.id, "Different topic");
    let shared = entry(&t);
    assert_eq!(shared.latest_effective_status, SummaryStatus::Invalidated);
    assert!(shared.ready.is_none());

    let pending = requested(request_thread_summary(&t, &thread, david));
    let seen = t.events().len();
    t.write(move |tx| Message::find(tx.conn(), later.id)?.destroy(tx));
    assert_eq!(summary_broadcasts(&t, seen), 1);
    assert_eq!(
        submit(&t, &pending, "Too late"),
        SubmitResultOutcome::Invalidated
    );

    // A thread with no replies is covered through its root.
    let bare = t.write(move |tx| {
        let root = Message::create(
            tx,
            NewMessage {
                room_id,
                creator_id: david,
                markdown_source: Some("Lonely root".into()),
                ..Default::default()
            },
        )?;
        ChannelThread::create(
            tx,
            NewChannelThread {
                room_id,
                creator_id: david,
                parent_message_id: Some(root.id),
                name: Some("No replies".into()),
                ..Default::default()
            },
        )
    });
    let req = requested(request_thread_summary(&t, &bare, david));
    assert_eq!(req.through_message_id, bare.parent_message_id);
}

#[test]
fn an_older_summary_that_still_holds_outlives_an_invalidated_one() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");
    create_personal_agent(&t, david, "DavidHelper", room_id);
    let (_root, thread, _reply) = seed_thread(&t, room_id, david);

    let first = requested(request_thread_summary(&t, &thread, david));
    submit(&t, &first, "First");
    let later = reply_in(&t, &thread, david, "Second reply");
    let second = requested(request_thread_summary(&t, &thread, david));
    submit(&t, &second, "Second");
    edit(&t, later.id, "Second reply, edited");

    let entries = t.read(|conn| SummaryRequest::list_shared_for_thread(conn, thread.id, t.now()));
    assert_eq!(
        entries[0].latest_effective_status,
        SummaryStatus::Invalidated
    );
    assert_eq!(entries[0].ready.as_ref().unwrap().id, first.id);
    assert_eq!(entries[0].newer_count, 1);
}

#[test]
fn expired_and_revoked_requests_are_refused() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");
    let (_bot, agent) = create_personal_agent(&t, david, "DavidHelper", room_id);
    let (_root, thread, _reply) = seed_thread(&t, room_id, david);

    let expired = requested(request_thread_summary(&t, &thread, david));
    t.travel(crate::models::summary::REQUEST_TTL_SECS + 1);
    assert_eq!(submit(&t, &expired, "Late"), SubmitResultOutcome::Expired);
    let entries = t.read(|conn| SummaryRequest::list_shared_for_thread(conn, thread.id, t.now()));
    assert_eq!(entries[0].latest_effective_status, SummaryStatus::Expired);

    let revoked = requested(request_thread_summary(&t, &thread, david));
    t.write(move |tx| {
        tx.conn().execute(
            "UPDATE agent_grants SET revoked_at = ?1 WHERE agent_id = ?2",
            rusqlite::params![tx.now(), agent.id],
        )?;
        Ok(())
    });
    assert_eq!(
        submit(&t, &revoked, "No access"),
        SubmitResultOutcome::NotFound
    );
}

#[test]
fn a_workspace_default_must_be_able_to_read_the_request_dm() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");
    let (_bot, agent) = create_workspace_agent(&t, "Summarizer", room_id);
    set_workspace_default(&t, agent.id);
    let candidates = |t: &TestDb| {
        t.read(|conn| eligible_agents(conn, david, Some(room_id), None))
            .len()
    };
    assert_eq!(candidates(&t), 1);
    assert_eq!(
        t.read(|conn| Ok(validate_workspace_default_agent(conn, agent.id))),
        Ok(())
    );
    // Reading a room's messages takes being in it.
    assert!(
        t.read(|conn| eligible_agents(conn, david, Some(id("pets")), None))
            .is_empty()
    );

    t.write(move |tx| {
        tx.conn().execute(
            "UPDATE agent_grants SET room_id = ?1 WHERE agent_id = ?2 AND room_id IS NULL",
            [room_id, agent.id],
        )?;
        Ok(())
    });
    assert_eq!(candidates(&t), 0);
    assert!(
        t.read(|conn| Ok(validate_workspace_default_agent(conn, agent.id)))
            .is_err()
    );
}

#[test]
fn summary_idempotency_cache_and_source_invalidation() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");
    let jz = id("jz");
    t.write(move |tx| {
        Room::find(tx.conn(), room_id)?.grant_to(tx, &[jz])?;
        Ok(())
    });
    let (_bot, agent) = create_workspace_agent(&t, "Summarizer", room_id);
    set_workspace_default(&t, agent.id);
    let (_root, thread, reply) = seed_thread(&t, room_id, david);

    assert!(validate_idempotency_key("req-1").is_ok());
    assert!(validate_idempotency_key("bad\nkey").is_err());

    let created = t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id: thread.id,
                requester_id: david,
                scope: SummaryScope::Thread,
                message_ids: Vec::new(),
                through_message_id: None,
                refresh: false,
                idempotency_key: Some("k-1".into()),
                scope_key_override: None,
                instructions_override: None,
            },
        )
    });
    let req = match created {
        CreateSummaryOutcome::Created(req) => req,
        other => panic!("expected Created, got {other:?}"),
    };
    assert_eq!(req.status, SummaryStatus::Pending);
    assert!(req.dm_room_id.is_some());
    assert!(req.dm_message_id.is_some());

    // Same idempotency key + same payload replays.
    let replayed = t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id: thread.id,
                requester_id: david,
                scope: SummaryScope::Thread,
                message_ids: Vec::new(),
                through_message_id: None,
                refresh: false,
                idempotency_key: Some("k-1".into()),
                scope_key_override: None,
                instructions_override: None,
            },
        )
    });
    assert!(matches!(replayed, CreateSummaryOutcome::IdempotentReplay(r) if r.id == req.id));

    // Same idempotency key + different payload conflicts.
    let conflict = t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id: thread.id,
                requester_id: david,
                scope: SummaryScope::Thread,
                message_ids: Vec::new(),
                through_message_id: None,
                refresh: true,
                idempotency_key: Some("k-1".into()),
                scope_key_override: None,
                instructions_override: None,
            },
        )
    });
    assert_eq!(conflict, CreateSummaryOutcome::IdempotencyConflict);

    // Different user with same effective agent and empty prompt shares cache.
    let reused = t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id: thread.id,
                requester_id: jz,
                scope: SummaryScope::Thread,
                message_ids: Vec::new(),
                through_message_id: None,
                refresh: false,
                idempotency_key: Some("jz-1".into()),
                scope_key_override: None,
                instructions_override: None,
            },
        )
    });
    assert!(matches!(reused, CreateSummaryOutcome::Reused(r) if r.id == req.id));

    // Submit ready result and verify idempotent retry.
    let done = t.write(move |tx| {
        SummaryRequest::submit_result(
            tx,
            req.id,
            agent.id,
            Some("Concise summary"),
            Some("test-1"),
            None,
        )
    });
    assert!(matches!(done, SubmitResultOutcome::Completed(r) if r.status == SummaryStatus::Ready));

    let retry = t.write(move |tx| {
        SummaryRequest::submit_result(
            tx,
            req.id,
            agent.id,
            Some("Concise summary"),
            Some("test-1"),
            None,
        )
    });
    assert!(matches!(retry, SubmitResultOutcome::Replayed(r) if r.id == req.id));

    // Editing a covered message invalidates the ready summary on read.
    t.write(move |tx| {
        let mut msg = Message::find(tx.conn(), reply.id)?;
        msg.update(
            tx,
            crate::MessageChanges {
                markdown_source: Some("Edited reply".into()),
                ..Default::default()
            },
        )
    });
    let entries = t.read(|conn| SummaryRequest::list_shared_for_thread(conn, thread.id, t.now()));
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].latest_effective_status,
        SummaryStatus::Invalidated
    );
    assert!(entries[0].ready.is_none());
}

#[test]
fn summary_block_validation_limits_pending_cap_and_cancel() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");
    let (bot, agent) = create_personal_agent(&t, david, "DavidHelper", room_id);
    let (_root, thread, human_reply) = seed_thread(&t, room_id, david);

    let (b1, b2) = t.write(move |tx| {
        let mut thread = ChannelThread::find(tx.conn(), thread.id)?;
        let b1 = thread.post_message(
            tx,
            bot.id,
            NewMessage {
                room_id,
                creator_id: bot.id,
                thread_id: Some(thread.id),
                markdown_source: Some("Agent step 1".into()),
                ..Default::default()
            },
        )?;
        let b2 = thread.post_message(
            tx,
            bot.id,
            NewMessage {
                room_id,
                creator_id: bot.id,
                thread_id: Some(thread.id),
                markdown_source: Some("Agent step 2".into()),
                ..Default::default()
            },
        )?;
        Ok((b1, b2))
    });

    // Human message in block rejected.
    let bad_human = t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id: thread.id,
                requester_id: david,
                scope: SummaryScope::Block,
                message_ids: vec![human_reply.id],
                through_message_id: None,
                refresh: false,
                idempotency_key: Some("bh-1".into()),
                scope_key_override: None,
                instructions_override: None,
            },
        )
    });
    assert!(matches!(bad_human, CreateSummaryOutcome::Invalid(_)));

    // Valid consecutive agent block succeeds.
    let ok_block = t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id: thread.id,
                requester_id: david,
                scope: SummaryScope::Block,
                message_ids: vec![b1.id, b2.id],
                through_message_id: None,
                refresh: false,
                idempotency_key: Some("blk-1".into()),
                scope_key_override: None,
                instructions_override: None,
            },
        )
    });
    let blk_req = match ok_block {
        CreateSummaryOutcome::Created(r) => r,
        other => panic!("expected block Created, got {other:?}"),
    };
    assert_eq!(blk_req.scope_key, format!("block:{}", b1.id));

    // Only requester can cancel.
    assert_eq!(
        t.write(move |tx| SummaryRequest::cancel(tx, blk_req.id, id("jz"))),
        CancelSummaryOutcome::NotFound
    );
    assert!(matches!(
        t.write(move |tx| SummaryRequest::cancel(tx, blk_req.id, david)),
        CancelSummaryOutcome::Cancelled(_)
    ));
    // Cancel is idempotent.
    assert!(matches!(
        t.write(move |tx| SummaryRequest::cancel(tx, blk_req.id, david)),
        CancelSummaryOutcome::Cancelled(_)
    ));

    // Pending cap of 3: 4th fails unless oldest spin_off_draft can be evicted.
    let (_r2, th2, _) = seed_thread(&t, room_id, david);
    let (_r3, th3, _) = seed_thread(&t, room_id, david);
    for (idx, tid) in [thread.id, th2.id, th3.id].into_iter().enumerate() {
        let out = t.write(move |tx| {
            SummaryRequest::request(
                tx,
                CreateSummaryInput {
                    room_id,
                    thread_id: tid,
                    requester_id: david,
                    scope: if idx == 0 {
                        SummaryScope::SpinOffDraft
                    } else {
                        SummaryScope::Thread
                    },
                    message_ids: Vec::new(),
                    through_message_id: None,
                    refresh: true,
                    idempotency_key: Some(format!("cap-{idx}")),
                    scope_key_override: None,
                    instructions_override: None,
                },
            )
        });
        assert!(matches!(out, CreateSummaryOutcome::Created(_)));
    }
    let evicted = t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id: thread.id,
                requester_id: david,
                scope: SummaryScope::Thread,
                message_ids: Vec::new(),
                through_message_id: None,
                refresh: true,
                idempotency_key: Some("cap-3".into()),
                scope_key_override: None,
                instructions_override: None,
            },
        )
    });
    assert!(matches!(evicted, CreateSummaryOutcome::Created(_)));

    // 4th non-draft fails with TooManyPending.
    let denied = t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id: th2.id,
                requester_id: david,
                scope: SummaryScope::Thread,
                message_ids: Vec::new(),
                through_message_id: None,
                refresh: true,
                idempotency_key: Some("cap-4".into()),
                scope_key_override: None,
                instructions_override: None,
            },
        )
    });
    assert_eq!(denied, CreateSummaryOutcome::TooManyPending);

    // Oversized body check (> 300,000 bytes rejected with no truncation).
    let (_r_big, th_big, _) = seed_thread(&t, room_id, david);
    t.write(move |tx| {
        let mut th = ChannelThread::find(tx.conn(), th_big.id)?;
        for _ in 0..7 {
            th.post_message(
                tx,
                david,
                NewMessage {
                    room_id,
                    creator_id: david,
                    thread_id: Some(th.id),
                    markdown_source: Some("a".repeat(45_000)),
                    ..Default::default()
                },
            )?;
        }
        Ok(())
    });
    const { assert!(7 * 45_000 > MAX_SOURCE_BYTES) };
    let too_big = t.write(move |tx| {
        SummaryRequest::request(
            tx,
            CreateSummaryInput {
                room_id,
                thread_id: th_big.id,
                requester_id: david,
                scope: SummaryScope::Thread,
                message_ids: Vec::new(),
                through_message_id: None,
                refresh: true,
                idempotency_key: Some("big-1".into()),
                scope_key_override: None,
                instructions_override: None,
            },
        )
    });
    assert!(matches!(too_big, CreateSummaryOutcome::Invalid(_)));

    // Personal preference accepts own agent, rejects others.
    let saved =
        t.write(move |tx| UserSummaryPreference::save(tx, david, Some(agent.id), "Be brief"));
    assert!(saved.is_ok());
    let list = t.read(|conn| eligible_agents(conn, david, Some(room_id), Some(thread.id)));
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, agent.id);
    let other_list = t.read(|conn| eligible_agents(conn, id("jz"), Some(room_id), Some(thread.id)));
    assert!(other_list.is_empty());
}
