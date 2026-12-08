//! `test/models/channel_thread_messages_count_test.rb`, `message_conversations_test.rb`,
//! `thread_tag_test.rb`, and the core `ChannelThread` rules they lean on (validations, the
//! lifecycle, `receive`, the stale sweep, thread memberships).

use super::*;
use crate::broadcasts::Broadcast;
use crate::models::channel_thread::{PushMessageJob, ThreadVisibility, thread_base_push};
use crate::{
    ChannelThread, Error, Involvement, Membership, Message, NewChannelThread, NewMessage, Room,
    RoomType, ThreadInvolvement, ThreadMembership, ThreadStatus, ThreadTag, Timeline,
};

/// `TestDb::new()` with time frozen, so timestamps compare exactly.
pub(super) fn frozen() -> TestDb {
    let t = TestDb::new();
    t.clock.travel_to(t.now());
    t
}

pub(super) fn markdown(room: &str, creator: &str, text: &str) -> NewMessage {
    NewMessage {
        room_id: id(room),
        creator_id: id(creator),
        markdown_source: Some(text.into()),
        ..Default::default()
    }
}

pub(super) fn post_root(t: &TestDb, room: &str, creator: &str, text: &str) -> Message {
    let attributes = markdown(room, creator, text);
    t.write(move |tx| Message::create(tx, attributes))
}

pub(super) fn create_thread(
    t: &TestDb,
    room: &str,
    creator: &str,
    parent_message_id: Option<i64>,
    name: Option<&str>,
) -> ChannelThread {
    let attributes = NewChannelThread {
        room_id: id(room),
        creator_id: id(creator),
        parent_message_id,
        name: name.map(Into::into),
        ..Default::default()
    };
    t.write(move |tx| ChannelThread::create(tx, attributes))
}

pub(super) fn post_reply(t: &TestDb, thread_id: i64, creator: &str, text: &str) -> Message {
    let creator_id = id(creator);
    let attributes = NewMessage {
        markdown_source: Some(text.into()),
        ..Default::default()
    };
    t.write(move |tx| {
        ChannelThread::find(tx.conn(), thread_id)?.post_message(tx, creator_id, attributes)
    })
}

fn thread(t: &TestDb, id: i64) -> ChannelThread {
    t.read(|c| ChannelThread::find(c, id))
}

fn message(t: &TestDb, id: i64) -> Message {
    t.read(|c| Message::find(c, id))
}

/// The thread indicator replaces broadcast since `from` (an index into the recorded events).
fn indicators(t: &TestDb, from: usize) -> Vec<(String, i64)> {
    t.events()[from..]
        .iter()
        .filter_map(|event| match event.as_broadcast()? {
            Broadcast::ThreadIndicator {
                message_id,
                reply_count,
            } => {
                let parent = t.read(|conn| Message::find(conn, message_id));
                Some((
                    format!("thread_indicator_message_{}", parent.client_message_id),
                    reply_count,
                ))
            }
            _ => None,
        })
        .collect()
}

struct Counted {
    t: TestDb,
    parent: Message,
    thread: ChannelThread,
}

/// `setup`: a thread on `messages(:third)` in designers.
fn counted() -> Counted {
    let t = frozen();
    let parent = message(&t, id("third"));
    let thread = create_thread(&t, "designers", "jz", Some(parent.id), Some("Counted"));
    Counted { t, parent, thread }
}

fn indicator_target(parent: &Message) -> String {
    format!("thread_indicator_message_{}", parent.client_message_id)
}

// channel_thread_messages_count_test.rb

#[test]
fn a_new_thread_starts_at_zero() {
    let c = counted();
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 0);
}

#[test]
fn posting_a_reply_counts_it_and_bumps_the_parent_message() {
    let c = counted();
    let stamp = message(&c.t, c.parent.id).updated_at;
    c.t.travel(60);
    post_reply(&c.t, c.thread.id, "jz", "First");
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 1);
    assert!(message(&c.t, c.parent.id).updated_at > stamp);
}

#[test]
fn the_counter_refresh_leaves_the_threads_own_updated_at_alone() {
    let c = counted();
    let reply = post_reply(&c.t, c.thread.id, "jz", "First");
    let stamp = thread(&c.t, c.thread.id).updated_at;
    c.t.travel(60);
    c.t.write(move |tx| reply.destroy(tx));
    let after = thread(&c.t, c.thread.id);
    assert_eq!(after.messages_count, 0);
    assert_eq!(after.updated_at, stamp);
}

#[test]
fn deleting_an_older_reply_lowers_the_count() {
    let c = counted();
    let older = post_reply(&c.t, c.thread.id, "jz", "Older");
    post_reply(&c.t, c.thread.id, "jz", "Newer");
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 2);
    c.t.write(move |tx| older.destroy(tx));
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 1);
}

#[test]
fn system_notes_never_count() {
    let c = counted();
    post_reply(&c.t, c.thread.id, "jz", "Real");
    let attributes = NewMessage {
        thread_id: Some(c.thread.id),
        system_note: true,
        ..markdown("designers", "jz", "pinned a message")
    };
    c.t.write(move |tx| Message::create(tx, attributes));
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 1);
}

