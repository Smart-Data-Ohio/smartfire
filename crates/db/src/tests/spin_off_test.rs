use super::*;
use crate::models::channel_thread::ThreadVisibility;
use crate::models::spin_off::{
    CROSS_CHANNEL_DEFAULT_BODY, CreateSpinOffInput, CreateSpinOffOutcome, DEFAULT_TITLE,
    RenameSpinOffOutcome, ShareToParentOutcome, ThreadSpinOff, can_copy_source_content,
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

    // Private thread in open room MUST NOT copy source text even into the same room?
    // Wait: spec forbids private thread -> different room! Same room check:
    let (priv_thread, priv_reply) = t.write(move |tx| {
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
        let reply = th.post_message(
            tx,
            david,
            NewMessage {
                room_id: open_room,
                creator_id: david,
                thread_id: Some(th.id),
                markdown_source: Some("Confidential thread reply".into()),
                ..Default::default()
            },
        )?;
        Ok((th, reply))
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
    let (pub_root, pub_reply) = t.write(move |tx| {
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
        let reply = th.post_message(
            tx,
            david,
            NewMessage {
                room_id: open_room,
                creator_id: david,
                thread_id: Some(th.id),
                markdown_source: Some("Idea worth spinning off\nSecond line".into()),
                ..Default::default()
            },
        )?;
        Ok((root, reply))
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
    let _ = (priv_thread, pub_root);
    t.write(move |tx| (*c2).destroy(tx));
    let cancelled = t.read(|conn| SummaryRequest::find_by_id(conn, d2)).unwrap();
    assert_eq!(cancelled.status, SummaryStatus::Cancelled);
}
