use super::*;
use crate::models::direct_agent_access::{Change, access, change, shared_rooms};
use crate::models::user_block::UserBlock;
use crate::{Error, Message, Room, Snapshot};

fn personal() -> TestDb {
    let t = TestDb::new();
    t.write(|tx| {
        tx.conn().execute(
            "DELETE FROM agent_grants WHERE agent_id=?",
            [id("bender_agent")],
        )?;
        tx.conn().execute(
            "UPDATE agents SET kind='personal' WHERE id=?",
            [id("bender_agent")],
        )?;
        Ok(())
    });
    t
}

fn request(tx: &mut Tx<'_>, room: i64) -> Result<i64> {
    change(tx, room, id("david"), Change::Request(id("bender_agent")))?;
    let state = access(tx.conn(), room, id("david"))?;
    assert_eq!(state.requests.len(), 1);
    assert!(state.requests[0].approved);
    assert!(state.agents.is_empty());
    Ok(state.requests[0].id)
}

#[test]
fn shared_text_keeps_mentions_without_expanding_other_attachments() {
    use crate::models::agent_reading::shared_direct_text;
    let mention = crate::rich_text::mention_attachment_for(7);
    let embed = r#"<action-text-attachment content-type="text/html" content="private embed"></action-text-attachment>"#;
    let body = format!("<p>Thanks {mention}{embed}</p>");
    let text = shared_direct_text(&body, |id| (id == 7).then(|| "Jay & Sam".into())).unwrap();
    assert_eq!(text, "Thanks @Jay & Sam");
    assert_eq!(shared_direct_text(embed, |_| None).unwrap(), "");
    assert_eq!(shared_direct_text("<p><br></p>", |_| None).unwrap(), "");
    let lines = shared_direct_text("<div>Ship it</div><div>Not that one</div>", |_| None).unwrap();
    assert_eq!(lines, "Ship it\nNot that one");
    let hidden =
        "<style>old theme</style><script>old script</script><unsupported>hidden</unsupported>";
    assert_eq!(shared_direct_text(hidden, |_| None).unwrap(), "");
}

#[test]
fn shared_text_keeps_legacy_mention_only_messages() {
    use crate::models::agent_reading::{Conversation, shared_direct_text};
    personal().write(|tx| {
        let room_id = id("david_and_jason");
        let message = Message::create(
            tx,
            crate::NewMessage {
                room_id,
                creator_id: id("david"),
                body: Some("Legacy message".into()),
                ..Default::default()
            },
        )?;
        let conversation = Conversation::SharedDirect(room_id);
        let cases = repo_json("vectors/rails_compat.json")["unverified_sgids"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|case| {
                case["case"]
                    .as_str()
                    .unwrap()
                    .starts_with("marshal era user")
            });
        let mut checked = 0;
        for case in cases {
            let sgid = case["sgid"].as_str().unwrap();
            let user = case["expected"]
                .as_str()
                .unwrap()
                .strip_prefix("gid://campfire/User/")
                .unwrap();
            for attribute in [
                r#"content-type="application/vnd.campfire.mention""#,
                r#"content-type="application/octet-stream""#,
                "",
            ] {
                let body = format!(
                    r#"<action-text-attachment sgid="{sgid}" {attribute}></action-text-attachment>"#
                );
                let text = shared_direct_text(&body, |id| Some(format!("person {id}"))).unwrap();
                assert_eq!(
                    text,
                    format!("@person {user}"),
                    "{} {attribute}",
                    case["case"]
                );
                let updated = tx.conn().execute(
                    "UPDATE action_text_rich_texts SET body=?
                     WHERE record_type='Message' AND record_id=? AND name='body'",
                    rusqlite::params![body, message.id],
                )?;
                assert_eq!(updated, 1);
                assert_eq!(
                    conversation.anchor(tx.conn(), &[message.id])?,
                    Some(message.id)
                );
            }
            checked += 1;
        }
        assert_eq!(checked, 3);
        Ok(())
    });
}

#[test]
fn group_requires_every_vote_and_membership_changes_void_consent() {
    personal().write(|tx| {
        let (owner, second, third) = (id("david"), id("jason"), id("kevin"));
        let room = Room::create_named_direct_for(tx, "Team", owner, &[owner, second, third])?;
        let agent = id("bender_agent");
        let first = request(tx, room.id)?;
        assert_eq!(request(tx, room.id)?, first);
        for _ in 0..2 {
            change(tx, room.id, second, Change::Approve(first))?;
        }
        let status = access(tx.conn(), room.id, third)?;
        let pending = &status.requests[0];
        assert_eq!((pending.approval_count, pending.participant_count), (2, 3));
        assert!(!pending.approved && pending.approvals_enabled && !pending.active);
        assert!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.is_empty());
        room.leave_direct(tx, third)?;
        assert!(access(tx.conn(), room.id, owner)?.requests.is_empty());
        assert!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.is_empty());

        let next = request(tx, room.id)?;
        assert_ne!(next, first);
        assert!(change(tx, room.id, second, Change::Approve(first)).is_err());
        change(tx, room.id, second, Change::Approve(next))?;
        assert_eq!(
            shared_rooms(&Snapshot::of_write(tx)?, agent)?[0].id,
            room.id
        );
        assert!(access(tx.conn(), room.id, owner)?.requests[0].active);
        assert!(Room::find_for_user(tx.conn(), id("bender"), room.id)?.is_none());
        room.add_direct_members(tx, &[third], owner)?;
        room.leave_direct(tx, third)?;
        assert!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.is_empty());
        assert!(access(tx.conn(), room.id, second)?.requests.is_empty());
        Ok(())
    });
}

