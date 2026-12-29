use super::channel_thread_test::frozen;
use super::*;
use crate::models::message_group_mentions as groups;
use crate::rich_text::mention_attachment_for;
use crate::{
    ActivityItem, ChannelThread, Message, MessageChanges, NewChannelThread, NewMessage,
    NewScheduledMessage, ScheduledMessage, ThreadInvolvement, ThreadMembership,
};

fn setup() -> TestDb {
    let t = frozen();
    t.write(|tx| {
        tx.conn().execute_batch("UPDATE memberships SET involvement='mentions',connected_at=NULL; UPDATE users SET inbox_preferences=NULL,dnd_enabled=0,quiet_hours_enabled=0,ooo_until=NULL,presence_setting='auto'; DELETE FROM activity_items;")?;
        Ok(())
    });
    t
}
fn post(t: &TestDb, source: &str, thread_id: Option<i64>) -> Message {
    let source = source.to_owned();
    t.write(move |tx| {
        Message::create(
            tx,
            NewMessage {
                room_id: id("designers"),
                creator_id: id("david"),
                markdown_source: Some(source),
                thread_id,
                ..Default::default()
            },
        )
    })
}
fn ids(t: &TestDb, message: &Message) -> Vec<i64> {
    t.read(|conn| {
        Ok(message
            .mentionees(conn, &BasicRichText)?
            .into_iter()
            .map(|u| u.id)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect())
    })
}
fn edit(t: &TestDb, mut message: Message, source: &str) -> Message {
    let source = source.to_owned();
    t.write(move |tx| {
        message.edit(
            tx,
            MessageChanges {
                markdown_source: Some(source),
                ..Default::default()
            },
        )?;
        Ok(message)
    })
}
#[test]
fn group_mentions_snapshot_eligibility_and_edit_activity() {
    let t = setup();
    let m = post(&t, "@channel @everyone", None);
    let expected: std::collections::BTreeSet<_> =
        [id("jason"), id("jz"), id("kevin")].into_iter().collect();
    assert_eq!(
        ids(&t, &m)
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>(),
        expected
    );
    for user in &expected {
        assert!(
            t.read(|c| ActivityItem::find_by_user_and_source(c, *user, "Message", m.id))
                .is_some()
        );
    }
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE memberships SET involvement='muted' WHERE user_id=?",
            [id("jason")],
        )?;
        tx.conn().execute(
            "UPDATE memberships SET involvement='nothing' WHERE user_id=?",
            [id("jz")],
        )?;
        tx.conn().execute(
            "INSERT INTO user_blocks(blocker_id,blocked_id,created_at) VALUES (?,?,?)",
            rusqlite::params![id("kevin"), id("david"), tx.now()],
        )?;
        Ok(())
    });
    // Kevin ignores the author: the count doesn't show it, and nothing reaches him.
    let ignored = post(&t, "@everyone", None);
    assert_eq!(ids(&t, &ignored), [id("kevin")]);
    assert!(
        t.read(|c| ActivityItem::find_by_user_and_source(c, id("kevin"), "Message", ignored.id))
            .is_none()
    );
    let m = edit(&t, m, "@channel @everyone unchanged");
    assert_eq!(ids(&t, &m).len(), 3);
    t.write(|tx| crate::Room::find(tx.conn(), id("designers"))?.revoke_from(tx, &[id("kevin")]));
    assert_eq!(ids(&t, &m).len(), 2);
    let m = edit(&t, m, "removed");
    assert!(ids(&t, &m).is_empty());
    for user in expected {
        assert!(
            t.read(|c| ActivityItem::find_by_user_and_source(c, user, "Message", m.id))
                .is_none_or(|item| item.read_at.is_some())
        );
    }
    let t = setup();
    let m = post(&t, "plain", None);
    let before = t.events().len();
    let m = edit(&t, m, "@everyone");
    assert_eq!(ids(&t, &m).len(), 3);
    for user in ids(&t, &m) {
        let item = t
            .read(|c| ActivityItem::find_by_user_and_source(c, user, "Message", m.id))
            .unwrap();
        assert!(item.event_type == "mention" && item.read_at.is_none());
    }
    assert!(
        t.events()[before..]
            .iter()
            .all(|e| !format!("{e:?}").contains("PushMessageJob"))
    );
    // The message's own push may still be waiting: it doesn't reach whom an edit added.
    let pushed = |m: &Message| t.read(|c| m.pushed_mentionees(c, &BasicRichText)).len();
    assert_eq!(pushed(&m), 0);
    let m = edit(&t, post(&t, "@channel", None), "@channel @everyone");
    assert_eq!(pushed(&m), 3);
}

