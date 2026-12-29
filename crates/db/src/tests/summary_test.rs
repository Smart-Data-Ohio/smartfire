use super::*;
use crate::models::summary::{
    CancelSummaryOutcome, CreateSummaryInput, CreateSummaryOutcome, MAX_SOURCE_BYTES,
    SubmitResultOutcome, SummaryRequest, SummaryScope, SummaryStatus, UserSummaryPreference,
    eligible_agents, validate_idempotency_key,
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
        for cap in ["read_messages", "post_messages"] {
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: agent.id,
                    room_id: Some(room_id),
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
    t.write(move |tx| {
        let mut account = crate::Account::first_in(tx)?;
        account.update(
            tx,
            None,
            None,
            Some(&[("default_summary_agent_id", &agent.id.to_string())]),
        )?;
        Ok(())
    });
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
    let entries = t.read(|conn| {
        SummaryRequest::list_shared_for_thread(
            conn,
            t.db.env().rich_text.as_ref(),
            thread.id,
            t.now(),
        )
    });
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
