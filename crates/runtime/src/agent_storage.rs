//! Agents' storage folders over HTTP: the one implementation of upload, download and delete
//! behind the agents' REST API, their MCP tools and the app. Each caller authenticates, then
//! names its [`StorageActor`]; `campfire_db::models::agent_storage` decides what it may do.

use std::fs::File;
use std::io::{self, Read, Write};

use campfire_app::app::AppCtx;
use campfire_db::AgentStorageFile;
use campfire_db::models::agent_storage::{
    DeletedFiles, SavedFile, StorageActor, StorageFolder, StorageOutcome, StorageRefusal,
    StoredUpload, normalize_storage_path, normalize_storage_prefix,
};
use campfire_kit::{Body, Ctx, Error, Response, Result, StatusCode};
use campfire_richtext::storage_path::file_name;
use campfire_storage::filename::Filename;
use campfire_storage::{DiskService, disposition, key, marcel};
use sha2::{Digest, Sha256};

use crate::context::db_error;

/// The only types a browser may show in place. None of them can run a script.
const INLINE_TYPES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/avif",
];

/// Types an HTTP client declares when nobody chose one.
const UNDECLARED_TYPES: [&str; 3] = [
    marcel::BINARY,
    "application/x-www-form-urlencoded",
    "multipart/form-data",
];

pub fn is_inline_image(content_type: &str) -> bool {
    INLINE_TYPES.contains(&content_type)
}

/// The folder and the files under `prefix`.
pub async fn list(
    c: &Ctx,
    actor: StorageActor,
    agent_id: i64,
    prefix: String,
) -> Result<StorageOutcome<(StorageFolder, Vec<AgentStorageFile>)>> {
    c.app()
        .db
        .read_snapshot(move |conn| {
            let folder = match StorageFolder::open(conn, actor, agent_id)? {
                Ok(folder) => folder,
                Err(refusal) => return Ok(Err(refusal)),
            };
            if let Err(problem) = normalize_storage_prefix(&prefix) {
                return Ok(Err(StorageRefusal::InvalidPath(problem)));
            }
            let files = AgentStorageFile::list(conn, agent_id, &prefix)?;
            Ok(Ok((folder, files)))
        })
        .await
        .map_err(db_error)
}