#[test]
fn group_mentions_here_online_snapshot_and_empty_kind_stays_empty() {
    let t = setup();
    t.write(|tx| {
        crate::WorkspacePresenceLease::establish(tx, id("david"), id("david_safari"))?;
        // Give Jason an active lease, JZ an idle one, Kevin none.
        tx.conn().execute("INSERT INTO sessions(id,user_id,token,created_at,updated_at,last_active_at) VALUES (90001,?,'group-test',?,?,?)", rusqlite::params![id("jason"),tx.now(),tx.now(),tx.now()])?;
        crate::WorkspacePresenceLease::establish(tx,id("jason"),90001)?.unwrap().refresh(tx,true)?;
        tx.conn().execute("INSERT INTO sessions(id,user_id,token,created_at,updated_at,last_active_at) VALUES (90002,?,'group-idle',?,?,?)", rusqlite::params![id("jz"),tx.now(),tx.now(),tx.now()])?;
        crate::WorkspacePresenceLease::establish(tx,id("jz"),90002)?;
        tx.conn().execute("UPDATE workspace_presence_leases SET last_active_at=? WHERE user_id=?",rusqlite::params![tx.now().since(jiff::SignedDuration::from_mins(-11)),id("jz")])?;
        Ok(())
    });
    let m = post(&t, "@here", None);
    assert_eq!(ids(&t, &m), [id("jason")]);
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE users SET presence_setting='invisible' WHERE id=?",
            [id("jason")],
        )?;
        Ok(())
    });
    let empty = post(&t, "@here", None);
    assert!(ids(&t, &empty).is_empty());
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE users SET presence_setting='auto' WHERE id=?",
            [id("jason")],
        )?;
        Ok(())
    });
    assert!(ids(&t, &edit(&t, empty, "@here unchanged")).is_empty());
    assert_eq!(ids(&t, &m), [id("jason")]);
    // Quiet hours silence the push, and the person still shows as Online.
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE users SET quiet_hours_enabled=1,quiet_hours_start_minute=0,quiet_hours_end_minute=1439 WHERE id=?",
            [id("jason")],
        )?;
        Ok(())
    });
    assert_eq!(ids(&t, &post(&t, "@here", None)), [id("jason")]);
    for setting in ["dnd", "invisible"] {
        t.write(move |tx| {
            tx.conn().execute(
                "UPDATE users SET presence_setting=? WHERE id=?",
                rusqlite::params![setting, id("jason")],
            )?;
            Ok(())
        });
        assert!(ids(&t, &post(&t, "@here", None)).is_empty());
    }
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE users SET presence_setting='auto',ooo_until=? WHERE id=?",
            rusqlite::params![
                tx.now().since(jiff::SignedDuration::from_hours(1)),
                id("jason")
            ],
        )?;
        Ok(())
    });
    assert!(ids(&t, &post(&t, "@here", None)).is_empty());
}