fn start_stream(c: &Counted, client_message_id: &str) -> Message {
    let bender = id("bender");
    let room_id = id("designers");
    c.t.write(move |tx| Room::find(tx.conn(), room_id)?.grant_to(tx, &[bender]));
    let attributes = NewMessage {
        client_message_id: Some(client_message_id.into()),
        streaming: true,
        markdown_source: Some("Thinking".into()),
        ..Default::default()
    };
    let thread_id = c.thread.id;
    c.t.write(move |tx| {
        ChannelThread::find(tx.conn(), thread_id)?.post_message(tx, bender, attributes)
    })
}

/// "a streaming reply counts only once it finalizes" and "a quietly finalized stream counts
/// too": both go through `claim_stream_finalized!`, which is what counts it.
#[test]
fn a_streaming_reply_counts_only_once_its_finalize_claim_lands() {
    let c = counted();
    let mut stream = start_stream(&c, "counter-stream");
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 0);
    assert!(c.t.write(move |tx| stream.claim_stream_finalized(tx)));
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 1);
}

#[test]
fn a_second_finalize_claim_loses() {
    let c = counted();
    let stream = start_stream(&c, "counter-stream-twice");
    let mut first = stream.clone();
    assert!(c.t.write(move |tx| first.claim_stream_finalized(tx)));
    let mut second = stream;
    assert!(!c.t.write(move |tx| second.claim_stream_finalized(tx)));
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 1);
}

#[test]
fn deleting_a_streaming_reply_leaves_the_count_alone() {
    let c = counted();
    post_reply(&c.t, c.thread.id, "jz", "Done");
    let stream = start_stream(&c, "counter-dropped-stream");
    c.t.write(move |tx| stream.destroy(tx));
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 1);
}

#[test]
fn the_count_heals_from_the_rows_after_a_missed_refresh() {
    let c = counted();
    post_reply(&c.t, c.thread.id, "jz", "One");
    let thread_id = c.thread.id;
    c.t.write(move |tx| {
        Ok(tx.conn().execute(
            "UPDATE channel_threads SET messages_count = 42 WHERE id = ?",
            [thread_id],
        )?)
    });
    post_reply(&c.t, c.thread.id, "jz", "Two");
    assert_eq!(thread(&c.t, c.thread.id).messages_count, 2);
}

#[test]
fn destroying_the_thread_with_its_replies_succeeds_and_stamps_the_parent() {
    let c = counted();
    post_reply(&c.t, c.thread.id, "jz", "One");
    post_reply(&c.t, c.thread.id, "jz", "Two");
    let stamp = message(&c.t, c.parent.id).updated_at;
    c.t.travel(60);
    let doomed = thread(&c.t, c.thread.id);
    c.t.write(move |tx| doomed.destroy(tx));
    assert!(
        c.t.read(|conn| ChannelThread::find_by_id(conn, c.thread.id))
            .is_none()
    );
    assert!(message(&c.t, c.parent.id).updated_at > stamp);
    assert_eq!(
        c.t.read(|conn| crate::sql::count(
            conn,
            "SELECT COUNT(*) FROM messages WHERE thread_id IS NOT NULL",
            []
        )),
        0
    );
}

#[test]
fn a_posted_reply_broadcasts_the_parents_indicator_with_the_new_count() {
    let c = counted();
    let from = c.t.events().len();
    post_reply(&c.t, c.thread.id, "jz", "First");
    assert_eq!(
        indicators(&c.t, from),
        vec![(indicator_target(&c.parent), 1)]
    );
    assert_eq!(c.parent.room_id, id("designers"));
}

#[test]
fn a_deleted_reply_broadcasts_the_lowered_count() {
    let c = counted();
    let older = post_reply(&c.t, c.thread.id, "jz", "Older");
    post_reply(&c.t, c.thread.id, "jz", "Newer");
    let from = c.t.events().len();
    c.t.write(move |tx| older.destroy(tx));
    assert_eq!(
        indicators(&c.t, from),
        vec![(indicator_target(&c.parent), 1)]
    );
}

#[test]
fn deleting_the_last_reply_broadcasts_a_hidden_indicator() {
    let c = counted();
    let reply = post_reply(&c.t, c.thread.id, "jz", "Only");
    let from = c.t.events().len();
    c.t.write(move |tx| reply.destroy(tx));
    assert_eq!(
        indicators(&c.t, from),
        vec![(indicator_target(&c.parent), 0)]
    );
}

#[test]
fn a_finalized_thread_stream_broadcasts_the_parents_indicator() {
    let c = counted();
    let mut stream = start_stream(&c, "counter-broadcast-stream");
    let from = c.t.events().len();
    c.t.write(move |tx| stream.claim_stream_finalized(tx));
    assert_eq!(
        indicators(&c.t, from),
        vec![(indicator_target(&c.parent), 1)]
    );
}

#[test]
fn deleting_the_thread_broadcasts_a_hidden_indicator() {
    let c = counted();
    post_reply(&c.t, c.thread.id, "jz", "One");
    let from = c.t.events().len();
    let doomed = thread(&c.t, c.thread.id);
    c.t.write(move |tx| doomed.destroy(tx));
    assert_eq!(
        indicators(&c.t, from),
        vec![(indicator_target(&c.parent), 0)]
    );
}

