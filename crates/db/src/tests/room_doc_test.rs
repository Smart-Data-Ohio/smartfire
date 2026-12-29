use super::*;
use crate::events::Broadcast;
use crate::models::room_doc::{MAX_BODY_BYTES, MAX_VERSIONS_LIMIT, RoomDocChanged, UpdateOutcome};
use crate::{Event, Membership, Room, RoomDoc, User};

#[test]
fn empty_doc_defaults_before_first_save() {
    let t = TestDb::new();
    let room_id = id("designers");

    let doc = t.read(|conn| RoomDoc::find(conn, room_id));
    assert_eq!(doc.room_id, room_id);
    assert_eq!(doc.body, "");
    assert_eq!(doc.version, 0);
    assert_eq!(doc.updated_by_id, None);
    assert_eq!(doc.created_at, None);
    assert_eq!(doc.updated_at, None);

    let history = t.read(|conn| RoomDoc::versions(conn, room_id, None, 50));
    assert!(history.versions.is_empty());
    assert!(!history.has_more);
    assert_eq!(history.next_before_version, None);
}

#[test]
fn saves_normalizes_and_records_append_only_versions() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");
    let jason = id("jason");

    let before_unreads: Vec<(i64, Option<crate::Timestamp>)> = t.read(|conn| {
        Ok(Membership::for_room(conn, room_id)?
            .into_iter()
            .map(|m| (m.user_id, m.unread_at))
            .collect())
    });

    let outcome = t
        .write(move |tx| RoomDoc::update(tx, room_id, Some(david), "# Notes\r\nLine 2\rLine 3", 0));
    let UpdateOutcome::Saved { doc, changed } = outcome else {
        panic!("expected Saved, got {outcome:?}");
    };
    assert!(changed);
    assert_eq!(doc.version, 1);
    assert_eq!(doc.body, "# Notes\nLine 2\nLine 3");
    assert_eq!(doc.updated_by_id, Some(david));
    assert!(doc.updated_at.is_some());

    // Saving emits only RoomDocChanged; no unreads or activity notifications.
    let broadcasts: Vec<_> = t
        .events()
        .into_iter()
        .filter_map(|event| match event {
            Event::Broadcast(req) if req.kind == RoomDocChanged::KIND => Some(req),
            _ => None,
        })
        .collect();
    assert_eq!(broadcasts.len(), 1);
    assert_eq!(
        broadcasts[0].decode::<RoomDocChanged>().unwrap().unwrap(),
        RoomDocChanged { room_id }
    );
    let after_unreads: Vec<(i64, Option<crate::Timestamp>)> = t.read(|conn| {
        Ok(Membership::for_room(conn, room_id)?
            .into_iter()
            .map(|m| (m.user_id, m.unread_at))
            .collect())
    });
    assert_eq!(before_unreads, after_unreads);

    // Clearing the doc creates v2 and keeps v1 in history.
    t.travel(5);
    let outcome = t.write(move |tx| RoomDoc::update(tx, room_id, Some(jason), "", 1));
    let UpdateOutcome::Saved { doc, changed } = outcome else {
        panic!("expected Saved, got {outcome:?}");
    };
    assert!(changed);
    assert_eq!(doc.version, 2);
    assert_eq!(doc.body, "");
    assert_eq!(doc.updated_by_id, Some(jason));

    let history = t.read(|conn| RoomDoc::versions(conn, room_id, None, 50));
    assert_eq!(history.versions.len(), 2);
    assert_eq!(history.versions[0].version, 2);
    assert_eq!(history.versions[0].body, "");
    assert_eq!(history.versions[0].author_id, Some(jason));
    assert_eq!(history.versions[1].version, 1);
    assert_eq!(history.versions[1].body, "# Notes\nLine 2\nLine 3");
    assert_eq!(history.versions[1].author_id, Some(david));
}

