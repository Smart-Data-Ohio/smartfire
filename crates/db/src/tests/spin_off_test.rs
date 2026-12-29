use super::*;
use crate::models::channel_thread::ThreadVisibility;
use crate::models::spin_off::{
    CROSS_CHANNEL_DEFAULT_BODY, CreateSpinOffInput, CreateSpinOffOutcome, DEFAULT_TITLE,
    RenameSpinOffOutcome, ShareToParentOutcome, SpinOffChanged, ThreadSpinOff,
    can_copy_source_content,
};
use crate::models::summary::{SubmitResultOutcome, SummaryRequest, SummaryStatus};
use crate::{
    Agent, AgentGrant, AgentKind, ChannelThread, Message, NewAgent, NewChannelThread, NewGrant,
    NewMessage, NewUser, Role, Room, RoomType, User,
};

#[test]
fn spin_off_privacy_boundaries_rename_and_delete_cleanup() {
    let t = TestDb::new();
    let david = id("david");
    let open_room = id("pets");
    let dest_open = id("watercooler");
    let closed_room = id("designers");

    let (private_msg, open_msg, dm_room) = t.write(move |tx| {
        let mut closed = Room::find(tx.conn(), closed_room)?;
        closed.room_type = RoomType::Closed;
        tx.conn().execute(
            "UPDATE rooms SET type = 'Rooms::Closed' WHERE id = ?",
            [closed_room],
        )?;
        let dm = Room::find_or_create_direct_for(tx, &[david, id("jz")], david)?;
        let private_msg = Message::create(
            tx,
            NewMessage {
                room_id: closed_room,
                creator_id: david,
                markdown_source: Some("Secret roadmap details".into()),
                ..Default::default()
            },
        )?;
        let open_msg = Message::create(
            tx,
            NewMessage {
                room_id: open_room,
                creator_id: david,
                markdown_source: Some("Public launch checklist\nDetails here".into()),
                ..Default::default()
            },
        )?;
        Ok((private_msg, open_msg, dm))
    });

    t.read(|conn| {
        let open = Room::find(conn, open_room)?;
        let dest = Room::find(conn, dest_open)?;
        let closed = Room::find(conn, closed_room)?;
        assert!(can_copy_source_content(&open, None, &open));
        assert!(can_copy_source_content(&open, None, &dest));
        assert!(!can_copy_source_content(&open, None, &dm_room));
        assert!(!can_copy_source_content(&closed, None, &dest));
        assert!(can_copy_source_content(&closed, None, &closed));
        Ok(())
    });

    // Cross-channel spin-off from closed room MUST NOT copy source text or title.
    let cross = t.write(move |tx| {
        ThreadSpinOff::create(
            tx,
            CreateSpinOffInput {
                source_message_id: private_msg.id,
                destination_room_id: dest_open,
                creator_id: david,
                creator_is_bot: false,
                title: None,
                body: None,
                client_message_id: None,
            },
        )
    });
    let (cross_spin_off, cross_msg, copied) = match cross {
        CreateSpinOffOutcome::Created {
            spin_off,
            child_message,
            copied_source,
            ..
        } => (spin_off, child_message, copied_source),
        other => panic!("expected Created, got {other:?}"),
    };
    assert!(!copied);
    assert_eq!(cross_spin_off.title, DEFAULT_TITLE);
    assert_eq!(
        cross_msg.markdown_source.as_deref(),
        Some(CROSS_CHANNEL_DEFAULT_BODY)
    );

    // A private thread's text stays out of its own room too.
    let priv_reply = t.write(move |tx| {
        let mut th = ChannelThread::create(
            tx,
            NewChannelThread {
                room_id: open_room,
                creator_id: david,
                parent_message_id: Some(open_msg.id),
                name: Some("Secret side chat".into()),
                visibility: ThreadVisibility::Private,
                ..Default::default()
            },
        )?;
        th.post_message(
            tx,
            david,
            NewMessage {
                room_id: open_room,
                creator_id: david,
                thread_id: Some(th.id),
                markdown_source: Some("Confidential thread reply".into()),
                ..Default::default()
            },
        )
    });
    let priv_spin = t.write(move |tx| {
        ThreadSpinOff::create(
            tx,
            CreateSpinOffInput {
                source_message_id: priv_reply.id,
                destination_room_id: open_room,
                creator_id: david,
                creator_is_bot: false,
                title: None,
                body: None,
                client_message_id: None,
            },
        )
    });
    assert!(matches!(
        priv_spin,
        CreateSpinOffOutcome::Created {
            copied_source: false,
            draft_request: None,
            ..
        }
    ));

    // Create personal agent & public thread reply so auto-draft runs and rename wins against late draft.
    let (_bot, agent) = t.write(move |tx| {
        let bot = User::create_with_open_room_grant(
            tx,
            NewUser {
                name: "DraftBot".into(),
                role: Role::Bot,
                ..Default::default()
            },
            false,
        )?;
        let agent = Agent::create(
            tx,
            NewAgent {
                user_id: bot.id,
                owner_id: Some(david),
                kind: AgentKind::Personal,
                ..Default::default()
            },
        )?;
        Room::find(tx.conn(), open_room)?.grant_to(tx, &[bot.id])?;
        for cap in ["read_messages", "post_messages"] {
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: agent.id,
                    room_id: Some(open_room),
                    capability: cap.into(),
                    granted_by_id: david,
                    ..Default::default()
                },
            )?;
        }
        Ok((bot, agent))
    });
    let pub_reply = t.write(move |tx| {
        let root = Message::create(
            tx,
            NewMessage {
                room_id: open_room,
                creator_id: david,
                markdown_source: Some("Public root".into()),
                ..Default::default()
            },
        )?;
        let mut th = ChannelThread::create(
            tx,
            NewChannelThread {
                room_id: open_room,
                creator_id: david,
                parent_message_id: Some(root.id),
                name: Some("Public discussion".into()),
                visibility: ThreadVisibility::Public,
                ..Default::default()
            },
        )?;
        th.post_message(
            tx,
            david,
            NewMessage {
                room_id: open_room,
                creator_id: david,
                thread_id: Some(th.id),
                markdown_source: Some("Idea worth spinning off\nSecond line".into()),
                ..Default::default()
            },
        )
    });

    let same = t.write(move |tx| {
        ThreadSpinOff::create(
            tx,
            CreateSpinOffInput {
                source_message_id: pub_reply.id,
                destination_room_id: open_room,
                creator_id: david,
                creator_is_bot: false,
                title: None,
                body: None,
                client_message_id: None,
            },
        )
    });
    let (spin_off, child_msg, draft_id) = match same {
        CreateSpinOffOutcome::Created {
            spin_off,
            child_message,
            copied_source,
            draft_request,
            ..
        } => {
            assert!(copied_source);
            (spin_off, child_message, draft_request.expect("draft").id)
        }
        other => panic!("expected Created, got {other:?}"),
    };

    // Rename protects against late agent title overwrite.
    let renamed = t.write(move |tx| {
        let actor = User::find(tx.conn(), david)?;
        ThreadSpinOff::rename(tx, child_msg.id, &actor, "Human Chosen Title")
    });
    assert!(matches!(renamed, RenameSpinOffOutcome::Renamed(s) if s.title_renamed));

    let done = t.write(move |tx| {
        SummaryRequest::submit_result(
            tx,
            draft_id,
            agent.id,
            Some("Agent Title\nAgent summary brief body"),
            Some("m1"),
            None,
        )
    });
    assert!(matches!(done, SubmitResultOutcome::Completed(_)));
    let after = t
        .read(|conn| ThreadSpinOff::find_by_id(conn, spin_off.id))
        .unwrap();
    assert_eq!(after.title, "Human Chosen Title");
    assert!(after.child_thread_id.is_some());

    // Share reply back to parent thread.
    let child_thread_id = after.child_thread_id.unwrap();
    let child_reply = t.write(move |tx| {
        let mut th = ChannelThread::find(tx.conn(), child_thread_id)?;
        th.post_message(
            tx,
            david,
            NewMessage {
                room_id: open_room,
                creator_id: david,
                thread_id: Some(child_thread_id),
                markdown_source: Some("Decision reached".into()),
                ..Default::default()
            },
        )
    });
    let shared = t.write(move |tx| {
        let actor = User::find(tx.conn(), david)?;
        ThreadSpinOff::share_to_parent(tx, spin_off.id, child_reply.id, &actor)
    });
    assert!(matches!(shared, ShareToParentOutcome::Shared { .. }));

    // Deleting a child root message cancels its pending draft request.
    let (_s2, c2, d2) = t.write(move |tx| {
        match ThreadSpinOff::create(
            tx,
            CreateSpinOffInput {
                source_message_id: pub_reply.id,
                destination_room_id: open_room,
                creator_id: david,
                creator_is_bot: false,
                title: None,
                body: None,
                client_message_id: None,
            },
        )? {
            CreateSpinOffOutcome::Created {
                spin_off,
                child_message,
                draft_request,
                ..
            } => Ok((spin_off, child_message, draft_request.expect("draft").id)),
            other => panic!("expected Created, got {other:?}"),
        }
    });
    t.write(move |tx| (*c2).destroy(tx));
    let cancelled = t.read(|conn| SummaryRequest::find_by_id(conn, d2)).unwrap();
    assert_eq!(cancelled.status, SummaryStatus::Cancelled);
}

