//! Personal notification sounds: upload, select, ownership and validation through the real API.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use serde_json::{Value, json};

use super::admin_tests::{app, error, get, parse, write};
use super::api_tests::Sync;
use crate::controllers::presenters::test_support::{Browser, DAVID, KEVIN, Req};

const SOUNDS: &str = "/api/v1/settings/notification_sounds";
const SELECT: &str = "/api/v1/settings/notification_sound";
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
    write(&mut b, Method::PUT, SELECT, json!({"soundId": drop})).await;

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
    assert_eq!(message_sound_url(&mut b).await, None);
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
async fn only_the_sound_owner_can_play_the_audio_url() {
    let Some(a) = app().await else { return };
    let mut david = a.sign_in(DAVID).await;
    let library = create(&mut david, "Ding").await;
    let url = &library.sounds[0].audio_url;
    let audio = david.get(url).await;
    assert_eq!(audio.status, StatusCode::OK);
    assert_eq!(audio.body, MP3);
    assert_eq!(audio.header("cache-control"), Some("private, no-store"));
    assert_eq!(
        a.sign_in(KEVIN).await.get(url).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(a.anonymous().get(url).await.status, StatusCode::NOT_FOUND);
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
    let after: api::Settings = parse(&david.send(get("/api/v1/settings")).await);
    assert_eq!(after.notifications.message_sound_volume, 0);
    assert!(after.revision > before.revision);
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
}
