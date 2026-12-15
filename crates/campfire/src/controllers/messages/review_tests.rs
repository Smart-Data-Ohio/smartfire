use crate::controllers::accounts::attachment_tests::owned_upload;
use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use campfire_db::{ChannelThread, Message, NewChannelThread, ThreadMembership};
use campfire_kit::clock::FrozenClock;
use serde_json::{Value, json};
use std::sync::Arc;

async fn app() -> TestApp {
    TestApp::boot_with_test_clock(Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap())))
        .await
        .unwrap()
        .without_job_runner()
        .await
}
async fn thread(app: &TestApp) -> i64 {
    app.db()
        .write(|tx| {
            ChannelThread::create(
                tx,
                NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: JASON,
                    name: Some("Review".into()),
                    ..Default::default()
                },
            )
            .map(|t| t.id)
        })
        .await
        .unwrap()
}
fn signed_blob_id(app: &TestApp, signed: &str) -> i64 {
    campfire_storage::paths::verify_signed_blob_id(
        &*app.booted.app.storage.verifier,
        signed,
        app.booted.app.clock.now(),
    )
    .unwrap()
}

async fn jpeg(app: &TestApp) -> String {
    let blob = app
        .db()
        .read(|c| Ok(campfire_storage::Blob::find(c, 1).unwrap().unwrap()))
        .await
        .unwrap();
    owned_upload(
        app,
        &app.booted.app.storage.service.download(&blob.key).unwrap(),
        "moon.jpg",
        "image/jpeg",
    )
    .await
}

#[tokio::test]
async fn jpeg_posts_and_retries_keep_one_set_of_variants() {
    for kind in ["root", "initial", "reply"] {
        let app = app().await;
        let id = if kind == "reply" {
            Some(thread(&app).await)
        } else {
            None
        };
        let signed = jpeg(&app).await;
        let blob_id = signed_blob_id(&app, &signed);
        let mut browser = app.david();
        let request = || file_request(kind, id, &signed, "jpeg-retry");
        let response = browser.write(request()).await;
        assert_eq!(
            response.status,
            StatusCode::CREATED,
            "{kind} {}",
            response.text()
        );
        if kind != "root" {
            super::attachment_processing_tests::perform_queued(&app, 1)
                .await
                .unwrap();
        }
        let files = file_snapshot(app.booted.app.storage.service.root());
        let variants = async || {
            app.db()
                .read(move |c| {
                    assert_eq!(
                        c.query_row(
                            "SELECT COUNT(*) FROM messages WHERE client_message_id='jpeg-retry'",
                            [],
                            |r| r.get::<_, i64>(0)
                        )?,
                        1
                    );
                    let mut query = c.prepare(
                        "SELECT id FROM active_storage_variant_records WHERE blob_id=? ORDER BY id",
                    )?;
                    let ids = query
                        .query_map([blob_id], |r| r.get::<_, i64>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok(ids
                        .into_iter()
                        .map(|id| {
                            campfire_storage::Blob::attached(
                                c,
                                "ActiveStorage::VariantRecord",
                                id,
                                "image",
                            )
                            .unwrap()
                            .unwrap()
                            .key
                        })
                        .collect::<Vec<_>>())
                })
                .await
                .unwrap()
        };
        let generated = variants().await;
        assert!(!generated.is_empty(), "{kind}");
        for key in &generated {
            assert!(app.booted.app.storage.service.path_for(key).exists());
        }
        let retry = browser.write(request()).await;
        assert_eq!(retry.status, StatusCode::OK, "{kind} {}", retry.text());
        assert_eq!(variants().await, generated, "{kind}");
        assert_eq!(
            file_snapshot(app.booted.app.storage.service.root()),
            files,
            "{kind}"
        );
    }
}

#[tokio::test]
async fn missing_thread_original_fails_in_job_after_post_and_reopen_commit() {
    let app = app().await;
    let id = thread(&app).await;
    app.db()
        .write(move |tx| ChannelThread::find(tx.conn(), id)?.close(tx))
        .await
        .unwrap();
    let signed = jpeg(&app).await;
    let missing = signed_blob_id(&app, &signed);
    let key = app
        .db()
        .read(move |c| {
            Ok(campfire_storage::Blob::find(c, missing)
                .unwrap()
                .unwrap()
                .key)
        })
        .await
        .unwrap();
    let reply = app
        .david()
        .write(file_request(
            "reply",
            Some(id),
            &signed,
            "review-missing-file",
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    // The API requires a completed upload. Lose the original after commit, before the worker reads it.
    app.booted.app.storage.service.delete(&key).unwrap();
    let files = file_snapshot(app.booted.app.storage.service.root());
    let state = app
        .db()
        .read(move |c| {
            Ok((
                Message::in_thread(c, id)?.len(),
                ThreadMembership::find_by_thread_and_user(c, id, DAVID)?.is_some(),
                ChannelThread::find(c, id)?.closed_at.is_some(),
            ))
        })
        .await
        .unwrap();
    assert_eq!(state, (1, true, false));
    assert!(
        super::attachment_processing_tests::perform_queued(&app, 1)
            .await
            .is_err()
    );
    assert_eq!(file_snapshot(app.booted.app.storage.service.root()), files);
}

// Request record tables; the running retention worker may claim/finish its own queue
// row during media processing. Durable request enqueue rollback has separate HTTP
// trigger regressions, so unrelated consumer state is not a request invariant.
async fn row_snapshot(app: &TestApp) -> Vec<(String, Vec<Vec<String>>)> {
    app.db()
        .read(|conn| {
            [
                "rooms",
                "memberships",
                "channel_threads",
                "thread_memberships",
                "messages",
                "action_text_rich_texts",
                "active_storage_attachments",
                "active_storage_blobs",
                "active_storage_variant_records",
            ]
            .into_iter()
            .map(|table| {
                let mut statement =
                    conn.prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))?;
                let columns = statement.column_count();
                let rows = statement
                    .query_map([], |row| {
                        (0..columns)
                            .map(|i| row.get_ref(i).map(|v| format!("{v:?}")))
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok((table.to_owned(), rows))
            })
            .collect()
        })
        .await
        .unwrap()
}

fn file_snapshot(
    root: &std::path::Path,
) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    fn visit(
        root: &std::path::Path,
        path: &std::path::Path,
        files: &mut std::collections::BTreeMap<std::path::PathBuf, Vec<u8>>,
    ) {
        for entry in std::fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                visit(root, &entry.path(), files);
            } else {
                files.insert(
                    entry.path().strip_prefix(root).unwrap().to_owned(),
                    std::fs::read(entry.path()).unwrap(),
                );
            }
        }
    }
    let mut files = Default::default();
    visit(root, root, &mut files);
    files
}