/// Stores the request's body at `path`. The caller, the path and the declared size are checked
/// before the body is read, and it is spooled to disk no further than the smaller of the file
/// limit and the remaining quota.
pub async fn receive(
    c: &mut Ctx,
    actor: StorageActor,
    agent_id: i64,
    path: String,
) -> Result<StorageOutcome<SavedFile>> {
    let declared_size = c
        .request
        .header("content-length")
        .and_then(|length| length.trim().parse::<u64>().ok())
        .map(|length| i64::try_from(length).unwrap_or(i64::MAX))
        .unwrap_or(0);
    let wanted = path.clone();
    let admitted = c
        .app()
        .db
        .read(move |conn| StorageFolder::admit(conn, actor, agent_id, &wanted, declared_size))
        .await
        .map_err(db_error)?;
    let admitted = match admitted {
        Ok(admitted) => admitted,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let max_file_bytes = admitted.folder.max_file_bytes;
    let remaining_bytes = admitted.remaining_bytes;
    let quota_bound = remaining_bytes < max_file_bytes;
    let spool_bytes = if quota_bound {
        remaining_bytes
    } else {
        max_file_bytes
    };
    let limit = usize::try_from(spool_bytes).map_err(Error::internal)?;
    match c.spool_body(limit).await {
        Err(Error::Status(StatusCode::PAYLOAD_TOO_LARGE)) => {
            return Ok(Err(if quota_bound {
                StorageRefusal::OverQuota {
                    used_bytes: admitted.folder.used_bytes,
                    quota_bytes: admitted.folder.quota_bytes,
                }
            } else {
                StorageRefusal::TooLarge { max_file_bytes }
            }));
        }
        result => result?,
    }
    let declared_type = c.request.header("content-type").map(str::to_owned);
    let body = c.take_body_file().await.map_err(Error::internal)?;
    store(c, actor, agent_id, path, declared_type, body).await
}

/// Stores `body` at `path`, replacing the file there.
pub async fn store(
    c: &Ctx,
    actor: StorageActor,
    agent_id: i64,
    path: String,
    declared_type: Option<String>,
    body: impl Read + Send + 'static,
) -> Result<StorageOutcome<SavedFile>> {
    if let Err(problem) = normalize_storage_path(&path) {
        return Ok(Err(StorageRefusal::InvalidPath(problem)));
    }
    let service = c.app().storage.service.clone();
    let staged = tokio::task::spawn_blocking(move || {
        StagedFile::write(service, path, declared_type.as_deref(), body)
    })
    .await
    .map_err(Error::internal)?
    .map_err(Error::internal)?;
    c.app()
        .db
        .write(move |tx| {
            let saved = AgentStorageFile::save(tx, actor, agent_id, &staged.upload)?;
            if saved.is_ok() {
                tx.on_commit_success(move || staged.keep());
            }
            Ok(saved)
        })
        .await
        .map_err(db_error)
}

/// Deletes the file at `path`, or every file in the folder there.
pub async fn delete(
    c: &Ctx,
    actor: StorageActor,
    agent_id: i64,
    path: String,
) -> Result<StorageOutcome<DeletedFiles>> {
    c.app()
        .db
        .write(move |tx| AgentStorageFile::delete(tx, actor, agent_id, &path))
        .await
        .map_err(db_error)
}

/// A file someone may read, open: a replacement can delete the blob, not what was opened.
#[derive(Debug)]
pub struct OpenFile {
    pub folder: StorageFolder,
    pub file: AgentStorageFile,
    pub reader: File,
}

pub async fn open(
    c: &Ctx,
    actor: StorageActor,
    agent_id: i64,
    path: String,
) -> Result<StorageOutcome<OpenFile>> {
    if let Err(problem) = normalize_storage_path(&path) {
        return Ok(Err(StorageRefusal::InvalidPath(problem)));
    }
    let service = &c.app().storage.service;
    // A replacement between the row and the blob leaves the next row to read.
    for _ in 0..3 {
        let wanted = path.clone();
        let found = c
            .app()
            .db
            .read_snapshot(move |conn| {
                let folder = match StorageFolder::open(conn, actor, agent_id)? {
                    Ok(folder) => folder,
                    Err(refusal) => return Ok(Err(refusal)),
                };
                Ok(AgentStorageFile::find(conn, agent_id, &wanted)?
                    .map(|file| (folder, file))
                    .ok_or(StorageRefusal::NotFound))
            })
            .await
            .map_err(db_error)?;
        let (folder, file) = match found {
            Ok(found) => found,
            Err(refusal) => return Ok(Err(refusal)),
        };
        match tokio::fs::File::open(service.path_for(&file.storage_key)).await {
            Ok(reader) => {
                return Ok(Ok(OpenFile {
                    folder,
                    file,
                    reader: reader.into_std().await,
                }));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(Error::internal(error)),
        }
    }
    tracing::error!(agent_id, %path, "agent storage file has no blob");
    Ok(Err(StorageRefusal::NotFound))
}

/// JavaScript MIME types browsers execute as script even under `nosniff`.
fn is_script_type(content_type: &str) -> bool {
    let Some((_, subtype)) = content_type.split_once('/') else {
        return false;
    };
    matches!(
        subtype,
        "javascript"
            | "x-javascript"
            | "ecmascript"
            | "x-ecmascript"
            | "jscript"
            | "livescript"
    ) || subtype.starts_with("javascript")
}

/// The file as an HTTP response. Its bytes are untrusted, so the browser gets them as a download
/// unless they are a raster image, never guesses their type, and runs nothing in them.
pub fn serve(c: &Ctx, open: OpenFile) -> Response {
    let OpenFile { file, reader, .. } = open;
    let inline = is_inline_image(&file.content_type) && c.param_str("download") != Some("1");
    let name = Filename::new(file_name(&file.path)).sanitized();
    // Never serve executable script MIME types on the app origin (`verify_same_origin_request`
    // and `script-src 'self'`).
    let content_type = if is_script_type(&file.content_type) {
        marcel::BINARY
    } else {
        &file.content_type
    };
    let mut response = Response::new(StatusCode::OK)
        .content_type(content_type)
        .header("content-length", &file.byte_size.to_string())
        .header("etag", &format!("\"{}\"", file.sha256))
        .header("cache-control", "private, no-cache")
        .header("x-content-type-options", "nosniff")
        .header("content-security-policy", "default-src 'none'; sandbox")
        .header(
            "content-disposition",
            &disposition::format(if inline { "inline" } else { "attachment" }, &name),
        );
    response.body = Body::Stream(axum::body::Body::from_stream(chunks(reader)));
    response
}

fn chunks(file: File) -> impl futures_util::Stream<Item = io::Result<bytes::Bytes>> + Send {
    use tokio::io::AsyncReadExt;
    const CHUNK: usize = 64 * 1024;
    futures_util::stream::try_unfold(tokio::fs::File::from_std(file), |mut file| async move {
        let mut chunk = vec![0; CHUNK];
        let read = file.read(&mut chunk).await?;
        chunk.truncate(read);
        Ok((read > 0).then(|| (bytes::Bytes::from(chunk), file)))
    })
}

/// At most the first `limit` bytes of an open file.
pub async fn read_start(reader: File, limit: usize) -> Result<Vec<u8>> {
    tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        reader.take(limit as u64).read_to_end(&mut bytes)?;
        Ok::<_, io::Error>(bytes)
    })
    .await
    .map_err(Error::internal)?
    .map_err(Error::internal)
}

