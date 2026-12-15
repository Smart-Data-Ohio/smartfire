//! Smartfire room HTTP regressions, with the required Rails-built seed.
use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use campfire_db::{CachedStatements, Membership, Room, RoomType};

async fn app() -> TestApp {
    TestApp::boot()
        .await
        .expect("build parity/.seed/default before running room parity tests")
}

#[tokio::test]
async fn parity_room_scoped_endpoints_reject_deleted_rooms_even_with_membership() {
    let app = app().await;
    app.db()
        .write(|tx| {
            tx.conn().execute_cached(
                "UPDATE rooms SET deleted_at=? WHERE id=?",
                (tx.now(), ALL_TALK),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut david = app.david();
    let reply = david
        .classic_page(&format!("/rooms/{ALL_TALK}/involvement"))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let reply = david.classic_page(&format!("/rooms/{ALL_TALK}")).await;
    assert_eq!(reply.location(), Some("http://campfire.test/"));
}

#[tokio::test]
async fn parity_inbound_address_rotation_requires_emailable_room_and_admin_or_creator() {
    let app = app().await;
    let mut david = app.david();
    let path = format!("/rooms/{ALL_TALK}/inbound_email_address");
    for _ in 0..2 {
        assert_eq!(
            david.write(Req::new(Method::POST, &path)).await.location(),
            Some(format!("http://campfire.test/rooms/{ALL_TALK}/edit").as_str())
        );
    }
    assert!(
        app.db()
            .read(|conn| Ok(Room::find(conn, ALL_TALK)?.inbound_email_token.is_some()))
            .await
            .unwrap()
    );
    assert_eq!(
        david
            .write(Req::new(
                Method::POST,
                &format!("/rooms/{DIRECT_DAVID_JASON}/inbound_email_address")
            ))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.sign_in(KEVIN)
            .await
            .write(Req::new(Method::POST, &path))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let id = app
        .db()
        .write(|tx| {
            Ok(Room::create_for(
                tx,
                RoomType::Closed,
                Some("secret"),
                JASON,
                &[DAVID, JASON, KEVIN],
            )?
            .id)
        })
        .await
        .unwrap();
    assert_eq!(
        app.sign_in(KEVIN)
            .await
            .write(Req::new(
                Method::POST,
                &format!("/rooms/{id}/inbound_email_address")
            ))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn parity_plain_leave_keeps_room_and_last_direct_leave_enqueues_destroy() {
    let app = app().await.without_job_runner().await;
    let mut david = app.david();
    let left = david
        .write(Req::new(
            Method::DELETE,
            &format!("/api/v1/rooms/{ALL_TALK}/membership"),
        ))
        .await;
    assert!(left.status.is_success(), "{}", left.text());
    assert!(
        app.db()
            .read(|conn| Ok(Room::find(conn, ALL_TALK)?.deleted_at.is_none()))
            .await
            .unwrap()
    );
    let solo = app
        .db()
        .write(|tx| Ok(Room::find_or_create_direct_for(tx, &[DAVID], DAVID)?.id))
        .await
        .unwrap();
    let left = david
        .write(Req::new(
            Method::DELETE,
            &format!("/api/v1/rooms/{solo}/membership"),
        ))
        .await;
    assert!(left.status.is_success(), "{}", left.text());
    let room = app
        .db()
        .read(move |conn| Room::find(conn, solo))
        .await
        .unwrap();
    assert!(room.deleted_at.is_some());
    assert!(room.destroy_enqueued_at.is_some());
}

#[tokio::test]
async fn unread_facts_keep_tuple_boundaries_deleted_pointers_and_off_page_counts() {
    let app = TestApp::boot_frozen().await.expect("seed required");
    let room = app.db().write(|tx| {
        let room = Room::create_for(tx, RoomType::Closed, Some("Unread boundary"), DAVID, &[DAVID])?;
        for id in 10000..10008 {
            tx.conn().execute("INSERT INTO messages(id,room_id,creator_id,client_message_id,created_at,updated_at) VALUES(?,?,?,?,'2026-03-02 15:00:00','2026-03-02 15:00:00')", rusqlite::params![id, room.id, DAVID, format!("unread-{id}")])?;
        }
        Ok(room.id)
    }).await.unwrap();
    for (pointer, expected) in [(10001, (10002, 6)), (10002, (10003, 5))] {
        app.db().write(move |tx| {
            tx.conn().execute("UPDATE memberships SET unread_at='2026-03-02 15:00:00',last_read_message_id=? WHERE room_id=? AND user_id=?", (pointer, room, DAVID))?;
            Ok(())
        }).await.unwrap();
        let found = app
            .db()
            .read(move |conn| {
                let membership = Membership::find_by_room_and_user(conn, room, DAVID)?.unwrap();
                crate::controllers::presenters::room_unread::first_unread(conn, &membership)
            })
            .await
            .unwrap();
        assert_eq!(found, Some(expected));
    }
    app.db().write(move |tx| {
        for id in 10008..10138 {
            tx.conn().execute("INSERT INTO messages(id,room_id,creator_id,client_message_id,created_at,updated_at) VALUES(?,?,?,?,'2026-03-02 15:00:00','2026-03-02 15:00:00')", rusqlite::params![id, room, DAVID, format!("unread-{id}")])?;
        }
        tx.conn().execute("DELETE FROM messages WHERE id=10002", [])?;
        Ok(())
    }).await.unwrap();
    let found = app
        .db()
        .read(move |conn| {
            let membership = Membership::find_by_room_and_user(conn, room, DAVID)?.unwrap();
            crate::controllers::presenters::room_unread::first_unread(conn, &membership)
        })
        .await
        .unwrap();
    assert_eq!(found, Some((10003, 135)));
    app.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE memberships SET unread_at=NULL WHERE room_id=? AND user_id=?",
                (room, DAVID),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let found = app
        .db()
        .read(move |conn| {
            let membership = Membership::find_by_room_and_user(conn, room, DAVID)?.unwrap();
            crate::controllers::presenters::room_unread::first_unread(conn, &membership)
        })
        .await
        .unwrap();
    assert_eq!(found, None);
}
