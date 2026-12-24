//! The longest body and client id a writer may give a message, and what stays possible with a
//! stored body that is over the limit or can't be rendered.
use super::*;
use crate::message::{BODY_LIMIT, CLIENT_MESSAGE_ID_LIMIT, UNRENDERABLE_TEXT};
use crate::models::announcement;
use crate::models::forwarder::{self, BlobCopier, Destination};
use crate::rich_text::UserNames;
use crate::{Blob, Error, Message, MessageChanges, NewMessage, RichText};

struct NoCopies;

impl BlobCopier for NoCopies {
    fn copy(&self, _tx: &mut Tx<'_>, _blob: &Blob) -> Result<Blob> {
        unreachable!("the messages here have no attachments")
    }

    fn discard(&self, _blobs: &[Blob]) {}
}

fn with_body(body: String) -> NewMessage {
    NewMessage {
        room_id: id("designers"),
        creator_id: id("david"),
        body: Some(body),
        ..Default::default()
    }
}

fn create(t: &TestDb, attributes: NewMessage) -> Result<Message> {
    t.try_write(move |tx| Message::create(tx, attributes))
}

fn edit(t: &TestDb, message: &Message, body: String) -> Result<()> {
    let mut message = message.clone();
    t.try_write(move |tx| {
        message.edit(
            tx,
            MessageChanges {
                body: Some(body),
                ..Default::default()
            },
        )
    })
}

/// A message whose stored body has `length` characters, as one written before the limit may.
fn stored(t: &TestDb, length: usize) -> Message {
    let message = create(t, with_body("short".into())).unwrap();
    let id = message.id;
    t.write(move |tx| {
        tx.conn().execute(
            "UPDATE action_text_rich_texts SET body=? WHERE record_type='Message' AND record_id=?",
            rusqlite::params!["é".repeat(length), id],
        )?;
        Ok(())
    });
    t.read(|c| Message::find(c, id))
}

fn body_length(t: &TestDb, message: &Message) -> usize {
    t.read(|c| message.body_html(c)).unwrap().chars().count()
}

fn assert_too_long(result: Result<impl std::fmt::Debug>, field: &str, limit: usize) {
    let Error::RecordInvalid(errors) = result.unwrap_err() else {
        panic!("expected a validation error");
    };
    assert_eq!(
        errors.on(field),
        [format!("is too long (maximum is {limit} characters)")]
    );
}

#[test]
fn a_new_body_is_limited_in_characters() {
    let t = TestDb::new();
    assert!(create(&t, with_body("é".repeat(BODY_LIMIT))).is_ok());
    assert_too_long(
        create(&t, with_body("é".repeat(BODY_LIMIT + 1))),
        "body",
        BODY_LIMIT,
    );
}

#[test]
fn a_client_message_id_is_limited() {
    let t = TestDb::new();
    let named = |length| NewMessage {
        client_message_id: Some("a".repeat(length)),
        ..with_body("hello".into())
    };
    assert!(create(&t, named(CLIENT_MESSAGE_ID_LIMIT)).is_ok());
    assert_too_long(
        create(&t, named(CLIENT_MESSAGE_ID_LIMIT + 1)),
        "client_message_id",
        CLIENT_MESSAGE_ID_LIMIT,
    );
}

#[test]
fn an_edit_may_not_make_a_body_longer_than_the_limit_or_the_stored_one() {
    let t = TestDb::new();
    let short = create(&t, with_body("short".into())).unwrap();
    assert_too_long(
        edit(&t, &short, "a".repeat(BODY_LIMIT + 1)),
        "body",
        BODY_LIMIT,
    );
    edit(&t, &short, "a".repeat(BODY_LIMIT)).unwrap();

    let long = stored(&t, BODY_LIMIT + 10);
    assert_too_long(
        edit(&t, &long, "a".repeat(BODY_LIMIT + 11)),
        "body",
        BODY_LIMIT,
    );
    edit(&t, &long, "a".repeat(BODY_LIMIT + 10)).unwrap();
    edit(&t, &long, "a".repeat(BODY_LIMIT + 5)).unwrap();
    assert_eq!(body_length(&t, &long), BODY_LIMIT + 5);
}

#[test]
fn a_stored_body_over_the_limit_is_still_forwarded() {
    let t = TestDb::new();
    let long = stored(&t, BODY_LIMIT + 10);
    let forwarded = t
        .write(move |tx| {
            let destinations = [Destination::room(id("watercooler"))];
            forwarder::forward(tx, &long, &destinations, None, id("david"), &NoCopies)
        })
        .unwrap();
    assert_eq!(body_length(&t, &forwarded[0].message), BODY_LIMIT + 10);
}

#[test]
fn a_stored_body_over_the_limit_is_still_announced_and_kept_in_sync() {
    let t = TestDb::new();
    let long = stored(&t, BODY_LIMIT + 10);
    let message = long.clone();
    let publication = t.write(move |tx| {
        announcement::set_flag(tx, id("designers"), true)?;
        announcement::follow(tx, id("designers"), id("watercooler"), id("david"))?;
        let publication = announcement::publish(tx, &message, id("david"))?;
        announcement::deliver(tx, publication)?;
        Ok(publication)
    });
    let copied = |length| {
        let copies = t.read(|c| announcement::copies(c, publication));
        assert_eq!(copies.len(), 1);
        assert_eq!(body_length(&t, &copies[0]), length);
    };
    copied(BODY_LIMIT + 10);

    edit(&t, &long, "a".repeat(BODY_LIMIT + 5)).unwrap();
    t.write(move |tx| announcement::deliver(tx, publication));
    copied(BODY_LIMIT + 5);
}

struct NoPlainText;

impl RichText for NoPlainText {
    fn to_plain_text(&self, _: &Connection, _: &str, _: UserNames<'_>) -> String {
        unreachable!("readers use the fallible method")
    }

    fn try_to_plain_text(
        &self,
        _: &Connection,
        _: &str,
        _: UserNames<'_>,
    ) -> std::result::Result<String, String> {
        Err("no plain text".into())
    }

    fn mentioned_user_ids(&self, _: &Connection, _: &str) -> Vec<i64> {
        Vec::new()
    }
}

#[test]
fn a_body_that_cannot_be_rendered_reads_as_a_fallback() {
    let t = TestDb::new();
    let message = create(&t, with_body("<p>hello</p>".into())).unwrap();
    assert_eq!(
        t.read(|c| message.plain_text_body(c, &NoPlainText)),
        UNRENDERABLE_TEXT
    );
    assert_eq!(
        t.read(|c| message.notification_text(c, &NoPlainText)),
        UNRENDERABLE_TEXT
    );
}