/// A blob on disk whose row isn't saved yet. Dropping it deletes the blob.
struct StagedFile {
    service: DiskService,
    upload: StoredUpload,
    kept: bool,
}

impl StagedFile {
    fn write(
        service: DiskService,
        path: String,
        declared_type: Option<&str>,
        body: impl Read,
    ) -> campfire_storage::Result<Self> {
        let mut staged = Self {
            service,
            upload: StoredUpload {
                path,
                storage_key: key::generate_key(),
                content_type: String::new(),
                byte_size: 0,
                sha256: String::new(),
            },
            kept: false,
        };
        let mut body = Measured {
            inner: body,
            digest: Sha256::new(),
            size: 0,
            start: Vec::new(),
            start_len: marcel::magic_prefix_len(),
        };
        staged
            .service
            .upload(&staged.upload.storage_key, &mut body, None)?;
        staged.upload.byte_size = body.size;
        staged.upload.sha256 = format!("{:x}", body.digest.finalize());
        staged.upload.content_type = content_type(&staged.upload.path, declared_type, &body.start);
        Ok(staged)
    }

    fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.kept
            && let Err(error) = self.service.delete(&self.upload.storage_key)
        {
            tracing::warn!(%error, key = %self.upload.storage_key, "unsaved agent storage file not deleted");
        }
    }
}

/// Digests and counts a body as it is copied, and keeps its start to tell its type.
struct Measured<R> {
    inner: R,
    digest: Sha256,
    size: i64,
    start: Vec<u8>,
    start_len: usize,
}

impl<R: Read> Read for Measured<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buffer)?;
        let bytes = &buffer[..read];
        self.digest.write_all(bytes)?;
        self.size += read as i64;
        let wanted = (self.start_len - self.start.len()).min(read);
        self.start.extend_from_slice(&bytes[..wanted]);
        Ok(read)
    }
}

