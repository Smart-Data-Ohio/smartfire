use super::*;
use crate::models::agent_storage::{
    MAX_FILES, SavedFile, StorageActor, StorageFolder, StorageRefusal, StoredUpload,
    normalize_storage_prefix,
};
use crate::{Agent, AgentKind, AgentStorageFile, NewAgent, NewUser, Role, User};
use campfire_storage::DiskService;

struct Storage {
    t: TestDb,
    /// The same database, opened with a disk service as the server opens it.
    db: Database,
    service: DiskService,
    _dir: tempfile::TempDir,
}

impl Storage {
    fn new() -> Self {
        let t = TestDb::new();
        let dir = tempfile::tempdir().unwrap();
        let service = DiskService::new(dir.path(), "local");
        let mut config = Config::new(t.db.path());
        config.prepare = false;
        let env = Env {
            clock: Arc::new(t.clock.clone()),
            attachment_service: Some(service.clone()),
            ..Default::default()
        };
        Self {
            db: Database::open(config, env).unwrap(),
            t,
            service,
            _dir: dir,
        }
    }

    fn save(
        &self,
        actor: StorageActor,
        path: &str,
        bytes: usize,
    ) -> Result<SavedFile, StorageRefusal> {
        self.save_for(actor, bender_id(), path, bytes)
    }

    fn save_for(
        &self,
        actor: StorageActor,
        agent_id: i64,
        path: &str,
        bytes: usize,
    ) -> Result<SavedFile, StorageRefusal> {
        let upload = upload(path, bytes);
        self.service
            .upload(&upload.storage_key, vec![b'x'; bytes].as_slice(), None)
            .unwrap();
        self.db
            .write_blocking(move |tx| AgentStorageFile::save(tx, actor, agent_id, &upload))
            .unwrap()
    }

    fn delete(&self, actor: StorageActor, path: &str) -> Result<(i64, i64, i64), StorageRefusal> {
        let path = path.to_owned();
        self.db
            .write_blocking(move |tx| AgentStorageFile::delete(tx, actor, bender_id(), &path))
            .unwrap()
            .map(|deleted| (deleted.count, deleted.freed_bytes, deleted.used_bytes))
    }

    fn paths(&self, prefix: &str) -> Vec<String> {
        self.t
            .read(|conn| AgentStorageFile::list(conn, bender_id(), prefix))
            .into_iter()
            .map(|file| file.path)
            .collect()
    }

    fn open(&self, actor: StorageActor) -> Result<bool, StorageRefusal> {
        self.t
            .read(|conn| StorageFolder::open(conn, actor, bender_id()))
            .map(|folder| folder.can_write)
    }

    fn limits(&self, settings: &'static [(&'static str, &'static str)]) {
        self.t
            .write(move |tx| crate::Account::first_in(tx)?.update(tx, None, None, Some(settings)));
    }

    fn agents(&self, sql: &str) {
        let sql = sql.to_owned();
        self.t.write(move |tx| {
            tx.conn().execute(
                &format!("UPDATE agents SET {sql} WHERE id=?"),
                [bender_id()],
            )?;
            Ok(())
        });
    }
}

fn upload(path: &str, bytes: usize) -> StoredUpload {
    StoredUpload {
        path: path.into(),
        storage_key: campfire_storage::key::generate_key(),
        content_type: "text/plain".into(),
        byte_size: bytes as i64,
        sha256: "0".repeat(64),
    }
}

fn bender_id() -> i64 {
    id("bender_agent")
}

fn bender() -> StorageActor {
    StorageActor::Agent(bender_id())
}

fn person(name: &str) -> StorageActor {
    StorageActor::Person(id(name))
}

fn personal_agent(t: &TestDb, owner: &str) -> (User, Agent) {
    let owner_id = id(owner);
    t.write(move |tx| {
        let user = User::create_with_open_room_grant(
            tx,
            NewUser {
                name: "Helper".into(),
                role: Role::Bot,
                ..Default::default()
            },
            false,
        )?;
        let agent = Agent::create(
            tx,
            NewAgent {
                user_id: user.id,
                owner_id: Some(owner_id),
                kind: AgentKind::Personal,
                ..Default::default()
            },
        )?;
        Ok((user, agent))
    })
}

