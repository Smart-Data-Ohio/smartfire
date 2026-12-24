//! Domain runtime adapters consumed by WS8b's actions.
use crate::app::App;
use campfire_db::{Blob, Message, Result, Tx};
use campfire_storage::{Staged, Storage};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::sync::Semaphore;

mod operations;
pub use operations::{
    canonicalize_body, canonicalize_edited_body, process_attachment, process_attachment_now,
    save_staged,
};

/// The most forwards that read their files at once.
const MAX_COPY_JOBS: usize = 2;
static COPY_PERMITS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_COPY_JOBS)));

/// What the write answers when the message's files aren't the ones copied for it.
pub const FILES_CHANGED: &str = "That message has changed. Try again.";

/// Copies of a message's files, made before the forward's write by [`ForwarderCopier::stage`]. A
/// copy the write doesn't use or commit is deleted when it's dropped.
pub struct ForwarderCopier {
    storage: Arc<Storage>,
    staged: Mutex<HashMap<i64, Vec<Staged>>>,
}

impl ForwarderCopier {
    /// Copies each of the source's files once per destination.
    pub async fn stage(
        app: &App,
        source: &Message,
        destinations: usize,
    ) -> campfire_kit::Result<Self> {
        let source = source.clone();
        let files = app
            .db
            .read(move |conn| {
                source
                    .attachments(conn)?
                    .into_iter()
                    .map(|(_, blob)| find_blob(conn, blob.id))
                    .collect::<Result<Vec<_>>>()
            })
            .await
            .map_err(crate::context::db_error)?;
        let storage = app.storage.clone();
        let mut staged = HashMap::new();
        if !files.is_empty() {
            let permit = COPY_PERMITS
                .clone()
                .acquire_owned()
                .await
                .map_err(campfire_kit::Error::internal)?;
            let storage = storage.clone();
            staged = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                files
                    .into_iter()
                    .map(|blob| Ok((blob.id, storage.stage_copies(&blob, destinations)?)))
                    .collect::<campfire_storage::Result<HashMap<_, _>>>()
            })
            .await
            .map_err(campfire_kit::Error::internal)?
            .map_err(campfire_kit::Error::internal)?;
        }
        Ok(Self {
            storage,
            staged: Mutex::new(staged),
        })
    }
}

fn find_blob(conn: &campfire_db::Connection, id: i64) -> Result<campfire_storage::Blob> {
    campfire_storage::Blob::find(conn, id)
        .map_err(|e| campfire_db::Error::Other(e.to_string()))?
        .ok_or(campfire_db::Error::RecordNotFound("ActiveStorage::Blob"))
}

impl campfire_db::models::forwarder::BlobCopier for ForwarderCopier {
    fn copy(&self, tx: &mut Tx<'_>, blob: &Blob) -> Result<Blob> {
        let staged = self
            .staged
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&blob.id)
            .and_then(Vec::pop)
            .ok_or_else(|| campfire_db::Error::Other(FILES_CHANGED.into()))?;
        let saved = staged
            .insert(tx.conn(), tx.now().jiff())
            .map_err(|e| campfire_db::Error::Other(e.to_string()))?;
        tx.conn().execute("UPDATE active_storage_blobs SET metadata=json_remove(metadata,'$.private_thread_media') WHERE id=? AND json_extract(metadata,'$.private_thread_media')=1", [saved.id])?;
        let row = Blob::find(tx.conn(), saved.id)?;
        // The guard belongs to this transaction, not just to forward()'s return value.
        // A deferred enqueue failure drops the guard and deletes the uploaded file.
        crate::active_storage::keep_after_commit(tx, staged);
        Ok(row)
    }
    fn discard(&self, blobs: &[Blob]) {
        for blob in blobs {
            if let Err(error) = self.storage.service.delete(&blob.key) {
                tracing::warn!(key=%blob.key,%error,"Could not remove failed forward attachment");
            }
        }
    }
    fn process(&self, tx: &mut Tx<'_>, message: &campfire_db::Message) -> Result<()> {
        if let Some(blob) =
            campfire_storage::Blob::attached(tx.conn(), "Message", message.id, "attachment")
                .map_err(|e| campfire_db::Error::Other(e.to_string()))?
        {
            crate::controllers::presenters::attachments::enqueue_analysis(tx, &blob);
        }
        campfire_db::models::message_attachment_processing::schedule_message(tx, message)
    }
}

/// ChannelThread posts process after the outermost posting transaction commits.
pub fn process_message_attachment(
    tx: &mut Tx<'_>,
    _storage: Arc<Storage>,
    message: &campfire_db::Message,
) -> Result<()> {
    campfire_db::models::message_attachment_processing::schedule_message(tx, message)
}
