use super::*;

fn blob_id(a: &TestApp, file: &api::DirectUpload) -> i64 {
    campfire_storage::paths::verify_signed_blob_id(
        &*a.booted.app.storage.verifier,
        &file.signed_id,
        a.booted.app.clock.now(),
    )
    .unwrap()
}

async fn legacy_attachment_edit(thread: bool, grouped: bool) {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let file = upload(&mut david, "current.txt").await;
    let file_id = blob_id(&a, &file);
    let message = a
        .db()
        .write(move |tx| {
            let thread_id = if thread {
                Some(
                    campfire_db::ChannelThread::create(
                        tx,
                        campfire_db::NewChannelThread {
                            room_id: ALL_TALK,
                            creator_id: DAVID,
                            ..Default::default()
                        },
                    )?
                    .id,
                )
            } else {
                None
            };
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    thread_id,
                    markdown_source: Some("Original".into()),
                    attachment_blob_id: (!grouped).then_some(file_id),
                    attachment_blob_ids: if grouped { vec![file_id] } else { Vec::new() },
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let base = message.thread_id.map_or_else(
        || format!("/rooms/{ALL_TALK}/messages"),
        |id| format!("/rooms/{ALL_TALK}/threads/{id}/messages"),
    );
    let path = format!("{base}/{}.json", message.id);
    let reply = david
        .write(json_body(
            Method::PATCH,
            &path,
            &json!({"message": {"attachment": file.signed_id, "markdown_source": "Changed"}}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
    a.db()
        .read(move |conn| {
            let saved = campfire_db::Message::find(conn, message.id)?;
            assert_eq!(saved.markdown_source.as_deref(), Some("Changed"));
            assert_eq!(saved.attachments(conn)?.len(), 1);
            assert!(
                saved
                    .attachments(conn)?
                    .iter()
                    .all(|(_, blob)| blob.id == file_id)
            );
            Ok(())
        })
        .await
        .unwrap();

    a.db().write(move |tx| {
        tx.conn().execute("UPDATE active_storage_blobs SET metadata=json_set(metadata,'$.uploader_id',?) WHERE id=?", [KEVIN, file_id])?;
        Ok(())
    }).await.unwrap();
    let reply = david
        .write(json_body(
            Method::PATCH,
            &path,
            &json!({"message": {"attachment": file.signed_id, "markdown_source": "Changed"}}),
        ))
        .await;
    assert_eq!(
        reply.status,
        StatusCode::OK,
        "a current attachment keeps its original uploader: {}",
        reply.text()
    );

    a.db()
        .write(move |tx| {
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    attachment_blob_id: Some(file_id),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let before = write_counts(&a).await;
    let reply = david
        .write(json_body(
            Method::PATCH,
            &path,
            &json!({"message": {"attachment": file.signed_id, "markdown_source": "Shared"}}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(write_counts(&a).await, before);
    a.db()
        .read(move |conn| {
            assert_eq!(
                campfire_db::Message::find(conn, message.id)?
                    .markdown_source
                    .as_deref(),
                Some("Shared")
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn grouped_files_round4_legacy_room_edit_keeps_current_attachment() {
    legacy_attachment_edit(false, false).await;
}

#[tokio::test]
async fn grouped_files_round4_legacy_thread_edit_keeps_current_attachment() {
    legacy_attachment_edit(true, false).await;
}

#[tokio::test]
async fn grouped_files_round4_legacy_edit_accepts_current_grouped_attachment() {
    legacy_attachment_edit(false, true).await;
}

#[tokio::test]
async fn grouped_files_round5_legacy_edit_retains_ten_grouped_files_and_text() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let mut files = Vec::new();
    for index in 0..10 {
        files.push(
            upload(&mut david, &format!("retain-{index}.txt"))
                .await
                .signed_id,
        );
    }
    let created = david.write(json_body(Method::POST,
        &format!("/api/v1/rooms/{ALL_TALK}/messages"),
        &json!({"clientMessageId": "retain-ten-grouped", "markdownSource": "Original", "attachmentSignedIds": files}))).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let message: api::MessageDTO = parse(&created);
    let id = message.id;
    let original = a
        .db()
        .read(move |conn| campfire_db::Message::find(conn, id)?.attachments(conn))
        .await
        .unwrap();
    let before = write_counts(&a).await;
    let reply = david
        .write(json_body(
            Method::PATCH,
            &format!("/rooms/{ALL_TALK}/messages/{id}.json"),
            &json!({"message": {"attachment": files[0], "markdown_source": "Changed"}}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(write_counts(&a).await, before);
    let read: api::MessageRead = parse(&david.send(get(&format!("/api/v1/messages/{id}"))).await);
    assert_eq!(read.message.markdown_source.as_deref(), Some("Changed"));
    assert_eq!(read.message.attachments, message.attachments);
    a.db()
        .read(move |conn| {
            let saved = campfire_db::Message::find(conn, id)?;
            assert_eq!(saved.markdown_source.as_deref(), Some("Changed"));
            assert!(saved.edited_at.is_some());
            assert_eq!(saved.attachments(conn)?, original);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn grouped_files_round4_bot_edit_keeps_current_attachment() {
    use crate::controllers::presenters::test_support::{BENDER, BENDER_KEY};
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let file = upload(&mut a.sign_in(DAVID).await, "bot-current.txt").await;
    let file_id = blob_id(&a, &file);
    let id = a.db().write(move |tx| {
        tx.conn().execute("UPDATE active_storage_blobs SET metadata=json_set(metadata,'$.uploader_id',?) WHERE id=?", [BENDER, file_id])?;
        Ok(campfire_db::Message::create(tx, campfire_db::NewMessage {
            room_id: ALL_TALK, creator_id: BENDER, attachment_blob_id: Some(file_id),
            ..Default::default()
        })?.id)
    }).await.unwrap();
    let reply = a
        .anonymous()
        .send(json_body(
            Method::PATCH,
            &format!("/rooms/{ALL_TALK}/{BENDER_KEY}/messages/{id}"),
            &json!({"attachment": file.signed_id}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    a.db()
        .read(move |conn| {
            let files = campfire_db::Message::find(conn, id)?.attachments(conn)?;
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].1.id, file_id);
            Ok(())
        })
        .await
        .unwrap();
}

async fn legacy_attachment_edit_limit(thread: bool, bot: bool) {
    use crate::controllers::presenters::test_support::{BENDER, BENDER_KEY};
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let mut files = Vec::new();
    for index in 0..10 {
        files.push(upload(&mut david, &format!("{index}.txt")).await.signed_id);
    }
    let extra = upload(&mut david, "eleventh.txt").await;
    let extra_id = blob_id(&a, &extra);
    let creator = if bot { BENDER } else { DAVID };
    let thread_id = if thread {
        Some(
            a.db()
                .write(|tx| {
                    Ok(campfire_db::ChannelThread::create(
                        tx,
                        campfire_db::NewChannelThread {
                            room_id: ALL_TALK,
                            creator_id: DAVID,
                            ..Default::default()
                        },
                    )?
                    .id)
                })
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let create_path = thread_id.map_or_else(
        || format!("/api/v1/rooms/{ALL_TALK}/messages"),
        |id| format!("/api/v1/threads/{id}/messages"),
    );
    let created = david.write(json_body(Method::POST, &create_path,
        &json!({"clientMessageId": "ten-files-edit", "markdownSource": "Original", "attachmentSignedIds": files}))).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let id = parse::<api::MessageDTO>(&created).id;
    if bot {
        a.db().write(move |tx| {
            tx.conn().execute("UPDATE messages SET creator_id=? WHERE id=?", [creator, id])?;
            tx.conn().execute("UPDATE active_storage_blobs SET metadata=json_set(metadata,'$.uploader_id',?) WHERE id=?", [creator, extra_id])?;
            Ok(())
        }).await.unwrap();
    }
    let path = if bot {
        format!("/rooms/{ALL_TALK}/{BENDER_KEY}/messages/{id}")
    } else if let Some(thread_id) = thread_id {
        format!("/rooms/{ALL_TALK}/threads/{thread_id}/messages/{id}.json")
    } else {
        format!("/rooms/{ALL_TALK}/messages/{id}.json")
    };
    let before = write_counts(&a).await;
    let input = if bot {
        json!({"attachment": extra.signed_id})
    } else {
        json!({"message": {"attachment": extra.signed_id, "markdown_source": "Rejected"}})
    };
    let request = json_body(Method::PATCH, &path, &input);
    let reply = if bot {
        a.anonymous().send(request).await
    } else {
        david.write(request).await
    };
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{path}: {}",
        reply.text()
    );
    assert!(reply.text().contains("10"), "{}", reply.text());
    assert_eq!(write_counts(&a).await, before);
    let read = david.send(get(&format!("/api/v1/messages/{id}"))).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text());
    let read: Value = parse(&read);
    assert_eq!(read["message"]["attachments"].as_array().unwrap().len(), 10);
    assert_eq!(read["message"]["markdownSource"], "Original");
    a.db()
        .read(move |conn| {
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM active_storage_attachments WHERE blob_id=?",
                    [extra_id],
                    |row| row.get::<_, i64>(0)
                )?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
    a.db()
        .write(move |tx| {
            let files = campfire_db::Message::find(tx.conn(), id)?.attachments(tx.conn())?;
            files.last().unwrap().0.delete(tx)
        })
        .await
        .unwrap();
    for _ in 0..2 {
        let request = json_body(Method::PATCH, &path, &input);
        let reply = if bot {
            a.anonymous().send(request).await
        } else {
            david.write(request).await
        };
        assert_eq!(
            reply.status,
            StatusCode::OK,
            "nine grouped files plus the legacy file: {}",
            reply.text()
        );
        a.db()
            .read(move |conn| {
                let files = campfire_db::Message::find(conn, id)?.attachments(conn)?;
                assert_eq!(files.len(), 10);
                assert_eq!(files.last().unwrap().1.id, extra_id);
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn grouped_files_round4_legacy_room_edit_enforces_total_limit() {
    legacy_attachment_edit_limit(false, false).await;
}

#[tokio::test]
async fn grouped_files_round4_legacy_thread_edit_enforces_total_limit() {
    legacy_attachment_edit_limit(true, false).await;
}

#[tokio::test]
async fn grouped_files_round4_bot_edit_enforces_total_limit() {
    legacy_attachment_edit_limit(false, true).await;
}

async fn legacy_attachment_reuse(thread: bool, edit: bool) {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let foreign = upload(&mut a.sign_in(KEVIN).await, "foreign.txt").await;
    let used = upload(&mut david, "used.txt").await;
    let owned = upload(&mut david, "owned.txt").await;
    let used_id = blob_id(&a, &used);
    let (thread_id, message_id) = a
        .db()
        .write(move |tx| {
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    attachment_blob_id: Some(used_id),
                    ..Default::default()
                },
            )?;
            let thread_id = if thread {
                Some(
                    campfire_db::ChannelThread::create(
                        tx,
                        campfire_db::NewChannelThread {
                            room_id: ALL_TALK,
                            creator_id: DAVID,
                            ..Default::default()
                        },
                    )?
                    .id,
                )
            } else {
                None
            };
            let message = campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    thread_id,
                    markdown_source: Some("Keep me".into()),
                    ..Default::default()
                },
            )?;
            Ok((thread_id, message.id))
        })
        .await
        .unwrap();
    let base = thread_id.map_or_else(
        || format!("/rooms/{ALL_TALK}/messages"),
        |id| format!("/rooms/{ALL_TALK}/threads/{id}/messages"),
    );
    let path = if edit {
        format!("{base}/{message_id}")
    } else {
        base
    };
    let method = if edit { Method::PATCH } else { Method::POST };
    for file in [&foreign, &used] {
        let file_id = blob_id(&a, file);
        let client = format!("legacy-reuse-{file_id}");
        let reply = david.write(Req::new(method.clone(), &path)
            .header("accept", if !edit && !thread { "text/vnd.turbo-stream.html" } else { "application/json" })
            .header("content-type", "application/json")
            .body(json!({"message": {"attachment": file.signed_id, "markdown_source": "Changed", "client_message_id": client}}).to_string())).await;
        assert_eq!(
            reply.status,
            if !edit {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            },
            "{path}: {}",
            reply.text()
        );
        a.db()
            .read(move |conn| {
                let saved =
                    campfire_db::Message::find_duplicate(conn, ALL_TALK, DAVID, &client)?.unwrap();
                assert_eq!(saved.attachment(conn)?.unwrap().1.id, file_id);
                assert_eq!(saved.markdown_source.as_deref(), Some("Changed"));
                assert_eq!(saved.thread_id, thread_id);
                if edit {
                    assert_eq!(saved.id, message_id);
                }
                Ok(())
            })
            .await
            .unwrap();
    }
    let reply = david
        .write(
            Req::new(method, &path)
                .header(
                    "accept",
                    if !edit && !thread {
                        "text/vnd.turbo-stream.html"
                    } else {
                        "application/json"
                    },
                )
                .header("content-type", "application/json")
                .body(
                    json!({"message": {"attachment": owned.signed_id, "markdown_source": "Owned"}})
                        .to_string(),
                ),
        )
        .await;
    assert!(reply.status.is_success(), "{}", reply.text());
    let owned_id = blob_id(&a, &owned);
    assert_eq!(
        a.db()
            .read(move |conn| Ok(conn.query_row(
                "SELECT COUNT(*) FROM active_storage_attachments WHERE blob_id=?",
                [owned_id],
                |row| row.get::<_, i64>(0)
            )?))
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn grouped_files_round3_legacy_room_posts_reuse_signed_blobs() {
    legacy_attachment_reuse(false, false).await;
}

#[tokio::test]
async fn grouped_files_round3_legacy_thread_posts_reuse_signed_blobs() {
    legacy_attachment_reuse(true, false).await;
}

#[tokio::test]
async fn grouped_files_round3_legacy_room_edits_reuse_signed_blobs() {
    legacy_attachment_reuse(false, true).await;
}

#[tokio::test]
async fn grouped_files_round3_legacy_thread_edits_reuse_signed_blobs() {
    legacy_attachment_reuse(true, true).await;
}

async fn agent_attachment_reuse(bot_key: bool, thread: bool) {
    use crate::controllers::agent_http_tests::{AGENT, SECRET, initialize};
    use crate::controllers::presenters::test_support::{BENDER, BENDER_KEY};
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    initialize(&a).await;
    a.db().write(|tx| {
        tx.conn().execute("INSERT INTO agent_grants(agent_id,capability,granted_by_id,created_at,updated_at) VALUES(?,'post_messages',?,?,?)",
            rusqlite::params![AGENT, DAVID, tx.now(), tx.now()])?;
        Ok(())
    }).await.unwrap();
    let mut david = a.sign_in(DAVID).await;
    let foreign = upload(&mut david, "foreign.txt").await;
    let owned = upload(&mut david, "agent-owned.txt").await;
    let owned_id = blob_id(&a, &owned);
    a.db().write(move |tx| {
        tx.conn().execute("UPDATE active_storage_blobs SET metadata=json_set(metadata,'$.uploader_id',?) WHERE id=?",
            [BENDER, owned_id])?;
        Ok(())
    }).await.unwrap();
    let path = if bot_key {
        format!("/rooms/{ALL_TALK}/{BENDER_KEY}/messages")
    } else {
        format!("/rooms/{ALL_TALK}/agents/messages")
    };
    let thread_id = if thread {
        Some(
            a.db()
                .write(|tx| {
                    Ok(campfire_db::ChannelThread::create(
                        tx,
                        campfire_db::NewChannelThread {
                            room_id: ALL_TALK,
                            creator_id: DAVID,
                            ..Default::default()
                        },
                    )?
                    .id)
                })
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let mut client = a.anonymous();
    for file in [&foreign, &owned, &owned] {
        let before = write_counts(&a).await;
        let body = if bot_key {
            json!({"attachment": file.signed_id})
        } else {
            json!({"thread_id": thread_id, "message": {"attachment": file.signed_id}})
        };
        let mut request = json_body(Method::POST, &path, &body);
        if !bot_key {
            request = request.header("authorization", &format!("Bearer {SECRET}"));
        }
        let reply = client.send(request).await;
        assert_eq!(
            reply.status,
            StatusCode::CREATED,
            "{path}: {}",
            reply.text()
        );
        let after = write_counts(&a).await;
        assert_eq!(after, (before.0 + 1, before.1, before.2 + 1));
    }
}

#[tokio::test]
async fn grouped_files_round3_bot_posts_reuse_signed_blobs() {
    agent_attachment_reuse(true, false).await;
}

#[tokio::test]
async fn grouped_files_round3_agent_token_posts_reuse_signed_blobs() {
    agent_attachment_reuse(false, false).await;
}

#[tokio::test]
async fn grouped_files_round3_agent_token_thread_posts_reuse_signed_blobs() {
    agent_attachment_reuse(false, true).await;
}

#[tokio::test]
async fn grouped_files_round3_bot_edits_reuse_signed_blobs() {
    use crate::controllers::presenters::test_support::{BENDER, BENDER_KEY};
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let file = upload(&mut david, "foreign.txt").await;
    let message = a
        .db()
        .write(|tx| {
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: BENDER,
                    body: Some("Keep me".into()),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let before = write_counts(&a).await;
    let reply = a
        .anonymous()
        .send(json_body(
            Method::PATCH,
            &format!("/rooms/{ALL_TALK}/{BENDER_KEY}/messages/{}", message.id),
            &json!({"attachment": file.signed_id}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(write_counts(&a).await, (before.0, before.1, before.2 + 1));
    let file_id = blob_id(&a, &file);
    a.db()
        .read(move |conn| {
            assert_eq!(
                campfire_db::Message::find(conn, message.id)?
                    .attachment(conn)?
                    .unwrap()
                    .1
                    .id,
                file_id
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn grouped_files_round3_legacy_thread_openers_accept_signed_blobs() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let file = upload(&mut a.sign_in(KEVIN).await, "foreign.txt").await;
    let before = write_counts(&a).await;
    let reply = a.sign_in(DAVID).await.write(json_body(Method::POST,
        &format!("/rooms/{ALL_TALK}/threads"),
        &json!({"channel_thread": {"name": "Files"}, "message": {"attachment": file.signed_id}}))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    assert_eq!(
        write_counts(&a).await,
        (before.0 + 1, before.1 + 1, before.2 + 1)
    );
}

#[tokio::test]
async fn grouped_files_round3_forwards_copy_visible_foreign_owned_files() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut kevin = a.sign_in(KEVIN).await;
    let file = upload(&mut kevin, "kevin.txt").await;
    let source = kevin.write(json_body(Method::POST, &format!("/api/v1/rooms/{HQ}/messages"),
        &json!({"clientMessageId": "foreign-forward-source", "attachmentSignedIds": [file.signed_id]}))).await;
    assert_eq!(source.status, StatusCode::CREATED, "{}", source.text());
    let source_id = parse::<api::MessageDTO>(&source).id;
    let mut david = a.sign_in(DAVID).await;
    let path = format!("/api/v1/messages/{source_id}/forwards");
    let body = json!({"destinations": [{"roomId": ALL_TALK}]});
    let forward = david.write(json_body(Method::POST, &path, &body)).await;
    assert_eq!(forward.status, StatusCode::CREATED, "{}", forward.text());
    let copy_id = parse::<api::ForwardResult>(&forward).forwards[0].id;
    a.db()
        .read(move |conn| {
            let source = campfire_db::Message::find(conn, source_id)?.attachments(conn)?;
            let copied = campfire_db::Message::find(conn, copy_id)?.attachments(conn)?;
            assert_ne!(source[0].1.id, copied[0].1.id);
            assert_ne!(source[0].1.key, copied[0].1.key);
            assert_eq!(copied[0].1.filename, source[0].1.filename);
            Ok(())
        })
        .await
        .unwrap();
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "DELETE FROM memberships WHERE room_id=? AND user_id=?",
                [HQ, DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let before = write_counts(&a).await;
    let denied = david.write(json_body(Method::POST, &path, &body)).await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
    assert_eq!(write_counts(&a).await, before);
}

#[tokio::test]
async fn scheduled_files_reject_foreign_uploads_and_mixed_slots() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let file = upload(&mut a.sign_in(KEVIN).await, "foreign.txt").await;
    let file_id = blob_id(&a, &file);
    let scheduled = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/rooms/{ALL_TALK}/scheduled_messages"),
            &json!({"markdownSource": "Text only", "sendAt": "2026-03-03T16:00:00Z",
            "attachmentSignedId": file.signed_id, "attachmentSignedIds": [file.signed_id]}),
        ))
        .await;
    assert_eq!(
        scheduled.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        scheduled.text()
    );
    let scheduled = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/rooms/{ALL_TALK}/scheduled_messages"),
            &json!({"markdownSource": "Foreign", "sendAt": "2026-03-03T16:00:00Z",
            "attachmentSignedIds": [file.signed_id]}),
        ))
        .await;
    assert_eq!(
        scheduled.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        scheduled.text()
    );
    a.db()
        .read(move |conn| {
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM active_storage_attachments WHERE blob_id=?",
                    [file_id],
                    |row| row.get::<_, i64>(0)
                )?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
}

pub(super) async fn upload(b: &mut Browser<'_>, filename: &str) -> api::DirectUpload {
    let reply = b
        .write(json_body(
            Method::POST,
            "/api/v1/uploads",
            &json!({
                "filename": filename, "byteSize": 5, "checksum": "XUFAKrxLKna5cZ2REBfFkg==",
                "contentType": "text/plain",
            }),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let upload: api::DirectUpload = parse(&reply);
    let reply = b
        .send(
            Req::new(Method::PUT, &upload.upload_url)
                .header("content-type", "text/plain")
                .header("content-length", "5")
                .body("hello"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    upload
}

fn file_posts(client: &str, files: Value) -> [(String, Value); 3] {
    let mut message = files;
    message["clientMessageId"] = json!(client);
    [
        (
            format!("/api/v1/rooms/{ALL_TALK}/messages"),
            message.clone(),
        ),
        (
            "/api/v1/rooms/654632876/threads".into(),
            json!({"parentMessageId": 935962057, "message": message}),
        ),
        (
            "/api/v1/rooms/699448332/posts".into(),
            json!({"name": "Files", "status": "planned", "tags": [], "message": message}),
        ),
    ]
}

async fn write_counts(a: &TestApp) -> (i64, i64, i64) {
    a.db().read(|conn| {
        Ok(conn.query_row(
            "SELECT (SELECT COUNT(*) FROM messages), (SELECT COUNT(*) FROM channel_threads), (SELECT COUNT(*) FROM active_storage_attachments)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    }).await.unwrap()
}

#[tokio::test]
async fn grouped_files_round6_enforce_current_per_file_limit_before_any_write() {
    const MB: usize = 1024 * 1024;
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let small = upload(&mut david, "small.txt").await;
    let bytes = vec![0; 2 * MB];
    let created = david
        .write(json_body(
            Method::POST,
            "/api/v1/uploads",
            &json!({
                "filename": "large.bin", "byteSize": bytes.len(),
                "checksum": campfire_storage::key::checksum(&bytes),
                "contentType": "application/octet-stream",
            }),
        ))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let large: api::DirectUpload = parse(&created);
    let received = david
        .send(
            Req::new(Method::PUT, &large.upload_url)
                .header("content-type", "application/octet-stream")
                .header("content-length", &bytes.len().to_string())
                .body(bytes),
        )
        .await;
    assert_eq!(
        received.status,
        StatusCode::NO_CONTENT,
        "{}",
        received.text()
    );
    let lowered = david
        .write(json_body(
            Method::PATCH,
            "/api/v1/admin/workspace",
            &json!({"uploadLimitBytes": MB}),
        ))
        .await;
    assert_eq!(lowered.status, StatusCode::OK, "{}", lowered.text());
    let before = write_counts(&a).await;
    let path = format!("/api/v1/rooms/{ALL_TALK}/messages");
    let single = david
        .write(json_body(
            Method::POST,
            &path,
            &json!({
                "clientMessageId": "size-limit-single", "attachmentSignedId": large.signed_id,
            }),
        ))
        .await;
    assert_eq!(
        single.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        single.text()
    );
    assert_eq!(write_counts(&a).await, before);
    for (path, body) in file_posts(
        "size-limit-grouped",
        json!({
            "attachmentSignedIds": [small.signed_id, large.signed_id],
        }),
    ) {
        let reply = david.write(json_body(Method::POST, &path, &body)).await;
        assert_eq!(
            reply.status,
            StatusCode::PAYLOAD_TOO_LARGE,
            "{path}: {}",
            reply.text()
        );
        assert_eq!(
            write_counts(&a).await,
            before,
            "{path} must not claim either upload"
        );
    }
    let raised = david
        .write(json_body(
            Method::PATCH,
            "/api/v1/admin/workspace",
            &json!({"uploadLimitBytes": 2 * MB}),
        ))
        .await;
    assert_eq!(raised.status, StatusCode::OK, "{}", raised.text());
    let accepted = david
        .write(json_body(
            Method::POST,
            &path,
            &json!({
                "clientMessageId": "size-limit-grouped",
                "attachmentSignedIds": [small.signed_id, large.signed_id],
            }),
        ))
        .await;
    assert_eq!(accepted.status, StatusCode::CREATED, "{}", accepted.text());
    assert_eq!(
        parse::<api::MessageDTO>(&accepted)
            .attachments
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn grouped_files_reject_other_uploaders_without_claiming_owned_files() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let foreign = upload(&mut kevin, "foreign.txt").await;
    let owned = upload(&mut david, "owned.txt").await;
    let before = write_counts(&a).await;
    for files in [
        json!({"attachmentSignedId": foreign.signed_id}),
        json!({"attachmentSignedIds": [owned.signed_id, foreign.signed_id]}),
    ] {
        for (path, body) in file_posts("foreign-upload", files.clone()) {
            let reply = david.write(json_body(Method::POST, &path, &body)).await;
            assert_eq!(
                reply.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{path}: {}",
                reply.text()
            );
            assert_eq!(tag(&reply), "Validation");
            let field = if files.get("attachmentSignedId").is_some() {
                "attachmentSignedId"
            } else {
                "attachmentSignedIds"
            };
            assert!(parse::<Value>(&reply)["error"]["fields"][field].is_array());
            assert_eq!(write_counts(&a).await, before, "{path} must roll back");
        }
    }
    for (b, signed_id, client) in [
        (&mut david, owned.signed_id, "owned-upload"),
        (&mut kevin, foreign.signed_id, "foreign-owner"),
    ] {
        let reply = b
            .write(json_body(
                Method::POST,
                &format!("/api/v1/rooms/{HQ}/messages"),
                &json!({"clientMessageId": client, "attachmentSignedIds": [signed_id]}),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    }
}

#[tokio::test]
async fn grouped_files_reject_already_attached_uploads_in_both_slots() {
    let Some(a) = app(true).await else { return };
    let mut b = a.sign_in(DAVID).await;
    for slot in ["attachmentSignedId", "attachmentSignedIds"] {
        let used = upload(&mut b, "used.txt").await;
        let fresh = upload(&mut b, "fresh.txt").await;
        let mut body = json!({"clientMessageId": format!("first-{slot}")});
        body[slot] = if slot == "attachmentSignedId" {
            json!(used.signed_id)
        } else {
            json!([used.signed_id])
        };
        let reply = b
            .write(json_body(
                Method::POST,
                &format!("/api/v1/rooms/{HQ}/messages"),
                &body,
            ))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
        let before = write_counts(&a).await;
        for files in [
            json!({"attachmentSignedId": used.signed_id}),
            json!({"attachmentSignedIds": [fresh.signed_id, used.signed_id]}),
        ] {
            for (path, body) in file_posts(&format!("reuse-{slot}"), files.clone()) {
                let reply = b.write(json_body(Method::POST, &path, &body)).await;
                assert_eq!(
                    reply.status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "{path}: {}",
                    reply.text()
                );
                assert_eq!(tag(&reply), "Validation");
                assert!(
                    reply.text().contains("already attached"),
                    "{}",
                    reply.text()
                );
                assert_eq!(write_counts(&a).await, before, "{path} must roll back");
            }
        }
        let reply = b.write(json_body(Method::POST, &format!("/api/v1/rooms/{HQ}/messages"),
            &json!({"clientMessageId": format!("fresh-{slot}"), "attachmentSignedIds": [fresh.signed_id]}))).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    }
}

#[tokio::test]
async fn grouped_files_round7_legacy_signed_blobs_remain_shareable() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let file = upload(&mut david, "legacy.txt").await;
    let file_id = blob_id(&a, &file);
    let original_id = a
        .db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE active_storage_blobs SET metadata='{}' WHERE id=?",
                [file_id],
            )?;
            let message = campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    attachment_blob_id: Some(file_id),
                    ..Default::default()
                },
            )?;
            Ok(message.attachments(tx.conn())?[0].0.id)
        })
        .await
        .unwrap();
    let reply = david
        .write(
            Req::new(Method::POST, &format!("/rooms/{ALL_TALK}/messages"))
                .header("accept", "text/vnd.turbo-stream.html")
                .header("content-type", "application/json")
                .body(json!({"message": {"attachment": file.signed_id}}).to_string()),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    a.db()
        .read(move |conn| {
            let mut query = conn
                .prepare("SELECT id FROM active_storage_attachments WHERE blob_id=? ORDER BY id")?;
            let ids = query
                .query_map([file_id], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(ids.len(), 2);
            assert_eq!(ids[0], original_id);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn grouped_files_require_recorded_upload_ownership() {
    let Some(a) = app(true).await else { return };
    let mut b = a.sign_in(DAVID).await;
    let file = upload(&mut b, "unowned.txt").await;
    let id = campfire_storage::paths::verify_signed_blob_id(
        &*a.booted.app.storage.verifier,
        &file.signed_id,
        a.booted.app.clock.now(),
    )
    .unwrap();
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE active_storage_blobs SET metadata='{}' WHERE id=?",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let before = write_counts(&a).await;
    for files in [
        json!({"attachmentSignedId": file.signed_id}),
        json!({"attachmentSignedIds": [file.signed_id]}),
    ] {
        for (path, body) in file_posts("unowned", files.clone()) {
            let reply = b.write(json_body(Method::POST, &path, &body)).await;
            assert_eq!(
                reply.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{path}: {}",
                reply.text()
            );
            assert_eq!(write_counts(&a).await, before);
        }
    }
}

#[tokio::test]
async fn grouped_files_record_authenticated_upload_owner_over_client_metadata() {
    let Some(a) = app(true).await else { return };
    let mut b = a.sign_in(KEVIN).await;
    let reply = b.write(json_body(Method::POST, "/rails/active_storage/direct_uploads", &json!({
        "blob": {"filename": "owned.txt", "byte_size": 5, "checksum": "XUFAKrxLKna5cZ2REBfFkg==",
            "content_type": "text/plain", "metadata": {"uploader_id": DAVID}},
    }))).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let file: Value = parse(&reply);
    let id = file["id"].as_i64().unwrap();
    let owner = a
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT json_extract(metadata, '$.uploader_id') FROM active_storage_blobs WHERE id=?",
                [id],
                |row| row.get::<_, Option<i64>>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(owner, Some(KEVIN));
    let reply = b
        .send(
            Req::new(Method::PUT, file["direct_upload"]["url"].as_str().unwrap())
                .header("content-type", "text/plain")
                .header("content-length", "5")
                .body("hello"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    let body =
        json!({"clientMessageId": "metadata-owner", "attachmentSignedIds": [file["signed_id"]]});
    let path = format!("/api/v1/rooms/{HQ}/messages");
    let mut david = a.sign_in(DAVID).await;
    let reply = david.write(json_body(Method::POST, &path, &body)).await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    let reply = b.write(json_body(Method::POST, &path, &body)).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
}

#[tokio::test]
async fn grouped_files_claim_one_upload_once_when_distinct_posts_race() {
    let Some(a) = app(true).await else { return };
    let a = a.without_job_runner().await;
    let mut first = a.sign_in(DAVID).await;
    let mut second = a.sign_in(DAVID).await;
    first.authenticity_token().await;
    second.authenticity_token().await;
    let file = upload(&mut first, "raced.txt").await;
    let before = write_counts(&a).await;
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let db = a.db().clone();
    let blocker = tokio::spawn(async move {
        db.write(move |_| {
            entered.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(10)).unwrap();
            Ok(())
        })
        .await
        .unwrap();
    });
    ready.await.unwrap();
    let path = format!("/api/v1/rooms/{HQ}/messages");
    let (one, two, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            first.write(json_body(Method::POST, &path,
                &json!({"clientMessageId": "upload-claim-race-1", "attachmentSignedId": file.signed_id}))),
            second.write(json_body(Method::POST, &path,
                &json!({"clientMessageId": "upload-claim-race-2", "attachmentSignedIds": [file.signed_id]}))),
            async {
                // Both requests have staged their files and queued their message writes.
                tokio::time::timeout(Duration::from_secs(5), async {
                    while a.db().queued_writes() < 2 {
                        tokio::task::yield_now().await;
                    }
                }).await.unwrap();
                assert_eq!(write_counts(&a).await, before);
                release.send(()).unwrap();
                blocker.await.unwrap();
            },
        )
    }).await.unwrap();
    let mut statuses = [one.status, two.status];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::CREATED, StatusCode::UNPROCESSABLE_ENTITY],
        "{} / {}",
        one.text(),
        two.text()
    );
    assert_eq!(
        write_counts(&a).await,
        (before.0 + 1, before.1, before.2 + 1)
    );
}

#[tokio::test]
async fn grouped_files_retry_race_replays_the_claimed_upload() {
    let Some(a) = app(true).await else { return };
    let mut first = a.sign_in(DAVID).await;
    let mut second = a.sign_in(DAVID).await;
    first.authenticity_token().await;
    second.authenticity_token().await;
    let file = upload(&mut first, "retry.txt").await;
    campfire_api::test_hooks::hold_after_duplicate_check("upload-retry-race", 2);
    let before = write_counts(&a).await;
    let path = format!("/api/v1/rooms/{HQ}/messages");
    let body =
        json!({"clientMessageId": "upload-retry-race", "attachmentSignedIds": [file.signed_id]});
    let (one, two) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            first.write(json_body(Method::POST, &path, &body)),
            second.write(json_body(Method::POST, &path, &body)),
        )
    })
    .await
    .unwrap();
    let mut statuses = [one.status, two.status];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::OK, StatusCode::CREATED],
        "{} / {}",
        one.text(),
        two.text()
    );
    assert_eq!(parse::<Value>(&one)["id"], parse::<Value>(&two)["id"]);
    assert_eq!(
        write_counts(&a).await,
        (before.0 + 1, before.1, before.2 + 1)
    );
}

#[tokio::test]
async fn grouped_files_post_read_retry_edit_and_delete() {
    let Some(a) = app(true).await else { return };
    let mut b = a.sign_in(DAVID).await;
    let (addr, server) = serve(&a).await;
    let mut sync = Sync::connect(addr, &b.cookie_header(), &[format!("room:{ALL_TALK}")]).await;
    sync.welcome().await;
    let first = upload(&mut b, "first.txt").await;
    let second = upload(&mut b, "second.txt").await;
    let path = format!("/api/v1/rooms/{ALL_TALK}/messages");
    let body = json!({"clientMessageId": "grouped", "markdownSource": "Two files",
        "attachmentSignedIds": [second.signed_id, first.signed_id]});
    let reply = b.write(json_body(Method::POST, &path, &body)).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let posted: Value = parse(&reply);
    assert_eq!(posted["attachments"][0]["filename"], "second.txt");
    assert_eq!(posted["attachments"][1]["filename"], "first.txt");
    assert_eq!(posted["attachment"], posted["attachments"][0]);
    let event = sync.until(created_in(ALL_TALK), |_| false).await;
    let api::SyncPayload::MessageCreated(live) = event.payload else {
        unreachable!()
    };
    assert_eq!(
        serde_json::to_value(live).unwrap()["attachments"],
        posted["attachments"]
    );
    let id = posted["id"].as_i64().unwrap();
    let retry = b.write(json_body(Method::POST, &path, &body)).await;
    assert_eq!(retry.status, StatusCode::OK);
    assert_eq!(parse::<Value>(&retry)["attachments"], posted["attachments"]);
    let read: Value = parse(&b.send(get(&format!("/api/v1/messages/{id}"))).await);
    assert_eq!(read["message"]["attachments"], posted["attachments"]);
    let page: Value = parse(&b.send(get(&path)).await);
    assert_eq!(
        page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap()["attachments"],
        posted["attachments"]
    );
    let edit = b
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/messages/{id}"),
            &json!({"markdownSource": ""}),
        ))
        .await;
    assert_eq!(edit.status, StatusCode::OK, "{}", edit.text());
    assert_eq!(parse::<Value>(&edit)["attachments"], posted["attachments"]);
    let forward = b
        .write(json_body(
            Method::POST,
            &format!("/api/v1/messages/{id}/forwards"),
            &json!({"destinations": [{"roomId": HQ, "threadId": null}]}),
        ))
        .await;
    assert_eq!(forward.status, StatusCode::CREATED, "{}", forward.text());
    let forwarded: api::ForwardResult = parse(&forward);
    let forwarded_id = forwarded.forwards[0].id;
    let read: Value = parse(
        &b.send(get(&format!("/api/v1/messages/{forwarded_id}")))
            .await,
    );
    assert_eq!(read["message"]["attachments"][0]["filename"], "second.txt");
    assert_eq!(read["message"]["attachments"][1]["filename"], "first.txt");
    let deleted = b
        .write(json_body(
            Method::DELETE,
            &format!("/api/v1/messages/{id}"),
            &json!({}),
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.text());
    assert_eq!(a.db().read(move |conn| Ok(conn.query_row("SELECT COUNT(*) FROM active_storage_attachments WHERE record_type='Message' AND record_id=?", [id], |row| row.get::<_, i64>(0))?)).await.unwrap(), 0);
    let read: Value = parse(
        &b.send(get(&format!("/api/v1/messages/{forwarded_id}")))
            .await,
    );
    for file in read["message"]["attachments"].as_array().unwrap() {
        let reply = b.send(get(file["url"].as_str().unwrap())).await;
        assert!(reply.status.is_redirection(), "{}", reply.text());
    }
    server.abort();
}

#[tokio::test]
async fn grouped_files_are_kept_by_thread_and_board_openers() {
    let Some(a) = app(true).await else { return };
    let mut b = a.sign_in(DAVID).await;
    for (path, body) in [
        (
            "/api/v1/rooms/654632876/threads",
            json!({"parentMessageId": 935962057, "message": {"clientMessageId": "grouped-opener"}}),
        ),
        (
            "/api/v1/rooms/699448332/posts",
            json!({"name": "Files", "status": "planned", "tags": [], "message": {"clientMessageId": "grouped-board"}}),
        ),
    ] {
        let first = upload(&mut b, "first.txt").await;
        let second = upload(&mut b, "second.txt").await;
        let mut body = body;
        body["message"]["attachmentSignedIds"] = json!([first.signed_id, second.signed_id]);
        let reply = b.write(json_body(Method::POST, path, &body)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
        let thread_id = if path.ends_with("/threads") {
            parse::<api::ThreadCreated>(&reply).detail.thread.id
        } else {
            parse::<api::ThreadDetail>(&reply).thread.id
        };
        let page: Value = parse(
            &b.send(get(&format!("/api/v1/threads/{thread_id}/messages")))
                .await,
        );
        assert_eq!(
            page["messages"][0]["attachments"][0]["filename"],
            "first.txt"
        );
        assert_eq!(
            page["messages"][0]["attachments"][1]["filename"],
            "second.txt"
        );
        let before = write_counts(&a).await;
        let retry = b.write(json_body(Method::POST, path, &body)).await;
        assert_eq!(retry.status, StatusCode::OK, "{}", retry.text());
        assert_eq!(write_counts(&a).await, before);
        a.db().read(move |conn| {
            let thread = campfire_db::ChannelThread::find(conn, thread_id)?;
            assert_eq!(thread.message_count(conn)?, 1);
            let files: i64 = conn.query_row("SELECT COUNT(*) FROM active_storage_attachments a JOIN messages m ON m.id=a.record_id WHERE a.record_type='Message' AND m.thread_id=? AND a.name='attachments'", [thread_id], |row| row.get(0))?;
            assert_eq!(files, 2);
            Ok(())
        }).await.unwrap();
    }
}

#[tokio::test]
async fn grouped_files_followups_files_pins_saved_and_search_keep_every_file() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let first = upload(&mut david, "first-grouped.txt").await;
    let second = upload(&mut david, "second-grouped.txt").await;
    let reply = david.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages"),
        &json!({"clientMessageId": "grouped-readers", "attachmentSignedIds": [second.signed_id, first.signed_id]}))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let message: api::MessageDTO = parse(&reply);
    let id = message.id;
    let files: api::FileList = parse(
        &david
            .send(get(&format!("/api/v1/rooms/{ALL_TALK}/files")))
            .await,
    );
    let mut names = files
        .files
        .iter()
        .filter(|file| file.message_id == id)
        .map(|file| file.attachment.filename.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["first-grouped.txt", "second-grouped.txt"]);
    let pinned = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/messages/{id}/pin"),
            &json!({}),
        ))
        .await;
    assert_eq!(pinned.status, StatusCode::CREATED, "{}", pinned.text());
    let saved = david
        .write(json_body(
            Method::POST,
            "/api/v1/saved",
            &json!({"messageId": id}),
        ))
        .await;
    assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.text());
    let saved_id = parse::<api::SavedItem>(&saved).id;
    let activity_id = a.db().write(move |tx| {
        Ok(tx.conn().query_row("INSERT INTO activity_items (user_id,source_type,source_id,event_type,created_at,updated_at) VALUES (?,'Message',?,'mention',?,?) RETURNING id",
            rusqlite::params![DAVID, id, tx.now(), tx.now()], |row| row.get::<_, i64>(0))?)
    }).await.unwrap();
    let activity: api::ActivityList = parse(&david.send(get("/api/v1/activity")).await);
    assert_eq!(
        activity
            .items
            .iter()
            .find(|item| item.id == activity_id)
            .unwrap()
            .source
            .body,
        "second-grouped.txt, first-grouped.txt"
    );
    for path in [
        format!("/api/v1/rooms/{ALL_TALK}/pins"),
        "/api/v1/saved".into(),
        format!("/api/v1/search?q=has:file%20in_id:{ALL_TALK}"),
        format!("/api/v1/search?q=first-grouped%20in_id:{ALL_TALK}"),
    ] {
        let reply = david.send(get(&path)).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
        let page: Value = parse(&reply);
        let row = page["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("grouped message missing from {path}: {page}"));
        assert_eq!(
            row["attachments"],
            serde_json::to_value(&message.attachments).unwrap(),
            "{path}"
        );
    }
    let rich_text = a.booted.app.db.env().rich_text.clone();
    a.db()
        .read(move |conn| {
            let message = campfire_db::Message::find(conn, id)?;
            assert_eq!(
                message.plain_text_body(conn, &*rich_text)?,
                "second-grouped.txt, first-grouped.txt"
            );
            let room = campfire_db::Room::find(conn, ALL_TALK)?;
            let push =
                campfire_db::PushSubscription::payload_for(conn, &*rich_text, &room, &message)?;
            assert_eq!(push.body, "David: second-grouped.txt, first-grouped.txt");
            let reminder =
                campfire_db::SavedItem::reminder_push(conn, &*rich_text, saved_id, &|_| true)?
                    .unwrap();
            assert_eq!(
                reminder.payload.body,
                "Reminder: second-grouped.txt, first-grouped.txt"
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn grouped_files_followups_bot_json_keeps_every_file_and_appends_fields() {
    use crate::controllers::presenters::test_support::BENDER_KEY;
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let first = upload(&mut david, "first-bot.txt").await;
    let second = upload(&mut david, "second-bot.txt").await;
    let reply = david.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages"),
        &json!({"clientMessageId": "grouped-bot-json", "attachmentSignedIds": [second.signed_id, first.signed_id]}))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let id = parse::<api::MessageDTO>(&reply).id;
    for path in [
        format!("/rooms/{ALL_TALK}/{BENDER_KEY}/messages"),
        format!("/rooms/{ALL_TALK}/messages/{id}.json"),
    ] {
        let reply = if path.ends_with(".json") {
            david
                .write(json_body(
                    Method::PATCH,
                    &path,
                    &json!({"message": {"markdown_source": ""}}),
                ))
                .await
        } else {
            a.anonymous().send(get(&path)).await
        };
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
        let data: Value = parse(&reply);
        let message = if path.ends_with(".json") {
            &data
        } else {
            data.as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap()
        };
        assert_eq!(
            message["body"]["plain_text"],
            "second-bot.txt, first-bot.txt"
        );
        assert_eq!(message["attachments"].as_array().unwrap().len(), 2);
        assert_eq!(message["attachments"][0]["filename"], "second-bot.txt");
        assert_eq!(message["attachments"][1]["filename"], "first-bot.txt");
        for file in message["attachments"].as_array().unwrap() {
            assert_eq!(file["content_type"], "text/plain");
            assert_eq!(file["byte_size"], 5);
            assert!(
                file["url"]
                    .as_str()
                    .unwrap()
                    .contains("/rails/active_storage/blobs/redirect/")
            );
            assert!(
                file["download_url"]
                    .as_str()
                    .unwrap()
                    .ends_with("?disposition=attachment")
            );
        }
        assert_eq!(
            message
                .as_object()
                .unwrap()
                .keys()
                .next_back()
                .map(String::as_str),
            Some("attachments")
        );
    }
    let app = a.booted.app.clone();
    a.db()
        .read(move |conn| {
            let mut presenter = campfire_runtime::presenters::Presenter::new(conn, &app, None);
            presenter.current_user_id = Some(DAVID);
            presenter.cache_base_url = Some("https://payload.test".into());
            let message = campfire_db::Message::find(conn, id)?;
            let preloaded = presenter.preload_payload(std::slice::from_ref(&message))?;
            let single = presenter.agent_message_payload(&message)?;
            assert_eq!(preloaded.agent_message_payload(&message)?, single);
            assert_eq!(
                preloaded.attachment(&message)?.unwrap().filename,
                "second-bot.txt"
            );
            assert_eq!(
                presenter
                    .preload_plain_text(std::slice::from_ref(&message))?
                    .plain_text_body(&message)?,
                "second-bot.txt, first-bot.txt"
            );
            Ok(())
        })
        .await
        .unwrap();
    let captioned = david
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/messages/{id}"),
            &json!({"markdownSource": "A caption"}),
        ))
        .await;
    assert_eq!(captioned.status, StatusCode::OK, "{}", captioned.text());
    let app = a.booted.app.clone();
    a.db()
        .read(move |conn| {
            let presenter = campfire_runtime::presenters::Presenter::new(conn, &app, None);
            let message = campfire_db::Message::find(conn, id)?;
            assert_eq!(
                message.plain_text_body(conn, &*app.db.env().rich_text)?,
                "A caption"
            );
            assert_eq!(presenter.plain_text_body(&message)?, "A caption");
            assert_eq!(
                presenter
                    .preload_plain_text(std::slice::from_ref(&message))?
                    .plain_text_body(&message)?,
                "A caption"
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn grouped_files_followups_delete_purges_every_file_and_cleans_readers() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let first = upload(&mut david, "purge-first.txt").await;
    let second = upload(&mut david, "purge-second.txt").await;
    let file_ids = [blob_id(&a, &first), blob_id(&a, &second)];
    let file_keys = a
        .db()
        .read(move |conn| {
            file_ids
                .iter()
                .map(|id| campfire_db::Blob::find(conn, *id).map(|blob| blob.key))
                .collect::<campfire_db::Result<Vec<_>>>()
        })
        .await
        .unwrap();
    assert!(
        file_keys
            .iter()
            .all(|key| a.booted.app.storage.service.exist(key))
    );
    let reply = david.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages"),
        &json!({"clientMessageId": "grouped-purge", "attachmentSignedIds": [first.signed_id, second.signed_id]}))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let id = parse::<api::MessageDTO>(&reply).id;
    let pinned = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/messages/{id}/pin"),
            &json!({}),
        ))
        .await;
    assert_eq!(pinned.status, StatusCode::CREATED, "{}", pinned.text());
    let saved = david
        .write(json_body(
            Method::POST,
            "/api/v1/saved",
            &json!({"messageId": id}),
        ))
        .await;
    assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.text());
    let deleted = david
        .write(json_body(
            Method::DELETE,
            &format!("/api/v1/messages/{id}"),
            &json!({}),
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.text());
    a.db().read(move |conn| {
        for table in ["message_pins", "saved_items"] {
            let count: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE message_id=?"), [id], |row| row.get(0))?;
            assert_eq!(count, 0, "{table}");
        }
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM active_storage_attachments WHERE record_type='Message' AND record_id=?", [id], |row| row.get(0))?;
        assert_eq!(count, 0);
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class='ActiveStorage::PurgeJob'", [], |row| row.get(0))?;
        assert_eq!(count, 2);
        Ok(())
    }).await.unwrap();
    for file_id in file_ids {
        crate::active_storage::purge(&a.booted.app, file_id)
            .await
            .unwrap();
    }
    assert!(
        file_keys
            .iter()
            .all(|key| !a.booted.app.storage.service.exist(key))
    );
    a.db()
        .read(move |conn| {
            for file_id in file_ids {
                assert!(
                    campfire_storage::Blob::find(conn, file_id)
                        .unwrap()
                        .is_none()
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    let files: api::FileList = parse(
        &david
            .send(get(&format!(
                "/api/v1/rooms/{ALL_TALK}/files?filename=purge"
            )))
            .await,
    );
    assert!(files.files.is_empty());
}

#[tokio::test]
async fn grouped_files_read_existing_slots_in_attachment_id_order_and_keep_shared_blobs() {
    let Some(a) = app(true).await else { return };
    let a = a.without_job_runner().await;
    let mut b = a.sign_in(DAVID).await;
    let first = upload(&mut b, "first.txt").await;
    let second = upload(&mut b, "second.txt").await;
    let verifier = &*a.booted.app.storage.verifier;
    let now = a.booted.app.clock.now();
    let first_id =
        campfire_storage::paths::verify_signed_blob_id(verifier, &first.signed_id, now).unwrap();
    let second_id =
        campfire_storage::paths::verify_signed_blob_id(verifier, &second.signed_id, now).unwrap();
    let (id, shared_id) = a
        .db()
        .write(move |tx| {
            let message = campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    markdown_source: Some("Files".into()),
                    ..Default::default()
                },
            )?;
            campfire_db::Attachment::create(tx, "Message", message.id, "attachments", second_id)?;
            campfire_db::Attachment::create(tx, "Message", message.id, "attachment", first_id)?;
            let shared = campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    attachment_blob_id: Some(second_id),
                    ..Default::default()
                },
            )?;
            assert!(campfire_db::models::message_attachment_processing::owns(
                tx.conn(),
                message.id,
                second_id
            )?);
            campfire_db::models::message_attachment_processing::schedule_message(tx, &message)?;
            Ok((message.id, shared.id))
        })
        .await
        .unwrap();
    let read: Value = parse(&b.send(get(&format!("/api/v1/messages/{id}"))).await);
    assert_eq!(read["message"]["attachments"][0]["filename"], "second.txt");
    assert_eq!(read["message"]["attachments"][1]["filename"], "first.txt");
    let files: Value = parse(
        &b.send(get(&format!(
            "/api/v1/rooms/{ALL_TALK}/files?filename=first.txt"
        )))
        .await,
    );
    assert_eq!(files["files"][0]["attachment"]["filename"], "first.txt");
    let detached = b.write(json_body(
        Method::PATCH,
        &format!("/api/v1/messages/{id}"),
        &json!({"markdownSource": "Files", "removeAttachmentIds": [read["message"]["attachments"][0]["id"]]}),
    )).await;
    assert_eq!(detached.status, StatusCode::OK, "{}", detached.text());
    let detached: api::MessageDTO = parse(&detached);
    assert!(detached.attachments.is_none());
    assert_eq!(detached.attachment.unwrap().filename, "first.txt");
    crate::active_storage::purge(&a.booted.app, second_id)
        .await
        .unwrap();
    let shared: api::MessageRead =
        parse(&b.send(get(&format!("/api/v1/messages/{shared_id}"))).await);
    assert_eq!(shared.message.attachment.unwrap().filename, "second.txt");

    let removed = b
        .write(json_body(
            Method::DELETE,
            &format!("/api/v1/messages/{id}"),
            &json!({}),
        ))
        .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    crate::active_storage::purge(&a.booted.app, first_id)
        .await
        .unwrap();
    crate::active_storage::purge(&a.booted.app, second_id)
        .await
        .unwrap();
    assert_eq!(
        a.db()
            .read(move |conn| Ok((
                campfire_storage::Blob::find(conn, first_id)
                    .unwrap()
                    .is_none(),
                campfire_storage::Blob::find(conn, second_id)
                    .unwrap()
                    .is_some()
            )))
            .await
            .unwrap(),
        (true, true)
    );
    let shared: api::MessageRead =
        parse(&b.send(get(&format!("/api/v1/messages/{shared_id}"))).await);
    assert_eq!(shared.message.attachment.unwrap().filename, "second.txt");
}

#[tokio::test]
async fn grouped_files_validate_every_file_and_the_ten_file_cap_atomically() {
    let Some(a) = app(true).await else { return };
    let mut b = a.sign_in(DAVID).await;
    let upload = upload(&mut b, "valid.txt").await;
    let path = format!("/api/v1/rooms/{ALL_TALK}/messages");
    for (client, ids, single) in [
        ("over-cap", vec![upload.signed_id.clone(); 11], None),
        (
            "invalid",
            vec![upload.signed_id.clone(), "forged".into()],
            None,
        ),
        ("duplicate", vec![upload.signed_id.clone(); 2], None),
        (
            "mixed",
            vec![upload.signed_id.clone()],
            Some(upload.signed_id.clone()),
        ),
    ] {
        let reply = b
            .write(json_body(
                Method::POST,
                &path,
                &json!({
                    "clientMessageId": client, "markdownSource": "Files",
                    "attachmentSignedIds": ids, "attachmentSignedId": single,
                }),
            ))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{client}: {}",
            reply.text()
        );
        let error: Value = parse(&reply);
        assert!(
            error["error"]["fields"]["attachmentSignedIds"].is_array(),
            "{error}"
        );
        if client == "over-cap" {
            assert!(reply.text().contains("10"));
        }
        let client = client.to_string();
        assert!(
            a.db()
                .read(move |conn| campfire_db::Message::find_duplicate(
                    conn, ALL_TALK, DAVID, &client
                ))
                .await
                .unwrap()
                .is_none()
        );
    }
    let reply = b
        .write(json_body(
            Method::POST,
            &path,
            &json!({
                "clientMessageId": "no-text", "attachmentSignedIds": [upload.signed_id],
            }),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let mut ten = Vec::new();
    for index in 0..10 {
        ten.push(
            self::upload(&mut b, &format!("{index}.txt"))
                .await
                .signed_id,
        );
    }
    let reply = b
        .write(json_body(
            Method::POST,
            &path,
            &json!({"clientMessageId": "ten-files", "attachmentSignedIds": ten}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let posted: api::MessageDTO = parse(&reply);
    let files = posted.attachments.unwrap();
    assert_eq!(files.len(), 10);
    let extra = self::upload(&mut b, "replacement-eleven.txt").await;
    let edit_path = format!("/api/v1/messages/{}", posted.id);
    let overflow = b
        .write(json_body(
            Method::PATCH,
            &edit_path,
            &json!({"markdownSource": "", "addAttachmentSignedIds": [extra.signed_id]}),
        ))
        .await;
    assert_eq!(
        overflow.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        overflow.text()
    );
    let untouched: api::MessageRead = parse(&b.send(get(&edit_path)).await);
    assert_eq!(untouched.message.attachments.unwrap(), files);
    let swapped = b.write(json_body(
        Method::PATCH,
        &edit_path,
        &json!({"markdownSource": "", "removeAttachmentIds": [files[0].id.unwrap()], "addAttachmentSignedIds": [extra.signed_id]}),
    )).await;
    assert_eq!(swapped.status, StatusCode::OK, "{}", swapped.text());
    let swapped = parse::<api::MessageDTO>(&swapped).attachments.unwrap();
    assert_eq!(swapped.len(), 10);
    assert_eq!(&swapped[..9], &files[1..]);
    assert_eq!(swapped[9].filename, "replacement-eleven.txt");
    let unfinished: api::DirectUpload = parse(&b.write(json_body(Method::POST, "/api/v1/uploads", &json!({"filename": "pending.txt", "byteSize": 5, "checksum": "XUFAKrxLKna5cZ2REBfFkg==", "contentType": "text/plain"}))).await);
    let reply = b.write(json_body(Method::POST, &path, &json!({"clientMessageId": "unfinished", "markdownSource": "Files", "attachmentSignedIds": [unfinished.signed_id]}))).await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert!(reply.text().contains("finished"));
}

#[tokio::test]
async fn grouped_files_keep_room_thread_and_delete_permissions() {
    let Some(a) = app(true).await else { return };
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let upload = upload(&mut david, "thread.txt").await;
    let body = json!({"clientMessageId": "grouped-thread", "markdownSource": "Files", "attachmentSignedIds": [upload.signed_id]});
    let denied = kevin
        .write(json_body(
            Method::POST,
            &format!("/api/v1/rooms/{ALL_PETS}/messages"),
            &body,
        ))
        .await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
    let private = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/rooms/{ALL_PETS}/messages"),
            &body,
        ))
        .await;
    assert_eq!(private.status, StatusCode::CREATED, "{}", private.text());
    let private: Value = parse(&private);
    let private_id = private["id"].as_i64().unwrap();
    let denied = kevin
        .send(get(&format!("/api/v1/messages/{private_id}")))
        .await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
    let thread_upload = self::upload(&mut david, "thread.txt").await;
    let mut body = body;
    body["attachmentSignedIds"] = json!([thread_upload.signed_id]);
    let path = "/api/v1/threads/1/messages";
    let reply = david.write(json_body(Method::POST, path, &body)).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let posted: Value = parse(&reply);
    assert_eq!(posted["attachments"][0]["filename"], "thread.txt");
    let id = posted["id"].as_i64().unwrap();
    let denied = kevin
        .write(json_body(
            Method::DELETE,
            &format!("/api/v1/messages/{id}"),
            &json!({}),
        ))
        .await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE channel_threads SET locked_at=? WHERE id=1",
                [tx.now()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut locked_body = body;
    let locked_upload = self::upload(&mut david, "locked.txt").await;
    locked_body["clientMessageId"] = json!("locked-files");
    locked_body["attachmentSignedIds"] = json!([locked_upload.signed_id]);
    let locked = david
        .write(json_body(Method::POST, path, &locked_body))
        .await;
    assert_eq!(locked.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn scheduled_files_dispatch_in_order_with_reply_and_survive_history_deletion() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut b = a.sign_in(DAVID).await;
    let first = upload(&mut b, "first.txt").await;
    let second = upload(&mut b, "second.txt").await;
    let target = a
        .db()
        .write(|tx| {
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: KEVIN,
                    markdown_source: Some("Target".into()),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let (addr, server) = serve(&a).await;
    let mut sync = Sync::connect(addr, &b.cookie_header(), &[format!("room:{ALL_TALK}")]).await;
    sync.welcome().await;
    let reply = b.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/scheduled_messages"),
        &json!({"markdownSource": "", "sendAt": "2026-03-03T16:00:00Z", "replyToMessageId": target.id,
            "attachmentSignedIds": [second.signed_id, first.signed_id]}))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let row: Value = parse(&reply);
    assert_eq!(
        row["attachments"][0]["attachment"]["filename"],
        "second.txt"
    );
    let id = row["id"].as_i64().unwrap();
    let sent = b
        .write(json_body(
            Method::POST,
            &format!("/api/v1/scheduled_messages/{id}/send_now"),
            &json!({}),
        ))
        .await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.text());
    a.db()
        .write(move |tx| campfire_db::ScheduledMessage::find(tx.conn(), id)?.destroy(tx))
        .await
        .unwrap();
    let message_id = parse::<api::ScheduledMessage>(&sent)
        .sent_message_id
        .unwrap();
    let event = sync.until(created_in(ALL_TALK), |_| false).await;
    let api::SyncPayload::MessageCreated(live) = event.payload else {
        unreachable!()
    };
    assert_eq!(live.reply_to_message_id, Some(target.id));
    assert_eq!(
        live.attachments
            .unwrap()
            .iter()
            .map(|file| file.filename.as_str())
            .collect::<Vec<_>>(),
        ["second.txt", "first.txt"]
    );
    a.db().read(move |conn| {
        let message = campfire_db::Message::find(conn, message_id)?;
        assert_eq!(message.reply_to_message_id, Some(target.id));
        assert_eq!(message.markdown_source, None);
        assert_eq!(message.attachments(conn)?.iter().map(|(_, blob)| blob.filename.as_str()).collect::<Vec<_>>(), ["second.txt", "first.txt"]);
        let jobs: i64 = conn.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class='Message::AttachmentProcessingJob'", [], |row| row.get(0))?;
        assert_eq!(jobs, 2);
        Ok(())
    }).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn scheduled_files_cancel_purges_and_failure_retains_for_retry() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut b = a.sign_in(DAVID).await;
    let file = upload(&mut b, "retry.txt").await;
    let file_id = blob_id(&a, &file);
    let reply = b.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/scheduled_messages"),
        &json!({"markdownSource": "Retry", "sendAt": "2026-03-03T16:00:00Z", "attachmentSignedIds": [file.signed_id]}))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let id = parse::<api::ScheduledMessage>(&reply).id;
    a.db().write(|tx| {
        tx.conn().execute_batch("CREATE TRIGGER reject_scheduled_file BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'injected failure'); END")?;
        Ok(())
    }).await.unwrap();
    assert!(
        a.db()
            .write(move |tx| campfire_db::ScheduledMessage::dispatch(tx, id, tx.now(), true))
            .await
            .is_err()
    );
    a.db().read(move |conn| {
        assert_eq!(campfire_db::ScheduledMessage::find(conn, id)?.claimed_at, None);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM active_storage_attachments WHERE record_type='ScheduledMessage' AND record_id=? AND blob_id=?", [id, file_id], |row| row.get::<_, i64>(0))?, 1);
        Ok(())
    }).await.unwrap();
    let cancelled = b
        .write(json_body(
            Method::DELETE,
            &format!("/api/v1/scheduled_messages/{id}"),
            &json!({}),
        ))
        .await;
    assert_eq!(cancelled.status, StatusCode::NO_CONTENT);
    a.db().read(move |conn| {
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM active_storage_attachments WHERE blob_id=?", [file_id], |row| row.get::<_, i64>(0))?, 0);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class='ActiveStorage::PurgeJob'", [], |row| row.get::<_, i64>(0))?, 1);
        Ok(())
    }).await.unwrap();
    crate::active_storage::purge(&a.booted.app, file_id)
        .await
        .unwrap();
    a.db()
        .read(move |conn| {
            assert!(
                campfire_storage::Blob::find(conn, file_id)
                    .unwrap()
                    .is_none()
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn scheduled_files_edit_add_remove_reorder_and_reject_over_limit() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut b = a.sign_in(DAVID).await;
    let first = upload(&mut b, "first.txt").await;
    let second = upload(&mut b, "second.txt").await;
    let third = upload(&mut b, "third.txt").await;
    let reply = b.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/scheduled_messages"),
        &json!({"markdownSource": "Files", "sendAt": "2026-03-03T16:00:00Z", "attachmentSignedIds": [first.signed_id, second.signed_id]}))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let id = parse::<api::ScheduledMessage>(&reply).id;
    let path = format!("/api/v1/scheduled_messages/{id}");
    let edit = b
        .write(json_body(
            Method::PATCH,
            &path,
            &json!({"attachmentSignedIds": [second.signed_id, third.signed_id]}),
        ))
        .await;
    assert_eq!(edit.status, StatusCode::OK, "{}", edit.text());
    let saved: Value = parse(&edit);
    assert_eq!(
        saved["attachments"][0]["attachment"]["filename"],
        "second.txt"
    );
    assert_eq!(
        saved["attachments"][1]["attachment"]["filename"],
        "third.txt"
    );
    let denied = b
        .write(json_body(
            Method::PATCH,
            &path,
            &json!({"attachmentSignedIds": vec![third.signed_id; 11]}),
        ))
        .await;
    assert_eq!(denied.status, StatusCode::UNPROCESSABLE_ENTITY);
    let clear = b
        .write(json_body(
            Method::PATCH,
            &path,
            &json!({"attachmentSignedIds": []}),
        ))
        .await;
    assert_eq!(clear.status, StatusCode::OK, "{}", clear.text());
    assert_eq!(parse::<Value>(&clear)["attachments"], json!([]));
}

#[tokio::test]
async fn scheduled_files_due_thread_dispatch_retries_without_losing_files_or_reply() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut b = a.sign_in(DAVID).await;
    let first = upload(&mut b, "thread-first.txt").await;
    let second = upload(&mut b, "thread-second.txt").await;
    let (thread_id, target_id) = a
        .db()
        .write(|tx| {
            let mut thread = campfire_db::ChannelThread::create(
                tx,
                campfire_db::NewChannelThread {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    ..Default::default()
                },
            )?;
            let target = thread.post_message(
                tx,
                DAVID,
                campfire_db::NewMessage {
                    markdown_source: Some("Thread target".into()),
                    ..Default::default()
                },
            )?;
            Ok((thread.id, target.id))
        })
        .await
        .unwrap();
    let reply = b.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/scheduled_messages"),
        &json!({"markdownSource": "Thread files", "threadId": thread_id, "replyToMessageId": target_id,
            "sendAt": "2026-03-03T16:00:00Z", "attachmentSignedIds": [second.signed_id, first.signed_id]}))).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let id = parse::<api::ScheduledMessage>(&reply).id;
    a.db().write(|tx| {
        tx.conn().execute_batch("CREATE TRIGGER reject_file_attachment BEFORE INSERT ON active_storage_attachments WHEN NEW.record_type='Message' BEGIN SELECT RAISE(ABORT, 'attachment failure'); END")?;
        Ok(())
    }).await.unwrap();
    let due = a
        .booted
        .app
        .db
        .env()
        .now()
        .since(jiff::SignedDuration::from_secs(172800));
    let db = a.db().clone();
    assert!(
        !tokio::task::spawn_blocking(move || campfire_db::ScheduledMessage::dispatch_due(&db, due))
            .await
            .unwrap()
            .unwrap()
            .contains(&id)
    );
    a.db()
        .read(move |conn| {
            let row = campfire_db::ScheduledMessage::find(conn, id)?;
            assert!(row.pending());
            assert_eq!(row.claimed_at, None);
            assert_eq!(row.attachments(conn)?.len(), 2);
            Ok(())
        })
        .await
        .unwrap();
    a.db()
        .write(|tx| {
            tx.conn()
                .execute_batch("DROP TRIGGER reject_file_attachment")?;
            Ok(())
        })
        .await
        .unwrap();
    let db = a.db().clone();
    assert!(
        tokio::task::spawn_blocking(move || campfire_db::ScheduledMessage::dispatch_due(&db, due))
            .await
            .unwrap()
            .unwrap()
            .contains(&id)
    );
    a.db()
        .read(move |conn| {
            let row = campfire_db::ScheduledMessage::find(conn, id)?;
            let message = campfire_db::Message::find(conn, row.sent_message_id.unwrap())?;
            assert_eq!(
                (
                    message.room_id,
                    message.thread_id,
                    message.reply_to_message_id
                ),
                (ALL_TALK, Some(thread_id), Some(target_id))
            );
            assert_eq!(
                message
                    .attachments(conn)?
                    .iter()
                    .map(|(_, blob)| blob.filename.as_str())
                    .collect::<Vec<_>>(),
                ["thread-second.txt", "thread-first.txt"]
            );
            assert!(row.attachments(conn)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn scheduled_files_validate_unfinished_invalid_and_current_size_limit_before_claiming() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut b = a.sign_in(DAVID).await;
    let file = upload(&mut b, "large.txt").await;
    let file_id = blob_id(&a, &file);
    let unfinished = b.write(json_body(Method::POST, "/api/v1/uploads", &json!({
        "filename": "unfinished.txt", "byteSize": 5, "checksum": "XUFAKrxLKna5cZ2REBfFkg==", "contentType": "text/plain"
    }))).await;
    let unfinished = parse::<api::DirectUpload>(&unfinished);
    let path = format!("/api/v1/rooms/{ALL_TALK}/scheduled_messages");
    for ids in [
        vec!["invalid".to_string()],
        vec![unfinished.signed_id],
        vec![file.signed_id.clone(); 11],
        vec![file.signed_id.clone(); 2],
    ] {
        let reply = b.write(json_body(Method::POST, &path, &json!({
            "markdownSource": "Files", "sendAt": "2026-03-03T16:00:00Z", "attachmentSignedIds": ids
        }))).await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
    }
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE active_storage_blobs SET byte_size=104857601 WHERE id=?",
                [file_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let reply = b.write(json_body(Method::POST, &path, &json!({
        "markdownSource": "Large", "sendAt": "2026-03-03T16:00:00Z", "attachmentSignedIds": [file.signed_id]
    }))).await;
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.text()
    );
    a.db()
        .read(move |conn| {
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM active_storage_attachments WHERE blob_id=?",
                    [file_id],
                    |row| row.get::<_, i64>(0)
                )?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn file_spoilers_legacy_payloads_omit_public_single_files_and_keep_spa_flags() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let first = upload(&mut david, "first-public.txt").await;
    let second = upload(&mut david, "second-public.txt").await;
    let first_id = blob_id(&a, &first);
    let second_id = blob_id(&a, &second);
    for (name, single, grouped, flags, legacy_flags) in [
        ("fileless", None, vec![], vec![], None),
        ("legacy-single", Some(first_id), vec![], vec![], None),
        ("grouped-single", None, vec![first_id], vec![], None),
        (
            "spoiler-single",
            Some(first_id),
            vec![],
            vec![true],
            Some(vec![true]),
        ),
        (
            "grouped-public",
            None,
            vec![first_id, second_id],
            vec![],
            Some(vec![false, false]),
        ),
    ] {
        let message = a
            .db()
            .write(move |tx| {
                campfire_db::Message::create(
                    tx,
                    campfire_db::NewMessage {
                        room_id: ALL_TALK,
                        creator_id: DAVID,
                        markdown_source: Some(name.into()),
                        attachment_blob_id: single,
                        attachment_blob_ids: grouped,
                        attachment_spoilers: flags,
                        ..Default::default()
                    },
                )
            })
            .await
            .unwrap();
        let id = message.id;
        let app = a.booted.app.clone();
        let (payload, preloaded) = a
            .db()
            .read(move |conn| {
                let mut presenter = campfire_runtime::presenters::Presenter::new(conn, &app, None);
                presenter.current_user_id = Some(DAVID);
                presenter.cache_base_url = Some("https://payload.test".into());
                let payload = presenter.agent_message_payload(&message)?;
                let preloaded = presenter
                    .preload_payload(std::slice::from_ref(&message))?
                    .agent_message_payload(&message)?;
                Ok((payload, preloaded))
            })
            .await
            .unwrap();
        let actual = payload.get("attachments").map(|files| {
            files
                .as_array()
                .unwrap()
                .iter()
                .map(|file| file["spoiler"].as_bool().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(actual, legacy_flags, "{name}");
        assert_eq!(preloaded, payload, "{name}");
        let read = david.send(get(&format!("/api/v1/messages/{id}"))).await;
        assert_eq!(read.status, StatusCode::OK, "{name}: {}", read.text());
        let message = parse::<api::MessageRead>(&read).message;
        let files = message
            .attachments
            .unwrap_or_else(|| message.attachment.into_iter().collect());
        let expected = match name {
            "fileless" => vec![],
            "spoiler-single" => vec![true],
            "grouped-public" => vec![false, false],
            _ => vec![false],
        };
        assert_eq!(
            files.iter().map(|file| file.spoiler).collect::<Vec<_>>(),
            expected,
            "{name}"
        );
    }
}

#[tokio::test]
async fn file_spoilers_mixed_flags_dtos_edits_payloads_and_previews() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let first = upload(&mut david, "secret.png").await;
    let second = upload(&mut david, "public.txt").await;
    let first_id = blob_id(&a, &first);
    // DTO readers use analyzed metadata; this test does not depend on local image codecs.
    a.db().write(move |tx| {
        tx.conn().execute("UPDATE active_storage_blobs SET content_type='image/png',metadata=json_set(metadata,'$.width',800,'$.height',600,'$.analyzed',true) WHERE id=?", [first_id])?;
        Ok(())
    }).await.unwrap();
    let created = david.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages"),
        &json!({"clientMessageId":"mixed-spoilers", "markdownSource":"Spoiler files", "attachmentSignedIds":[first.signed_id,second.signed_id], "attachmentSpoilers":[true,false]}))).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let message: api::MessageDTO = parse(&created);
    let id = message.id;
    let files = message.attachments.as_ref().unwrap();
    assert!(files[0].spoiler);
    assert!(!files[1].spoiler);
    assert_eq!(files[0].preview, api::AttachmentPreview::Image);
    assert!(files[0].url.contains("/blobs/redirect/"));
    let edited = david
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/messages/{id}"),
            &json!({"markdownSource":"Edited caption"}),
        ))
        .await;
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.text());
    assert_eq!(
        parse::<api::MessageDTO>(&edited).attachments,
        message.attachments
    );
    let pinned = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/messages/{id}/pin"),
            &json!({}),
        ))
        .await;
    assert_eq!(pinned.status, StatusCode::CREATED, "{}", pinned.text());
    for path in [
        format!("/api/v1/rooms/{ALL_TALK}/messages"),
        format!("/api/v1/rooms/{ALL_TALK}/pins"),
        format!("/api/v1/rooms/{ALL_TALK}/files"),
        "/api/v1/search?q=Edited".into(),
    ] {
        let reply = david.send(get(&path)).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
        assert!(
            reply.text().contains("\"spoiler\":true"),
            "{path}: {}",
            reply.text()
        );
    }
    let app = a.booted.app.clone();
    a.db()
        .read(move |conn| {
            let message = campfire_db::Message::find(conn, id)?;
            let mut presenter = campfire_runtime::presenters::Presenter::new(conn, &app, None);
            presenter.current_user_id = Some(DAVID);
            presenter.cache_base_url = Some("https://payload.test".into());
            assert!(presenter.attachment(&message)?.unwrap().spoiler);
            let payload = presenter.agent_message_payload(&message)?;
            assert_eq!(payload["attachments"][0]["spoiler"], true);
            assert_eq!(payload["attachments"][1]["spoiler"], false);
            assert_eq!(
                presenter
                    .preload_payload(std::slice::from_ref(&message))?
                    .agent_message_payload(&message)?,
                payload
            );
            let push = campfire_db::PushSubscription::payload_for(
                conn,
                &*app.db.env().rich_text,
                &campfire_db::Room::find(conn, ALL_TALK)?,
                &message,
            )?;
            assert!(serde_json::to_value(push).unwrap().get("image").is_none());
            Ok(())
        })
        .await
        .unwrap();
    let edited = david
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/messages/{id}"),
            &json!({"markdownSource":"Edited caption", "attachmentSpoilers":[false,true]}),
        ))
        .await;
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.text());
    assert_eq!(
        parse::<api::MessageDTO>(&edited)
            .attachments
            .unwrap()
            .iter()
            .map(|file| file.spoiler)
            .collect::<Vec<_>>(),
        [false, true]
    );
    let invalid = david
        .write(json_body(
            Method::PATCH,
            &format!("/api/v1/messages/{id}"),
            &json!({"markdownSource":"Edited caption", "attachmentSpoilers":[]}),
        ))
        .await;
    assert_eq!(
        invalid.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        invalid.text()
    );
}

#[tokio::test]
async fn file_spoilers_single_and_scheduled_files_preserve_flags_on_reorder_and_dispatch() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let single = upload(&mut david, "single.txt").await;
    let created = david.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/messages"),
        &json!({"clientMessageId":"single-spoiler", "attachmentSignedId":single.signed_id, "attachmentSpoilers":[true]}))).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let single_created: api::MessageDTO = parse(&created);
    let single_attachment = single_created.attachment.unwrap();
    assert!(single_attachment.spoiler);
    let shared_blob = blob_id(&a, &single);
    let public = a
        .db()
        .write(move |tx| {
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    attachment_blob_id: Some(shared_blob),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let read = david
        .send(get(&format!("/api/v1/messages/{}", public.id)))
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text());
    let public_attachment = parse::<api::MessageRead>(&read).message.attachment.unwrap();
    assert_eq!(public_attachment.url, single_attachment.url);
    assert!(!public_attachment.spoiler);
    let original = david
        .send(get(&format!("/api/v1/messages/{}", single_created.id)))
        .await;
    assert!(
        parse::<api::MessageRead>(&original)
            .message
            .attachment
            .unwrap()
            .spoiler
    );
    let first = upload(&mut david, "scheduled-secret.txt").await;
    let second = upload(&mut david, "scheduled-public.txt").await;
    let created = david.write(json_body(Method::POST, &format!("/api/v1/rooms/{ALL_TALK}/scheduled_messages"),
        &json!({"markdownSource":"", "sendAt":"2026-03-03T16:00:00Z", "attachmentSignedIds":[first.signed_id,second.signed_id], "attachmentSpoilers":[true,false]}))).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let row: api::ScheduledMessage = parse(&created);
    let id = row.id;
    let edit = david.write(json_body(Method::PATCH, &format!("/api/v1/scheduled_messages/{id}"),
        &json!({"markdownSource":"Scheduled caption", "attachmentSignedIds":[second.signed_id,first.signed_id]}))).await;
    assert_eq!(edit.status, StatusCode::OK, "{}", edit.text());
    assert_eq!(
        parse::<api::ScheduledMessage>(&edit)
            .attachments
            .iter()
            .map(|file| file.attachment.spoiler)
            .collect::<Vec<_>>(),
        [false, true]
    );
    let sent = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/scheduled_messages/{id}/send_now"),
            &json!({}),
        ))
        .await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.text());
    let sent: api::ScheduledMessage = parse(&sent);
    assert_eq!(
        sent.attachments
            .iter()
            .map(|file| file.attachment.spoiler)
            .collect::<Vec<_>>(),
        [false, true]
    );
    a.db()
        .read(move |conn| {
            let message = campfire_db::Message::find(conn, sent.sent_message_id.unwrap())?;
            assert_eq!(
                message
                    .attachments(conn)?
                    .iter()
                    .map(|(file, _)| file.spoiler)
                    .collect::<Vec<_>>(),
                [false, true]
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn file_spoilers_thread_and_board_openers_store_the_per_file_flag() {
    for index in 1..3 {
        let a = app(true)
            .await
            .expect("restored default seed")
            .without_job_runner()
            .await;
        let mut david = a.sign_in(DAVID).await;
        let file = upload(&mut david, "opener.txt").await;
        let (path, body) = file_posts(
            "spoiler-opener",
            json!({"attachmentSignedId":file.signed_id, "attachmentSpoilers":[true]}),
        )[index]
            .clone();
        let reply = david.write(json_body(Method::POST, &path, &body)).await;
        assert_eq!(
            reply.status,
            StatusCode::CREATED,
            "{path}: {}",
            reply.text()
        );
        a.db()
            .read(|conn| {
                let id = conn.query_row(
                    "SELECT id FROM messages WHERE client_message_id='spoiler-opener'",
                    [],
                    |row| row.get(0),
                )?;
                assert!(
                    campfire_db::Message::find(conn, id)?
                        .attachment(conn)?
                        .unwrap()
                        .0
                        .spoiler
                );
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn message_attachment_edit_replaces_a_legacy_upload_and_rejects_an_empty_save() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut david = a.sign_in(DAVID).await;
    let old = upload(&mut david, "legacy-edit-before.txt").await;
    let old_blob = blob_id(&a, &old);
    let legacy = a
        .db()
        .write(move |tx| {
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: DAVID,
                    attachment_blob_id: Some(old_blob),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let path = format!("/api/v1/messages/{}", legacy.id);
    let before: api::MessageRead = parse(&david.send(get(&path)).await);
    let old_id = before.message.attachment.as_ref().unwrap().id.unwrap();
    let empty = david
        .write(json_body(
            Method::PATCH,
            &path,
            &json!({
                "markdownSource": " ", "removeAttachmentIds": [old_id]
            }),
        ))
        .await;
    assert_eq!(
        empty.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        empty.text()
    );
    let after_refusal: api::MessageRead = parse(&david.send(get(&path)).await);
    assert_eq!(after_refusal.message.attachment, before.message.attachment);
    assert_eq!(after_refusal.message.updated_at, before.message.updated_at);

    let replacement = upload(&mut david, "legacy-edit-after.txt").await;
    let edited = david
        .write(json_body(
            Method::PATCH,
            &path,
            &json!({
                "markdownSource": "", "removeAttachmentIds": [old_id],
                "addAttachmentSignedIds": [replacement.signed_id], "attachmentSpoilers": [true]
            }),
        ))
        .await;
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.text());
    let edited: api::MessageDTO = parse(&edited);
    assert!(edited.edited_at.is_none());
    assert!(edited.attachments.is_none());
    let attachment = edited.attachment.unwrap();
    assert_eq!(attachment.filename, "legacy-edit-after.txt");
    assert!(attachment.spoiler);
    assert_ne!(attachment.id.unwrap(), old_id);
}

#[tokio::test]
async fn message_attachment_edit_owns_new_uploads_and_keeps_forwarded_rows() {
    let a = app(true)
        .await
        .expect("restored default seed")
        .without_job_runner()
        .await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut david = a.sign_in(DAVID).await;
    let first = upload(&mut kevin, "forwarded-keep.txt").await;
    let second = upload(&mut kevin, "forwarded-remove.txt").await;
    let foreign = upload(&mut kevin, "foreign-unused.txt").await;
    let source = kevin
        .write(json_body(
            Method::POST,
            &format!("/api/v1/rooms/{HQ}/messages"),
            &json!({
                "clientMessageId": "edit-forward-source", "markdownSource": "Caption",
                "attachmentSignedIds": [first.signed_id, second.signed_id],
                "attachmentSpoilers": [true, false]
            }),
        ))
        .await;
    assert_eq!(source.status, StatusCode::CREATED, "{}", source.text());
    let source: api::MessageDTO = parse(&source);
    let forwarded = david
        .write(json_body(
            Method::POST,
            &format!("/api/v1/messages/{}/forwards", source.id),
            &json!({
                "destinations": [{"roomId": ALL_TALK}]
            }),
        ))
        .await;
    assert_eq!(
        forwarded.status,
        StatusCode::CREATED,
        "{}",
        forwarded.text()
    );
    let copy = parse::<api::ForwardResult>(&forwarded).forwards.remove(0);
    let files = copy.attachments.unwrap();
    let path = format!("/api/v1/messages/{}", copy.id);
    let replacement = upload(&mut david, "edit-forward-replacement.txt").await;
    let edit = |signed_id: &str| {
        json_body(
            Method::PATCH,
            &path,
            &json!({
                "markdownSource": "Caption changed",
                "removeAttachmentIds": [files[1].id.unwrap(), source.attachments.as_ref().unwrap()[0].id.unwrap()],
                "addAttachmentSignedIds": [signed_id], "attachmentSpoilers": [false, true]
            }),
        )
    };
    let outsider = kevin.write(edit(&replacement.signed_id)).await;
    assert_eq!(
        outsider.status,
        StatusCode::NOT_FOUND,
        "{}",
        outsider.text()
    );
    let mut jason = a.sign_in(JASON).await;
    let non_author = jason.write(edit(&replacement.signed_id)).await;
    assert_eq!(
        non_author.status,
        StatusCode::FORBIDDEN,
        "{}",
        non_author.text()
    );
    let denied = david.write(edit(&foreign.signed_id)).await;
    assert_eq!(
        denied.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        denied.text()
    );
    assert_eq!(
        parse::<Value>(&denied)["error"]["fields"]["attachmentSignedIds"],
        json!(["includes an upload that isn't yours"])
    );
    let unchanged: api::MessageRead = parse(&david.send(get(&path)).await);
    assert_eq!(unchanged.message.attachments.as_ref().unwrap(), &files);
    let accepted = david.write(edit(&replacement.signed_id)).await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.text());
    let accepted: api::MessageDTO = parse(&accepted);
    assert!(accepted.edited_at.is_some());
    let saved = accepted.attachments.unwrap();
    assert_eq!(
        saved[0],
        api::Attachment {
            spoiler: false,
            ..files[0].clone()
        }
    );
    assert_eq!(saved[1].filename, "edit-forward-replacement.txt");
    assert!(saved[1].spoiler);
    assert_ne!(saved[1].id, files[1].id);

    let original: api::MessageRead = parse(
        &kevin
            .send(get(&format!("/api/v1/messages/{}", source.id)))
            .await,
    );
    assert_eq!(original.message.attachments, source.attachments);
}