#[test]
fn group_mentions_thread_followers_without_invites_and_later_joiners() {
    let t = setup();
    let thread = t.write(|tx| {
        let thread = ChannelThread::create(
            tx,
            NewChannelThread {
                room_id: id("designers"),
                creator_id: id("david"),
                visibility: crate::models::channel_thread::ThreadVisibility::Private,
                ..Default::default()
            },
        )?;
        thread.add_access_member(tx, id("david"), id("jason"))?;
        ThreadMembership::join(tx, thread.id, id("jason"))?
            .update_involvement(tx, ThreadInvolvement::Everything)?;
        Ok(thread)
    });
    let m = post(&t, "@channel", Some(thread.id));
    assert_eq!(ids(&t, &m), [id("jason")]);
    assert!(!t.read(|c| thread.readable_by(c, id("jz"))));
    assert!(
        t.read(|c| ThreadMembership::find_by_thread_and_user(c, thread.id, id("jz")))
            .is_none()
    );
    let tid = thread.id;
    t.write(move |tx| {
        thread.add_access_member(tx, id("david"), id("jz"))?;
        ThreadMembership::join(tx, tid, id("jz"))?;
        Ok(())
    });
    assert_eq!(ids(&t, &m), [id("jason")]);
    // JZ was added but doesn't follow, which is also what unfollowing leaves.
    assert_eq!(ids(&t, &post(&t, "@channel", Some(tid))), [id("jason")]);
    // Unfollowing before the push goes out takes a group mention's away, not one by name.
    let named = t.write(move |tx| {
        Message::create(
            tx,
            NewMessage {
                room_id: id("designers"),
                creator_id: id("david"),
                body: Some(mention_attachment_for(id("jason"))),
                thread_id: Some(tid),
                ..Default::default()
            },
        )
    });
    let mentioned = |m: &Message| {
        t.read(|c| {
            let thread = ChannelThread::find(c, tid)?;
            let candidates = ChannelThread::push_candidates(c, &BasicRichText, &thread, m)?;
            Ok(candidates
                .iter()
                .any(|each| each.recipient.id == id("jason") && each.mentioned))
        })
    };
    assert!(mentioned(&m) && mentioned(&named));
    t.write(move |tx| {
        ThreadMembership::find_by_thread_and_user(tx.conn(), tid, id("jason"))?
            .unwrap()
            .update_involvement(tx, ThreadInvolvement::Mentions)
    });
    assert!(!mentioned(&m) && mentioned(&named));
}

#[test]
fn group_mentions_scheduled_resolves_on_dispatch_and_import_bot_literal() {
    let t = setup();
    let row = t.write(|tx| {
        ScheduledMessage::create(
            tx,
            NewScheduledMessage {
                user_id: id("david"),
                room_id: id("designers"),
                thread_id: None,
                reply_to_message_id: None,
                markdown_source: "@everyone".into(),
                send_at: tx.now().since(jiff::SignedDuration::from_hours(1)),
            },
        )
    });
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE memberships SET involvement='muted' WHERE user_id=?",
            [id("jz")],
        )?;
        Ok(())
    });
    let m = t.write(move |tx| {
        ScheduledMessage::dispatch(tx, row.id, tx.now(), true, &Default::default())?;
        Message::find(
            tx.conn(),
            ScheduledMessage::find(tx.conn(), row.id)?
                .sent_message_id
                .unwrap(),
        )
    });
    assert_eq!(ids(&t, &m).len(), 2);
    let imported = t.write(|tx| {
        Message::create_imported(
            tx,
            NewMessage {
                room_id: id("designers"),
                creator_id: id("david"),
                markdown_source: Some("@channel".into()),
                ..Default::default()
            },
            tx.now(),
            None,
        )
    });
    assert!(ids(&t, &edit(&t, imported, "@everyone")).is_empty());
    let bot = t.write(|tx| {
        Message::create(
            tx,
            NewMessage {
                room_id: id("watercooler"),
                creator_id: id("bender"),
                markdown_source: Some("@channel @here @everyone".into()),
                ..Default::default()
            },
        )
    });
    assert!(ids(&t, &bot).is_empty());
    let count = t
        .read(|c| {
            groups::resolve(
                c,
                id("designers"),
                None,
                id("david"),
                "@everyone @channel",
                t.now(),
            )
        })
        .count();
    assert_eq!(count, ids(&t, &m).len());
}

