//! Personal notification sounds: upload, select, ownership and validation through the real API.

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use serde_json::json;

use super::admin_tests::{app, error, get, parse, write};
use crate::controllers::presenters::test_support::{Browser, DAVID, KEVIN, TestApp};

const SOUNDS: &str = "/api/v1/settings/notification_sounds";
const SELECT: &str = "/api/v1/settings/notification_sound";
const MP3: &[u8] = include_bytes!("../../../../test-support/attachments/soundboard/audio.mp3");
const FLAC: &[u8] = include_bytes!("../../../../test-support/attachments/soundboard/audio.flac");

async fn upload(a: &TestApp, bytes: &[u8], filename: &str, content_type: &str) -> String {
    let staged = a
        .booted
        .app
        .storage
        .stage_bytes(
            bytes,
            campfire_storage::Filename::new(filename),
            Some(content_type),
        )
        .unwrap();
    let blob = a
        .db()
        .write(move |tx| crate::controllers::messages::save_staged(tx, staged))
        .await
        .unwrap();
    campfire_storage::paths::signed_blob_id(&*a.booted.app.storage.verifier, blob.id, None)
}

async fn create(a: &TestApp, b: &mut Browser<'_>, name: &str) -> api::NotificationSoundLibrary {
    let signed_id = upload(a, MP3, "ding.mp3", "audio/mpeg").await;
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

    let library = create(&a, &mut b, "  Ding  ").await;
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
    let audio = b.send(get(&sound.audio_url)).await;
    assert!(
        audio.status.is_success() || audio.status.is_redirection(),
        "{}",
        audio.status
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
    create(&a, &mut b, "Keep").await;
    let library = create(&a, &mut b, "Drop").await;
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
    let id = create(&a, &mut david, "Mine").await.sounds[0].id;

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

    let signed_id = upload(&a, FLAC, "sound.flac", "audio/flac").await;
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

    let signed_id = upload(&a, MP3, "ding.mp3", "audio/mpeg").await;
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
    let library = create(&a, &mut b, "Loud").await;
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
