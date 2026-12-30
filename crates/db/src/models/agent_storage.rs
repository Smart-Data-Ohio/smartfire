//! An agent's storage folder: files it saves for the workspace to read.
//!
//! A row maps a clean relative `path` to a blob under an opaque server key, so no filesystem
//! path is ever built from what a caller typed. Access, the workspace limits and the row all
//! settle in the caller's write transaction. A blob is removed only once the change that
//! orphaned it has committed.

use rusqlite::{Row, params};

use super::account::{Account, AccountSettings};
use crate::sql::{count, exists, query_all, query_one};
use crate::{Agent, Connection, Result, Timestamp, Tx, User};

pub use campfire_richtext::storage_path::{file_url, normalize as normalize_storage_path};

/// The most files one agent keeps. Empty files cost no quota, so the quota alone can't bound them.
pub const MAX_FILES: i64 = 5_000;

const COLUMNS: &str =
    "id, agent_id, path, storage_key, content_type, byte_size, sha256, created_at, updated_at";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStorageFile {
    pub id: i64,
    pub agent_id: i64,
    pub path: String,
    pub storage_key: String,
    pub content_type: String,
    pub byte_size: i64,
    pub sha256: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Who is asking, by agent id or by person's user id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageActor {
    Agent(i64),
    Person(i64),
}

/// A file whose bytes are already stored under `storage_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredUpload {
    pub path: String,
    pub storage_key: String,
    pub content_type: String,
    pub byte_size: i64,
    pub sha256: String,
}

/// An agent's folder as one reader may use it.
#[derive(Debug, Clone)]
pub struct StorageFolder {
    pub agent: Agent,
    pub can_write: bool,
    pub used_bytes: i64,
    pub max_file_bytes: i64,
    pub quota_bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedFile {
    pub file: AgentStorageFile,
    pub created: bool,
    pub used_bytes: i64,
    pub quota_bytes: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeletedFiles {
    pub count: i64,
    pub freed_bytes: i64,
    pub used_bytes: i64,
}

/// Why a storage request changed nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageRefusal {
    NotFound,
    Forbidden,
    /// The path or prefix, and what is wrong with it.
    InvalidPath(&'static str),
    /// A file and a folder can't share a name.
    Collision {
        path: String,
    },
    Disabled,
    TooLarge {
        max_file_bytes: i64,
    },
    OverQuota {
        used_bytes: i64,
        quota_bytes: i64,
    },
    TooManyFiles,
}

pub type StorageOutcome<T> = std::result::Result<T, StorageRefusal>;

impl StorageRefusal {
    pub fn message(&self) -> String {
        match self {
            Self::NotFound => "Not found".into(),
            Self::Forbidden => {
                "Only the agent, its owner or an administrator can change this folder".into()
            }
            Self::InvalidPath(problem) => format!("Path {problem}"),
            Self::Collision { path } => format!("{path} is already a file or a folder"),
            Self::Disabled => "Agent storage is turned off".into(),
            Self::TooLarge { max_file_bytes } => {
                format!("File is too large (maximum is {max_file_bytes} bytes)")
            }
            Self::OverQuota {
                used_bytes,
                quota_bytes,
            } => format!("Storage quota exceeded ({used_bytes} of {quota_bytes} bytes used)"),
            Self::TooManyFiles => format!("Folder is full (maximum is {MAX_FILES} files)"),
        }
    }
}

/// `path`, checked; a prefix may also be empty, for the whole folder.
pub fn normalize_storage_prefix(prefix: &str) -> std::result::Result<&str, &'static str> {
    if prefix.is_empty() {
        return Ok(prefix);
    }
    normalize_storage_path(prefix)
}

/// A folder's state alongside the headroom available for an admitted write at a path.
#[derive(Debug, Clone)]
pub struct AdmittedUpload {
    pub folder: StorageFolder,
    pub remaining_bytes: i64,
}

impl StorageFolder {
    /// The folder of `agent_id`, or `NotFound` when `actor` may not see it. A folder whose agent
    /// is paused, suspended or without an active owner stays open to its owner and to
    /// administrators only.
    pub fn open(
        conn: &Connection,
        actor: StorageActor,
        agent_id: i64,
    ) -> Result<StorageOutcome<Self>> {
        let Some(agent) = Agent::find(conn, agent_id)? else {
            return Ok(Err(StorageRefusal::NotFound));
        };
        let (reads, can_write) = match actor {
            StorageActor::Agent(id) => (working_agent(conn, id)?, id == agent_id),
            StorageActor::Person(id) => match User::find_by_id(conn, id)? {
                Some(user) if user.is_active() && !user.is_bot() => (
                    true,
                    user.is_administrator() || agent.owner_id == Some(user.id),
                ),
                _ => (false, false),
            },
        };
        if !reads || !(can_write || working_agent(conn, agent_id)?) {
            return Ok(Err(StorageRefusal::NotFound));
        }
        let settings = settings(conn)?;
        Ok(Ok(Self {
            used_bytes: AgentStorageFile::used_bytes(conn, agent_id)?,
            max_file_bytes: settings.storage_max_file_bytes(),
            quota_bytes: settings.storage_quota_bytes(),
            agent,
            can_write,
        }))
    }

