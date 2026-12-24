use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use campfire_db::{ChannelThread, Message, NewChannelThread, NewMessage};
use campfire_db::{Room, RoomType, ThreadMembership};
use campfire_kit::clock::FrozenClock;
use serde_json::{Value, json};
use std::sync::Arc;

fn oracle() -> Value {
    serde_json::from_str(include_str!("../../../../vectors/messaging/forwards.json")).unwrap()
}

async fn fixture() -> TestApp {
    let app = TestApp::boot_with_test_clock(Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap())))
        .await
        .unwrap()
        .without_job_runner()
        .await;
    app.db().write(|tx| {
        let source = Message::create(tx, NewMessage {room_id: ALL_TALK, creator_id: DAVID, markdown_source: Some("**Snapshot**".into()), client_message_id: Some("forward-source".into()), drive_file_ids: vec!["abcdefghij".into()], ..Default::default()})?;
        let open = ChannelThread::create(tx, NewChannelThread {room_id: ALL_TALK, creator_id: DAVID, name: Some("Forward open".into()), ..Default::default()})?;
        let mut locked = ChannelThread::create(tx, NewChannelThread {room_id: ALL_TALK, creator_id: DAVID, name: Some("Forward locked".into()), ..Default::default()})?;
        locked.lock_conversation(tx)?;
        let stale = ChannelThread::create(tx, NewChannelThread {room_id: ALL_TALK, creator_id: DAVID, name: Some("Forward stale".into()), ..Default::default()})?;
        tx.conn().execute("UPDATE channel_threads SET last_activity_at = ?, auto_archive_after_minutes = 60 WHERE id = ?", (tx.now().since(jiff::SignedDuration::from_hours(-2)), stale.id))?;
        let child = Message::create(tx, NewMessage {room_id: ALL_TALK, thread_id: Some(open.id), creator_id: DAVID, markdown_source: Some("Nested source".into()), client_message_id: Some("forward-child".into()), ..Default::default()})?;
        let board = Room::create_for(tx, RoomType::Board, Some("Forward board"), DAVID, &[DAVID])?;
        let copy = Message::create(tx, NewMessage {room_id: QUIET_CORNER, creator_id: DAVID, body: source.body_html(tx.conn())?, forwarded_from_message_id: Some(source.id), forwarded_at: Some(tx.now()), forwarded_markdown: true, client_message_id: Some("forward-copy".into()), ..Default::default()})?;
        let nested_copy = Message::create(tx, NewMessage {room_id: ALL_TALK, thread_id: Some(open.id), creator_id: DAVID, body: child.body_html(tx.conn())?, forwarded_from_message_id: Some(child.id), forwarded_at: Some(tx.now()), forwarded_markdown: true, client_message_id: Some("forward-nested-copy".into()), ..Default::default()})?;
        tx.conn().execute("UPDATE channel_threads SET closed_at = NULL, last_activity_at = ? WHERE id = ?", (tx.now().since(jiff::SignedDuration::from_hours(-2)), stale.id))?;
        for (key, id) in [("source_id",source.id),("thread_id",open.id),("locked_id",locked.id),("stale_id",stale.id),("child_id",child.id),("board_id",board.id),("copy_id",copy.id),("nested_copy_id",nested_copy.id)] {assert_eq!(oracle()[key],id);}
        Ok(())
    }).await.unwrap();
    app
}
#[tokio::test]
async fn forward_snapshots_drive_ids_and_thread_membership_survive_source_edit_and_deletion() {
    let app = fixture().await;
    let source = oracle()["source_id"].as_i64().unwrap();
    let thread = oracle()["stale_id"].as_i64().unwrap();
    let response = app.david().write(Req::new(Method::POST,&format!("/api/v1/messages/{source}/forwards"))
        .header("content-type","application/json").body(json!({"note":"Note <&>","destinations":[{"roomId":QUIET_CORNER},{"roomId":ALL_TALK,"threadId":thread}]}).to_string())).await;
    assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());

    let ids = response.json()["forwards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2);
    app.db()
        .write(move |tx| {
            let mut message = Message::find(tx.conn(), source)?;
            message.edit(
                tx,
                campfire_db::MessageChanges {
                    markdown_source: Some("Changed".into()),
                    ..Default::default()
                },
            )?;
            message.destroy(tx)
        })
        .await
        .unwrap();
    app.db()
        .read(move |conn| {
            let first = Message::find(conn, ids[0])?;
            let second = Message::find(conn, ids[1])?;
            assert_ne!(first.client_message_id, second.client_message_id);
            assert!(first.client_message_id.parse::<uuid::Uuid>().is_ok());
            for message in [first, second] {
                assert_eq!(
                    message.body_html(conn)?.as_deref(),
                    Some("<p><strong>Snapshot</strong></p>")
                );
                assert_eq!(message.forward_note.as_deref(), Some("Note <&>"));
                assert!(message.forwarded_markdown);
                assert_eq!(message.forwarded_from_message_id, None);
                assert_eq!(message.drive_file_ids(conn)?, vec!["abcdefghij"]);
            }
            let thread = ChannelThread::find(conn, thread)?;
            assert!(thread.closed_at.is_none());
            assert!(ThreadMembership::find_by_thread_and_user(conn, thread.id, DAVID)?.is_some());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn forwarded_attachment_is_a_private_copy_and_failed_enqueue_removes_all_copies() {
    let app = fixture().await;
    let uploaded = app
        .david()
        .write(
            Req::new(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages")).json_body(&json!({"clientMessageId":"copy-upload","attachmentSignedIds":[file(&app,"forward.txt",b"Private copy\n").await]})),
        )
        .await;
    assert_eq!(uploaded.status, StatusCode::CREATED, "{}", uploaded.text());
    let id = app
        .db()
        .read(|conn| {
            Ok(
                Message::find_duplicate(conn, ALL_TALK, DAVID, "copy-upload")?
                    .unwrap()
                    .id,
            )
        })
        .await
        .unwrap();
    assert_eq!(uploaded.json()["id"], id);
    let path = format!("/api/v1/messages/{id}/forwards");
    let response = app
        .david()
        .write(
            Req::new(Method::POST, &path)
                .header("content-type", "application/json")
                .body(json!({"destinations":[{"roomId":QUIET_CORNER}]}).to_string()),
        )
        .await;
    assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());
    let copy = response.json()["forwards"][0]["id"].as_i64().unwrap();
    let (original, copied) = app
        .db()
        .read(move |conn| {
            Ok((
                Message::find(conn, id)?.attachment(conn)?.unwrap().1,
                Message::find(conn, copy)?.attachment(conn)?.unwrap().1,
            ))
        })
        .await
        .unwrap();
    assert_ne!(original.id, copied.id);
    assert_ne!(original.key, copied.key);
    assert_eq!(original.checksum, copied.checksum);
    assert_eq!(
        app.booted
            .app
            .storage
            .service
            .download(&copied.key)
            .unwrap(),
        b"Private copy\n"
    );
    let files_before = storage_keys(&app);
    let before = app
        .db()
        .read(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM messages", [], |row| {
                row.get::<_, i64>(0)
            })?)
        })
        .await
        .unwrap();
    app.db().write(|tx| {tx.conn().execute_batch("CREATE TRIGGER ws8bm_forward_reject_job BEFORE INSERT ON background_jobs BEGIN SELECT RAISE(ABORT,'WS8bm copy rollback'); END;")?;Ok(())}).await.unwrap();
    let rejected = app
        .david()
        .write(
            Req::new(Method::POST, &path)
                .header("content-type", "application/json")
                .body(
                    json!({"destinations":[{"roomId":QUIET_CORNER},{"roomId":ALL_TALK}]})
                        .to_string(),
                ),
        )
        .await;
    assert_eq!(rejected.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(storage_keys(&app), files_before);
    let after = app
        .db()
        .read(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM messages", [], |row| {
                row.get::<_, i64>(0)
            })?)
        })
        .await
        .unwrap();
    assert_eq!(after, before);
}
fn storage_keys(app: &TestApp) -> Vec<String> {
    fn visit(path: &std::path::Path, keys: &mut Vec<String>) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                visit(&entry.path(), keys)
            } else {
                keys.push(entry.path().to_string_lossy().into_owned())
            }
        }
    }
    let mut keys = Vec::new();
    visit(app.booted.app.storage.service.root(), &mut keys);
    keys.sort();
    keys
}

