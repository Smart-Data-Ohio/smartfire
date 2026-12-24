//! The Active Storage flows Campfire drives, over one disk service and the app verifier:
//! uploads (`create_and_upload!`), analysis, tracked variants (`VariantWithRecord`) and video
//! previews (`ActiveStorage::Preview`).
//!
//! Each flow is split in two, so the slow part never holds the database's writer: the file work
//! (copying, checksumming, libvips, ffmpeg, analysis) takes no connection and is blocking, so
//! call it from a blocking task; it leaves a [`Staged`] blob whose file is already uploaded. The
//! record step then saves rows inside a transaction and is quick. The `&Connection` methods that
//! do both at once are for tests and tools.

use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use rusqlite::Connection;
use tempfile::NamedTempFile;

use crate::analyze::Analyzer;
use crate::blob::{self, Blob, NewBlob};
use crate::disk::DiskService;
use crate::filename::Filename;
use crate::json::Json;
use crate::key::checksum_file;
use crate::marshal::Value;
use crate::process;
use crate::variation::Variation;
use crate::verifier::Verifier;
use crate::{Error, Result};

pub struct Storage {
    pub service: DiskService,
    pub verifier: Arc<dyn Verifier>,
}

/// A new blob whose file is already in the service but whose row isn't saved yet. Dropping it
/// deletes the file, so a write that rolls back (or never saves the row) leaves no orphan behind;
/// [`Staged::keep`] it once the row is committed.
#[derive(Debug)]
pub struct Staged {
    blob: NewBlob,
    service: DiskService,
    kept: bool,
}

impl Staged {
    pub fn with_metadata(mut self, metadata: Json) -> Self {
        self.blob.metadata = metadata;
        self
    }

    pub fn blob(&self) -> &NewBlob {
        &self.blob
    }

    pub(crate) fn with_image_dimensions(mut self, width: i32, height: i32) -> Self {
        self.blob.metadata.set("width", Json::Int(width.into()));
        self.blob.metadata.set("height", Json::Int(height.into()));
        self.blob.metadata.set("analyzed", Json::Bool(true));
        self
    }

    /// A generated attachment is identified now and analyzed by its after-commit
    /// attachment callback. Keep that boundary when persisting a variant for HTTP.
    pub fn defer_analysis(mut self) -> Self {
        self.blob.metadata = Json::object();
        self.blob.metadata.set("identified", Json::Bool(true));
        self
    }

    /// Inserts the blob's row.
    pub fn insert(&self, conn: &Connection, now: jiff::Timestamp) -> Result<Blob> {
        self.blob.clone().insert(conn, now)
    }

    /// The row is saved for good: keep the file.
    pub fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.kept {
            let _ = self.service.delete(&self.blob.key);
        }
    }
}

impl Storage {
    pub fn new(service: DiskService, verifier: Arc<dyn Verifier>) -> Self {
        Self { service, verifier }
    }

    /// GIF and WebP loaders report the frame count without decoding the whole animation.
    /// Variants load page 0, so callers must serve the source to retain animation.
    pub fn is_animated(&self, blob: &Blob) -> Result<bool> {
        if !matches!(blob.content_type(), "image/gif" | "image/webp") {
            return Ok(false);
        }
        let image = crate::vips::Image::open_sequential(&self.service.path_for(&blob.key))?;
        Ok(image
            .get_string("n-pages")
            .and_then(|pages| pages.parse::<u32>().ok())
            .is_some_and(|pages| pages > 1))
    }

    /// `Blob#identify_without_saving`, called by signed-ID assignment before validation.
    /// Rails reads at most 4 KB from the service, and saves these changes with the attachment.
    pub fn identify_blob(&self, mut blob: Blob) -> Result<Blob> {
        if !blob.is_identified() {
            let mut head = Vec::new();
            if blob.byte_size > 0 {
                std::fs::File::open(self.path_for(&blob))?
                    .take(4096)
                    .read_to_end(&mut head)?;
            }
            // Blob::Identifiable#identify_content_type passes Filename#to_s (sanitized).
            blob.content_type = Some(crate::marcel::identify(
                &head,
                Some(&blob.filename.sanitized()),
                blob.content_type.as_deref(),
            ));
            blob.metadata.set("identified", Json::Bool(true));
        }
        Ok(blob)
    }

