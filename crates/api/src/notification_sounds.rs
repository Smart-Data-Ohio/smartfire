//! Each person's own notification sounds: upload a few, pick one to play instead of the
//! new-message chime. Audio is validated as the soundboard's is.

use axum::{
    Router,
    routing::{delete, get, put},
};
use campfire_api_types as api;
use campfire_app::app::AppCtx;
use campfire_db::models::notification_policy::NotificationPreferences;
use campfire_db::models::notification_sound::{CAPACITY, NotificationSound};
use campfire_db::models::soundboard::AudioFacts;
use campfire_db::models::user::profile_settings;
use campfire_db::{CachedStatements, Connection, Errors};
use campfire_kit::{Ctx, Error, Kit, Result, StatusCode, action, unparsed_action};
use campfire_runtime::context::db_error;
use campfire_runtime::presenters::attachments::{self, Assignment, Record};
use campfire_storage::Storage;

use crate::admin::{body, viewer};
use crate::dto::time;
use crate::error::{fail, validation};

pub fn routes() -> Router<Kit> {
    Router::new()
        .route(
            "/api/v1/settings/notification_sounds",
            get(action(index)).post(unparsed_action(create)),
        )
        .route(
            "/api/v1/settings/notification_sounds/{id}",
            delete(action(destroy)).patch(unparsed_action(update)),
        )
        .route(
            "/api/v1/settings/notification_sound",
            put(unparsed_action(select)),
        )
}

endpoint!(
    /// `GET /api/v1/settings/notification_sounds`
    index => list_sounds
);
endpoint!(
    /// `POST /api/v1/settings/notification_sounds`
    create => create_sound
);
endpoint!(
    /// `PATCH /api/v1/settings/notification_sounds/:id`
    update => update_sound
);
endpoint!(
    /// `DELETE /api/v1/settings/notification_sounds/:id`
    destroy => delete_sound
);
endpoint!(
    /// `PUT /api/v1/settings/notification_sound`
    select => select_sound
);

fn audio_url(storage: &Storage, blob: &campfire_storage::Blob) -> String {
    campfire_storage::paths::blob_proxy_path(&*storage.verifier, blob, Some("inline"))
}

/// The person's chosen sound's audio and volume, if it is still one of theirs with audio attached.
pub(crate) fn selected_sound(
    conn: &Connection,
    storage: &Storage,
    user_id: i64,
    selected: Option<i64>,
) -> campfire_db::Result<Option<(String, i64)>> {
    let Some(id) = selected else {
        return Ok(None);
    };
    match NotificationSound::find_for_user(conn, user_id, id) {
        Ok(sound) => Ok(
            attachments::attached_blob(conn, "NotificationSound", sound.id, "audio")?
                .map(|blob| (audio_url(storage, &blob), sound.volume)),
        ),
        Err(campfire_db::Error::RecordNotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn reply_library(c: &mut Ctx, user_id: i64, status: StatusCode) -> Result {
    let storage = c.app().storage.clone();
    let now = c.now();
    let library = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let preferences = NotificationPreferences::load(conn, user_id)?;
            let sounds = NotificationSound::list_for_user(conn, user_id)?
                .into_iter()
                .filter_map(|sound| {
                    attachments::attached_blob(conn, "NotificationSound", sound.id, "audio")
                        .map(|blob| {
                            blob.map(|blob| api::NotificationSound {
                                id: sound.id,
                                name: sound.name,
                                audio_url: audio_url(&storage, &blob),
                                volume: sound.volume,
                                created_at: time(sound.created_at),
                            })
                        })
                        .transpose()
                })
                .collect::<campfire_db::Result<Vec<_>>>()?;
            let selected_id = preferences
                .message_sound_id
                .filter(|id| sounds.iter().any(|sound| sound.id == *id));
            Ok(api::NotificationSoundLibrary {
                revision: preferences.settings_revision,
                evaluated_at: campfire_db::Timestamp::from_jiff(now).to_evaluation_time(),
                sounds,
                selected_id,
                capacity: CAPACITY,
            })
        })
        .await
        .map_err(db_error)?;
    c.json(status, &library)
}

/// Stores the chosen sound in the notification preferences; `None` goes back to the chime.
fn save_selection(
    tx: &campfire_db::Tx<'_>,
    user_id: i64,
    sound_id: Option<i64>,
) -> campfire_db::Result<()> {
    // Saving merges keys into the stored preferences, so clearing needs an explicit null.
    profile_settings::update(
        tx,
        user_id,
        profile_settings::Changes {
            inbox_preferences: Some(serde_json::json!({ "message_sound_id": sound_id })),
            ..Default::default()
        },
    )?;
    profile_settings::bump_revision(tx, user_id)
}

/// Tells the person's open tabs their notification settings changed (the chime's sound).
async fn broadcast_settings(c: &mut Ctx, user_id: i64) {
    match crate::settings::load(c, user_id).await {
        Ok(settings) => campfire_app::cable::sync::settings_updated(&c.app().cable, settings),
        Err(error) => {
            tracing::warn!(%error, user_id, "could not broadcast saved notification settings")
        }
    }
}

async fn list_sounds(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    reply_library(c, user.id, StatusCode::OK).await
}

/// Whether the blob is an upload of the person's that nothing uses yet.
pub(crate) fn own_upload(
    conn: &Connection,
    blob_id: i64,
    user_id: i64,
) -> campfire_db::Result<bool> {
    Ok(conn.query_row_cached(
        "SELECT EXISTS(SELECT 1 FROM active_storage_blobs b WHERE b.id = ?1
         AND json_extract(b.metadata, '$.uploader_id') = ?2
         AND json_extract(b.metadata, '$.notification_sound_owner') IS NULL
         AND json_extract(b.metadata, '$.scheduled_by') IS NULL
         AND NOT EXISTS (SELECT 1 FROM active_storage_attachments a WHERE a.blob_id = b.id))",
        [blob_id, user_id],
        |row| row.get(0),
    )?)
}