    fn writable(
        conn: &Connection,
        actor: StorageActor,
        agent_id: i64,
    ) -> Result<StorageOutcome<Self>> {
        Ok(Self::open(conn, actor, agent_id)?.and_then(|folder| {
            if folder.can_write {
                Ok(folder)
            } else {
                Err(StorageRefusal::Forbidden)
            }
        }))
    }

    /// Whether a file of `byte_size` bytes would fit at `path`. [`AgentStorageFile::save`] asks
    /// again as it writes; an upload asks first, to refuse without reading the body.
    pub fn admit(
        conn: &Connection,
        actor: StorageActor,
        agent_id: i64,
        path: &str,
        byte_size: i64,
    ) -> Result<StorageOutcome<AdmittedUpload>> {
        if let Err(problem) = normalize_storage_path(path) {
            return Ok(Err(StorageRefusal::InvalidPath(problem)));
        }
        let folder = match Self::writable(conn, actor, agent_id)? {
            Ok(folder) => folder,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if folder.quota_bytes == 0 {
            return Ok(Err(StorageRefusal::Disabled));
        }
        if byte_size > folder.max_file_bytes {
            return Ok(Err(StorageRefusal::TooLarge {
                max_file_bytes: folder.max_file_bytes,
            }));
        }
        if let Some(path) = AgentStorageFile::collision(conn, agent_id, path)? {
            return Ok(Err(StorageRefusal::Collision { path }));
        }
        let replaced = AgentStorageFile::find(conn, agent_id, path)?;
        let kept = folder.used_bytes - replaced.as_ref().map_or(0, |file| file.byte_size);
        if kept.saturating_add(byte_size) > folder.quota_bytes {
            return Ok(Err(StorageRefusal::OverQuota {
                used_bytes: folder.used_bytes,
                quota_bytes: folder.quota_bytes,
            }));
        }
        if replaced.is_none() && AgentStorageFile::count(conn, agent_id)? >= MAX_FILES {
            return Ok(Err(StorageRefusal::TooManyFiles));
        }
        let remaining_bytes = folder.quota_bytes.saturating_sub(kept);
        Ok(Ok(AdmittedUpload {
            folder,
            remaining_bytes,
        }))
    }
}

/// An agent that can act now: live, and not paused.
fn working_agent(conn: &Connection, agent_id: i64) -> Result<bool> {
    exists(
        conn,
        &format!(
            "SELECT 1 FROM agents a WHERE a.id=? AND a.paused_at IS NULL AND ({})",
            super::agent_access::agent_live("a")
        ),
        [agent_id],
    )
}

fn settings(conn: &Connection) -> Result<AccountSettings> {
    Ok(Account::first(conn)?.map_or_else(AccountSettings::default, |account| account.settings()))
}

impl AgentStorageFile {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            agent_id: row.get("agent_id")?,
            path: row.get("path")?,
            storage_key: row.get("storage_key")?,
            content_type: row.get("content_type")?,
            byte_size: row.get("byte_size")?,
            sha256: row.get("sha256")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    pub fn url(&self) -> String {
        file_url(self.agent_id, &self.path)
    }

    pub fn find(conn: &Connection, agent_id: i64, path: &str) -> Result<Option<Self>> {
        query_one(
            conn,
            &format!("SELECT {COLUMNS} FROM agent_storage_files WHERE agent_id=?1 AND path=?2"),
            params![agent_id, path],
            Self::from_row,
        )
    }

    /// Every file under the folder `prefix`, in path order; the whole storage for an empty one.
    pub fn list(conn: &Connection, agent_id: i64, prefix: &str) -> Result<Vec<Self>> {
        if prefix.is_empty() {
            return query_all(
                conn,
                &format!(
                    "SELECT {COLUMNS} FROM agent_storage_files WHERE agent_id=?1 ORDER BY path"
                ),
                [agent_id],
                Self::from_row,
            );
        }
        let (from, to) = inside(prefix);
        query_all(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM agent_storage_files
                 WHERE agent_id=?1 AND path>=?2 AND path<?3 ORDER BY path"
            ),
            params![agent_id, from, to],
            Self::from_row,
        )
    }

    pub fn used_bytes(conn: &Connection, agent_id: i64) -> Result<i64> {
        count(
            conn,
            "SELECT COALESCE(SUM(byte_size),0) FROM agent_storage_files WHERE agent_id=?",
            [agent_id],
        )
    }

    fn count(conn: &Connection, agent_id: i64) -> Result<i64> {
        count(
            conn,
            "SELECT COUNT(*) FROM agent_storage_files WHERE agent_id=?",
            [agent_id],
        )
    }