#[test]
fn a_file_is_created_then_replaced() {
    let s = Storage::new();
    let first = s.save(bender(), "reports/q4.txt", 10).unwrap();
    assert!(first.created);
    assert_eq!(first.used_bytes, 10);
    assert_eq!(first.quota_bytes, 100 * 1024 * 1024);
    assert_eq!(
        first.file.url(),
        format!("/api/v1/storage/{}/reports/q4.txt", bender_id())
    );
    assert!(s.service.exist(&first.file.storage_key));

    s.t.travel(60);
    let second = s.save(bender(), "reports/q4.txt", 4).unwrap();
    assert!(!second.created);
    assert_eq!(second.used_bytes, 4);
    assert_eq!(second.file.id, first.file.id);
    assert_eq!(second.file.created_at, first.file.created_at);
    assert!(second.file.updated_at > first.file.updated_at);
    assert!(s.service.exist(&second.file.storage_key));
    assert!(!s.service.exist(&first.file.storage_key));
}

#[test]
fn a_rolled_back_change_keeps_the_old_blob() {
    let s = Storage::new();
    let first = s.save(bender(), "a.txt", 10).unwrap().file;
    let next = upload("a.txt", 3);
    let failed: crate::Result<()> = s.db.write_blocking(move |tx| {
        AgentStorageFile::save(tx, bender(), bender_id(), &next)?.unwrap();
        AgentStorageFile::delete(tx, bender(), bender_id(), "a.txt")?.unwrap();
        Err(crate::Error::Other("no".into()))
    });
    assert!(failed.is_err());
    assert!(s.service.exist(&first.storage_key));
    assert_eq!(
        s.t.read(|conn| AgentStorageFile::find(conn, bender_id(), "a.txt")),
        Some(first)
    );
}

#[test]
fn a_file_and_a_folder_cant_share_a_name() {
    let s = Storage::new();
    s.save(bender(), "a/b/c.txt", 1).unwrap();
    s.save(bender(), "a/b0", 1).unwrap();
    s.save(bender(), "a/b.txt", 1).unwrap();
    for (path, taken) in [
        ("a", "a"),
        ("a/b", "a/b"),
        ("a/b/c.txt/d", "a/b/c.txt"),
        ("a/b/c.txt/d/e/f", "a/b/c.txt"),
        ("a/b0/x", "a/b0"),
    ] {
        assert_eq!(
            s.save(bender(), path, 1),
            Err(StorageRefusal::Collision { path: taken.into() }),
            "{path}"
        );
    }
    // Names that only start alike, or read as LIKE patterns, don't collide.
    s.save(bender(), "a/b/c.txt2", 1).unwrap();
    s.save(bender(), "a/_", 1).unwrap();
    s.save(bender(), "%", 1).unwrap();
}

#[test]
fn a_prefix_lists_and_deletes_only_its_folder() {
    let s = Storage::new();
    for path in [
        "r/a", "r/b/c", "r-x", "r.txt", "r0", "rr/a", "%/a", "R/a", "_/a",
    ] {
        s.save(bender(), path, 2).unwrap();
    }
    assert_eq!(s.paths("r"), ["r/a", "r/b/c"]);
    assert_eq!(s.paths("r/b"), ["r/b/c"]);
    assert_eq!(s.paths("r/a"), Vec::<String>::new());
    assert_eq!(s.paths("%"), ["%/a"]);
    assert_eq!(s.paths("_"), ["_/a"]);
    assert_eq!(s.paths("").len(), 9);

    let blobs: Vec<String> =
        s.t.read(|conn| AgentStorageFile::list(conn, bender_id(), "r"))
            .into_iter()
            .map(|file| file.storage_key)
            .collect();
    assert_eq!(s.delete(bender(), "r"), Ok((2, 4, 14)));
    assert!(blobs.iter().all(|key| !s.service.exist(key)));
    assert_eq!(s.delete(bender(), "r"), Err(StorageRefusal::NotFound));
    assert_eq!(s.delete(bender(), "r0"), Ok((1, 2, 12)));
    assert_eq!(s.delete(bender(), "%"), Ok((1, 2, 10)));
    assert_eq!(s.paths(""), ["R/a", "_/a", "r-x", "r.txt", "rr/a"]);
}