/// The type the caller declared, or else the one its first bytes and its name give.
fn content_type(path: &str, declared: Option<&str>, start: &[u8]) -> String {
    declared.and_then(chosen_type).unwrap_or_else(|| {
        match marcel::identify(start, Some(file_name(path)), None).as_str() {
            "text/x-web-markdown" => "text/markdown".into(),
            identified => identified.into(),
        }
    })
}

/// A declared `Content-Type` without its parameters, if it is one somebody chose.
fn chosen_type(declared: &str) -> Option<String> {
    let essence = declared.split(';').next()?.trim().to_ascii_lowercase();
    let (kind, subtype) = essence.split_once('/')?;
    let token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b))
    };
    (essence.len() <= 127
        && token(kind)
        && token(subtype)
        && !UNDECLARED_TYPES.contains(&essence.as_str()))
    .then_some(essence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chosen_type_is_kept_without_its_parameters() {
        assert_eq!(
            content_type("a.bin", Some("Text/CSV; charset=utf-8"), b"a,b"),
            "text/csv"
        );
        for unchosen in [
            None,
            Some(""),
            Some("application/x-www-form-urlencoded"),
            Some("multipart/form-data; boundary=x"),
            Some("application/octet-stream"),
            Some("text"),
            Some("text/"),
            Some("text/a b"),
            Some("text/html\r\nX: y"),
        ] {
            assert_eq!(content_type("r/a.csv", unchosen, b"a,b"), "text/csv");
        }
    }

    #[test]
    fn a_type_comes_from_the_bytes_or_the_name() {
        for (path, start, expected) in [
            ("a", b"\x89PNG\r\n\x1a\n".as_slice(), "image/png"),
            ("notes.md", b"# Notes", "text/markdown"),
            ("a.json", b"{}", "application/json"),
            ("a.html", b"<p>hi</p>", "text/html"),
            ("a.txt", b"hi", "text/plain"),
            ("a", b"\x00\x01\x02", "application/octet-stream"),
        ] {
            assert_eq!(content_type(path, None, start), expected, "{path}");
        }
    }

    #[test]
    fn a_staged_file_is_measured_and_goes_unless_it_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let service = DiskService::new(dir.path(), "local");
        let write = || {
            StagedFile::write(service.clone(), "a.txt".into(), None, b"hello".as_slice()).unwrap()
        };
        let staged = write();
        let dropped = staged.upload.clone();
        assert_eq!(dropped.byte_size, 5);
        assert_eq!(
            dropped.sha256,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert!(!dropped.storage_key.contains("a.txt"));
        assert!(service.exist(&dropped.storage_key));
        drop(staged);
        assert!(!service.exist(&dropped.storage_key));

        let staged = write();
        let kept = staged.upload.storage_key.clone();
        staged.keep();
        assert_eq!(service.download(&kept).unwrap(), b"hello");
    }

    #[test]
    fn script_mime_types_are_identified_for_downgrade() {
        for script in [
            "text/javascript",
            "application/javascript",
            "application/x-javascript",
            "text/x-javascript",
            "text/ecmascript",
            "application/ecmascript",
            "text/x-ecmascript",
            "text/jscript",
            "text/livescript",
            "text/javascript1.5",
        ] {
            assert!(is_script_type(script), "{script}");
        }
        for safe in ["application/json", "text/plain", "image/png", "text/csv"] {
            assert!(!is_script_type(safe), "{safe}");
        }
    }

    #[test]
    fn a_failed_copy_leaves_nothing() {
        struct Fails;
        impl Read for Fails {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("gone"))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let service = DiskService::new(dir.path(), "local");
        let body = b"some bytes".as_slice().chain(Fails);
        assert!(StagedFile::write(service, "a".into(), None, body).is_err());
        fn files(dir: &std::path::Path) -> usize {
            std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .map(|path| if path.is_dir() { files(&path) } else { 1 })
                .sum()
        }
        assert_eq!(files(dir.path()), 0);
    }
}