#[test]
fn a_system_note_in_the_thread_broadcasts_nothing() {
    let c = counted();
    post_reply(&c.t, c.thread.id, "jz", "Real");
    let from = c.t.events().len();
    let attributes = NewMessage {
        thread_id: Some(c.thread.id),
        system_note: true,
        ..markdown("designers", "jz", "note")
    };
    c.t.write(move |tx| Message::create(tx, attributes));
    assert_eq!(indicators(&c.t, from), vec![]);
}

// message_conversations_test.rb

#[test]
fn deleting_a_replied_to_message_leaves_a_body_less_tombstone() {
    let t = frozen();
    let source = post_root(&t, "designers", "jason", "Original body");
    let reply_attributes = NewMessage {
        reply_to_message_id: Some(source.id),
        ..markdown("designers", "jz", "Reply body")
    };
    let reply = t.write(move |tx| Message::create(tx, reply_attributes));
    t.write(move |tx| source.destroy(tx));
    let reply = message(&t, reply.id);
    assert!(reply.reply());
    assert_eq!(reply.reply_to_message_id, None);
    assert!(reply.reply_target_deleted_at.is_some());
    assert_eq!(
        t.read(|c| reply.plain_text_body(c, &BasicRichText)),
        "Reply body"
    );
}

#[test]
fn replies_must_remain_in_their_root_stream_or_thread_except_a_thread_starter() {
    let t = frozen();
    let starter = post_root(&t, "designers", "jason", "Starter");
    let other_root = post_root(&t, "designers", "jason", "Elsewhere");
    let thread = create_thread(&t, "designers", "jz", Some(starter.id), Some("Discussion"));
    let thread_id = thread.id;
    t.write(move |tx| ThreadMembership::join(tx, thread_id, id("jz")));

    let to_starter = NewMessage {
        thread_id: Some(thread.id),
        reply_to_message_id: Some(starter.id),
        ..markdown("designers", "jz", "Allowed")
    };
    assert!(t.read(|c| Message::validate(c, &to_starter)).is_empty());

    let to_other = NewMessage {
        thread_id: Some(thread.id),
        reply_to_message_id: Some(other_root.id),
        ..markdown("designers", "jz", "Rejected")
    };
    let errors = t.read(|c| Message::validate(c, &to_other));
    assert_eq!(
        errors.on("reply_to_message"),
        vec!["must be in the same conversation"]
    );

    // And a root reply can't point into a thread.
    let in_thread = post_reply(&t, thread.id, "jz", "Threaded");
    let root_to_thread = NewMessage {
        reply_to_message_id: Some(in_thread.id),
        ..markdown("designers", "jz", "Out")
    };
    assert_eq!(
        t.read(|c| Message::validate(c, &root_to_thread))
            .on("reply_to_message"),
        vec!["must be in the same conversation"]
    );
}

#[test]
fn thread_push_notification_opens_the_parent_room_at_the_thread_message() {
    let t = frozen();
    let thread = create_thread(&t, "designers", "jz", None, Some("Push target"));
    let thread_id = thread.id;
    t.write(move |tx| {
        ThreadMembership::join(tx, thread_id, id("jz"))?;
        ThreadMembership::join(tx, thread_id, id("jason"))?
            .update_involvement(tx, ThreadInvolvement::Everything)?;
        ThreadMembership::join(tx, thread_id, id("kevin"))?
            .update_involvement(tx, ThreadInvolvement::Everything)?;
        let mut kevin =
            Membership::find_by_room_and_user(tx.conn(), id("designers"), id("kevin"))?.unwrap();
        kevin.update_involvement(tx, Involvement::Invisible)
    });
    let attributes = NewMessage {
        client_message_id: Some("thread-push-target".into()),
        markdown_source: Some("Open here".into()),
        ..Default::default()
    };
    let message = t.write(move |tx| {
        ChannelThread::find(tx.conn(), thread_id)?.post_message(tx, id("jz"), attributes)
    });

    let pushes = t.read(|c| {
        ChannelThread::push_recipients(c, &BasicRichText, thread_id, message.id, &thread_base_push)
    });
    assert_eq!(pushes.len(), 1);
    let push = &pushes[0];
    assert_eq!(push.user_id, id("jason"));
    assert_eq!(
        push.payload.path,
        format!(
            "/rooms/{}?message_id={}&thread={}",
            id("designers"),
            message.id,
            thread_id
        )
    );
    assert_eq!(push.tag, format!("room-{}", id("designers")));
    assert_eq!(push.payload.title, "Push target");
    assert_eq!(push.payload.body, "JZ: Open here");
    assert!(push.subscriptions.iter().all(|s| s.user_id == id("jason")));
}

// thread_tag_test.rb

fn board_post(t: &TestDb, name: &'static str) -> ChannelThread {
    let david = id("david");
    t.write(move |tx| {
        let room = match Room::for_user_of_type(tx.conn(), david, RoomType::Board)?
            .into_iter()
            .next()
        {
            Some(room) => room,
            None => Room::create_for(tx, RoomType::Board, Some("Launch"), david, &[david])?,
        };
        ChannelThread::create(
            tx,
            NewChannelThread {
                room_id: room.id,
                creator_id: david,
                name: Some(name.into()),
                work_status: Some("planned".into()),
                ..Default::default()
            },
        )
    })
}