#[tokio::test]
async fn attachment_processing_failure_preserves_every_forward_and_thread_side_effect() {
    let app = fixture().await;
    let thread = oracle()["stale_id"].as_i64().unwrap();
    let uploaded = app
        .david()
        .write(
            Req::new(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages")).json_body(&json!({"clientMessageId":"processing-rollback","attachmentSignedIds":[file(&app,"source.txt",b"Forward rollback\n").await]})),
        )
        .await;
    assert_eq!(uploaded.status, StatusCode::CREATED, "{}", uploaded.text());
    let source = app.db().write(move |tx| {
        let source = Message::find_duplicate(tx.conn(), ALL_TALK, DAVID, "processing-rollback")?.unwrap();
        // Put the target back into its pre-post state; a successful forward would join/reopen it.
        tx.conn().execute("DELETE FROM thread_memberships WHERE thread_id = ? AND user_id = ?", (thread, DAVID))?;
        tx.conn().execute("UPDATE channel_threads SET closed_at = ?, last_activity_at = ? WHERE id = ?", (tx.now(), tx.now().since(jiff::SignedDuration::from_hours(-2)), thread))?;
        tx.conn().execute_batch("CREATE TRIGGER ws8bm_forward_reject_analysis BEFORE UPDATE OF metadata ON active_storage_blobs WHEN NEW.id > (SELECT blob_id FROM active_storage_attachments WHERE record_type = 'Message' AND record_id = (SELECT id FROM messages WHERE client_message_id = 'processing-rollback')) BEGIN SELECT RAISE(ABORT, 'WS8bm processing rollback'); END;")?;
        Ok(source.id)
    }).await.unwrap();
    let response = app.david().write(Req::new(Method::POST, &format!("/api/v1/messages/{source}/forwards"))
        .header("content-type", "application/json").body(json!({"destinations": [{"roomId": ALL_TALK, "threadId": thread}, {"roomId": QUIET_CORNER}]}).to_string())).await;
    assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());
    let files = storage_keys(&app);
    assert!(
        super::messages::attachment_processing_tests::perform_queued(&app, 1)
            .await
            .is_err()
    );
    app.db()
        .read(move |conn| {
            assert_eq!(
                conn.query_row(
                    "SELECT count(*) FROM messages WHERE forwarded_from_message_id=?",
                    [source],
                    |r| r.get::<_, i64>(0)
                )?,
                2
            );
            assert!(ChannelThread::find(conn, thread)?.closed_at.is_none());
            assert!(ThreadMembership::find_by_thread_and_user(conn, thread, DAVID)?.is_some());
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        storage_keys(&app),
        files,
        "processing failure retains committed private copies"
    );
}

fn forward_row_counts(conn: &campfire_db::Connection) -> campfire_db::Result<Vec<i64>> {
    [
        "messages",
        "action_text_rich_texts",
        "active_storage_blobs",
        "active_storage_attachments",
        "active_storage_variant_records",
        "thread_memberships",
    ]
    .iter()
    .map(|table| {
        Ok(
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })?,
        )
    })
    .collect()
}