#[test]
fn group_mentions_room_and_category_mutes_bots_and_muted_followers() {
    let t = setup();
    t.write(|tx| {
        let room = id("designers");
        tx.conn().execute(
            "UPDATE users SET inbox_preferences=? WHERE id=?",
            rusqlite::params![
                serde_json::json!({"room_mute_until":{room.to_string():null}}).to_string(),
                id("jason")
            ],
        )?;
        let category = crate::WorkspaceCategory::create(tx, "Group tests")?;
        tx.conn().execute(
            "UPDATE rooms SET workspace_category_id=? WHERE id=?",
            rusqlite::params![category.id, room],
        )?;
        tx.conn().execute(
            "UPDATE users SET inbox_preferences=? WHERE id=?",
            rusqlite::params![
                serde_json::json!({"workspace_category_mute_until":{category.id.to_string():null}})
                    .to_string(),
                id("jz")
            ],
        )?;
        tx.conn().execute(
            "UPDATE memberships SET involvement='invisible' WHERE user_id=?",
            [id("kevin")],
        )?;
        Ok(())
    });
    assert!(ids(&t, &post(&t, "@everyone", None)).is_empty());
    let m = t.write(|tx| {
        Message::create(
            tx,
            NewMessage {
                room_id: id("watercooler"),
                creator_id: id("david"),
                markdown_source: Some("@everyone".into()),
                ..Default::default()
            },
        )
    });
    assert_eq!(ids(&t, &m), [id("jason")]);
    assert_eq!(
        t.read(|c| crate::sql::count(
            c,
            "SELECT COUNT(*) FROM agent_events WHERE message_id=?",
            [m.id]
        )),
        0
    );
    let t = setup();
    let thread = t.write(|tx| {
        let thread = ChannelThread::create(
            tx,
            NewChannelThread {
                room_id: id("designers"),
                creator_id: id("david"),
                ..Default::default()
            },
        )?;
        ThreadMembership::join(tx, thread.id, id("jason"))?
            .update_involvement(tx, ThreadInvolvement::Nothing)?;
        Ok(thread)
    });
    assert!(ids(&t, &post(&t, "@everyone", Some(thread.id))).is_empty());
}

#[test]
fn group_mentions_can_be_added_to_older_human_messages_quietly() {
    let t = setup();
    let message = post(&t, "Before group mentions", None);
    let mid = message.id;
    t.write(move |tx| {
        tx.conn().execute(
            "UPDATE messages SET group_mentions_enabled=NULL WHERE id=?",
            [mid],
        )?;
        Ok(())
    });
    let message = edit(&t, message, "Now @channel");
    assert_eq!(ids(&t, &message).len(), 3);
}

#[test]
fn group_mentions_event_announcements_stay_literal_on_create_and_edit() {
    let t = setup();
    t.write(|tx| {
        crate::CalendarEvent::create(
            tx,
            crate::NewCalendarEvent {
                room_id: id("designers"),
                organizer_id: id("david"),
                title: "Planning @channel @here @everyone".into(),
                starts_at: Some(tx.now().since(jiff::SignedDuration::from_hours(1))),
                time_zone: "UTC".into(),
                ..Default::default()
            },
        )
    });
    let message = t.read(|conn| {
        let message_id = conn.query_row("SELECT id FROM messages WHERE room_id=? AND markdown_source LIKE 'Scheduled an event:%' ORDER BY id DESC LIMIT 1", [id("designers")], |row| row.get(0))?;
        Message::find(conn, message_id)
    });
    assert!(ids(&t, &message).is_empty());
    assert!(ids(&t, &edit(&t, message, "Changed @channel")).is_empty());
}