/// A workspace agent that reads everywhere and posts where `rooms` puts it, set as the default
/// summary agent.
fn default_draft_agent(t: &TestDb, rooms: Vec<i64>) -> Agent {
    let david = id("david");
    t.write(move |tx| {
        let bot = User::create_with_open_room_grant(
            tx,
            NewUser {
                name: "Drafter".into(),
                role: Role::Bot,
                ..Default::default()
            },
            false,
        )?;
        let agent = Agent::create(
            tx,
            NewAgent {
                user_id: bot.id,
                owner_id: Some(david),
                kind: AgentKind::Workspace,
                ..Default::default()
            },
        )?;
        for room_id in rooms {
            Room::find(tx.conn(), room_id)?.grant_to(tx, &[bot.id])?;
        }
        for capability in ["read_messages", "post_messages"] {
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: agent.id,
                    capability: capability.into(),
                    granted_by_id: david,
                    ..Default::default()
                },
            )?;
        }
        let mut account = crate::Account::first_in(tx)?;
        account.update(
            tx,
            None,
            None,
            Some(&[("default_summary_agent_id", &agent.id.to_string())]),
        )?;
        Ok(agent)
    })
}

/// A public thread in `room_id` with one reply: the reply is what gets spun off.
fn threaded_reply(t: &TestDb, room_id: i64, text: &'static str) -> Message {
    let david = id("david");
    t.write(move |tx| {
        let root = Message::create(
            tx,
            NewMessage {
                room_id,
                creator_id: david,
                markdown_source: Some("Root".into()),
                ..Default::default()
            },
        )?;
        thread_on(tx, &root, ThreadVisibility::Public)?.post_message(
            tx,
            david,
            NewMessage {
                room_id,
                creator_id: david,
                markdown_source: Some(text.into()),
                ..Default::default()
            },
        )
    })
}