#[tokio::test]
async fn thread_media_failure_preserves_committed_upload_and_discards_failed_variant() {
    for initial in [false, true] {
        let app = app().await;
        let id = thread(&app).await;
        app.db().write(move |tx| {
            ChannelThread::find(tx.conn(), id)?.close(tx)?;
            tx.conn().execute_batch("CREATE TRIGGER ws8bm_reject_variant BEFORE INSERT ON active_storage_variant_records BEGIN SELECT RAISE(ABORT, 'thread variant persistence failed'); END;")?;
            Ok(())
        }).await.unwrap();
        let mut browser = app.david();
        let signed = jpeg(&app).await;
        let response = browser
            .write(file_request(
                if initial { "initial" } else { "reply" },
                Some(id),
                &signed,
                "failed-variant",
            ))
            .await;
        assert_eq!(
            response.status,
            StatusCode::CREATED,
            "initial={initial} {}",
            response.text()
        );
        let files = file_snapshot(app.booted.app.storage.service.root());
        assert!(
            super::attachment_processing_tests::perform_queued(&app, 1)
                .await
                .is_err()
        );
        assert_eq!(
            file_snapshot(app.booted.app.storage.service.root()),
            files,
            "failed derivative cannot remove the committed original"
        );
        app.db().read(|c| {
            assert_eq!(c.query_row("SELECT count(*) FROM messages WHERE client_message_id='failed-variant'", [], |r| r.get::<_,i64>(0))?, 1);
            assert_eq!(c.query_row("SELECT count(*) FROM active_storage_variant_records WHERE blob_id IN (SELECT blob_id FROM active_storage_attachments WHERE record_type='Message' AND record_id IN (SELECT id FROM messages WHERE client_message_id='failed-variant'))", [], |r| r.get::<_,i64>(0))?, 0);
            Ok(())
        }).await.unwrap();
    }
}

#[tokio::test]
async fn human_attachment_edits_enqueue_atomically_on_roots_and_threads() {
    use base64::Engine as _;
    for in_thread in [false, true] {
        {
            let app = app().await;
            let thread_id = if in_thread {
                Some(thread(&app).await)
            } else {
                None
            };
            let message = app
                .db()
                .write(move |tx| {
                    Message::create(
                        tx,
                        campfire_db::NewMessage {
                            room_id: ALL_TALK,
                            creator_id: DAVID,
                            thread_id,
                            markdown_source: Some("Preserve this edit".into()),
                            ..Default::default()
                        },
                    )
                })
                .await
                .unwrap();
            let vectors: Value = serde_json::from_str(include_str!(
                "../../../../../vectors/attachment_assignments.json"
            ))
            .unwrap();
            let png = base64::engine::general_purpose::STANDARD
                .decode(vectors["png_base64"].as_str().unwrap())
                .unwrap();
            let capability = owned_upload(&app, &png, "edit.png", "image/png").await;
            let request=Req::new(Method::PATCH,&format!("/api/v1/messages/{}",message.id)).json_body(&json!({"markdownSource":"Reject this edit","addAttachmentSignedIds":[capability]}));
            app.db().write(|tx| {
                tx.conn().execute_batch("CREATE TRIGGER reject_message_edit_analysis BEFORE INSERT ON background_jobs WHEN NEW.job_class='ActiveStorage::AnalyzeJob' BEGIN SELECT RAISE(ABORT,'edit analysis must commit atomically'); END;")?;
                Ok(())
            }).await.unwrap();
            let rows = row_snapshot(&app).await;
            let files = file_snapshot(app.booted.app.storage.service.root());
            let response = app.david().write(request).await;
            assert_eq!(
                response.status,
                StatusCode::INTERNAL_SERVER_ERROR,
                "thread={in_thread}"
            );
            assert_eq!(row_snapshot(&app).await, rows, "thread={in_thread}");
            assert_eq!(
                file_snapshot(app.booted.app.storage.service.root()),
                files,
                "thread={in_thread}"
            );
        }
    }
}