#[test]
fn group_mentions_announcement_copies_stay_literal_including_legacy_edits() {
    use crate::models::announcement;
    let t = setup();
    let source = post(&t, "@channel", None);
    assert_eq!(ids(&t, &source).len(), 3);
    let publication = t.write(move |tx| {
        announcement::set_flag(tx, id("designers"), true)?;
        announcement::follow(tx, id("designers"), id("watercooler"), id("david"))?;
        assert!(
            groups::resolve(
                tx.conn(),
                id("watercooler"),
                None,
                id("david"),
                "@channel",
                tx.now()
            )?
            .count()
                > 0
        );
        announcement::publish(tx, &source, id("david"))
    });
    t.write(move |tx| announcement::deliver(tx, publication));
    let mut copies = t.read(move |conn| announcement::copies(conn, publication));
    assert_eq!(copies.len(), 1);
    let copy = copies.remove(0);
    assert!(ids(&t, &copy).is_empty());
    let copy_id = copy.id;
    t.write(move |tx| {
        tx.conn().execute(
            "UPDATE messages SET group_mentions_enabled=NULL WHERE id=?",
            [copy_id],
        )?;
        Ok(())
    });
    assert!(ids(&t, &edit(&t, copy, "@everyone")).is_empty());
}

/// `(kind, user)` saved for a message.
fn saved(t: &TestDb, message: &Message) -> Vec<(String, i64)> {
    let message = message.id;
    t.read(|conn| {
        Ok(conn
            .prepare("SELECT kind,user_id FROM message_group_mentions WHERE message_id=? ORDER BY kind,user_id")?
            .query_map([message], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })
}

fn post_as(t: &TestDb, author: &str, source: &str) -> Message {
    let (author, source) = (id(author), source.to_owned());
    t.write(move |tx| {
        Message::create(
            tx,
            NewMessage {
                room_id: id("designers"),
                creator_id: author,
                markdown_source: Some(source),
                ..Default::default()
            },
        )
    })
}

#[test]
fn agent_group_words_reach_member_agents_and_keep_the_owner_at_posting_time() {
    let t = setup();
    t.write(|tx| {
        crate::Room::find(tx.conn(), id("designers"))?.grant_to(tx, &[id("bender")])
    });
    let row = |kind: &str, user: &str| (kind.to_owned(), id(user));

    let mine = post_as(&t, "david", "@myagents");
    assert_eq!(saved(&t, &mine), [row("myagents", "bender")]);
    assert!(saved(&t, &post_as(&t, "jason", "@myagents")).is_empty());
    assert_eq!(
        saved(&t, &post_as(&t, "jason", "@agents")),
        [row("agents", "bender")]
    );
    let humans = post_as(&t, "david", "@humans");
    let people: std::collections::BTreeSet<_> =
        saved(&t, &humans).into_iter().map(|(_, id)| id).collect();
    assert_eq!(
        people,
        [id("jason"), id("jz"), id("kevin")].into_iter().collect()
    );

    // An agent may call people and other agents, never `@channel`, and not itself.
    let from_agent = post_as(&t, "bender", "@channel @agents @humans @myagents");
    let kinds: std::collections::BTreeSet<_> = saved(&t, &from_agent)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect();
    assert_eq!(kinds, ["humans".to_owned()].into_iter().collect());

    // Ownership is as it was when the message was posted.
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE agents SET owner_id=? WHERE id=?",
            [id("jason"), id("bender_agent")],
        )?;
        Ok(())
    });
    assert_eq!(saved(&t, &mine), [row("myagents", "bender")]);
    assert!(ids(&t, &mine).contains(&id("bender")));

    // A suspended agent is left out.
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE agents SET suspended_at='2026-01-01 00:00:00' WHERE id=?",
            [id("bender_agent")],
        )?;
        Ok(())
    });
    assert!(saved(&t, &post_as(&t, "david", "@agents")).is_empty());
}
