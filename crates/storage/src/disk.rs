//! `ActiveStorage::Service::DiskService`: files at `<root>/<key[0..2]>/<key[2..4]>/<key>`, and the
//! signed disk URLs (`/rails/active_storage/disk/:encoded_key/*filename`) and upload tokens
//! (`PUT /rails/active_storage/disk/:encoded_token`).

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::disposition::{content_disposition_with, escape_path, escape_segment};
use crate::filename::Filename;
use crate::json::Json;
use crate::verifier::Verifier;
use crate::{Error, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use md5::{Digest, Md5};

#[derive(Clone, Debug)]
pub struct DiskService {
    root: PathBuf,
    name: String,
}

/// The payload of a disk URL's `encoded_key` (purpose "blob_key").
#[derive(Clone, Debug, PartialEq)]
pub struct DiskKey {
    pub key: String,
    pub disposition: String,
    pub content_type: Option<String>,
    pub service_name: String,
}

/// The payload of a direct-upload `encoded_token` (purpose "blob_token").
#[derive(Clone, Debug, PartialEq)]
pub struct DiskToken {
    pub key: String,
    pub content_type: Option<String>,
    pub content_length: i64,
    pub checksum: String,
    pub service_name: String,
}

struct Checksummed<R> {
    reader: R,
    digest: Md5,
}

impl<R: Read> Read for Checksummed<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.reader.read(buffer)?;
        self.digest.update(&buffer[..n]);
        Ok(n)
    }
}