#[test]
fn consent_is_specific_to_the_dm_agent_and_request() {
    personal().write(|tx| {
        let (room, other, agent) = (
            id("david_and_jason"),
            id("david_and_kevin"),
            id("bender_agent"),
        );
        let (owner, peer, outsider) = (id("david"), id("jason"), id("kevin"));
        assert!(access(tx.conn(), room, outsider).is_err());
        assert!(!access(tx.conn(), id("bender_and_kevin"), outsider)?.eligible);
        let note = Room::find_or_create_direct_for(tx, &[owner], owner)?;
        for (target, actor) in [
            (room, peer),
            (room, outsider),
            (note.id, owner),
            (id("watercooler"), owner),
        ] {
            assert!(matches!(
                change(tx, target, actor, Change::Request(agent)),
                Err(Error::RecordNotFound(_))
            ));
        }
        UserBlock::set(tx, peer, owner, true)?;
        assert!(change(tx, room, owner, Change::Request(agent)).is_err());
        UserBlock::set(tx, peer, owner, false)?;
        let first = request(tx, room)?;
        assert!(change(tx, room, outsider, Change::Approve(first)).is_err());
        assert!(change(tx, other, outsider, Change::Approve(first)).is_err());
        assert!(change(tx, room, outsider, Change::Revoke(first)).is_err());
        change(tx, room, peer, Change::Revoke(first))?;
        let next = request(tx, room)?;
        assert!(change(tx, room, peer, Change::Approve(first)).is_err());
        assert!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.is_empty());
        change(tx, room, peer, Change::Approve(next))?;
        assert!(change(tx, room, peer, Change::Revoke(first)).is_err());
        let rooms = shared_rooms(&Snapshot::of_write(tx)?, agent)?;
        assert_eq!(rooms.iter().map(|r| r.id).collect::<Vec<_>>(), [room]);
        assert!(shared_rooms(&Snapshot::of_write(tx)?, agent + 1)?.is_empty());
        change(tx, room, peer, Change::Revoke(next))?;
        assert!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.is_empty());
        assert!(access(tx.conn(), room, owner)?.requests.is_empty());
        assert_eq!(
            Message::for_room(tx.conn(), room)?
                .iter()
                .filter(|m| m.system_note)
                .count(),
            5
        );
        Ok(())
    });
}

#[test]
fn paused_agents_and_disabled_workspaces_never_block_revocation() {
    personal().write(|tx| {
        let (room, peer, agent) = (id("david_and_jason"), id("jason"), id("bender_agent"));
        let req = request(tx, room)?;
        tx.conn().execute(
            "UPDATE agents SET paused_at=CURRENT_TIMESTAMP WHERE id=?",
            [agent],
        )?;
        let owner_state = access(tx.conn(), room, id("david"))?;
        assert!(owner_state.requests[0].approved && !owner_state.requests[0].approvals_enabled);
        assert!(!access(tx.conn(), room, peer)?.requests[0].approvals_enabled);
        assert!(change(tx, room, peer, Change::Approve(req)).is_err());
        tx.conn()
            .execute("UPDATE agents SET paused_at=NULL WHERE id=?", [agent])?;
        change(tx, room, peer, Change::Approve(req))?;
        assert_eq!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.len(), 1);
        tx.conn().execute(
            r#"UPDATE accounts SET settings='{"member_agents_enabled":false}'"#,
            [],
        )?;
        assert!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.is_empty());
        assert!(!access(tx.conn(), room, peer)?.requests[0].active);
        change(tx, room, peer, Change::Revoke(req))?;
        tx.conn().execute("UPDATE accounts SET settings=NULL", [])?;
        assert!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.is_empty());
        Ok(())
    });
}

#[test]
fn losing_a_participant_or_agent_cancels_consent_even_if_reinstated() {
    personal().write(|tx| {
        let (room, owner, peer, bot, agent) = (
            id("david_and_jason"),
            id("david"),
            id("jason"),
            id("bender"),
            id("bender_agent"),
        );
        for (disable, enable, target) in [
            (
                "UPDATE users SET status=2 WHERE id=?",
                "UPDATE users SET status=0 WHERE id=?",
                peer,
            ),
            (
                "UPDATE users SET status=1 WHERE id=?",
                "UPDATE users SET status=0 WHERE id=?",
                bot,
            ),
            (
                "UPDATE agents SET suspended_at=CURRENT_TIMESTAMP WHERE id=?",
                "UPDATE agents SET suspended_at=NULL WHERE id=?",
                agent,
            ),
        ] {
            let previous = request(tx, room)?;
            change(tx, room, peer, Change::Approve(previous))?;
            assert_eq!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.len(), 1);
            tx.conn().execute(disable, [target])?;
            assert!(
                access(tx.conn(), room, owner)?.requests.is_empty(),
                "{disable}"
            );
            tx.conn().execute(enable, [target])?;
            assert!(shared_rooms(&Snapshot::of_write(tx)?, agent)?.is_empty());
            assert!(change(tx, room, peer, Change::Approve(previous)).is_err());
        }
        Ok(())
    });
}