#[test]
fn idempotent_noop_does_not_bump_version_or_broadcast() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");

    // Empty onto v0 is a no-op and inserts no rows.
    let outcome = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), "", 0));
    assert!(matches!(
        outcome,
        UpdateOutcome::Saved {
            doc: RoomDoc { version: 0, .. },
            changed: false
        }
    ));
    let row_count: i64 = t.read(|conn| {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM room_docs WHERE room_id = ?",
            [room_id],
            |row| row.get(0),
        )?)
    });
    assert_eq!(row_count, 0);
    assert!(t.events().is_empty());

    // Save v1, then re-save equivalent text with CRLF (both current base_version and a
    // lost-response retry with the previous base_version are idempotent no-ops).
    let _ = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), "a\nb", 0));
    let events_after_v1 = t.events().len();
    for base in [1, 0] {
        let outcome =
            t.write(move |tx| RoomDoc::update(tx, room_id, Some(id("jason")), "a\r\nb", base));
        assert!(matches!(
            outcome,
            UpdateOutcome::Saved {
                doc: RoomDoc {
                    version: 1,
                    updated_by_id: Some(u),
                    ..
                },
                changed: false
            } if u == david
        ));
    }
    // A future base_version still conflicts even if the body matches.
    let future = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), "a\nb", 5));
    assert!(matches!(
        future,
        UpdateOutcome::Conflict {
            current: RoomDoc { version: 1, .. }
        }
    ));
    assert_eq!(t.events().len(), events_after_v1);
    let history = t.read(|conn| RoomDoc::versions(conn, room_id, None, 50));
    assert_eq!(history.versions.len(), 1);
}

#[test]
fn optimistic_lock_conflict_returns_latest_doc() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");
    let jason = id("jason");

    let _ = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), "v1 body", 0));
    let events_before = t.events().len();

    let outcome = t.write(move |tx| RoomDoc::update(tx, room_id, Some(jason), "stale write", 0));
    let UpdateOutcome::Conflict { current } = outcome else {
        panic!("expected Conflict, got {outcome:?}");
    };
    assert_eq!(current.version, 1);
    assert_eq!(current.body, "v1 body");
    assert_eq!(current.updated_by_id, Some(david));
    assert_eq!(t.events().len(), events_before);
}

#[test]
fn validates_nul_bytes_size_limit_and_base_version() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");

    // NUL byte rejected.
    let outcome = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), "bad\0doc", 0));
    let UpdateOutcome::Invalid(errors) = outcome else {
        panic!("expected Invalid, got {outcome:?}");
    };
    assert!(errors.0.iter().any(|(field, _)| *field == "body"));

    // Negative base_version rejected.
    let outcome = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), "ok", -1));
    let UpdateOutcome::Invalid(errors) = outcome else {
        panic!("expected Invalid, got {outcome:?}");
    };
    assert!(errors.0.iter().any(|(field, _)| *field == "base_version"));

    // Over 65,536 UTF-8 bytes rejected.
    let too_big = "a".repeat(MAX_BODY_BYTES + 1);
    let outcome = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), &too_big, 0));
    assert!(matches!(outcome, UpdateOutcome::Invalid(_)));

    // Exact 65,536 UTF-8 bytes (multi-byte UTF-8: 16,384 x 4-byte emoji) succeeds.
    let exact = "🔥".repeat(MAX_BODY_BYTES / 4);
    assert_eq!(exact.len(), MAX_BODY_BYTES);
    let outcome = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), &exact, 0));
    assert!(matches!(
        outcome,
        UpdateOutcome::Saved {
            doc: RoomDoc { version: 1, .. },
            changed: true
        }
    ));
}