#[tokio::test]
async fn forward_media_failure_is_deferred_and_precommit_enqueue_failure_still_rolls_back() {
    for trigger in [
        "CREATE TRIGGER ws8bm_reject_later_variant BEFORE INSERT ON active_storage_variant_records WHEN (SELECT COUNT(*) FROM messages WHERE forwarded_from_message_id = (SELECT id FROM messages WHERE client_message_id = 'variant-source')) > 1 BEGIN SELECT RAISE(ABORT,'later variant failed'); END;",
        "CREATE TRIGGER ws8bm_reject_media_job BEFORE INSERT ON background_jobs BEGIN SELECT RAISE(ABORT,'media enqueue failed'); END;",
    ] {
        let app = fixture().await;
        let id = app
            .db()
            .write(|tx| {
                Message::create(
                    tx,
                    NewMessage {
                        room_id: ALL_TALK,
                        creator_id: DAVID,
                        body: Some("Media snapshot".into()),
                        client_message_id: Some("variant-source".into()),
                        attachment_blob_id: Some(1),
                        ..Default::default()
                    },
                )
                .map(|m| m.id)
            })
            .await
            .unwrap();
        let before = app.db().read(forward_row_counts).await.unwrap();
        let files = storage_keys(&app);
        app.db()
            .write(move |tx| {
                tx.conn().execute_batch(trigger)?;
                Ok(())
            })
            .await
            .unwrap();
        let response = app
            .david()
            .write(
                Req::new(Method::POST, &format!("/api/v1/messages/{id}/forwards"))
                    .header("content-type", "application/json")
                    .body(
                        json!({"destinations": [{"roomId": QUIET_CORNER}, {"roomId": ALL_TALK}]})
                            .to_string(),
                    ),
            )
            .await;
        if trigger.contains("background_jobs") {
            assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(app.db().read(forward_row_counts).await.unwrap(), before);
            assert_eq!(storage_keys(&app), files);
        } else {
            assert_eq!(response.status, StatusCode::CREATED);
            let copied_files = storage_keys(&app);
            assert!(
                super::messages::attachment_processing_tests::perform_queued(&app, 1)
                    .await
                    .is_err()
            );
            assert_eq!(storage_keys(&app), copied_files);
            assert_eq!(
                app.db()
                    .read(move |c| Ok(c.query_row(
                        "SELECT count(*) FROM messages WHERE forwarded_from_message_id=?",
                        [id],
                        |r| r.get::<_, i64>(0)
                    )?))
                    .await
                    .unwrap(),
                2
            );
        }
    }
}

