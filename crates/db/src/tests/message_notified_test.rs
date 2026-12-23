use super::*;
use crate::models::notification_push::{MessageNotified, NotifiedUser};
use crate::models::user_block::UserBlock;
use crate::rich_text::mention_attachment_for;
use crate::sql::query_all;
use crate::{
    ChannelThread, Involvement, Membership, Message, MessageChanges, NewChannelThread, NewMessage,
    PushSubscription, Room, ThreadInvolvement, ThreadMembership,
};

fn post(t: &TestDb, room: &str, creator: &str, body: String) -> Message {
    let attributes = NewMessage {
        room_id: id(room),
        creator_id: id(creator),
        body: Some(body),
        ..Default::default()
    };
    t.write(move |tx| Message::create(tx, attributes))
}

fn recipients(t: &TestDb, message: &Message) -> Vec<NotifiedUser> {
    recipients_among(t, message, &everyone(t))
}

fn everyone(t: &TestDb) -> Vec<i64> {
    t.read(|c| {
        query_all(c, "SELECT id FROM users ORDER BY id", [], |row| {
            row.get::<_, i64>(0)
        })
    })
}

fn recipients_among(t: &TestDb, message: &Message, among: &[i64]) -> Vec<NotifiedUser> {
    t.read(|c| MessageNotified::recipients(c, &BasicRichText, message, t.now(), among))
}

fn notified(t: &TestDb, message: &Message) -> Vec<i64> {
    recipients(t, message)
        .into_iter()
        .map(|r| r.user_id)
        .collect()
}

fn pushed(t: &TestDb, message: &Message) -> Vec<i64> {
    t.read(|c| {
        Ok(
            PushSubscription::pushes_for(c, &BasicRichText, message, t.now())?
                .1
                .into_iter()
                .map(|s| s.user_id)
                .collect(),
        )
    })
}

fn emitted(t: &TestDb) -> Vec<i64> {
    t.sink
        .take()
        .into_iter()
        .filter_map(|event| match event {
            Event::Broadcast(request) => request.decode::<MessageNotified>()?.ok(),
            _ => None,
        })
        .map(|notified| notified.message_id)
        .collect()
}

#[test]
fn only_the_people_asked_about_are_notified() {
    let t = TestDb::new();
    let message = post(&t, "designers", "david", "hello".into());
    let all = notified(&t, &message);
    assert!(all.len() > 1, "{all:?}");
    let among = |ids: &[i64]| -> Vec<i64> {
        let recipients = recipients_among(&t, &message, ids).into_iter();
        recipients.map(|recipient| recipient.user_id).collect()
    };
    assert!(among(&[]).is_empty());
    assert_eq!(among(&all[..1]), all[..1]);
    assert!(among(&[id("david")]).is_empty(), "its author");
}

#[test]
fn a_room_message_notifies_members_watching_live_whom_web_push_skips() {
    let t = TestDb::new();
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE memberships SET connected_at=? WHERE room_id=? AND user_id=?",
            rusqlite::params![tx.now(), id("designers"), id("jason")],
        )?;
        Ok(())
    });
    let message = post(&t, "designers", "david", "Hello".into());

    let ids = notified(&t, &message);
    assert!(ids.contains(&id("jason")), "{ids:?}");
    assert!(!ids.contains(&id("david")), "never the author: {ids:?}");
    let pushed = pushed(&t, &message);
    assert!(
        !pushed.contains(&id("jason")),
        "web push skips a live viewer: {pushed:?}"
    );
}

#[test]
fn a_member_who_ignores_the_author_is_flagged_and_gets_no_web_push() {
    let t = TestDb::new();
    let jason = id("jason");
    let before = post(&t, "designers", "david", "Before".into());
    assert!(
        pushed(&t, &before).contains(&jason),
        "{:?}",
        pushed(&t, &before)
    );

    t.write(|tx| UserBlock::set(tx, id("jason"), id("david"), true));
    let message = post(&t, "designers", "david", "After".into());

    let flagged = recipients(&t, &message);
    assert!(
        flagged.contains(&NotifiedUser {
            user_id: jason,
            ignores_author: true
        }),
        "{flagged:?}"
    );
    assert!(
        flagged
            .iter()
            .filter(|r| r.user_id != jason)
            .all(|r| !r.ignores_author),
        "{flagged:?}"
    );
    assert!(
        !pushed(&t, &message).contains(&jason),
        "{:?}",
        pushed(&t, &message)
    );
}