#[test]
fn tag_name_is_required_lowercase_and_limited_in_length() {
    let t = frozen();
    let post = board_post(&t, "Tagged post");
    let errors = |name: String| t.read(|c| ThreadTag::validate(c, post.id, &name));
    assert!(errors("".into()).on("name").contains(&"can't be blank"));
    assert!(!errors("Needs Work!".into()).is_empty());
    assert!(!errors("a".repeat(31)).is_empty());
    assert!(errors("api-v2".into()).is_empty());
}

#[test]
fn tag_names_are_unique_per_post_but_reusable_across_posts() {
    let t = frozen();
    let post = board_post(&t, "Tagged post");
    t.write(move |tx| ThreadTag::create(tx, post.id, "bug"));
    let other = board_post(&t, "Other post");
    assert!(
        !t.read(|c| ThreadTag::validate(c, post.id, "bug"))
            .is_empty()
    );
    assert!(
        t.read(|c| ThreadTag::validate(c, other.id, "bug"))
            .is_empty()
    );
}

// The core rules the tests above lean on.

#[test]
fn threads_take_a_default_name_from_the_parents_first_line() {
    let t = frozen();
    let long = format!("{}\nsecond line", "x".repeat(120));
    let parent = post_root(&t, "designers", "jason", &long);
    let named = create_thread(&t, "designers", "jz", Some(parent.id), None);
    assert_eq!(named.name, format!("{}…", "x".repeat(99)));
    assert_eq!(named.name.chars().count(), 100);
    let unnamed = create_thread(&t, "designers", "jz", None, None);
    assert_eq!(unnamed.name, "New thread");
    assert_eq!(unnamed.auto_archive_after_minutes, 4320);
    assert_eq!(unnamed.last_activity_at, t.now());
}

#[test]
fn threads_validate_their_room_parent_and_board_state() {
    let t = frozen();
    // A direct conversation takes public threads, never private ones: it's already private.
    let direct = NewChannelThread {
        room_id: id("david_and_kevin"),
        creator_id: id("david"),
        name: Some("DM".into()),
        ..Default::default()
    };
    let created = t.write(move |tx| ChannelThread::create(tx, direct));
    assert_eq!(created.visibility, ThreadVisibility::Public);
    let private = NewChannelThread {
        room_id: id("david_and_kevin"),
        creator_id: id("david"),
        name: Some("Secret".into()),
        visibility: ThreadVisibility::Private,
        ..Default::default()
    };
    let error = t
        .try_write(move |tx| ChannelThread::create(tx, private))
        .unwrap_err();
    let Error::RecordInvalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(
        errors.on("visibility"),
        vec!["can't be private in a direct room"]
    );

    let elsewhere = post_root(&t, "pets", "david", "Elsewhere");
    let wrong_parent = NewChannelThread {
        room_id: id("designers"),
        creator_id: id("david"),
        parent_message_id: Some(elsewhere.id),
        ..Default::default()
    };
    let Error::RecordInvalid(errors) = t
        .try_write(move |tx| ChannelThread::create(tx, wrong_parent))
        .unwrap_err()
    else {
        panic!()
    };
    assert_eq!(
        errors.on("parent_message"),
        vec!["must be a root message in the parent room"]
    );

    let bad_archive = NewChannelThread {
        room_id: id("designers"),
        creator_id: id("david"),
        name: Some("x".into()),
        auto_archive_after_minutes: Some(5),
        ..Default::default()
    };
    let Error::RecordInvalid(errors) = t
        .try_write(move |tx| ChannelThread::create(tx, bad_archive))
        .unwrap_err()
    else {
        panic!()
    };
    assert_eq!(
        errors.on("auto_archive_after_minutes"),
        vec!["is not included in the list"]
    );

    let david = id("david");
    let board =
        t.write(move |tx| Room::create_for(tx, RoomType::Board, Some("Work"), david, &[david]));
    let untracked = NewChannelThread {
        room_id: board.id,
        creator_id: david,
        name: Some("Post".into()),
        tag_names: Some(vec!["A".into(), "b c".into(), " a ".into()]),
        ..Default::default()
    };
    let Error::RecordInvalid(errors) = t
        .try_write(move |tx| ChannelThread::create(tx, untracked))
        .unwrap_err()
    else {
        panic!()
    };
    assert_eq!(errors.on("work_status"), vec!["must be tracked in a board"]);
    assert_eq!(
        errors.on("tags"),
        vec!["use lowercase letters, digits, and hyphens"]
    );

    let tagged = NewChannelThread {
        room_id: board.id,
        creator_id: david,
        name: Some("Post".into()),
        work_status: Some("planned".into()),
        tag_names: Some(vec!["Bug".into(), "bug".into(), " ".into(), "ui".into()]),
        ..Default::default()
    };
    let post = t.write(move |tx| ChannelThread::create(tx, tagged));
    assert_eq!(t.read(|c| post.tag_names(c)), vec!["bug", "ui"]);
    assert_eq!(post.work_status_changed_at, Some(t.now()));
}