    // --- File work: no connection, blocking -------------------------------------------------------

    /// The file half of `Blob.create_and_upload!(io:, filename:, content_type:)` as attaching an
    /// uploaded file does (`identify: true`): unfurls the file at `source` and uploads it with
    /// checksum verification.
    pub fn stage_file(
        &self,
        source: &Path,
        filename: Filename,
        declared_type: Option<&str>,
    ) -> Result<Staged> {
        let blob =
            NewBlob::unfurl_file(source, filename, declared_type, self.service.name(), true)?;
        self.stage(blob, std::fs::File::open(source)?)
    }

    /// [`Self::stage_file`] for bytes in memory.
    pub fn stage_bytes(
        &self,
        data: &[u8],
        filename: Filename,
        declared_type: Option<&str>,
    ) -> Result<Staged> {
        let blob = NewBlob::unfurl(data, filename, declared_type, self.service.name(), true);
        self.stage(blob, data)
    }

    /// Messages::Forwarder#copy_attachment_to: checksum-verify the source, store it under a
    /// fresh key with identify:false, and retain its content type and ordinary metadata.
    /// KLIPY provenance is signed for the new key only if the source was verified.
    pub fn stage_copy(&self, source: &Blob) -> Result<Staged> {
        let mut copies = self.stage_copies(source, 1)?;
        Ok(copies.remove(0))
    }

    /// `count` copies of `source`, for as many messages. The file is read once, to verify it, and
    /// the copies share its bytes on disk ([`DiskService::link`]).
    pub fn stage_copies(&self, source: &Blob, count: usize) -> Result<Vec<Staged>> {
        let verified_import =
            crate::klipy::verified_import(&*self.verifier, source, jiff::Timestamp::now());
        // Messages::Forwarder#copy_attachment_to stores filename.to_s, not the raw name.
        let unfurled = NewBlob::unfurl_file(
            &self.path_for(source),
            Filename::new(source.filename.sanitized()),
            source.content_type.as_deref(),
            self.service.name(),
            false,
        )
        .map_err(|error| match error {
            Error::Io(error) => crate::disk::missing_file(error),
            error => error,
        })?;
        if source
            .checksum
            .as_ref()
            .is_some_and(|checksum| *checksum != unfurled.checksum)
        {
            return Err(Error::Integrity);
        }
        (0..count)
            .map(|_| {
                let mut blob = unfurled.clone();
                blob.key = crate::key::generate_key();
                blob.metadata = source.metadata.clone();
                if verified_import {
                    blob.metadata.set(
                        crate::klipy::MARK_KEY,
                        Json::String(crate::klipy::import_mark(&*self.verifier, &blob.key)),
                    );
                } else if let Json::Object(entries) = &mut blob.metadata {
                    entries.retain(|(key, _)| !key.starts_with("klipy_"));
                }
                blob.metadata.set("identified", Json::Bool(true));
                let staged = Staged {
                    blob,
                    service: self.service.clone(),
                    kept: false,
                };
                self.service.link(&source.key, &staged.blob.key)?;
                Ok(staged)
            })
            .collect()
    }

    fn stage(&self, blob: NewBlob, reader: impl std::io::Read) -> Result<Staged> {
        let checksum = blob.checksum.clone();
        let staged = Staged {
            blob,
            service: self.service.clone(),
            kept: false,
        };
        self.service
            .upload(&staged.blob.key, reader, Some(&checksum))?;
        Ok(staged)
    }