#[test]
fn a_mentions_room_notifies_a_real_mention_not_an_id_in_a_code_block() {
    let t = TestDb::new();
    t.write(|tx| {
        Membership::find(tx.conn(), id("jason_designers"))?
            .update_involvement(tx, Involvement::Mentions)
    });
    let jason = id("jason");

    let plain = post(&t, "designers", "david", "Hello".into());
    let code = post(
        &t,
        "designers",
        "david",
        format!(r#"<pre>data-user-id="{jason}"</pre>"#),
    );
    let mention = post(
        &t,
        "designers",
        "david",
        format!("Hey {}", mention_attachment_for(jason)),
    );

    assert!(!notified(&t, &plain).contains(&jason));
    assert!(!notified(&t, &code).contains(&jason));
    assert!(notified(&t, &mention).contains(&jason));
}

#[test]
fn every_reply_in_a_followed_thread_notifies_its_follower() {
    let t = TestDb::new();
    let thread = t.write(|tx| {
        let thread = ChannelThread::create(
            tx,
            NewChannelThread {
                room_id: id("designers"),
                creator_id: id("jz"),
                name: Some("Followed".into()),
                ..Default::default()
            },
        )?;
        ThreadMembership::join(tx, thread.id, id("jz"))?;
        ThreadMembership::join(tx, thread.id, id("jason"))?
            .update_involvement(tx, ThreadInvolvement::Everything)?;
        Ok(thread)
    });
    let reply = |text: &str| {
        let mut thread = thread.clone();
        let attributes = NewMessage {
            markdown_source: Some(text.into()),
            ..Default::default()
        };
        t.write(move |tx| thread.post_message(tx, id("jz"), attributes))
    };

    let first = reply("First");
    let second = reply("Second, while the thread is still unread");

    assert_eq!(notified(&t, &first), [id("jason")]);
    assert_eq!(notified(&t, &second), [id("jason")]);
}

#[test]
fn out_of_office_keeps_notifying_when_the_person_kept_notifications_on() {
    let t = TestDb::new();
    let away = |keep: bool| {
        t.write(move |tx| {
            tx.conn().execute(
                "UPDATE users SET ooo_until=?, ooo_notify_enabled=? WHERE id=?",
                rusqlite::params![
                    tx.now().since(jiff::SignedDuration::from_hours(1)),
                    keep,
                    id("jason")
                ],
            )?;
            Ok(())
        })
    };

    away(false);
    assert!(!notified(&t, &post(&t, "designers", "david", "Away".into())).contains(&id("jason")));
    away(true);
    assert!(notified(&t, &post(&t, "designers", "david", "Kept".into())).contains(&id("jason")));
}

#[test]
fn a_create_emits_it_and_an_edit_does_not() {
    let t = TestDb::new();
    t.sink.take();
    let mut message = post(&t, "designers", "david", "Hello".into());
    assert_eq!(emitted(&t), [message.id]);

    let changes = MessageChanges {
        body: Some(format!("Hello {}", mention_attachment_for(id("jason")))),
        ..Default::default()
    };
    t.write(move |tx| message.edit(tx, changes));
    assert_eq!(emitted(&t), Vec::<i64>::new());
}

#[test]
fn a_streaming_message_emits_it_once_at_its_finalize() {
    let t = super::channel_thread_test::frozen();
    t.write(|tx| {
        tx.conn().execute("DELETE FROM agent_grants", [])?;
        Room::find(tx.conn(), id("watercooler"))?.grant_to(tx, &[id("bender")])
    });
    let stream = |text: &'static str| {
        t.write(move |tx| {
            Message::create(
                tx,
                NewMessage {
                    room_id: id("watercooler"),
                    creator_id: id("bender"),
                    markdown_source: Some(text.into()),
                    streaming: true,
                    ..Default::default()
                },
            )
        })
    };
    t.sink.take();

    let mut loud = stream("Thinking");
    assert_eq!(
        emitted(&t),
        Vec::<i64>::new(),
        "the placeholder notifies no one"
    );
    let id = loud.id;
    t.write(move |tx| loud.finalize_stream(tx));
    t.write(move |tx| Message::find(tx.conn(), id)?.finalize_stream(tx));
    assert_eq!(emitted(&t), [id], "once, at the finalize");

    let mut quiet = stream("Never mind");
    t.write(move |tx| quiet.finalize_stream_quietly(tx));
    assert_eq!(
        emitted(&t),
        Vec::<i64>::new(),
        "a quiet finalize notifies no one"
    );
}

