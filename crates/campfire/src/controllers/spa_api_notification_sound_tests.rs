//! Personal notification sounds: upload, select, ownership and validation through the real API.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use serde_json::{Value, json};

use super::admin_tests::{app, error, get, parse, write};
use super::api_tests::Sync;
use crate::controllers::presenters::test_support::{Browser, DAVID, KEVIN, Req, TestApp};

const SOUNDS: &str = "/api/v1/settings/notification_sounds";
const SELECT: &str = "/api/v1/settings/notification_sound";
const SOUNDBOARD: &str = "/api/v1/admin/soundboard/sounds";
const MP3: &[u8] = include_bytes!("../../../../test-support/attachments/soundboard/audio.mp3");
const FLAC: &[u8] = include_bytes!("../../../../test-support/attachments/soundboard/audio.flac");

async fn upload(b: &mut Browser<'_>, bytes: &[u8], filename: &str, content_type: &str) -> String {
    let reply = write(
        b,
        Method::POST,
        "/api/v1/uploads",
        json!({
            "filename": filename, "byteSize": bytes.len(),
            "checksum": campfire_storage::key::checksum(bytes), "contentType": content_type
        }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let upload: api::DirectUpload = parse(&reply);
    let reply = b
        .send(
            Req::new(Method::PUT, &upload.upload_url)
                .header("content-type", content_type)
                .body(bytes),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.text());
    upload.signed_id
}

async fn create(b: &mut Browser<'_>, name: &str) -> api::NotificationSoundLibrary {
    let signed_id = upload(b, MP3, "ding.mp3", "audio/mpeg").await;
    let reply = write(
        b,
        Method::POST,
        SOUNDS,
        json!({"name": name, "signedId": signed_id}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    parse(&reply)
}

async fn message_sound_url(b: &mut Browser<'_>) -> Option<String> {
    parse::<api::Settings>(&b.send(get("/api/v1/settings")).await)
        .notifications
        .message_sound_url
}

#[tokio::test]
async fn uploaded_sound_replaces_the_chime_once_selected() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;

    let library = create(&mut b, "  Ding  ").await;
    assert_eq!(library.sounds.len(), 1);
    assert_eq!(library.sounds[0].name, "Ding");
    assert_eq!(library.selected_id, None);
    assert_eq!(library.capacity, 20);
    assert_eq!(message_sound_url(&mut b).await, None);

    let sound = library.sounds[0].clone();
    let reply = write(&mut b, Method::PUT, SELECT, json!({"soundId": sound.id})).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        parse::<api::NotificationSoundLibrary>(&reply).selected_id,
        Some(sound.id)
    );
    assert_eq!(
        message_sound_url(&mut b).await,
        Some(sound.audio_url.clone())
    );
    let reply = write(&mut b, Method::PUT, SELECT, json!({})).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(message_sound_url(&mut b).await, Some(sound.audio_url));
    let reply = write(&mut b, Method::PUT, SELECT, json!({"soundId": null})).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        parse::<api::NotificationSoundLibrary>(&reply).selected_id,
        None
    );
    assert_eq!(message_sound_url(&mut b).await, None);
}

#[tokio::test]
async fn deleting_the_selected_sound_goes_back_to_the_chime() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    create(&mut b, "Keep").await;
    let library = create(&mut b, "Drop").await;
    let drop = library.sounds.iter().find(|s| s.name == "Drop").unwrap().id;
    let before: api::Settings = parse(&b.send(get("/api/v1/settings")).await);
    let mut sync = Sync::in_process(&a, &b.cookie_header(), &[], Value::Null).await;
    sync.welcome().await;
    let reply = write(&mut b, Method::PUT, SELECT, json!({"soundId": drop})).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let choice: api::NotificationSoundLibrary = parse(&reply);
    assert_eq!(choice.selected_id, Some(drop));
    let selected = assert_settings_updated(&mut b, &mut sync, before.revision).await;
    assert_eq!(choice.revision, selected.revision);
    assert_eq!(choice.evaluated_at, selected.evaluated_at);
    assert!(selected.notifications.message_sound_url.is_some());

    let reply = b
        .write(super::admin_tests::json_body(
            Method::DELETE,
            &format!("{SOUNDS}/{drop}"),
            &json!({}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let library: api::NotificationSoundLibrary = parse(&reply);
    assert_eq!(
        library
            .sounds
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["Keep"]
    );
    assert_eq!(library.selected_id, None);
    let deleted = assert_settings_updated(&mut b, &mut sync, selected.revision).await;
    assert_eq!(library.revision, deleted.revision);
    assert_eq!(library.evaluated_at, deleted.evaluated_at);
    assert_eq!(deleted.notifications.message_sound_url, None);
    let saved = a
        .db()
        .read(|conn| {
            campfire_db::models::notification_policy::NotificationPreferences::load(conn, DAVID)
        })
        .await
        .unwrap();
    assert_eq!(saved.message_sound_id, None);
}

#[tokio::test]
async fn sounds_belong_to_their_uploader() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let id = create(&mut david, "Mine").await.sounds[0].id;

    let mut kevin = a.sign_in(KEVIN).await;
    let library: api::NotificationSoundLibrary = parse(&kevin.send(get(SOUNDS)).await);
    assert!(library.sounds.is_empty());
    let reply = write(&mut kevin, Method::PUT, SELECT, json!({"soundId": id})).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    let reply = kevin
        .write(super::admin_tests::json_body(
            Method::DELETE,
            &format!("{SOUNDS}/{id}"),
            &json!({}),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    assert_eq!(message_sound_url(&mut kevin).await, None);

    let library: api::NotificationSoundLibrary = parse(&david.send(get(SOUNDS)).await);
    assert_eq!(library.sounds.len(), 1);
}

#[tokio::test]
async fn rejects_files_that_are_not_playable_audio_and_blank_names() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;

    let signed_id = upload(&mut b, FLAC, "sound.flac", "audio/flac").await;
    let reply = write(
        &mut b,
        Method::POST,
        SOUNDS,
        json!({"name": "Flac", "signedId": signed_id}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert_eq!(
        error(&reply)["fields"]["audio"],
        json!(["must be a readable MP3, Ogg, WAV or audio-only WebM file"])
    );

    let signed_id = upload(&mut b, MP3, "ding.mp3", "audio/mpeg").await;
    let reply = write(
        &mut b,
        Method::POST,
        SOUNDS,
        json!({"name": "   ", "signedId": signed_id}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert_eq!(
        error(&reply)["fields"]["name"],
        json!(["must be between 1 and 32 characters"])
    );

    let library: api::NotificationSoundLibrary = parse(&b.send(get(SOUNDS)).await);
    assert!(library.sounds.is_empty());
}

#[tokio::test]
async fn each_sound_and_the_chime_keep_their_own_volume() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    let library = create(&mut b, "Loud").await;
    let sound = library.sounds[0].clone();
    assert_eq!(sound.volume, 100);

    let path = format!("{SOUNDS}/{}", sound.id);
    let reply = write(&mut b, Method::PATCH, &path, json!({"volume": 35})).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        parse::<api::NotificationSoundLibrary>(&reply).sounds[0].volume,
        35
    );

    let reply = write(&mut b, Method::PATCH, &path, json!({"volume": 101})).await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert_eq!(
        error(&reply)["fields"]["volume"],
        json!(["must be between 0 and 100"])
    );

    let settings = |reply: &crate::controllers::presenters::test_support::Reply| {
        parse::<api::Settings>(reply).notifications
    };
    let notifications = settings(&b.send(get("/api/v1/settings")).await);
    assert_eq!(notifications.message_sound_volume, 100);
    assert_eq!(notifications.message_chime_volume, 100);

    write(&mut b, Method::PUT, SELECT, json!({"soundId": sound.id})).await;
    let notifications = settings(&b.send(get("/api/v1/settings")).await);
    assert_eq!(notifications.message_sound_volume, 35);

    let reply = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"messageChimeVolume": 60}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(settings(&reply).message_chime_volume, 60);
    // The chosen sound keeps its own volume.
    assert_eq!(settings(&reply).message_sound_volume, 35);

    let reply = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"messageChimeVolume": -1}),
    )
    .await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );

    assert_eq!(
        error(&reply)["fields"]["messageChimeVolume"],
        json!(["must be between 0 and 100"])
    );
    let mut kevin = a.sign_in(KEVIN).await;
    let reply = write(&mut kevin, Method::PATCH, &path, json!({"volume": 10})).await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
}