    /// `blob.open`: a tempfile named `ActiveStorage-<id>-…<.ext>`, checksum-verified.
    pub fn open(&self, blob: &Blob) -> Result<NamedTempFile> {
        #[cfg(feature = "test-support")]
        test_hooks::opened(&blob.key);
        let file = tempfile::Builder::new()
            .prefix(&format!("ActiveStorage-{}-", blob.id))
            .suffix(blob.filename.extension_with_delimiter())
            .tempfile()?;
        std::fs::copy(self.service.path_for(&blob.key), file.path()).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::FileNotFound
            } else {
                e.into()
            }
        })?;
        if let Some(checksum) = &blob.checksum
            && &checksum_file(file.path())? != checksum
        {
            return Err(Error::Integrity);
        }
        Ok(file)
    }

    /// What `blob.analyze` saves: `metadata.merge(analyzer.metadata.merge(analyzed: true))`.
    pub fn analyzed_metadata(&self, blob: &Blob) -> Result<Json> {
        let analyzer = Analyzer::for_content_type(blob.content_type());
        let extracted = match analyzer {
            Analyzer::Null => Json::object(),
            _ => analyzer.metadata(self.open(blob)?.path())?,
        };
        Ok(analyzed(&blob.metadata, extracted))
    }

    /// The file half of `VariantWithRecord#processed` for an already-defaulted variation (see
    /// [`Self::variation_for`]): transforms the blob and stages the variant image, already
    /// analyzed (Rails analyzes it in an `AnalyzeJob` after commit).
    pub fn transform_variant(&self, blob: &Blob, variation: &Variation) -> Result<Staged> {
        self.stage_variant(blob, variation, true)
    }

    /// HTTP derivatives are analyzed by the attachment job after commit.
    pub fn stage_variant(
        &self,
        blob: &Blob,
        variation: &Variation,
        analyze: bool,
    ) -> Result<Staged> {
        let output = {
            let input = self.open(blob)?;
            process::transform(input.path(), variation)?
        };
        let filename = Filename::new(format!(
            "{}.{}",
            blob.filename.base(),
            variation.format()?.to_lowercase()
        ));
        self.stage_generated(output.path(), filename, &variation.content_type()?, analyze)
    }

    /// The file half of `Preview#process`: draws the video's frame with ffmpeg and stages it as
    /// `<base>.jpg` (`image/jpeg`), already analyzed.
    pub fn draw_preview_image(&self, blob: &Blob) -> Result<Staged> {
        self.stage_preview_image(blob, true)
    }

    pub fn stage_preview_image(&self, blob: &Blob, analyze: bool) -> Result<Staged> {
        if !blob.is_previewable() {
            return Err(Error::Unpreviewable(blob.content_type().to_string()));
        }
        let frame = {
            let input = self.open(blob)?;
            process::video_preview(input.path())?
        };
        let mut output = tempfile::Builder::new()
            .prefix("ActiveStorage-")
            .suffix(".jpg")
            .tempfile()?;
        std::io::Write::write_all(&mut output, &frame)?;
        self.stage_generated(
            output.path(),
            Filename::new(format!("{}.jpg", blob.filename.base())),
            "image/jpeg",
            analyze,
        )
    }

    fn stage_generated(
        &self,
        path: &Path,
        filename: Filename,
        content_type: &str,
        analyze: bool,
    ) -> Result<Staged> {
        let mut staged = self.stage_file(path, filename, Some(content_type))?;
        if !analyze {
            return Ok(staged);
        }
        let analyzer =
            Analyzer::for_content_type(staged.blob.content_type.as_deref().unwrap_or(""));
        staged.blob.metadata = analyzed(&staged.blob.metadata, analyzer.metadata(path)?);
        Ok(staged)
    }

    // --- Record work: quick, inside the caller's transaction -------------------------------------

    /// `blob.variant(transformations)`: the variation defaulted to the blob's variant format.
    pub fn variation_for(&self, blob: &Blob, transformations: &Variation) -> Result<Variation> {
        if !blob.is_variable() {
            return Err(Error::Invariable(blob.content_type().to_string()));
        }
        Ok(transformations
            .default_to(&[("format".into(), Value::Str(blob.default_variant_format()))]))
    }

    /// The processed variant's image blob, if `variant_records` already has it.
    pub fn existing_variant(
        &self,
        conn: &Connection,
        blob: &Blob,
        variation: &Variation,
    ) -> Result<Option<Blob>> {
        match blob::find_variant_record(conn, blob.id, &variation.digest())? {
            Some(record_id) => {
                Blob::attached(conn, "ActiveStorage::VariantRecord", record_id, "image")
            }
            None => Ok(None),
        }
    }

    /// A recorded variant ready to serve, rather than metadata-only `.processed?`.
    pub fn existing_variant_file(
        &self,
        conn: &Connection,
        blob: &Blob,
        variation: &Variation,
    ) -> Result<Option<Blob>> {
        self.require_existing_file(self.existing_variant(conn, blob, variation)?)
    }

    /// The record half of `VariantWithRecord#processed`: the variant record, its image blob and
    /// attachment. `None` when another request recorded the variant first; that one is then
    /// [`Self::existing_variant`], and `image` should be dropped.
    pub fn record_variant(
        &self,
        conn: &Connection,
        blob: &Blob,
        variation: &Variation,
        image: &Staged,
        now: jiff::Timestamp,
    ) -> Result<Option<Blob>> {
        let Some(record_id) = blob::insert_variant_record(conn, blob.id, &variation.digest())?
        else {
            return Ok(None);
        };
        let image = image.insert(conn, now)?;
        blob::insert_attachment(
            conn,
            "image",
            "ActiveStorage::VariantRecord",
            record_id,
            image.id,
            now,
        )?;
        Ok(Some(image))
    }

    /// `blob.preview_image`, if it has been generated.
    pub fn existing_preview_image(&self, conn: &Connection, blob: &Blob) -> Result<Option<Blob>> {
        Blob::attached(conn, "ActiveStorage::Blob", blob.id, "preview_image")
    }

    /// A recorded preview whose file can be used for serving or another transform.
    pub fn existing_preview_file(&self, conn: &Connection, blob: &Blob) -> Result<Option<Blob>> {
        self.require_existing_file(self.existing_preview_image(conn, blob)?)
    }

    // A variant/preview row is not proof of successful processing when its file was
    // lost. Fail cleanly rather than returning a dangling blob or adding another record.
    fn require_existing_file(&self, image: Option<Blob>) -> Result<Option<Blob>> {
        if image
            .as_ref()
            .is_some_and(|blob| !self.service.exist(&blob.key))
        {
            return Err(Error::FileNotFound);
        }
        Ok(image)
    }

    /// The record half of `Preview#process`: attaches the frame as the blob's `preview_image`.
    /// `None` when another request attached one first; `image` should then be dropped.
    pub fn record_preview_image(
        &self,
        conn: &Connection,
        blob: &Blob,
        image: &Staged,
        now: jiff::Timestamp,
    ) -> Result<Option<Blob>> {
        if self.existing_preview_image(conn, blob)?.is_some() {
            return Ok(None);
        }
        let image = image.insert(conn, now)?;
        blob::insert_attachment(
            conn,
            "preview_image",
            "ActiveStorage::Blob",
            blob.id,
            image.id,
            now,
        )?;
        Ok(Some(image))
    }

    // --- Both at once, for tests and tools ---------------------------------------------------------

    /// `Blob.create_and_upload!(io:, filename:, content_type:)`.
    pub fn create_and_upload(
        &self,
        conn: &Connection,
        data: &[u8],
        filename: Filename,
        declared_type: Option<&str>,
        now: jiff::Timestamp,
    ) -> Result<Blob> {
        let staged = self.stage_bytes(data, filename, declared_type)?;
        let blob = staged.insert(conn, now)?;
        staged.keep();
        Ok(blob)
    }

    /// `blob.analyze`: `update!(metadata: metadata.merge(analyzer.metadata.merge(analyzed: true)))`.
    /// Rails then touches the blob's attachment records (see [`blob::attachment_records`]).
    pub fn analyze(&self, conn: &Connection, blob: &mut Blob) -> Result<()> {
        let metadata = self.analyzed_metadata(blob)?;
        blob.update_metadata(conn, metadata)
    }

    /// `VariantWithRecord#processed`: reuses the variant record when present, otherwise
    /// transforms the blob and records the variant.
    pub fn process_variant(
        &self,
        conn: &Connection,
        blob: &Blob,
        variation: &Variation,
        now: jiff::Timestamp,
    ) -> Result<Blob> {
        if let Some(image) = self.existing_variant_file(conn, blob, variation)? {
            return Ok(image);
        }
        let image = self.transform_variant(blob, variation)?;
        match self.record_variant(conn, blob, variation, &image, now)? {
            Some(recorded) => {
                image.keep();
                Ok(recorded)
            }
            None => self
                .existing_variant_file(conn, blob, variation)?
                .ok_or(Error::FileNotFound),
        }
    }

    /// `blob.preview_image`, generating it with ffmpeg when missing (`Preview#process`).
    pub fn preview_image(
        &self,
        conn: &Connection,
        blob: &Blob,
        now: jiff::Timestamp,
    ) -> Result<Blob> {
        if let Some(image) = self.existing_preview_file(conn, blob)? {
            return Ok(image);
        }
        let image = self.draw_preview_image(blob)?;
        match self.record_preview_image(conn, blob, &image, now)? {
            Some(recorded) => {
                image.keep();
                Ok(recorded)
            }
            None => self
                .existing_preview_file(conn, blob)?
                .ok_or(Error::FileNotFound),
        }
    }

    /// `blob.preview(transformations).processed`, returning the blob to serve: the preview image
    /// itself for empty transformations, otherwise its processed variant.
    pub fn process_preview(
        &self,
        conn: &Connection,
        blob: &Blob,
        transformations: &Variation,
        now: jiff::Timestamp,
    ) -> Result<Blob> {
        let image = self.preview_image(conn, blob, now)?;
        if transformations.is_empty() {
            return Ok(image);
        }
        let variation = self.variation_for(&image, transformations)?;
        self.process_variant(conn, &image, &variation, now)
    }

    /// `blob.representation(transformations).processed`: a preview for previewable blobs, a
    /// variant for variable ones.
    pub fn process_representation(
        &self,
        conn: &Connection,
        blob: &Blob,
        transformations: &Variation,
        now: jiff::Timestamp,
    ) -> Result<Blob> {
        if blob.is_previewable() {
            self.process_preview(conn, blob, transformations, now)
        } else if blob.is_variable() {
            let variation = self.variation_for(blob, transformations)?;
            self.process_variant(conn, blob, &variation, now)
        } else {
            Err(Error::Unrepresentable(blob.content_type().to_string()))
        }
    }

    pub fn path_for(&self, blob: &Blob) -> std::path::PathBuf {
        self.service.path_for(&blob.key)
    }

    /// Deletes the blob's files (`Blob#delete`); rows are the caller's.
    pub fn delete_files(&self, blob: &Blob) -> Result<()> {
        blob.delete_files(&self.service)
    }
}