#[test]
fn paginates_history_newest_first() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");

    for version in 0..5 {
        let body = format!("version {}", version + 1);
        let outcome = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), &body, version));
        assert!(matches!(
            outcome,
            UpdateOutcome::Saved { changed: true, .. }
        ));
    }

    let page1 = t.read(|conn| RoomDoc::versions(conn, room_id, None, 2));
    assert_eq!(
        page1.versions.iter().map(|v| v.version).collect::<Vec<_>>(),
        vec![5, 4]
    );
    assert!(page1.has_more);
    assert_eq!(page1.next_before_version, Some(4));

    let page2 = t.read(|conn| RoomDoc::versions(conn, room_id, page1.next_before_version, 2));
    assert_eq!(
        page2.versions.iter().map(|v| v.version).collect::<Vec<_>>(),
        vec![3, 2]
    );
    assert!(page2.has_more);
    assert_eq!(page2.next_before_version, Some(2));

    let page3 = t.read(|conn| RoomDoc::versions(conn, room_id, page2.next_before_version, 2));
    assert_eq!(
        page3.versions.iter().map(|v| v.version).collect::<Vec<_>>(),
        vec![1]
    );
    assert!(!page3.has_more);
    assert_eq!(page3.next_before_version, None);

    // Limit clamping handles 0 and > MAX_VERSIONS_LIMIT safely.
    let min_clamped = t.read(|conn| RoomDoc::versions(conn, room_id, None, 0));
    assert_eq!(min_clamped.versions.len(), 1);
    let max_clamped =
        t.read(|conn| RoomDoc::versions(conn, room_id, None, MAX_VERSIONS_LIMIT + 50));
    assert_eq!(max_clamped.versions.len(), 5);
}

#[test]
fn soft_deleted_room_rejects_reads_and_writes_and_fk_actions_work() {
    let t = TestDb::new();
    let room_id = id("designers");
    let david = id("david");

    let _ = t.write(move |tx| RoomDoc::update(tx, room_id, Some(david), "hello", 0));

    // Soft delete room.
    t.write(move |tx| {
        tx.conn().execute(
            "UPDATE rooms SET deleted_at = ? WHERE id = ?",
            rusqlite::params![tx.now(), room_id],
        )?;
        Ok(())
    });

    assert_eq!(t.read(|conn| RoomDoc::find_alive(conn, room_id)), None);
    let err = t.try_write(move |tx| RoomDoc::update(tx, room_id, Some(david), "next", 1));
    assert!(matches!(err, Err(crate::Error::RecordNotFound("Room"))));

    // Restore room, verify user deletion sets updated_by_id / author_id to NULL.
    let temp_user = t.write(move |tx| {
        tx.conn()
            .execute("UPDATE rooms SET deleted_at = NULL WHERE id = ?", [room_id])?;
        let user = User::create_bot(tx, "temp-doc-bot", None)?;
        let _ = RoomDoc::update(tx, room_id, Some(user.id), "bot edit", 1)?;
        tx.conn()
            .execute("DELETE FROM users WHERE id = ?", [user.id])?;
        Ok(user.id)
    });
    assert!(temp_user > 0);
    let doc = t.read(|conn| RoomDoc::find(conn, room_id));
    assert_eq!(doc.version, 2);
    assert_eq!(doc.updated_by_id, None);
    let history = t.read(|conn| RoomDoc::versions(conn, room_id, None, 10));
    assert_eq!(history.versions[0].author_id, None);

    // Hard-deleting a fresh room cascades room_docs and room_doc_versions.
    let fresh_room = t.write(move |tx| {
        let room = Room::create(tx, crate::RoomType::Closed, Some("Temp Doc Room"), david)?;
        let _ = RoomDoc::update(tx, room.id, Some(david), "ephemeral", 0)?;
        tx.conn()
            .execute("DELETE FROM rooms WHERE id = ?", [room.id])?;
        Ok(room.id)
    });
    let remaining: (i64, i64) = t.read(|conn| {
        Ok((
            conn.query_row(
                "SELECT COUNT(*) FROM room_docs WHERE room_id = ?",
                [fresh_room],
                |r| r.get(0),
            )?,
            conn.query_row(
                "SELECT COUNT(*) FROM room_doc_versions WHERE room_id = ?",
                [fresh_room],
                |r| r.get(0),
            )?,
        ))
    });
    assert_eq!(remaining, (0, 0));
}