#[test]
fn threads_go_stale_and_the_next_thread_write_closes_them() {
    let t = frozen();
    let stale = create_thread(&t, "designers", "jz", None, Some("Quiet"));
    let busy = create_thread(&t, "designers", "jz", None, Some("Busy"));
    assert_eq!(t.read(|c| stale.status(c, t.now())), ThreadStatus::Active);

    t.travel(4320 * 60);
    // Reads report it closed before anything persists it.
    assert_eq!(t.read(|c| stale.status(c, t.now())), ThreadStatus::Closed);
    assert_eq!(thread(&t, stale.id).closed_at, None);

    // A post to a sibling thread runs the room's sweep after commit.
    post_reply(&t, busy.id, "jz", "Still here");
    assert_eq!(thread(&t, stale.id).closed_at, Some(t.now()));
    assert_eq!(thread(&t, busy.id).closed_at, None);
    assert_eq!(thread(&t, busy.id).last_activity_at, t.now());
}

#[test]
fn boards_never_go_stale() {
    let t = frozen();
    let post = board_post(&t, "Forever");
    t.travel(10_080 * 60 * 2);
    assert!(!t.read(|c| post.stale(c, t.now())));
    assert_eq!(t.write(|tx| ChannelThread::close_stale_in(tx, None)), 0);
}