#[test]
fn a_bad_path_is_refused_before_anything_else() {
    let s = Storage::new();
    for path in ["", "/a", "a/", "../a", "a/../../b", "a//b", "a\\b", "a\0"] {
        assert!(
            matches!(
                s.save(bender(), path, 1),
                Err(StorageRefusal::InvalidPath(_))
            ),
            "{path:?}"
        );
        assert!(
            matches!(
                s.delete(bender(), path),
                Err(StorageRefusal::InvalidPath(_))
            ),
            "{path:?}"
        );
    }
    assert_eq!(normalize_storage_prefix(""), Ok(""));
    assert_eq!(normalize_storage_prefix("a/b"), Ok("a/b"));
    assert!(normalize_storage_prefix("a/").is_err());
    assert!(normalize_storage_prefix("..").is_err());
}

#[test]
fn the_workspace_limits_hold() {
    let s = Storage::new();
    s.limits(&[
        ("storage_max_file_bytes", "1024"),
        ("storage_quota_bytes", "2000"),
    ]);
    assert_eq!(
        s.save(bender(), "a", 1025),
        Err(StorageRefusal::TooLarge {
            max_file_bytes: 1024
        })
    );
    s.save(bender(), "a", 1024).unwrap();
    s.save(bender(), "b", 976).unwrap();
    let full = StorageRefusal::OverQuota {
        used_bytes: 2000,
        quota_bytes: 2000,
    };
    assert_eq!(s.save(bender(), "c", 1), Err(full.clone()));
    // The file being replaced doesn't count against its own replacement.
    assert_eq!(s.save(bender(), "b", 977), Err(full));
    assert_eq!(s.save(bender(), "b", 976).unwrap().used_bytes, 2000);
    assert_eq!(s.save(bender(), "b", 10).unwrap().used_bytes, 1034);
    // Another agent's folder has its own quota.
    let (_, other) = personal_agent(&s.t, "kevin");
    s.save_for(StorageActor::Agent(other.id), other.id, "a", 1024)
        .unwrap();
}

#[test]
fn a_zero_quota_takes_nothing_but_still_deletes() {
    let s = Storage::new();
    s.save(bender(), "a", 1).unwrap();
    s.limits(&[("storage_quota_bytes", "0")]);
    assert_eq!(s.save(bender(), "a", 0), Err(StorageRefusal::Disabled));
    assert_eq!(s.save(bender(), "b", 0), Err(StorageRefusal::Disabled));
    assert_eq!(s.delete(bender(), "a"), Ok((1, 1, 0)));
}

#[test]
fn a_folder_holds_a_bounded_number_of_files() {
    let s = Storage::new();
    s.t.write(|tx| {
        tx.conn().execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?2)
             INSERT INTO agent_storage_files
               (agent_id, path, storage_key, content_type, byte_size, sha256, created_at, updated_at)
             SELECT ?1, 'f'||i, 'k'||i, 'text/plain', 0, '', ?3, ?3 FROM n",
            rusqlite::params![bender_id(), MAX_FILES, tx.now()],
        )?;
        Ok(())
    });
    assert_eq!(
        s.save(bender(), "one-more", 0),
        Err(StorageRefusal::TooManyFiles)
    );
    assert!(!s.save(bender(), "f1", 0).unwrap().created);
}

#[test]
fn settings_out_of_range_are_refused() {
    let s = Storage::new();
    for (key, value) in [
        ("storage_max_file_bytes", "1023"),
        ("storage_max_file_bytes", "52428801"),
        ("storage_max_file_bytes", "many"),
        ("storage_quota_bytes", "-1"),
        ("storage_quota_bytes", "10737418241"),
        ("storage_quota_bytes", ""),
    ] {
        let saved = s.t.try_write(move |tx| {
            crate::Account::first_in(tx)?.update(tx, None, None, Some(&[(key, value)]))
        });
        assert!(saved.is_err(), "{key}={value}");
    }
    s.limits(&[
        ("storage_max_file_bytes", "52428800"),
        ("storage_quota_bytes", "10737418240"),
    ]);
    let settings =
        s.t.read(|conn| Ok(crate::Account::first(conn)?.unwrap().settings()));
    assert_eq!(settings.storage_max_file_bytes(), 52_428_800);
    assert_eq!(settings.storage_quota_bytes(), 10_737_418_240);
}