impl DiskService {
    /// Campfire's `local` service: `root: Rails.root.join("storage", "files")` (config/storage.yml).
    pub fn new(root: impl Into<PathBuf>, name: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            name: name.into(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path_for(&self, key: &str) -> PathBuf {
        self.root.join(folder_for(key)).join(key)
    }

    /// `upload(key, io, checksum:)`: stage beside the blob, verify MD5, then atomically
    /// publish. Rails deletes the blob on checksum mismatch and leaves copied bytes on
    /// a copy failure; other failures remove the staging file without publishing it.
    pub fn upload(&self, key: &str, mut reader: impl Read, checksum: Option<&str>) -> Result<()> {
        let path = self.make_path_for(key)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".upload-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Retain File::create's permissions, restricted by the process umask.
            builder.permissions(fs::Permissions::from_mode(0o666));
        }
        // NamedTempFile removes the staged path on every error, including persist failure.
        let mut file = builder.tempfile_in(path.parent().expect("blob path has a parent"))?;
        let mut source = Checksummed {
            reader: &mut reader,
            digest: Md5::new(),
        };
        let copy = if checksum.is_some() {
            io::copy(&mut source, &mut file)
        } else {
            io::copy(source.reader, &mut file)
        };
        if let Err(error) = copy {
            // DiskService#upload's IO.copy_stream leaves the destination bytes on I/O
            // failure. Publish that partial copy, but still remove staging if rename fails.
            file.persist(&path).map_err(|error| error.error)?;
            return Err(error.into());
        }
        file.flush()?;
        if let Some(checksum) = checksum
            && STANDARD.encode(source.digest.finalize()) != checksum
        {
            // DiskService#ensure_integrity_of deletes even a previously completed blob.
            self.delete(key)?;
            return Err(Error::Integrity);
        }
        file.persist(&path).map_err(|error| error.error)?;
        Ok(())
    }

    /// Stores `source`'s file under `key` too. Files are only ever replaced or removed, never
    /// changed in place, so both keys can share one file; it goes when its last key does. Where
    /// the filesystem can't link, the bytes are copied.
    pub fn link(&self, source: &str, key: &str) -> Result<()> {
        let original = self.path_for(source);
        match fs::hard_link(&original, self.make_path_for(key)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(Error::FileNotFound),
            Err(_) => self.upload(key, fs::File::open(&original).map_err(missing_file)?, None),
        }
    }

    pub fn download(&self, key: &str) -> Result<Vec<u8>> {
        fs::read(self.path_for(key)).map_err(missing_file)
    }

    pub fn delete(&self, key: &str) -> Result<()> {
        match fs::remove_file(self.path_for(key)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// `delete_prefixed(prefix)`: `rm_rf` everything matching `path_for("#{prefix}*")`.
    pub fn delete_prefixed(&self, prefix: &str) -> Result<()> {
        let pattern = self.path_for(prefix);
        let pattern = pattern.to_string_lossy();
        let (dir, stem) = pattern.rsplit_once('/').unwrap_or((".", &pattern));
        let Ok(entries) = fs::read_dir(dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(stem) {
                let path = entry.path();
                if path.is_dir() {
                    fs::remove_dir_all(path)?
                } else {
                    fs::remove_file(path)?
                }
            }
        }
        Ok(())
    }

    pub fn exist(&self, key: &str) -> bool {
        self.path_for(key).exists()
    }

    /// The path of `service.url(key, expires_in:, filename:, content_type:, disposition:)`
    /// (the caller prefixes `ActiveStorage::Current.url_options`' protocol and host).
    pub fn url_path(
        &self,
        verifier: &dyn Verifier,
        key: &str,
        expires_at: Option<jiff::Timestamp>,
        filename: &Filename,
        content_type: Option<&str>,
        disposition: &str,
    ) -> String {
        let sanitized = filename.sanitized();
        let payload = Json::Object(vec![
            ("key".into(), key.into()),
            (
                "disposition".into(),
                content_disposition_with(disposition, &sanitized).into(),
            ),
            (
                "content_type".into(),
                content_type.map_or(Json::Null, Json::from),
            ),
            ("service_name".into(), self.name.as_str().into()),
        ]);
        let encoded_key = verifier.generate(&payload.encode(), "blob_key", expires_at);
        format!(
            "/rails/active_storage/disk/{}/{}",
            escape_segment(&encoded_key),
            escape_path(&sanitized)
        )
    }

    /// The path of `url_for_direct_upload`.
    pub fn url_path_for_direct_upload(
        &self,
        verifier: &dyn Verifier,
        key: &str,
        expires_at: jiff::Timestamp,
        content_type: Option<&str>,
        content_length: i64,
        checksum: &str,
    ) -> String {
        let payload = Json::Object(vec![
            ("key".into(), key.into()),
            (
                "content_type".into(),
                content_type.map_or(Json::Null, Json::from),
            ),
            ("content_length".into(), content_length.into()),
            ("checksum".into(), checksum.into()),
            ("service_name".into(), self.name.as_str().into()),
        ]);
        let token = verifier.generate(&payload.encode(), "blob_token", Some(expires_at));
        format!("/rails/active_storage/disk/{}", escape_segment(&token))
    }

    fn make_path_for(&self, key: &str) -> Result<PathBuf> {
        let path = self.path_for(key);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(path)
    }
}

/// `DiskController#decode_verified_key`.
pub fn decode_verified_key(
    verifier: &dyn Verifier,
    encoded_key: &str,
    now: jiff::Timestamp,
) -> Option<DiskKey> {
    let data = Json::parse(&verifier.verified(encoded_key, "blob_key", now)?).ok()?;
    Some(DiskKey {
        key: data.get("key")?.as_str()?.to_string(),
        disposition: data.get("disposition")?.as_str()?.to_string(),
        content_type: data
            .get("content_type")
            .and_then(Json::as_str)
            .map(str::to_string),
        service_name: data.get("service_name")?.as_str()?.to_string(),
    })
}

/// `DiskController#decode_verified_token`.
pub fn decode_verified_token(
    verifier: &dyn Verifier,
    encoded_token: &str,
    now: jiff::Timestamp,
) -> Option<DiskToken> {
    let data = Json::parse(&verifier.verified(encoded_token, "blob_token", now)?).ok()?;
    Some(DiskToken {
        key: data.get("key")?.as_str()?.to_string(),
        content_type: data
            .get("content_type")
            .and_then(Json::as_str)
            .map(str::to_string),
        content_length: data.get("content_length")?.as_i64()?,
        checksum: data.get("checksum")?.as_str()?.to_string(),
        service_name: data.get("service_name")?.as_str()?.to_string(),
    })
}

/// `[key[0..1], key[2..3]].join("/")`.
fn folder_for(key: &str) -> String {
    let a = key.get(0..2).unwrap_or(key);
    let b = key.get(2..4).or_else(|| key.get(2..)).unwrap_or("");
    format!("{a}/{b}")
}

pub(crate) fn missing_file(e: io::Error) -> Error {
    if e.kind() == io::ErrorKind::NotFound {
        Error::FileNotFound
    } else {
        e.into()
    }
}

#[test]
fn upload_checks_the_entire_stream_before_publishing() {
    let dir = tempfile::tempdir().unwrap();
    let service = DiskService::new(dir.path(), "local");
    let key = "abcdefgh";
    let mut bytes = vec![42; 131073];
    let checksum = crate::key::checksum(&bytes);
    service
        .upload(key, bytes.as_slice(), Some(&checksum))
        .unwrap();
    assert_eq!(service.download(key).unwrap(), bytes);
    *bytes.last_mut().unwrap() ^= 1;
    assert!(matches!(
        service.upload(key, bytes.as_slice(), Some(&checksum)),
        Err(Error::Integrity)
    ));
    assert!(!service.exist(key));
}