    /// The path that stops a file at `path`: a file where it needs a folder, or a folder there.
    fn collision(conn: &Connection, agent_id: i64, path: &str) -> Result<Option<String>> {
        for (at, _) in path.match_indices('/') {
            if Self::find(conn, agent_id, &path[..at])?.is_some() {
                return Ok(Some(path[..at].to_owned()));
            }
        }
        let (from, to) = inside(path);
        let folder = exists(
            conn,
            "SELECT 1 FROM agent_storage_files WHERE agent_id=?1 AND path>=?2 AND path<?3",
            params![agent_id, from, to],
        )?;
        Ok(folder.then(|| path.to_owned()))
    }

    /// Saves the row for bytes already stored, replacing the file at that path. When it is
    /// refused nothing changes, and the new blob is still the caller's to remove.
    pub fn save(
        tx: &mut Tx<'_>,
        actor: StorageActor,
        agent_id: i64,
        upload: &StoredUpload,
    ) -> Result<StorageOutcome<SavedFile>> {
        let folder =
            match StorageFolder::admit(tx.conn(), actor, agent_id, &upload.path, upload.byte_size)?
            {
                Ok(admitted) => admitted.folder,
                Err(refusal) => return Ok(Err(refusal)),
            };
        let replaced = Self::find(tx.conn(), agent_id, &upload.path)?;
        let now = tx.now();
        tx.conn().execute(
            "INSERT INTO agent_storage_files
               (agent_id, path, storage_key, content_type, byte_size, sha256, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(agent_id, path) DO UPDATE SET
               storage_key = excluded.storage_key,
               content_type = excluded.content_type,
               byte_size = excluded.byte_size,
               sha256 = excluded.sha256,
               updated_at = excluded.updated_at",
            params![
                agent_id,
                upload.path,
                upload.storage_key,
                upload.content_type,
                upload.byte_size,
                upload.sha256,
                now
            ],
        )?;
        let file = Self::find(tx.conn(), agent_id, &upload.path)?.expect("saved storage file");
        let created = replaced.is_none();
        if let Some(old) = replaced {
            delete_blobs_after_commit(tx, vec![old.storage_key]);
        }
        Ok(Ok(SavedFile {
            file,
            created,
            used_bytes: Self::used_bytes(tx.conn(), agent_id)?,
            quota_bytes: folder.quota_bytes,
        }))
    }

    /// Deletes the file at `path`, or every file in the folder there.
    pub fn delete(
        tx: &mut Tx<'_>,
        actor: StorageActor,
        agent_id: i64,
        path: &str,
    ) -> Result<StorageOutcome<DeletedFiles>> {
        if let Err(problem) = normalize_storage_path(path) {
            return Ok(Err(StorageRefusal::InvalidPath(problem)));
        }
        if let Err(refusal) = StorageFolder::writable(tx.conn(), actor, agent_id)? {
            return Ok(Err(refusal));
        }
        let (from, to) = inside(path);
        let removed = query_all(
            tx.conn(),
            "DELETE FROM agent_storage_files
             WHERE agent_id=?1 AND (path=?2 OR (path>=?3 AND path<?4))
             RETURNING storage_key, byte_size",
            params![agent_id, path, from, to],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )?;
        if removed.is_empty() {
            return Ok(Err(StorageRefusal::NotFound));
        }
        let deleted = DeletedFiles {
            count: removed.len() as i64,
            freed_bytes: removed.iter().map(|(_, bytes)| bytes).sum(),
            used_bytes: Self::used_bytes(tx.conn(), agent_id)?,
        };
        delete_blobs_after_commit(tx, removed.into_iter().map(|(key, _)| key).collect());
        Ok(Ok(deleted))
    }

    /// Removes an agent's files as the agent is destroyed: the row cascade can't reach the disk.
    pub fn purge(tx: &mut Tx<'_>, agent_id: i64) -> Result<()> {
        let keys = query_all(
            tx.conn(),
            "DELETE FROM agent_storage_files WHERE agent_id=? RETURNING storage_key",
            [agent_id],
            |row| row.get(0),
        )?;
        delete_blobs_after_commit(tx, keys);
        Ok(())
    }
}

/// The range of paths inside the folder `path`: `/` up to `0`, the byte after it. Unlike `LIKE`,
/// it reads `%` and `_` as themselves and uses the index.
fn inside(path: &str) -> (String, String) {
    (format!("{path}/"), format!("{path}0"))
}

/// Best effort: a blob left behind has no row, so nothing serves it.
fn delete_blobs_after_commit(tx: &mut Tx<'_>, keys: Vec<String>) {
    if keys.is_empty() {
        return;
    }
    let Some(service) = tx.env().attachment_service.clone() else {
        return;
    };
    tx.on_commit_success(move || {
        for key in keys {
            if let Err(error) = service.delete(&key) {
                tracing::warn!(%error, %key, "agent storage file not deleted");
            }
        }
    });
}