#[test]
fn everyone_reads_and_only_the_agent_its_owner_and_admins_write() {
    let s = Storage::new();
    s.agents(&format!("owner_id={}", id("kevin")));
    let (_, other) = personal_agent(&s.t, "jz");
    let other = StorageActor::Agent(other.id);

    for writer in [bender(), person("kevin"), person("david"), person("jason")] {
        assert_eq!(s.open(writer), Ok(true), "{writer:?}");
        s.save(writer, "a", 1).unwrap();
    }
    for reader in [person("jz"), other] {
        assert_eq!(s.open(reader), Ok(false), "{reader:?}");
        assert_eq!(s.save(reader, "a", 1), Err(StorageRefusal::Forbidden));
        assert_eq!(s.delete(reader, "a"), Err(StorageRefusal::Forbidden));
    }
    // The agent's own user row is not a person.
    for stranger in [
        person("bender"),
        StorageActor::Person(1),
        StorageActor::Agent(1),
    ] {
        assert_eq!(
            s.open(stranger),
            Err(StorageRefusal::NotFound),
            "{stranger:?}"
        );
        assert_eq!(s.save(stranger, "a", 1), Err(StorageRefusal::NotFound));
    }
    assert_eq!(
        s.save_for(person("david"), 1, "a", 1),
        Err(StorageRefusal::NotFound)
    );
}

#[test]
fn an_agent_that_cant_work_keeps_its_folder_to_its_owner_and_admins() {
    for state in [
        "paused_at='2026-01-01 00:00:00'",
        "suspended_at='2026-01-01 00:00:00'",
    ] {
        let s = Storage::new();
        s.save(bender(), "a", 1).unwrap();
        s.agents(&format!("owner_id={},{state}", id("kevin")));
        for locked_out in [bender(), person("jz")] {
            assert_eq!(s.open(locked_out), Err(StorageRefusal::NotFound), "{state}");
            assert_eq!(s.delete(locked_out, "a"), Err(StorageRefusal::NotFound));
        }
        assert_eq!(s.open(person("david")), Ok(true));
        assert_eq!(s.delete(person("kevin"), "a"), Ok((1, 1, 0)));
    }
}

#[test]
fn a_personal_agents_folder_closes_with_its_owner() {
    let s = Storage::new();
    let (_, agent) = personal_agent(&s.t, "kevin");
    let itself = StorageActor::Agent(agent.id);
    s.save_for(itself, agent.id, "a", 1).unwrap();
    s.t.write(|tx| {
        tx.conn()
            .execute("UPDATE users SET status=1 WHERE id=?", [id("kevin")])?;
        Ok(())
    });
    for locked_out in [itself, person("kevin"), person("jz")] {
        assert_eq!(
            s.save_for(locked_out, agent.id, "a", 1),
            Err(StorageRefusal::NotFound),
            "{locked_out:?}"
        );
    }
    s.save_for(person("david"), agent.id, "a", 1).unwrap();
}

#[test]
fn destroying_an_agent_removes_its_blobs() {
    let s = Storage::new();
    let (user, agent) = personal_agent(&s.t, "kevin");
    let kept = s.save(bender(), "a", 1).unwrap().file;
    let by_user = s
        .save_for(StorageActor::Agent(agent.id), agent.id, "a", 1)
        .unwrap()
        .file;
    s.db.write_blocking(move |tx| user.destroy(tx)).unwrap();
    assert!(!s.service.exist(&by_user.storage_key));
    assert!(s.service.exist(&kept.storage_key));

    s.db.write_blocking(|tx| Agent::find(tx.conn(), bender_id())?.unwrap().destroy(tx))
        .unwrap();
    assert!(!s.service.exist(&kept.storage_key));
    let left: i64 =
        s.t.read(|conn| crate::sql::count(conn, "SELECT COUNT(*) FROM agent_storage_files", []));
    assert_eq!(left, 0);
}