fn thread_on(
    tx: &mut crate::Tx<'_>,
    root: &Message,
    visibility: ThreadVisibility,
) -> crate::Result<ChannelThread> {
    ChannelThread::create(
        tx,
        NewChannelThread {
            room_id: root.room_id,
            creator_id: id("david"),
            parent_message_id: Some(root.id),
            name: Some("Discussion".into()),
            visibility,
            ..Default::default()
        },
    )
}

struct Made {
    spin_off: ThreadSpinOff,
    child: Message,
    draft: Option<SummaryRequest>,
    replayed: bool,
}

fn attempt(
    t: &TestDb,
    source_message_id: i64,
    destination_room_id: i64,
    title: Option<&'static str>,
    client_message_id: Option<&'static str>,
) -> CreateSpinOffOutcome {
    t.write(move |tx| {
        ThreadSpinOff::create(
            tx,
            CreateSpinOffInput {
                source_message_id,
                destination_room_id,
                creator_id: id("david"),
                creator_is_bot: false,
                title: title.map(str::to_owned),
                body: None,
                client_message_id: client_message_id.map(str::to_owned),
            },
        )
    })
}

fn made(outcome: CreateSpinOffOutcome) -> Made {
    match outcome {
        CreateSpinOffOutcome::Created {
            spin_off,
            child_message,
            draft_request,
            replayed,
            ..
        } => Made {
            spin_off: *spin_off,
            child: *child_message,
            draft: draft_request.map(|draft| *draft),
            replayed,
        },
        other => panic!("expected Created, got {other:?}"),
    }
}

fn submit_draft(t: &TestDb, made: &Made) -> ThreadSpinOff {
    let draft = made.draft.as_ref().expect("a draft was requested");
    let (request_id, agent_id, spin_off_id) = (draft.id, draft.agent_id, made.spin_off.id);
    let outcome = t.write(move |tx| {
        SummaryRequest::submit_result(
            tx,
            request_id,
            agent_id,
            Some("Drafted title\nDrafted brief"),
            None,
            None,
        )
    });
    assert!(
        matches!(&outcome, SubmitResultOutcome::Completed(req) if req.status == SummaryStatus::Ready),
        "{outcome:?}"
    );
    t.read(|conn| ThreadSpinOff::find_by_id(conn, spin_off_id))
        .unwrap()
}