#[tokio::test]
async fn variant_analysis_jobs_share_the_representation_transaction() {
    for kind in ["root", "initial", "reply"] {
        let app = app().await;
        let id = if kind == "reply" {
            Some(thread(&app).await)
        } else {
            None
        };
        let signed = jpeg(&app).await;
        let original = signed_blob_id(&app, &signed);
        app.db().write(move |tx| {
    tx.conn().execute_batch(&format!("CREATE TRIGGER reject_variant_analysis BEFORE INSERT ON background_jobs WHEN NEW.job_class='ActiveStorage::AnalyzeJob' AND json_extract(NEW.arguments,'$.blob_id') <> {original} BEGIN SELECT RAISE(ABORT,'variant analysis must commit atomically'); END;"))?;
    Ok(())
 }).await.unwrap();
        let rows = row_snapshot(&app).await;
        let files = file_snapshot(app.booted.app.storage.service.root());
        let response = app
            .david()
            .write(file_request(kind, id, &signed, "reject-variant-analysis"))
            .await;
        assert_eq!(
            response.status,
            StatusCode::CREATED,
            "{kind} {}",
            response.text()
        );
        if kind != "root" {
            assert!(
                super::attachment_processing_tests::perform_queued(&app, 1)
                    .await
                    .is_err()
            );
        }
        let after = row_snapshot(&app).await;
        {
            // Root Message.create_with_attachment! committed before representation processing.
            assert_eq!(
                after
                    .iter()
                    .find(|(name, _)| name == "active_storage_variant_records"),
                rows.iter()
                    .find(|(name, _)| name == "active_storage_variant_records")
            );
            // Explicit analysis of the original already committed too; no generated blob survives.
            assert_eq!(
                after
                    .iter()
                    .find(|(name, _)| name == "active_storage_blobs")
                    .unwrap()
                    .1
                    .len(),
                rows.iter()
                    .find(|(name, _)| name == "active_storage_blobs")
                    .unwrap()
                    .1
                    .len()
            );
            assert_eq!(
                after
                    .iter()
                    .find(|(name, _)| name == "messages")
                    .unwrap()
                    .1
                    .len(),
                rows.iter()
                    .find(|(name, _)| name == "messages")
                    .unwrap()
                    .1
                    .len()
                    + 1
            );
        }
        assert_eq!(
            file_snapshot(app.booted.app.storage.service.root()),
            files,
            "{kind}"
        );
    }
}

fn file_request(kind: &str, id: Option<i64>, signed: &str, client: &str) -> Req {
    let msg = json!({"clientMessageId":client,"markdownSource":"Keep boundaries","attachmentSignedIds":[signed]});
    match kind {
        "root" => {
            Req::new(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages")).json_body(&msg)
        }
        "reply" => Req::new(
            Method::POST,
            &format!("/api/v1/threads/{}/messages", id.unwrap()),
        )
        .json_body(&msg),
        "initial" => Req::new(Method::POST, "/api/v1/rooms/654632876/threads")
            .json_body(&json!({"parentMessageId":935962057,"name":"Image","message":msg})),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn rejected_job_keeps_the_upload_and_rolls_back_the_reply_join_and_reopening() {
    let app = app().await;
    let id = thread(&app).await;
    let signed = jpeg(&app).await;
    app.db().write(move |tx|{
  ChannelThread::find(tx.conn(),id)?.close(tx)?;
  tx.conn().execute_batch("CREATE TRIGGER reject_reply_job BEFORE INSERT ON background_jobs BEGIN SELECT RAISE(ABORT,'reject reply enqueue'); END;")?;
  Ok(())
 }).await.unwrap();
    let before = row_snapshot(&app).await;
    let files = file_snapshot(app.booted.app.storage.service.root());
    let reply = app
        .david()
        .write(file_request("reply", Some(id), &signed, "signed-rollback"))
        .await;
    assert_eq!(
        reply.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        reply.text()
    );
    assert_eq!(row_snapshot(&app).await, before);
    assert_eq!(file_snapshot(app.booted.app.storage.service.root()), files);
    app.db()
        .read(move |c| {
            assert!(ChannelThread::find(c, id)?.closed_at.is_some());
            assert!(ThreadMembership::find_by_thread_and_user(c, id, DAVID)?.is_none());
            Ok(())
        })
        .await
        .unwrap();
}