/// `metadata.merge(extracted.merge(analyzed: true))`
fn analyzed(metadata: &Json, mut extracted: Json) -> Json {
    extracted.set("analyzed", Json::Bool(true));
    let mut metadata = metadata.clone();
    metadata.merge(&extracted);
    metadata
}

#[cfg(feature = "test-support")]
pub mod test_hooks {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock, Mutex};

    static OPENS: LazyLock<Mutex<HashMap<String, Arc<AtomicUsize>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub struct OpenObservation {
        key: String,
        count: Arc<AtomicUsize>,
    }

    impl OpenObservation {
        pub fn count(&self) -> usize {
            self.count.load(Ordering::Relaxed)
        }
    }

    impl Drop for OpenObservation {
        fn drop(&mut self) {
            OPENS.lock().unwrap().remove(&self.key);
        }
    }

    /// Observe the copy path before it creates a tempfile or opens the source.
    pub fn observe_opens(key: &str) -> OpenObservation {
        let count = Arc::new(AtomicUsize::new(0));
        OPENS.lock().unwrap().insert(key.to_owned(), count.clone());
        OpenObservation {
            key: key.to_owned(),
            count,
        }
    }

    pub(super) fn opened(key: &str) {
        if let Some(count) = OPENS.lock().unwrap().get(key) {
            count.fetch_add(1, Ordering::Relaxed);
        }
    }
}