#[test]
fn an_active_computer_silences_the_phone_push_but_not_the_notification() {
    let t = TestDb::new();
    let jason = id("jason");
    t.write(|tx| {
        tx.conn().execute(
            "UPDATE push_subscriptions SET device_class='mobile' WHERE user_id=?",
            [id("jason")],
        )?;
        Ok(())
    });
    let thread = t.write(|tx| {
        let thread = ChannelThread::create(
            tx,
            NewChannelThread {
                room_id: id("designers"),
                creator_id: id("david"),
                name: Some("Plans".into()),
                ..Default::default()
            },
        )?;
        ThreadMembership::join(tx, thread.id, id("jason"))?
            .update_involvement(tx, ThreadInvolvement::Everything)?;
        Ok(thread)
    });
    let reply = |text: &str| {
        let mut thread = thread.clone();
        let attributes = NewMessage {
            markdown_source: Some(text.into()),
            ..Default::default()
        };
        t.write(move |tx| thread.post_message(tx, id("david"), attributes))
    };
    let thread_pushed = |message: &Message| {
        t.read(|c| {
            ChannelThread::push_recipients_with_policy(
                c,
                &BasicRichText,
                thread.id,
                message.id,
                t.now(),
            )
        })
        .into_iter()
        .map(|push| push.user_id)
        .collect::<Vec<_>>()
    };

    let room_before = post(&t, "designers", "david", "Away".into());
    let thread_before = reply("Away");
    assert!(
        pushed(&t, &room_before).contains(&jason),
        "the phone gets the room push"
    );
    assert!(
        thread_pushed(&thread_before).contains(&jason),
        "the phone gets the thread push"
    );

    t.write(|tx| {
        let session = crate::Session::start(
            tx,
            id("jason"),
            Some("Mozilla/5.0 (X11; Linux x86_64) Chrome/130.0.0.0"),
            None,
        )?;
        crate::WorkspacePresenceLease::establish_for_device(
            tx,
            id("jason"),
            session.id,
            Some(crate::DeviceClass::Desktop),
        )?;
        Ok(())
    });
    let room = post(&t, "designers", "david", "At the computer".into());
    let in_thread = reply("At the computer");

    assert!(
        !pushed(&t, &room).contains(&jason),
        "{:?}",
        pushed(&t, &room)
    );
    assert!(
        !thread_pushed(&in_thread).contains(&jason),
        "{:?}",
        thread_pushed(&in_thread)
    );
    assert!(
        notified(&t, &room).contains(&jason),
        "{:?}",
        notified(&t, &room)
    );
    assert!(
        notified(&t, &in_thread).contains(&jason),
        "{:?}",
        notified(&t, &in_thread)
    );
}

#[test]
fn every_membership_and_room_level_notifies_as_the_policy_says() {
    let t = TestDb::new();
    let (jason, designers) = (id("jason"), id("designers"));
    let messages = [
        (false, post(&t, "designers", "david", "Hello".into())),
        (
            true,
            post(&t, "designers", "david", mention_attachment_for(jason)),
        ),
    ];
    for stored in [
        Some("everything"),
        Some("mentions"),
        Some("muted"),
        Some("nothing"),
        Some("invisible"),
        None,
    ] {
        for level in [
            None,
            Some(r#""everything""#),
            Some(r#""mentions""#),
            Some(r#""nothing""#),
            Some("null"),
        ] {
            let preferences = level.map_or("{}".into(), |level| {
                format!(r#"{{"room_notification_levels":{{"{designers}":{level}}}}}"#)
            });
            t.write(move |tx| {
                tx.conn().execute(
                    "UPDATE memberships SET involvement=? WHERE room_id=? AND user_id=?",
                    rusqlite::params![stored, designers, jason],
                )?;
                tx.conn().execute(
                    "UPDATE users SET inbox_preferences=? WHERE id=?",
                    rusqlite::params![preferences, jason],
                )?;
                Ok(())
            });
            let effective = match level {
                Some("null") => Some("everything"),
                Some(level) => Some(level.trim_matches('"')),
                None => stored,
            };
            for (mentioned, message) in &messages {
                let expected = stored != Some("invisible")
                    && match effective {
                        Some("everything") => true,
                        Some("mentions" | "muted") => *mentioned,
                        _ => false,
                    };
                assert_eq!(
                    notified(&t, message).contains(&jason),
                    expected,
                    "stored {stored:?}, level {level:?}, mentioned {mentioned}"
                );
            }
        }
    }
}