fn thread_under(t: &TestDb, message: &Message) -> Option<ChannelThread> {
    t.read(|conn| ChannelThread::find_by_parent_message(conn, message.id))
}

/// The threads told to read their spin-offs again, after `seen` events.
fn changed_threads(t: &TestDb, seen: usize) -> Vec<i64> {
    t.events()
        .iter()
        .skip(seen)
        .filter_map(|event| match event {
            crate::Event::Broadcast(request)
                if request.kind == <SpinOffChanged as crate::events::Broadcast>::KIND =>
            {
                request.arguments["thread_id"].as_i64()
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_draft_completes_without_the_brief_its_agent_may_not_post() {
    let t = TestDb::new();
    let (source_room, other_room) = (id("pets"), id("watercooler"));
    let agent = default_draft_agent(&t, vec![source_room]);
    let source = threaded_reply(&t, source_room, "Worth its own thread");

    // The agent may post, so the brief arrives as the first reply.
    let allowed = made(attempt(&t, source.id, source_room, None, None));
    let seen = t.events().len();
    t.travel(1);
    let after = submit_draft(&t, &allowed);
    assert_eq!(after.title, "Drafted title");
    assert_eq!(
        after.child_thread_id,
        thread_under(&t, &allowed.child).map(|th| th.id)
    );
    assert!(after.child_thread_id.is_some());
    assert_eq!(changed_threads(&t, seen), vec![source.thread_id.unwrap()]);
    let child = t.read(|conn| Message::find(conn, allowed.child.id));
    assert!(child.updated_at > allowed.child.updated_at);

    // It isn't in the destination.
    let elsewhere = made(attempt(&t, source.id, other_room, None, None));
    assert_eq!(submit_draft(&t, &elsewhere).title, "Drafted title");
    assert!(thread_under(&t, &elsewhere.child).is_none());

    // Someone already opened a private thread there.
    let guarded = made(attempt(&t, source.id, source_room, None, None));
    let child = guarded.child.clone();
    let private = t.write(move |tx| thread_on(tx, &child, ThreadVisibility::Private));
    let after = submit_draft(&t, &guarded);
    assert_eq!(after.title, "Drafted title");
    assert_eq!(after.child_thread_id, None);
    let replies = t.read(|conn| Message::in_thread(conn, private.id));
    assert!(replies.is_empty());

    // It has no messages left today.
    let capped = made(attempt(&t, source.id, source_room, None, None));
    t.write(move |tx| {
        tx.conn().execute(
            "UPDATE agents SET daily_message_cap = 0 WHERE id = ?1",
            [agent.id],
        )?;
        Ok(())
    });
    assert_eq!(submit_draft(&t, &capped).title, "Drafted title");
    assert!(thread_under(&t, &capped.child).is_none());
}

#[test]
fn a_draft_from_a_room_that_closed_meanwhile_changes_nothing() {
    let t = TestDb::new();
    let (source_room, other_room) = (id("pets"), id("watercooler"));
    default_draft_agent(&t, vec![source_room, other_room]);
    let source = threaded_reply(&t, source_room, "Soon to be private");
    let made = made(attempt(&t, source.id, other_room, None, None));
    t.write(move |tx| {
        tx.conn().execute(
            "UPDATE rooms SET type = 'Rooms::Closed' WHERE id = ?1",
            [source_room],
        )?;
        Ok(())
    });
    assert_eq!(submit_draft(&t, &made).title, made.spin_off.title);
    assert!(thread_under(&t, &made.child).is_none());
}

#[test]
fn a_retried_spin_off_is_made_once() {
    let t = TestDb::new();
    let room_id = id("pets");
    let source = threaded_reply(&t, room_id, "Spin me off");
    let first = made(attempt(&t, source.id, room_id, None, Some("attempt-1")));
    assert!(!first.replayed);
    let again = made(attempt(&t, source.id, room_id, None, Some("attempt-1")));
    assert!(again.replayed);
    assert_eq!(again.spin_off.id, first.spin_off.id);
    assert_eq!(again.child.id, first.child.id);
    let rows = t.read(|conn| ThreadSpinOff::for_source_message(conn, source.id));
    assert_eq!(rows.len(), 1);

    // The id belongs to that spin-off, not to one of another message.
    let other = threaded_reply(&t, room_id, "Something else");
    assert!(matches!(
        attempt(&t, other.id, room_id, None, Some("attempt-1")),
        CreateSpinOffOutcome::Invalid(_)
    ));
}

#[test]
fn sharing_to_the_parent_happens_once_and_keeps_private_titles() {
    let t = TestDb::new();
    let david = id("david");
    let (source_room, closed_room) = (id("pets"), id("designers"));
    t.write(move |tx| {
        tx.conn().execute(
            "UPDATE rooms SET type = 'Rooms::Closed' WHERE id = ?1",
            [closed_room],
        )?;
        Ok(())
    });
    let source = threaded_reply(&t, source_room, "Parent reply");
    let share = |child: &Message, spin_off_id: i64| {
        let child = child.clone();
        let reply = t.write(move |tx| {
            thread_on(tx, &child, ThreadVisibility::Public)?.post_message(
                tx,
                david,
                NewMessage {
                    room_id: child.room_id,
                    creator_id: david,
                    markdown_source: Some("Decided".into()),
                    ..Default::default()
                },
            )
        });
        let once = move |t: &TestDb| {
            t.write(move |tx| {
                let actor = User::find(tx.conn(), david)?;
                ThreadSpinOff::share_to_parent(tx, spin_off_id, reply.id, &actor)
            })
        };
        let ShareToParentOutcome::Shared {
            message, replayed, ..
        } = once(&t)
        else {
            panic!("not shared")
        };
        assert!(!replayed);
        let ShareToParentOutcome::Shared {
            message: again,
            replayed,
            ..
        } = once(&t)
        else {
            panic!("not shared again")
        };
        assert!(replayed);
        assert_eq!(again.id, message.id);
        assert_eq!(message.thread_id, source.thread_id);
        message.markdown_source.unwrap()
    };

    let open = made(attempt(
        &t,
        source.id,
        source_room,
        Some("Ask <@17> and @[Kevin] about [this]"),
        None,
    ));
    let shared = share(&open.child, open.spin_off.id);
    assert!(shared.starts_with("Shared from spin-off ["), "{shared}");
    assert!(shared.contains("about"), "{shared}");
    assert!(
        !shared.contains("<@1") && !shared.contains("@["),
        "{shared}"
    );

    let closed = made(attempt(
        &t,
        source.id,
        closed_room,
        Some("Layoff plan"),
        None,
    ));
    let shared = share(&closed.child, closed.spin_off.id);
    assert!(shared.starts_with("Shared from [spin-off]("), "{shared}");
    assert!(!shared.contains("Layoff"), "{shared}");
}

#[test]
fn a_spin_offs_origin_shows_only_to_readers_of_its_source() {
    let t = TestDb::new();
    let (david, jz) = (id("david"), id("jz"));
    let (source_room, other_room) = (id("pets"), id("watercooler"));
    let source = threaded_reply(&t, source_room, "Where it began");
    let spun = made(attempt(&t, source.id, other_room, None, None));
    let sees = |t: &TestDb, viewer: i64| {
        t.read(|conn| ThreadSpinOff::origins_for_viewer(conn, &[spun.child.id], viewer))
            .contains_key(&spun.child.id)
    };
    assert!(sees(&t, david));
    t.write(move |tx| {
        tx.conn().execute(
            "DELETE FROM memberships WHERE room_id = ?1 AND user_id = ?2",
            [source_room, jz],
        )?;
        Ok(())
    });
    assert!(!sees(&t, jz));
}

#[test]
fn deleting_the_source_cancels_its_draft_and_refreshes_both_sides() {
    let t = TestDb::new();
    let room_id = id("pets");
    default_draft_agent(&t, vec![room_id]);
    let source = threaded_reply(&t, room_id, "About to go");
    let spun = made(attempt(&t, source.id, room_id, None, None));
    let draft_id = spun.draft.unwrap().id;
    let seen = t.events().len();
    t.travel(1);
    let (source_id, source_thread) = (source.id, source.thread_id.unwrap());
    t.write(move |tx| Message::find(tx.conn(), source_id)?.destroy(tx));
    let draft = t
        .read(|conn| SummaryRequest::find_by_id(conn, draft_id))
        .unwrap();
    assert_eq!(draft.status, SummaryStatus::Cancelled);
    assert_eq!(changed_threads(&t, seen), vec![source_thread]);
    let child = t.read(|conn| Message::find(conn, spun.child.id));
    assert!(child.updated_at > spun.child.updated_at);
}