#[tokio::test]
async fn only_the_uploader_can_claim_an_audio_file() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let signed_id = upload(&mut david, MP3, "ding.mp3", "audio/flac").await;
    let app = &a.booted.app;
    let id = campfire_storage::paths::verify_signed_blob_id(
        &*app.storage.verifier,
        &signed_id,
        app.clock.now(),
    )
    .unwrap();
    let input = json!({"name": "Ding", "signedId": signed_id});
    let reply = write(&mut kevin, Method::POST, SOUNDS, input.clone()).await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert_eq!(
        error(&reply)["fields"]["audio"],
        json!(["isn't an uploaded file"])
    );
    let blob = a
        .db()
        .read(move |conn| campfire_db::models::active_storage::Blob::find(conn, id))
        .await
        .unwrap();
    assert_eq!(blob.content_type.as_deref(), Some("audio/flac"));
    assert_eq!(
        write(&mut david, Method::POST, SOUNDS, input).await.status,
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn a_sound_cannot_claim_an_already_attached_upload() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let signed_id = upload(&mut david, MP3, "ding.mp3", "audio/mpeg").await;
    let input = json!({"name": "Ding", "signedId": signed_id});
    assert_eq!(
        write(&mut david, Method::POST, SOUNDS, input.clone())
            .await
            .status,
        StatusCode::CREATED
    );
    let reply = write(&mut david, Method::POST, SOUNDS, input).await;
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert_eq!(
        error(&reply)["fields"]["audio"],
        json!(["isn't an uploaded file"])
    );
    let library: api::NotificationSoundLibrary = parse(&david.send(get(SOUNDS)).await);
    assert_eq!(library.sounds.len(), 1);
}