async fn file(app: &TestApp, name: &str, bytes: &[u8]) -> String {
    super::accounts::attachment_tests::owned_upload(app, bytes, name, "text/plain").await
}

/// Posts a message with `name` attached and returns its id and the file's key.
async fn message_with_file(app: &TestApp, name: &str, bytes: &[u8]) -> (i64, String) {
    let signed_id = file(app, name, bytes).await;
    let response = app
        .david()
        .write(
            Req::new(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages"))
                .json_body(&json!({"clientMessageId": name, "attachmentSignedIds": [signed_id]})),
        )
        .await;
    assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());
    let id = response.json()["id"].as_i64().unwrap();
    (id, attachment_key(app, id).await)
}

async fn attachment_key(app: &TestApp, message: i64) -> String {
    app.db()
        .read(move |conn| {
            Ok(Message::find(conn, message)?
                .attachment(conn)?
                .unwrap()
                .1
                .key)
        })
        .await
        .unwrap()
}

fn forward(source: i64, destinations: Value) -> Req {
    Req::new(Method::POST, &format!("/api/v1/messages/{source}/forwards"))
        .json_body(&json!({ "destinations": destinations }))
}

#[tokio::test]
async fn a_forward_stores_its_files_before_it_takes_the_writer() {
    use std::os::unix::fs::MetadataExt;
    let app = fixture().await;
    let (source, key) = message_with_file(&app, "before-writer.txt", b"Shared bytes\n").await;
    let files = storage_keys(&app);

    let (held, holding) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let db = app.db().clone();
    let writer = tokio::spawn(async move {
        db.write(move |_| {
            held.send(()).unwrap();
            released.recv().unwrap();
            Ok(())
        })
        .await
    });
    holding.await.unwrap();

    let mut david = app.david();
    let destinations = json!([{"roomId": QUIET_CORNER}, {"roomId": ALL_TALK}]);
    let forwarding = david.write(forward(source, destinations));
    tokio::pin!(forwarding);
    let copied = async {
        while storage_keys(&app).len() < files.len() + 2 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = &mut forwarding => panic!("the forward finished without the writer"),
        copied = tokio::time::timeout(std::time::Duration::from_secs(20), copied) => {
            copied.expect("the files to be copied while another write runs")
        }
    }
    release.send(()).unwrap();
    writer.await.unwrap().unwrap();
    let response = forwarding.await;
    assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());

    let service = &app.booted.app.storage.service;
    let inode = |key: &str| std::fs::metadata(service.path_for(key)).unwrap().ino();
    for row in response.json()["forwards"].as_array().unwrap() {
        let copy = attachment_key(&app, row["id"].as_i64().unwrap()).await;
        assert_ne!(copy, key);
        assert_eq!(inode(&copy), inode(&key));
        service.delete(&copy).unwrap();
    }
    assert_eq!(service.download(&key).unwrap(), b"Shared bytes\n");
}

#[tokio::test]
async fn a_refused_forward_leaves_no_files() {
    let app = fixture().await;
    let (source, _) = message_with_file(&app, "refused.txt", b"Refused\n").await;
    let files = storage_keys(&app);
    let locked = oracle()["locked_id"].as_i64().unwrap();
    for (destinations, refusal) in [
        (json!([]), "Choose between 1 and 5 destinations"),
        (
            json!([{"roomId": QUIET_CORNER}, {"roomId": ALL_TALK, "threadId": locked}]),
            "That thread is locked",
        ),
    ] {
        let response = app.david().write(forward(source, destinations)).await;
        assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(response.text().contains(refusal), "{}", response.text());
        assert_eq!(storage_keys(&app), files);
    }
}

#[tokio::test]
async fn a_message_whose_files_changed_while_they_were_copied_is_not_forwarded() {
    use campfire_db::models::forwarder::{self, Destination};
    use campfire_runtime::messaging::{FILES_CHANGED, ForwarderCopier};
    let app = fixture().await;
    let (source, _) = message_with_file(&app, "changed.txt", b"Changed\n").await;
    let source = app
        .db()
        .read(move |conn| Message::find(conn, source))
        .await
        .unwrap();
    let files = storage_keys(&app);
    // One copy for two destinations stands for a file the staging didn't see.
    let copier = ForwarderCopier::stage(&app.booted.app, &source, 1)
        .await
        .unwrap();
    assert_eq!(storage_keys(&app).len(), files.len() + 1);
    let error = app
        .db()
        .write(move |tx| {
            let destinations = [Destination::room(QUIET_CORNER), Destination::room(ALL_TALK)];
            forwarder::forward(tx, &source, &destinations, None, DAVID, &copier)
        })
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), FILES_CHANGED);
    assert_eq!(storage_keys(&app), files);
}