fn claim_own_audio(
    tx: &campfire_db::Tx<'_>,
    blob: &campfire_storage::Blob,
    user_id: i64,
) -> campfire_db::Result<()> {
    // Probing happens outside the write transaction. Recheck before claiming the upload.
    if !own_upload(tx.conn(), blob.id, user_id)? {
        let mut errors = Errors::default();
        errors.add("audio", "isn't an uploaded file");
        return Err(campfire_db::Error::RecordInvalid(errors));
    }
    // The owner must outlive the attachment until the purge job deletes the bytes.
    tx.conn().execute_cached(
        "UPDATE active_storage_blobs SET content_type=?1,
         metadata=json_set(COALESCE(NULLIF(metadata, ''), '{}'), '$.notification_sound_owner', ?2)
         WHERE id=?3",
        rusqlite::params![blob.content_type, user_id, blob.id],
    )?;
    Ok(())
}

async fn create_sound(c: &mut Ctx) -> Result {
    let user_id = viewer(c).await?.id;
    let input: api::CreateNotificationSound = body(c).await?;
    let signed_id = input.signed_id.clone();
    if let Err(error) = add_sound(c, user_id, input).await {
        crate::soundboard::discard_upload(c, &signed_id, user_id).await;
        return Err(error);
    }
    reply_library(c, user_id, StatusCode::CREATED).await
}

async fn add_sound(c: &mut Ctx, user_id: i64, input: api::CreateNotificationSound) -> Result<()> {
    let id = campfire_storage::paths::verify_signed_blob_id(
        &*c.app().storage.verifier,
        &input.signed_id,
        c.app().clock.now(),
    )
    .ok_or_else(|| fail(c, validation("audio", "isn't an uploaded file")))?;
    if !c
        .app()
        .db
        .read(move |conn| own_upload(conn, id, user_id))
        .await
        .map_err(db_error)?
    {
        return Err(fail(c, validation("audio", "isn't an uploaded file")));
    }
    // The write below checks these again; the audio is only read once they hold.
    let name = input.name.clone();
    c.app()
        .db
        .read(move |conn| NotificationSound::errors(conn, user_id, &name)?.into_result())
        .await
        .map_err(db_error)?;
    let blob = crate::soundboard::uploaded_audio(c, &input.signed_id, user_id).await?;
    c.app()
        .db
        .write(move |tx| {
            claim_own_audio(tx, &blob, user_id)?;
            let facts = AudioFacts {
                content_type: blob.content_type().to_owned(),
                byte_size: blob.byte_size,
            };
            let sound = NotificationSound::create(tx, user_id, &input.name, &facts)?;
            attachments::assign(
                tx,
                Record::notification_sound(sound.id),
                "audio",
                Assignment::Existing(blob),
            )?;
            Ok(())
        })
        .await
        .map_err(db_error)
}

fn sound_id(c: &Ctx) -> Result<i64> {
    c.param_str("id")
        .and_then(|id| id.parse::<i64>().ok())
        .ok_or(Error::NotFound)
}

async fn update_sound(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let user_id = user.id;
    let id = sound_id(c)?;
    let input: api::UpdateNotificationSound = body(c).await?;
    let selected = c
        .app()
        .db
        .write(move |tx| {
            NotificationSound::find_for_user(tx.conn(), user_id, id)?
                .set_volume(tx, input.volume)?;
            let selected =
                NotificationPreferences::load(tx.conn(), user_id)?.message_sound_id == Some(id);
            if selected {
                profile_settings::bump_revision(tx, user_id)?;
            }
            Ok(selected)
        })
        .await
        .map_err(db_error)?;
    // The chosen sound's volume is part of the settings every open tab plays from.
    if selected {
        broadcast_settings(c, user_id).await;
    }
    reply_library(c, user_id, StatusCode::OK).await
}

async fn delete_sound(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let user_id = user.id;
    let id = sound_id(c)?;
    let was_selected = c
        .app()
        .db
        .write(move |tx| {
            let sound = NotificationSound::find_for_user(tx.conn(), user_id, id)?;
            attachments::destroy(tx, Record::notification_sound(sound.id), "audio")?;
            sound.destroy(tx)?;
            let selected = NotificationPreferences::load(tx.conn(), user_id)?.message_sound_id
                == Some(sound.id);
            if selected {
                save_selection(tx, user_id, None)?;
            }
            Ok(selected)
        })
        .await
        .map_err(db_error)?;
    if was_selected {
        broadcast_settings(c, user_id).await;
    }
    reply_library(c, user_id, StatusCode::OK).await
}

async fn select_sound(c: &mut Ctx) -> Result {
    let user = viewer(c).await?;
    let user_id = user.id;
    let input: api::SelectNotificationSound = body(c).await?;
    c.app()
        .db
        .write(move |tx| {
            if let Some(id) = input.sound_id {
                NotificationSound::find_for_user(tx.conn(), user_id, id)?;
            }
            save_selection(tx, user_id, input.sound_id)
        })
        .await
        .map_err(db_error)?;
    broadcast_settings(c, user_id).await;
    reply_library(c, user_id, StatusCode::OK).await
}