#[tokio::test]
async fn only_the_sound_owner_can_play_the_audio_until_purge() {
    let Some(a) = app().await else { return };
    let a = a.without_job_runner().await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let mut signed_out = a.anonymous();
    let library = create(&mut david, "Ding").await;
    let sound = &library.sounds[0];
    let proxy = &sound.audio_url;
    let redirect = proxy.replace("/blobs/proxy/", "/blobs/redirect/");
    let response = david.get(&redirect).await;
    assert_eq!(response.status, StatusCode::FOUND);
    let disk = response.location().unwrap();
    assert!(disk.contains("/disk/"));

    for deleted in [false, true] {
        if deleted {
            let reply = write(
                &mut david,
                Method::DELETE,
                &format!("{SOUNDS}/{}", sound.id),
                json!({}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::OK);
            assert!(
                parse::<api::NotificationSoundLibrary>(&reply)
                    .sounds
                    .is_empty()
            );
        }
        for path in [proxy.as_str(), &redirect, disk] {
            let owner = david.get(path).await;
            if path == redirect {
                assert_eq!(owner.status, StatusCode::FOUND);
            } else {
                assert_eq!(owner.status, StatusCode::OK);
                assert_eq!(owner.body, MP3);
            }
            assert_eq!(owner.header("cache-control"), Some("private, no-store"));
            for viewer in [&mut kevin, &mut signed_out] {
                assert_eq!(
                    viewer.get(path).await.status,
                    StatusCode::NOT_FOUND,
                    "{path} after delete={deleted}"
                );
            }
        }
    }
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE sessions SET two_factor_verified_at=NULL WHERE user_id=?",
                [DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for path in [proxy.as_str(), &redirect, disk] {
        assert_eq!(
            david.get(path).await.status,
            StatusCode::NOT_FOUND,
            "unverified owner: {path}"
        );
    }
}

#[tokio::test]
async fn notification_sound_owner_is_server_assigned_and_survives_source_purge() {
    let Some(a) = app().await else { return };
    let a = a.without_job_runner().await;
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let reply = write(
        &mut kevin,
        Method::POST,
        "/rails/active_storage/direct_uploads",
        json!({"blob":{
            "filename":"sound.mp3", "byte_size":MP3.len(),
            "checksum":campfire_storage::key::checksum(MP3), "content_type":"audio/mpeg",
            "metadata":{"notification_sound_owner":DAVID}
        }}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let upload_info: Value = parse(&reply);
    let source = upload_info["id"].as_i64().unwrap();
    let reply = kevin
        .send(
            Req::new(
                Method::PUT,
                upload_info["direct_upload"]["url"].as_str().unwrap(),
            )
            .header("content-type", "audio/mpeg")
            .header("content-length", &MP3.len().to_string())
            .body(MP3),
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let reply = write(
        &mut kevin,
        Method::POST,
        SOUNDS,
        json!({"name":"Bell","signedId":upload_info["signed_id"]}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let sound = &parse::<api::NotificationSoundLibrary>(&reply).sounds[0];
    let signed = upload(&mut kevin, MP3, "preview.mp3", "audio/mpeg").await;
    let app = &a.booted.app;
    let preview = campfire_storage::paths::verify_signed_blob_id(
        &*app.storage.verifier,
        &signed,
        app.clock.now(),
    )
    .unwrap();
    a.db()
        .write(move |tx| {
            campfire_db::Attachment::create(
                tx,
                "ActiveStorage::Blob",
                source,
                "preview_image",
                preview,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let path = format!("/rails/active_storage/blobs/proxy/{signed}/preview.mp3");
    for purged in [false, true] {
        if purged {
            let reply = write(
                &mut kevin,
                Method::DELETE,
                &format!("{SOUNDS}/{}", sound.id),
                json!({}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::OK);
            crate::active_storage::purge(app, source).await.unwrap();
        }
        assert_eq!(kevin.get(&path).await.status, StatusCode::OK);
        assert_eq!(
            david.get(&path).await.status,
            StatusCode::NOT_FOUND,
            "admin after purge={purged}"
        );
        assert!(
            !a.db()
                .read(move |conn| campfire_db::Blob::reusable_by(conn, preview, KEVIN, "Message"))
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn notification_audio_cannot_be_published_to_the_soundboard_or_reclaimed() {
    let Some(a) = app().await else { return };
    let a = a.without_job_runner().await;
    let mut david = a.sign_in(DAVID).await;
    let signed_id = upload(&mut david, MP3, "ding.mp3", "audio/mpeg").await;
    let input = json!({"name":"Ding", "signedId":signed_id});
    let created = write(&mut david, Method::POST, SOUNDS, input.clone()).await;
    assert_eq!(created.status, StatusCode::CREATED);
    let sound = &parse::<api::NotificationSoundLibrary>(&created).sounds[0];
    for deleted in [false, true] {
        if deleted {
            let reply = write(
                &mut david,
                Method::DELETE,
                &format!("{SOUNDS}/{}", sound.id),
                json!({}),
            )
            .await;
            assert_eq!(reply.status, StatusCode::OK);
        }
        for target in ["/api/v1/admin/soundboard/sounds", SOUNDS] {
            let reply = write(&mut david, Method::POST, target, input.clone()).await;
            assert_eq!(
                reply.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{}",
                reply.text()
            );
            assert_eq!(
                error(&reply)["fields"]["audio"],
                json!(["isn't an uploaded file"])
            );
        }
    }
}

#[tokio::test]
async fn another_users_audio_is_rejected_before_format_validation() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let mut kevin = a.sign_in(KEVIN).await;
    let signed_id = upload(&mut david, FLAC, "sound.flac", "audio/flac").await;
    let reply = write(
        &mut kevin,
        Method::POST,
        SOUNDS,
        json!({"name":"Flac","signedId":signed_id}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        error(&reply)["fields"]["audio"],
        json!(["isn't an uploaded file"])
    );
}

#[tokio::test]
async fn notification_sound_name_and_library_limits_are_inclusive() {
    let Some(a) = app().await else { return };
    let a = a.without_job_runner().await;
    let mut david = a.sign_in(DAVID).await;
    let signed_id = upload(&mut david, MP3, "ding.mp3", "audio/mpeg").await;
    let reply = write(
        &mut david,
        Method::POST,
        SOUNDS,
        json!({"name":"é".repeat(33),"signedId":signed_id}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        error(&reply)["fields"]["name"],
        json!(["must be between 1 and 32 characters"])
    );
    let name = "é".repeat(32);
    assert_eq!(create(&mut david, &name).await.sounds[0].name, name);
    for count in 2..=20 {
        assert_eq!(
            create(&mut david, &format!("Bell {count}"))
                .await
                .sounds
                .len(),
            count
        );
    }
    let reply = write(
        &mut david,
        Method::POST,
        SOUNDS,
        json!({"name":"Overflow","signedId":signed_id}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        error(&reply)["fields"]["base"],
        json!(["notification sound limit reached (limit: 20 sounds)"])
    );
}

fn stored_files(a: &TestApp) -> usize {
    fn count(path: &std::path::Path) -> usize {
        std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .map(|path| if path.is_dir() { count(&path) } else { 1 })
            .sum()
    }
    count(a.booted.app.storage.service.root())
}

/// Takes every media slot until the returned sender is dropped.
async fn fill_media_slots() -> tokio::sync::watch::Sender<()> {
    let (hold, _) = tokio::sync::watch::channel(());
    let (_, slots) = campfire_runtime::active_storage::media_permits();
    for _ in 0..slots {
        let mut held = hold.subscribe();
        tokio::spawn(campfire_runtime::active_storage::process_media(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            let _ = runtime.block_on(held.changed());
            Ok(())
        }));
    }
    while campfire_runtime::active_storage::media_permits().0 > 0 {
        tokio::task::yield_now().await;
    }
    hold
}

#[tokio::test]
async fn audio_is_read_in_a_media_slot_after_the_other_checks() {
    let Some(a) = app().await else { return };
    let a = a.without_job_runner().await;
    let mut david = a.sign_in(DAVID).await;
    let ding = upload(&mut david, MP3, "ding.mp3", "audio/mpeg").await;
    let unnamed = upload(&mut david, MP3, "unnamed.mp3", "audio/mpeg").await;
    let slots = fill_media_slots().await;

    for path in [SOUNDS, SOUNDBOARD] {
        let input = json!({"name": " ", "signedId": unnamed});
        let refused = write(&mut david, Method::POST, path, input);
        let reply = tokio::time::timeout(std::time::Duration::from_secs(20), refused)
            .await
            .expect("a refusal that doesn't wait for a media slot");
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(error(&reply)["fields"]["name"].is_array());
    }
    let create = write(
        &mut david,
        Method::POST,
        SOUNDS,
        json!({"name": "Ding", "signedId": ding}),
    );
    tokio::pin!(create);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(300), &mut create)
            .await
            .is_err()
    );
    drop(slots);
    assert_eq!(create.await.status, StatusCode::CREATED);
}

#[tokio::test]
async fn a_refused_sound_leaves_no_upload_behind() {
    use campfire_storage::Blob;
    let Some(a) = app().await else { return };
    let a = a.without_job_runner().await;
    let mut david = a.sign_in(DAVID).await;
    let (files, blobs) = (stored_files(&a), blob_count(&a).await);
    for path in [SOUNDS, SOUNDBOARD] {
        for (bytes, name) in [(FLAC, "Flac"), (MP3, "")] {
            let signed_id = upload(&mut david, bytes, "sound", "audio/mpeg").await;
            let input = json!({"name": name, "signedId": signed_id});
            let reply = write(&mut david, Method::POST, path, input).await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
            purge_queued(&a).await;
            assert_eq!(stored_files(&a), files, "{path} {name:?}");
            assert_eq!(blob_count(&a).await, blobs);
        }
    }

    // An upload someone else made, or a message already shows, isn't theirs to discard.
    let mut kevin = a.sign_in(KEVIN).await;
    let kevins = upload(&mut kevin, FLAC, "kevin.flac", "audio/flac").await;
    let posted = upload(&mut david, FLAC, "posted.flac", "audio/flac").await;
    let message = json!({"clientMessageId": "posted-flac", "attachmentSignedIds": [posted]});
    let room = format!(
        "/api/v1/rooms/{}/messages",
        crate::controllers::presenters::test_support::ALL_TALK
    );
    let reply = write(&mut david, Method::POST, &room, message).await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    for signed_id in [kevins, posted] {
        for path in [SOUNDS, SOUNDBOARD] {
            let input = json!({"name": "Theirs", "signedId": signed_id});
            let reply = write(&mut david, Method::POST, path, input).await;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        }
        purge_queued(&a).await;
        let app = &a.booted.app;
        let id = campfire_storage::paths::verify_signed_blob_id(
            &*app.storage.verifier,
            &signed_id,
            app.clock.now(),
        )
        .unwrap();
        let blob = a
            .db()
            .read(move |conn| Ok(Blob::find(conn, id).unwrap()))
            .await
            .unwrap()
            .expect("the upload to stay");
        assert!(app.storage.path_for(&blob).exists());
    }
}

async fn blob_count(a: &TestApp) -> i64 {
    a.db()
        .read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM active_storage_blobs", [], |row| {
                    row.get(0)
                })?,
            )
        })
        .await
        .unwrap()
}

/// Runs the queued purge jobs.
async fn purge_queued(a: &TestApp) {
    let blobs = a
        .db()
        .write(|tx| {
            let blobs = tx
                .conn()
                .prepare(
                    "SELECT json_extract(arguments, '$.blob_id') FROM background_jobs
                     WHERE job_class = 'ActiveStorage::PurgeJob'",
                )?
                .query_map([], |row| row.get::<_, i64>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            tx.conn().execute(
                "DELETE FROM background_jobs WHERE job_class = 'ActiveStorage::PurgeJob'",
                [],
            )?;
            Ok(blobs)
        })
        .await
        .unwrap();
    for blob in blobs {
        crate::active_storage::purge(&a.booted.app, blob)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn audio_checks_are_limited_per_person() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let mut last = StatusCode::OK;
    for _ in 0..=100 {
        let signed_id = upload(&mut david, b"no", "no.mp3", "audio/mpeg").await;
        let input = json!({"name": "No", "signedId": signed_id});
        let reply = write(&mut david, Method::POST, SOUNDS, input).await;
        assert_ne!(last, StatusCode::TOO_MANY_REQUESTS);
        last = reply.status;
        if last == StatusCode::TOO_MANY_REQUESTS {
            assert_eq!(reply.header("retry-after"), Some("3600"));
        }
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    let mut kevin = a.sign_in(KEVIN).await;
    create(&mut kevin, "Ding").await;
}

#[tokio::test]
async fn only_the_selected_volume_updates_the_settings_revision() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let id = create(&mut david, "Ding").await.sounds[0].id;
    let path = format!("{SOUNDS}/{id}");
    let original: api::Settings = parse(&david.send(get("/api/v1/settings")).await);
    let reply = write(&mut david, Method::PATCH, &path, json!({"volume": 25})).await;
    assert_eq!(reply.status, StatusCode::OK);
    let unselected: api::Settings = parse(&david.send(get("/api/v1/settings")).await);
    assert_eq!(unselected.revision, original.revision);
    write(&mut david, Method::PUT, SELECT, json!({"soundId": id})).await;
    let before: api::Settings = parse(&david.send(get("/api/v1/settings")).await);
    assert_eq!(before.notifications.message_sound_volume, 25);
    let mut sync = Sync::in_process(&a, &david.cookie_header(), &[], Value::Null).await;
    sync.welcome().await;
    let reply = write(&mut david, Method::PATCH, &path, json!({"volume": 0})).await;
    assert_eq!(reply.status, StatusCode::OK);
    let after = assert_settings_updated(&mut david, &mut sync, before.revision).await;
    assert_eq!(after.notifications.message_sound_volume, 0);
}

async fn assert_settings_updated(
    b: &mut Browser<'_>,
    sync: &mut Sync<tokio::io::DuplexStream>,
    revision: i64,
) -> api::Settings {
    let after: api::Settings = parse(&b.send(get("/api/v1/settings")).await);
    assert!(after.revision > revision);
    let event = sync
        .until(
            |event| matches!(event.payload, api::SyncPayload::SettingsUpdated(_)),
            |_| false,
        )
        .await;
    let api::SyncPayload::SettingsUpdated(snapshot) = event.payload else {
        unreachable!()
    };
    assert_eq!(snapshot.revision, after.revision);
    assert_eq!(snapshot.notifications, after.notifications);
    after
}