#[test]
fn posting_reopens_a_closed_thread_and_refuses_a_locked_one() {
    let t = frozen();
    let created = create_thread(&t, "designers", "jz", None, Some("Lifecycle"));
    let thread_id = created.id;
    t.write(move |tx| ChannelThread::find(tx.conn(), thread_id)?.close(tx));
    assert_eq!(
        t.read(|c| thread(&t, thread_id).status(c, t.now())),
        ThreadStatus::Closed
    );
    post_reply(&t, thread_id, "jz", "Back");
    assert_eq!(thread(&t, thread_id).closed_at, None);

    t.write(move |tx| ChannelThread::find(tx.conn(), thread_id)?.lock_conversation(tx));
    let locked = thread(&t, thread_id);
    assert_eq!(t.read(|c| locked.status(c, t.now())), ThreadStatus::Locked);
    assert!(locked.closed_at.is_some());
    let attributes = NewMessage {
        markdown_source: Some("Nope".into()),
        ..Default::default()
    };
    let error = t
        .try_write(move |tx| {
            ChannelThread::find(tx.conn(), thread_id)?.post_message(tx, id("jz"), attributes)
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "This thread is locked");

    // Closing a locked thread changes nothing; unlocking reopens it.
    let before = thread(&t, thread_id);
    t.write(move |tx| ChannelThread::find(tx.conn(), thread_id)?.close(tx));
    assert_eq!(thread(&t, thread_id), before);
    t.travel(4320 * 60);
    t.write(move |tx| ChannelThread::find(tx.conn(), thread_id)?.unlock_conversation(tx));
    let unlocked = thread(&t, thread_id);
    assert_eq!((unlocked.locked_at, unlocked.closed_at), (None, None));
    assert_eq!(
        unlocked.last_activity_at,
        t.now(),
        "a stale unlock gets fresh activity"
    );
}

#[test]
fn reopen_revives_a_stale_thread() {
    let t = frozen();
    let created = create_thread(&t, "designers", "jz", None, Some("Stale"));
    t.travel(60 * 60 * 24 * 4);
    let thread_id = created.id;
    t.write(move |tx| ChannelThread::find(tx.conn(), thread_id)?.reopen(tx));
    let reopened = thread(&t, thread_id);
    assert_eq!(
        t.read(|c| reopened.status(c, t.now())),
        ThreadStatus::Active
    );
    assert_eq!(reopened.last_activity_at, t.now());
}

#[test]
fn posting_requires_room_membership_and_joins_the_thread() {
    let t = frozen();
    let created = create_thread(&t, "designers", "jz", None, Some("Members"));
    let thread_id = created.id;
    // Bender isn't in designers.
    let attributes = NewMessage {
        markdown_source: Some("Hi".into()),
        ..Default::default()
    };
    let error = t
        .try_write(move |tx| {
            ChannelThread::find(tx.conn(), thread_id)?.post_message(tx, id("bender"), attributes)
        })
        .unwrap_err();
    assert!(
        matches!(error, Error::RecordNotFound("Membership")),
        "{error:?}"
    );
    assert!(
        t.try_write(move |tx| ThreadMembership::join(tx, thread_id, id("bender")))
            .is_err()
    );

    post_reply(&t, thread_id, "kevin", "Hello");
    let membership = t
        .read(|c| ThreadMembership::find_by_thread_and_user(c, thread_id, id("kevin")))
        .unwrap();
    assert_eq!(membership.involvement, ThreadInvolvement::Mentions);
    assert_eq!(membership.joined_at, t.now());
}

#[test]
fn receiving_marks_other_members_unread_broadcasts_and_enqueues_the_push() {
    let t = frozen();
    let created = create_thread(&t, "designers", "jz", None, Some("Unread"));
    let thread_id = created.id;
    t.write(move |tx| {
        ThreadMembership::join(tx, thread_id, id("jason"))?;
        ThreadMembership::join(tx, thread_id, id("kevin"))
    });
    // Kevin leaves the room: his thread membership goes with it.
    t.write(move |tx| {
        Membership::find_by_room_and_user(tx.conn(), id("designers"), id("kevin"))?
            .unwrap()
            .destroy(tx)
    });
    assert!(
        t.read(|c| ThreadMembership::find_by_thread_and_user(c, thread_id, id("kevin")))
            .is_none()
    );

    let from = t.events().len();
    t.travel(5);
    let reply = post_reply(&t, thread_id, "jz", "News");
    let jason = t
        .read(|c| ThreadMembership::find_by_thread_and_user(c, thread_id, id("jason")))
        .unwrap();
    assert_eq!(jason.unread_at, Some(reply.created_at));
    let jz = t
        .read(|c| ThreadMembership::find_by_thread_and_user(c, thread_id, id("jz")))
        .unwrap();
    assert_eq!(jz.unread_at, None);

    let events = t.events()[from..].to_vec();
    let cable: Vec<_> = events
        .iter()
        .filter_map(|e| match e.as_broadcast()? {
            Broadcast::Cable { stream, payload } => Some((stream.clone(), payload.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        cable,
        vec![(
            format!("user_{}_unread_threads", id("jason")),
            serde_json::json!({ "threadId": thread_id, "roomId": id("designers") })
        )]
    );
    let jobs: Vec<PushMessageJob> = events
        .iter()
        .filter_map(|e| e.as_job::<PushMessageJob>())
        .collect();
    assert_eq!(
        jobs,
        vec![PushMessageJob {
            thread_id,
            message_id: reply.id
        }]
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::PushMessage { .. })),
        "a thread reply doesn't push the room"
    );

    let mut jason = jason;
    t.write(move |tx| jason.read(tx));
    assert!(!t.read(|c| ChannelThread::find(c, thread_id)?.unread_for(c, id("jason"))));
}

/// Reading a thread records the unfiltered committed-message floor, even when already read.
/// An already-read thread keeps its timestamp and future replies still become unread.
#[test]
fn reading_a_thread_records_how_far_it_was_read() {
    let t = frozen();
    let thread_id = create_thread(&t, "designers", "jz", None, Some("Read through")).id;
    let joined = t.write(move |tx| ThreadMembership::join(tx, thread_id, id("jason")));
    assert_eq!(joined.last_read_message_id, None);

    t.travel(5);
    let first = post_reply(&t, thread_id, "jz", "One");
    let mut jason = t
        .read(|c| ThreadMembership::find_by_thread_and_user(c, thread_id, id("jason")))
        .unwrap();
    t.write(move |tx| jason.read(tx).map(|()| jason));
    let jason = t
        .read(|c| ThreadMembership::find_by_thread_and_user(c, thread_id, id("jason")))
        .unwrap();
    assert_eq!(
        (jason.unread_at, jason.last_read_message_id),
        (None, Some(first.id))
    );

    t.travel(5);
    let elsewhere = post_root(&t, "designers", "jz", "Elsewhere");
    let mut again = jason.clone();
    t.write(move |tx| again.read(tx).map(|()| again));
    let unchanged = t
        .read(|c| ThreadMembership::find_by_thread_and_user(c, thread_id, id("jason")))
        .unwrap();
    assert_eq!(unchanged.last_read_message_id, Some(elsewhere.id));
    assert_eq!(unchanged.updated_at, jason.updated_at);

    t.travel(5);
    let second = post_reply(&t, thread_id, "jz", "Two");
    let mut unread = t
        .read(|c| ThreadMembership::find_by_thread_and_user(c, thread_id, id("jason")))
        .unwrap();
    assert!(unread.unread());
    t.write(move |tx| unread.read(tx).map(|()| unread));
    let read = t
        .read(|c| ThreadMembership::find_by_thread_and_user(c, thread_id, id("jason")))
        .unwrap();
    assert_eq!(read.last_read_message_id, Some(second.id));
}

#[test]
fn the_room_timeline_leaves_thread_messages_out() {
    let t = frozen();
    let root = post_root(&t, "designers", "jz", "Root");
    let created = create_thread(&t, "designers", "jz", Some(root.id), None);
    let reply = post_reply(&t, created.id, "jz", "Threaded");
    let room_page = t.read(|c| Message::last_page(c, Timeline::Room(id("designers"))));
    assert!(room_page.iter().any(|m| m.id == root.id));
    assert!(!room_page.iter().any(|m| m.id == reply.id));
    let thread_page = t.read(|c| Message::last_page(c, Timeline::Thread(created.id)));
    assert_eq!(
        thread_page.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![reply.id]
    );
}

fn involvement_of(t: &TestDb, thread_id: i64, user: &str) -> Option<ThreadMembership> {
    let user_id = id(user);
    t.read(move |c| ThreadMembership::find_by_thread_and_user(c, thread_id, user_id))
}

/// A direct room's default involvement is `everything`, and its threads follow it: starting one
/// joins every human member, so a reply that mentions nobody still reaches the other person as
/// an unread thread, a followed-thread Activity item and a push. The room's own last root
/// message stays the conversation's preview.
#[test]
fn direct_threads_reach_every_member_without_a_mention() {
    let t = frozen();
    let root = post_root(&t, "david_and_kevin", "kevin", "Lunch plans?");
    let thread = create_thread(&t, "david_and_kevin", "david", Some(root.id), None);
    for user in ["david", "kevin"] {
        assert_eq!(
            involvement_of(&t, thread.id, user).map(|m| m.involvement),
            Some(ThreadInvolvement::Everything),
            "{user}"
        );
    }

    let reply = post_reply(&t, thread.id, "david", "Tacos at noon");
    let kevin = involvement_of(&t, thread.id, "kevin").unwrap();
    assert_eq!(kevin.unread_at, Some(reply.created_at));
    assert!(
        involvement_of(&t, thread.id, "david")
            .unwrap()
            .unread_at
            .is_none()
    );

    let pushed = t.write({
        let reply = reply.clone();
        move |tx| ChannelThread::notified_user_ids(tx.conn(), tx.rich_text(), &reply, tx.now())
    });
    assert_eq!(pushed, vec![id("kevin")]);

    let items = t.write({
        let reply = reply.clone();
        move |tx| crate::ActivityItem::record_message(tx, &reply)
    });
    let items: Vec<_> = items
        .iter()
        .map(|item| (item.user_id, item.event_type.as_str()))
        .collect();
    assert_eq!(items, vec![(id("kevin"), "thread_activity")]);

    // The thread reply never becomes the room's newest root message.
    let room = id("david_and_kevin");
    let newest: i64 = t.read(move |c| {
        Ok(c.query_row(
            "SELECT id FROM messages WHERE room_id=? AND thread_id IS NULL ORDER BY created_at DESC, id DESC LIMIT 1",
            [room],
            |row| row.get(0),
        )?)
    });
    assert_eq!(newest, root.id);
}

/// A direct room created by `creator` for `members`, with a thread `starter` opens on a root
/// message, as the API does it.
fn direct_thread(t: &TestDb, creator: &str, members: &[&str], starter: &str) -> ChannelThread {
    let creator_id = id(creator);
    let starter_id = id(starter);
    let member_ids: Vec<i64> = members.iter().map(|member| id(member)).collect();
    t.write(move |tx| {
        let room = Room::create_for(tx, RoomType::Direct, None, creator_id, &member_ids)?;
        let root = Message::create(
            tx,
            NewMessage {
                room_id: room.id,
                creator_id: starter_id,
                markdown_source: Some("Group plans".into()),
                ..Default::default()
            },
        )?;
        ChannelThread::create(
            tx,
            NewChannelThread {
                room_id: room.id,
                creator_id: starter_id,
                parent_message_id: Some(root.id),
                ..Default::default()
            },
        )
    })
}

fn deactivate(t: &TestDb, user: &str) {
    let user_id = id(user);
    t.write(move |tx| {
        tx.conn()
            .execute("UPDATE users SET status = 1 WHERE id = ?", [user_id])?;
        Ok(())
    });
}

/// Bots and deactivated people in the conversation aren't enrolled when a thread starts.
#[test]
fn direct_threads_enroll_only_active_humans() {
    let t = frozen();
    deactivate(&t, "jz");
    let thread = direct_thread(&t, "david", &["david", "kevin", "bender", "jz"], "kevin");
    for (user, enrolled) in [
        ("david", true),
        ("kevin", true),
        ("bender", false),
        ("jz", false),
    ] {
        assert_eq!(
            involvement_of(&t, thread.id, user).map(|m| m.involvement),
            enrolled.then_some(ThreadInvolvement::Everything),
            "{user}"
        );
    }
}

/// Someone added to a group conversation joins its existing threads right away, involved in
/// everything; a member who turned a thread down keeps their choice, and bots and deactivated
/// people added with them aren't enrolled.
#[test]
fn people_added_to_a_group_join_its_threads() {
    let t = frozen();
    let thread = direct_thread(&t, "david", &["david", "kevin"], "david");
    let (thread_id, room_id, kevin) = (thread.id, thread.room_id, id("kevin"));
    t.write(move |tx| {
        ThreadMembership::find_by_thread_and_user(tx.conn(), thread_id, kevin)?
            .unwrap()
            .update_involvement(tx, ThreadInvolvement::Nothing)
    });
    deactivate(&t, "jz");
    let added = [id("jason"), id("bender"), id("jz"), kevin];
    t.write(move |tx| Room::find(tx.conn(), room_id)?.grant_to(tx, &added));

    let jason = involvement_of(&t, thread_id, "jason").expect("Jason joins before any reply");
    assert_eq!(jason.involvement, ThreadInvolvement::Everything);
    assert!(involvement_of(&t, thread_id, "bender").is_none());
    assert!(involvement_of(&t, thread_id, "jz").is_none());
    assert_eq!(
        involvement_of(&t, thread_id, "kevin").unwrap().involvement,
        ThreadInvolvement::Nothing
    );

    let reply = post_reply(&t, thread_id, "david", "Saturday?");
    assert_eq!(
        involvement_of(&t, thread_id, "jason").unwrap().unread_at,
        Some(reply.created_at)
    );
}

/// Leaving a direct thread sticks: later replies don't bring the person back. Joining again, or
/// replying, follows it for everything once more.
#[test]
fn leaving_a_direct_thread_stays_left_until_rejoined() {
    let t = frozen();
    let thread = direct_thread(&t, "david", &["david", "kevin", "jason"], "david");
    let (thread_id, kevin, jason) = (thread.id, id("kevin"), id("jason"));
    t.write(move |tx| {
        tx.conn().execute(
            "DELETE FROM thread_memberships WHERE thread_id = ? AND user_id IN (?, ?)",
            [thread_id, kevin, jason],
        )?;
        Ok(())
    });

    post_reply(&t, thread_id, "david", "Anyone?");
    assert!(involvement_of(&t, thread_id, "kevin").is_none());
    assert!(involvement_of(&t, thread_id, "jason").is_none());

    let joined = t.write(move |tx| ThreadMembership::join(tx, thread_id, kevin));
    assert_eq!(joined.involvement, ThreadInvolvement::Everything);
    post_reply(&t, thread_id, "jason", "Me");
    assert_eq!(
        involvement_of(&t, thread_id, "jason").unwrap().involvement,
        ThreadInvolvement::Everything
    );
}

/// Granting a group to people who are already in it leaves their thread choices alone: only the
/// people the grant adds join its threads.
#[test]
fn granting_existing_members_again_keeps_them_out_of_threads_they_left() {
    let t = frozen();
    let thread = direct_thread(&t, "david", &["david", "kevin"], "david");
    let (thread_id, room_id, kevin) = (thread.id, thread.room_id, id("kevin"));
    t.write(move |tx| {
        tx.conn().execute(
            "DELETE FROM thread_memberships WHERE thread_id = ? AND user_id = ?",
            [thread_id, kevin],
        )?;
        Ok(())
    });

    let granted = [kevin, id("jason")];
    t.write(move |tx| Room::find(tx.conn(), room_id)?.grant_to(tx, &granted));
    assert!(involvement_of(&t, thread_id, "kevin").is_none());
    assert_eq!(
        involvement_of(&t, thread_id, "jason").unwrap().involvement,
        ThreadInvolvement::Everything
    );
}

/// A bot joining a direct thread, and anyone joining a channel thread, start at mentions.
#[test]
fn only_people_join_direct_threads_for_everything() {
    let t = frozen();
    let thread = direct_thread(&t, "david", &["david", "kevin", "bender"], "david");
    let (thread_id, bender) = (thread.id, id("bender"));
    let joined = t.write(move |tx| ThreadMembership::join(tx, thread_id, bender));
    assert_eq!(joined.involvement, ThreadInvolvement::Mentions);

    let root = post_root(&t, "designers", "david", "Channel plans");
    let channel = create_thread(&t, "designers", "david", Some(root.id), None);
    let (channel_id, kevin) = (channel.id, id("kevin"));
    let joined = t.write(move |tx| ThreadMembership::join(tx, channel_id, kevin));
    assert_eq!(joined.involvement, ThreadInvolvement::Mentions);
}

/// In a direct room the room's creator only sent its first message: the thread's creator and
/// administrators moderate its threads, never the other person.
#[test]
fn direct_threads_are_moderated_by_their_creator_not_the_rooms() {
    let t = frozen();
    let thread = direct_thread(&t, "kevin", &["kevin", "jz"], "jz");
    let room = t.read(|c| Room::find(c, thread.room_id));
    assert_eq!(room.creator_id, id("kevin"));
    for (user, moderator) in [("kevin", false), ("jz", true), ("david", true)] {
        let user = t.read(|c| crate::User::find(c, id(user)));
        assert_eq!(
            thread.manageable_in_room(&room, &user),
            moderator,
            "{}",
            user.name
        );
        let manageable = t.read(|c| thread.manageable_by(c, &user));
        assert_eq!(manageable, moderator, "{}", user.name);
    }

    // A channel thread is still the room creator's to moderate.
    let root = post_root(&t, "designers", "kevin", "Channel plans");
    let channel = create_thread(&t, "designers", "kevin", Some(root.id), None);
    let room = t.read(|c| Room::find(c, channel.room_id));
    let kevin = t.read(|c| crate::User::find(c, id("kevin")));
    assert!(!channel.manageable_in_room(&room, &kevin));
}

/// Closing a conversation reads its threads too, with their Activity, so no stale thread count
/// is left behind.
#[test]
fn closing_a_direct_room_reads_its_threads() {
    let t = frozen();
    let thread = direct_thread(&t, "david", &["david", "kevin"], "david");
    let reply = post_reply(&t, thread.id, "david", "Ping");
    t.write({
        let reply = reply.clone();
        move |tx| crate::ActivityItem::record_message(tx, &reply)
    });
    let (thread_id, room_id, kevin) = (thread.id, thread.room_id, id("kevin"));
    assert!(
        involvement_of(&t, thread_id, "kevin")
            .unwrap()
            .unread_at
            .is_some()
    );
    let unread_activity = move |c: &rusqlite::Connection| {
        Ok(c.query_row(
            "SELECT COUNT(*) FROM activity_items WHERE user_id = ? AND read_at IS NULL AND source_type = 'Message' AND source_id = ?",
            [kevin, reply.id],
            |row| row.get::<_, i64>(0),
        )?)
    };
    assert_eq!(t.read(unread_activity), 1);

    let read = t.write(move |tx| {
        Membership::find_by_room_and_user(tx.conn(), room_id, kevin)?
            .unwrap()
            .close_direct(tx)
    });
    assert_eq!(read, vec![thread_id]);
    assert!(
        involvement_of(&t, thread_id, "kevin")
            .unwrap()
            .unread_at
            .is_none()
    );
    assert_eq!(t.read(unread_activity), 0);
}
