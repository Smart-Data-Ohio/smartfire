use super::domain::{Evidence, ReportKind};
use super::exposures::{Disclosure, Exposed, ExposureLog, ExposureSource};
use super::items::ItemSource;
use super::reports::ReportSubmission;
use super::{SwarmError, boards, leases, now_ms, reports, tasks};
use crate::{Config, Database, Env, Error};
use rusqlite::params;

const ROOM: i64 = 10;
const TASK: i64 = 100;
const KEY: &[u8] = b"test deployment signing key";

fn fixture() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(
        Config::new(dir.path().join("swarm.sqlite3")),
        Env::default(),
    )
    .unwrap();
    db.write_durable_blocking(|tx| {
        tx.conn().execute_batch(
            "INSERT INTO users(id,name,role,status,created_at,updated_at) VALUES
             (1,'Manager',0,0,'2026-12-01 00:00:00','2026-12-01 00:00:00'),
             (2,'Agent One',2,0,'2026-12-01 00:00:00','2026-12-01 00:00:00'),
             (3,'Agent Two',2,0,'2026-12-01 00:00:00','2026-12-01 00:00:00'),
             (4,'Personal',2,0,'2026-12-01 00:00:00','2026-12-01 00:00:00');
             INSERT INTO agents(id,user_id,owner_id,kind,created_at,updated_at) VALUES
             (1,2,1,'workspace','2026-12-01 00:00:00','2026-12-01 00:00:00'),
             (2,3,1,'workspace','2026-12-01 00:00:00','2026-12-01 00:00:00'),
             (3,4,1,'personal','2026-12-01 00:00:00','2026-12-01 00:00:00');",
        )?;
        tx.conn().execute_batch(
            "INSERT INTO rooms(id,name,type,creator_id,created_at,updated_at)
             VALUES (10,'Board','Rooms::Board',1,'2026-12-01 00:00:00','2026-12-01 00:00:00');
             INSERT INTO memberships(room_id,user_id,created_at,updated_at)
             VALUES (10,1,'2026-12-01 00:00:00','2026-12-01 00:00:00'),(10,2,'2026-12-01 00:00:00','2026-12-01 00:00:00'),(10,3,'2026-12-01 00:00:00','2026-12-01 00:00:00');",
        )?;
        tx.conn().execute(
            "INSERT INTO channel_threads(id,room_id,creator_id,name,work_status,last_activity_at,created_at,updated_at)
             VALUES (?, ?, 1, 'Work', 'planned', ?3, ?3, ?3)",
            params![TASK, ROOM, tx.now()],
        )?;
        boards::set_enabled(tx, ROOM, 1, true)?;
        for agent in [1, 2] {
            boards::set_enrolled(tx, ROOM, agent, 1, true)?;
        }
        tasks::create(tx, TASK, 1, None, None)?;
        Ok(())
    }).unwrap();
    (dir, db)
}

fn wire_claim(db: &Database, claim: Exposed<leases::Claim>) -> serde_json::Value {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let committed = runtime
        .block_on(ExposureLog::commit_batch(
            db,
            0,
            ExposureSource::Claim,
            claim,
        ))
        .unwrap();
    serde_json::to_value(committed).unwrap()
}

#[test]
fn two_database_writers_claim_one_lease() {
    let (_dir, db) = fixture();
    let mut config = Config::new(db.path());
    config.prepare = false;
    let peer = Database::open(config, Env::default()).unwrap();
    let start = std::sync::Barrier::new(2);
    let (first, second) = std::thread::scope(|scope| {
        let contender = |db: Database, agent| {
            start.wait();
            db.write_durable_blocking(move |tx| leases::claim(tx, ROOM, agent, KEY))
                .unwrap()
        };
        let first_db = db.clone();
        let first = scope.spawn(move || contender(first_db, 1));
        let second = scope.spawn(move || contender(peer, 2));
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_ne!(first.is_some(), second.is_some());
    let claim = wire_claim(&db, first.or(second).unwrap());
    assert_eq!(
        (claim["generation"].as_i64(), claim["task_id"].as_i64()),
        (Some(1), Some(TASK))
    );
    db.read_blocking(|conn| {
        assert_eq!(
            conn.query_row("SELECT count(*) FROM agent_exposures", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        assert_eq!(
            crate::ChannelThread::find(conn, TASK)?
                .work_status
                .as_deref(),
            Some("in_progress")
        );
        Ok(())
    })
    .unwrap();
}

#[test]
fn personal_enrollment_and_workspace_downgrade_are_rejected_in_sql() {
    let (_dir, db) = fixture();
    db.write_blocking(|tx| {
        assert!(tx.conn().execute(
            "INSERT INTO swarm_board_agents(board_id,agent_id,enrolled_by_user_id,enrolled_ms)
             VALUES (?1,3,1,0)", [ROOM]
        ).is_err());
        assert!(
            tx.conn()
                .execute("UPDATE agents SET kind='personal' WHERE id=1", [])
                .is_err()
        );
        assert!(
            tx.conn()
                .execute(
                    "UPDATE swarm_board_agents SET agent_id=3 WHERE agent_id=1",
                    []
                )
                .is_err()
        );
        assert!(matches!(
            boards::set_enrolled(tx, ROOM, 3, 1, true),
            Err(Error::Swarm(SwarmError::Invalid(_)))
        ));
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn exposure_revisions_are_distinct_redactable_and_survive_hard_deletion() {
    let (_dir, db) = tokio::task::spawn_blocking(fixture).await.unwrap();
    for body in ["A", "B", "A"] {
        let value = ExposureLog::commit_batch(
            &db,
            1,
            ExposureSource::Read,
            Exposed::new(
                body,
                vec![Disclosure {
                    room_id: ROOM,
                    thread_id: Some(TASK),
                    source_kind: ItemSource::Message,
                    source_id: "m1".into(),
                    body: body.into(),
                }],
            ),
        )
        .await
        .unwrap();
        assert_eq!(serde_json::to_value(value).unwrap(), body);
    }
    db.write_durable(|tx| {
        let revisions = crate::sql::query_all(
            tx.conn(),
            "SELECT id,source_revision FROM swarm_items WHERE source_id='m1' ORDER BY source_revision",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        assert_eq!(revisions.iter().map(|(_, rev)| *rev).collect::<Vec<_>>(), [1, 2, 3]);
        super::items::redact(tx, revisions[0].0)?;
        assert!(tx.conn().execute(
            "UPDATE swarm_item_payloads SET body='A',redacted_ms=NULL WHERE item_id=?", [revisions[0].0]
        ).is_err());
        tx.conn().execute("DELETE FROM channel_threads WHERE id=?", [TASK])?;
        tx.conn().execute("DELETE FROM agents WHERE id=1", [])?;
        let ids = crate::sql::query_all(tx.conn(), "SELECT source_id FROM agent_exposures ORDER BY seq", [], |r| r.get::<_, i64>(0))?;
        assert_eq!(ids, revisions.into_iter().map(|(id, _)| id).collect::<Vec<_>>());
        assert!(!tx.conn().prepare("PRAGMA foreign_key_check")?.exists([])?);
        assert!(tx.conn().execute("UPDATE agent_exposures SET seq=99 WHERE seq=1", []).is_err());
        Ok(())
    }).await.unwrap();
}

#[test]
fn losing_and_regaining_authority_cannot_revive_a_lease() {
    let (_dir, db) = fixture();
    let first = db
        .write_durable_blocking(|tx| leases::claim(tx, ROOM, 1, KEY))
        .unwrap()
        .unwrap();
    let fence = wire_claim(&db, first)["fence"].as_str().unwrap().to_owned();
    db.write_blocking(|tx| {
        tx.conn().execute(
            "UPDATE agents SET paused_at=?1,updated_at=?1 WHERE id=1",
            [tx.now()],
        )?;
        tx.conn()
            .execute("UPDATE agents SET paused_at=NULL WHERE id=1", [])?;
        Ok(())
    })
    .unwrap();
    let renewed = db.write_durable_blocking(move |tx| leases::renew(tx, TASK, 1, &fence, KEY));
    assert!(matches!(renewed, Err(Error::Swarm(SwarmError::LeaseLost))));
    let claim = db
        .write_durable_blocking(|tx| leases::claim(tx, ROOM, 2, KEY))
        .unwrap()
        .unwrap();
    assert_eq!(wire_claim(&db, claim)["generation"], 2);
}

#[test]
fn report_review_is_atomic_with_an_attempt_reopen_and_original_receipt() {
    let (_dir, db) = fixture();
    let first = db
        .write_durable_blocking(|tx| leases::claim(tx, ROOM, 1, KEY))
        .unwrap()
        .unwrap();
    let fence = wire_claim(&db, first)["fence"].as_str().unwrap().to_owned();
    db.write_durable_blocking(move |tx| {
        let report = ReportSubmission {
            fence,
            kind: ReportKind::Infeasible,
            body: "Input missing".into(),
            evidence: Some(Evidence {
                obstacle: "No input".into(),
                attempted: "Read history".into(),
                alternatives: "Ask owner".into(),
            }),
            idempotency_key: "once".into(),
        };
        let accepted = reports::submit(tx, TASK, 1, KEY, &report)?;
        let detail = tasks::detail(tx.conn(), TASK, now_ms(tx.now()))?.unwrap();
        assert_eq!(detail.task.phase, super::domain::Phase::Review);
        let approval =
            crate::AgentApproval::find(tx.conn(), detail.task.approval_id.unwrap())?.unwrap();
        assert!(
            crate::ActivityItem::find_by_user_and_source(
                tx.conn(),
                1,
                "AgentApproval",
                approval.id
            )?
            .is_some()
        );
        let mut approval = approval;
        let manager = crate::User::find(tx.conn(), 1)?;
        assert!(!approval.cancel_by_agent(tx)?.is_empty());
        assert!(approval.decide(tx, "denied", &manager, None)?.is_empty());
        assert_eq!(tasks::state(tx.conn(), TASK)?.attempt, 2);
        assert_eq!(
            reports::submit(tx, TASK, 1, KEY, &report)?.report_id,
            accepted.report_id
        );
        let mut report = report;
        report.body.push_str(" changed");
        assert!(matches!(
            reports::submit(tx, TASK, 1, KEY, &report),
            Err(Error::Swarm(SwarmError::Conflict))
        ));
        Ok(())
    })
    .unwrap();
}

#[test]
fn tag_auto_assignment_fences_the_worker_in_its_owner_write() {
    let (_dir, db) = fixture();
    let claim = db
        .write_durable_blocking(|tx| leases::claim(tx, ROOM, 2, KEY))
        .unwrap()
        .unwrap();
    let fence = wire_claim(&db, claim)["fence"].as_str().unwrap().to_owned();
    db.write_blocking(|tx| {
        crate::BoardTagAssignment::create_from_form(tx, ROOM, "review".into(), Some(1), 1)?;
        let mut thread = crate::ChannelThread::find(tx.conn(), TASK)?;
        thread.update_metadata(tx, None, None, Some(&["review".into()]))?;
        Ok(())
    })
    .unwrap();
    db.read_blocking(|conn| {
        let thread = crate::ChannelThread::find(conn, TASK)?;
        assert_eq!(thread.work_owner_id, Some(1));
        let reason: String = conn.query_row(
            "SELECT end_reason FROM swarm_leases WHERE task_id=?",
            [TASK],
            |r| r.get(0),
        )?;
        assert_eq!(reason, "authority_lost");
        Ok(())
    })
    .unwrap();
    assert!(matches!(
        db.write_durable_blocking(move |tx| leases::release(tx, TASK, 2, &fence, KEY)),
        Err(Error::Swarm(SwarmError::LeaseLost))
    ));
}

#[test]
fn full_sync_is_scoped_to_the_main_commit_including_error_and_panic() {
    fn synchronous(conn: &crate::Connection) -> i64 {
        conn.pragma_query_value(None, "synchronous", |r| r.get(0))
            .unwrap()
    }

    let (_dir, db) = fixture();
    db.write_durable_blocking(|tx| {
        assert_eq!(synchronous(tx.conn()), 2);
        tx.after_commit(|tx| {
            assert!(tx.conn().is_autocommit());
            assert_eq!(synchronous(tx.conn()), 1);
            Ok(())
        });
        Ok(())
    })
    .unwrap();
    let rejected = db.write_durable_blocking::<(), _>(|tx| {
        assert_eq!(synchronous(tx.conn()), 2);
        Err(Error::Other("expected test error".into()))
    });
    assert!(matches!(rejected, Err(Error::Other(_))));
    db.configure_writer_blocking(|conn, _| {
        assert_eq!(synchronous(conn), 1);
        assert!(conn.is_autocommit());
        Ok(())
    })
    .unwrap();

    // Local Cranelift cannot unwind. CI's LLVM nextest configuration exercises the panic.
    if cfg!(panic = "unwind") {
        let interrupted = db.write_durable_blocking::<(), _>(|tx| {
            assert_eq!(synchronous(tx.conn()), 2);
            tx.conn()
                .execute("UPDATE swarm_boards SET enabled=0 WHERE room_id=?", [ROOM])?;
            panic!("expected durable-writer test panic")
        });
        assert!(matches!(interrupted, Err(Error::WriterGone)));
        db.configure_writer_blocking(|conn, _| {
            assert_eq!(synchronous(conn), 1);
            assert!(conn.is_autocommit());
            assert!(boards::is_enabled(conn, ROOM)?);
            Ok(())
        })
        .unwrap();
    }
}

#[test]
fn a_rolled_back_claim_cannot_cross_the_serialization_boundary() {
    let (_dir, db) = fixture();
    let uncommitted = db
        .write_durable_blocking(|tx| {
            let mut value = None;
            let rejected = tx.savepoint::<()>(|tx| {
                value = leases::claim(tx, ROOM, 1, KEY)?;
                Err(Error::Other("undo this claim".into()))
            });
            assert!(matches!(rejected, Err(Error::Other(_))));
            Ok(value.unwrap())
        })
        .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    assert!(
        runtime
            .block_on(ExposureLog::commit_batch(
                &db,
                1,
                ExposureSource::Claim,
                uncommitted
            ))
            .is_err()
    );
    db.read_blocking(|conn| {
        for table in ["swarm_leases", "agent_exposures"] {
            assert_eq!(
                conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))?,
                0
            );
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn revoking_and_restoring_a_required_read_grant_fences_the_prior_claim() {
    let (_dir, db) = fixture();
    let grant_id = db
        .write_blocking(|tx| {
            let grant = crate::AgentGrant::create(
                tx,
                crate::NewGrant {
                    agent_id: 1,
                    room_id: Some(ROOM),
                    capability: "read_messages".into(),
                    granted_by_id: 1,
                    ..Default::default()
                },
            )?;
            Ok(grant.id)
        })
        .unwrap();
    let first = db
        .write_durable_blocking(|tx| leases::claim(tx, ROOM, 1, KEY))
        .unwrap()
        .unwrap();
    let fence = wire_claim(&db, first)["fence"].as_str().unwrap().to_owned();
    db.write_blocking(move |tx| {
        let mut grant = crate::AgentGrant::find(tx.conn(), grant_id)?.unwrap();
        grant.revoke(tx)?;
        grant.update(
            tx,
            crate::GrantChanges {
                revoked_at: Some(None),
                ..Default::default()
            },
        )?;
        assert!(boards::authorize_worker(tx.conn(), ROOM, 1).is_ok());
        Ok(())
    })
    .unwrap();
    assert!(matches!(
        db.write_durable_blocking(move |tx| leases::renew(tx, TASK, 1, &fence, KEY)),
        Err(Error::Swarm(SwarmError::LeaseLost))
    ));
    let second = db
        .write_durable_blocking(|tx| leases::claim(tx, ROOM, 1, KEY))
        .unwrap()
        .unwrap();
    assert_eq!(wire_claim(&db, second)["generation"], 2);
}

#[test]
fn idle_expiry_uses_current_indexes_at_every_history_size() {
    let (_dir, db) = fixture();
    db.write_durable_blocking(|tx| {
        let conn = tx.conn();
        let now = now_ms(tx.now());
        let steps = |sql: &str| -> crate::Result<i32> {
            let mut stmt = conn.prepare(sql)?;
            assert!(!stmt.exists(params![now, 200])?);
            Ok(stmt.get_status(rusqlite::StatementStatus::VmStep))
        };
        let baseline = (steps(leases::DUE_TASKS)?, steps(leases::DUE_LEASES)?);
        assert!(leases::due_expiry(conn, now)?.is_empty());
        for (first, last) in [(2, 1_001), (1_002, 10_001)] {
            conn.execute(
                "WITH RECURSIVE history(n) AS (SELECT ?1 UNION ALL SELECT n+1 FROM history WHERE n<?2)
                 INSERT INTO swarm_task_attempts(task_id,attempt,opened_ms,deadline_ms,request_item_id,reason)
                 SELECT t.thread_id,n,1,2,t.request_item_id,'reopen' FROM history,swarm_tasks t WHERE t.thread_id=?3",
                params![first, last, TASK],
            )?;
            assert_eq!((steps(leases::DUE_TASKS)?, steps(leases::DUE_LEASES)?), baseline);
        }
        for (sql, index) in [
            (leases::DUE_TASKS, "index_swarm_tasks_deadline"),
            (leases::DUE_LEASES, "index_swarm_leases_expiry"),
        ] {
            let plan = crate::sql::query_all(conn, &format!("EXPLAIN QUERY PLAN {sql}"), params![now, 200], |row| row.get::<_, String>(3))?;
            assert!(plan.iter().any(|line| line.contains("SEARCH") && line.contains(index)), "{plan:?}");
        }
        Ok(())
    }).unwrap();
}

#[tokio::test]
async fn concurrent_exposures_share_a_durable_commit_and_isolate_a_denied_admission() {
    let (_dir, db) = tokio::task::spawn_blocking(fixture).await.unwrap();
    let request = |agent, suffix: &'static str, include_denied| {
        let entry = |room, thread, source_id: String| Disclosure {
            room_id: room,
            thread_id: thread,
            source_kind: ItemSource::Message,
            source_id,
            body: suffix.into(),
        };
        let mut disclosures = vec![entry(ROOM, Some(TASK), suffix.into())];
        if include_denied {
            disclosures.push(entry(9999, None, format!("{suffix}-denied")));
        }
        ExposureLog::commit_batch(
            &db,
            agent,
            ExposureSource::Read,
            Exposed::new(suffix, disclosures),
        )
    };
    let before = db.write_generation();
    let (first, denied, last) = tokio::join!(
        request(1, "one", false),
        request(1, "two", true),
        request(2, "three", false)
    );
    assert_eq!(serde_json::to_value(first.unwrap()).unwrap(), "one");
    assert!(matches!(denied, Err(Error::Swarm(SwarmError::Forbidden))));
    assert_eq!(serde_json::to_value(last.unwrap()).unwrap(), "three");
    assert_eq!(db.write_generation() - before, 2, "one writer transaction");
    db.read(|conn| {
        let items = crate::sql::query_all(conn,
            "SELECT i.source_id FROM agent_exposures e JOIN swarm_items i ON i.id=e.source_id ORDER BY e.agent_id",
            [], |r| r.get::<_, String>(0))?;
        assert_eq!(items, ["one", "three"]);
        assert!(!crate::sql::exists(conn, "SELECT 1 FROM swarm_items WHERE source_id='two'", [])?);
        Ok(())
    }).await.unwrap();

    db.write(|tx| {
        tx.conn().execute_batch(
            "CREATE TRIGGER abort_admission BEFORE INSERT ON agent_exposures WHEN NEW.agent_id=2
             BEGIN SELECT RAISE(ABORT, 'simulated exposure storage failure'); END;",
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let (first, failed) = tokio::join!(
        request(1, "rolled back", false),
        request(2, "failed", false)
    );
    assert!(first.is_err());
    assert!(failed.is_err());
    db.read(|conn| {
        let count: i64 =
            conn.query_row("SELECT count(*) FROM agent_exposures", [], |row| row.get(0))?;
        assert_eq!(
            count, 2,
            "shared write failure rolled back the prior admission"
        );
        Ok(())
    })
    .await
    .unwrap();
}

fn managed_post(tx: &mut crate::Tx<'_>, id: i64) -> crate::Result<()> {
    tx.conn().execute(
        "INSERT INTO channel_threads(id,room_id,creator_id,name,work_status,last_activity_at,created_at,updated_at)
         VALUES (?1,?2,1,'Work','planned',?3,?3,?3)",
        params![id, ROOM, tx.now()],
    )?;
    tasks::create(tx, id, 1, None, None)
}

#[test]
fn dependency_replacement_accepts_a_diamond_and_rolls_back_a_three_node_cycle() {
    use super::dependencies::replace;
    let (_dir, db) = fixture();
    db.write_durable_blocking(|tx| {
        for id in 101..=104 {
            managed_post(tx, id)?;
        }
        replace(tx, TASK, 1, &[101, 102])?;
        replace(tx, 101, 1, &[103])?;
        replace(tx, 102, 1, &[103])?;
        replace(tx, 103, 1, &[104])?;
        Ok(())
    })
    .unwrap();

    let error = db
        .write_durable_blocking(|tx| replace(tx, 103, 1, &[104, TASK]))
        .unwrap_err();
    assert!(
        matches!(error, Error::Swarm(SwarmError::Cycle(path)) if path == [103, TASK, 101, 103])
    );
    db.read_blocking(|conn| {
        let task = tasks::detail(conn, 103, i64::MAX / 1000)?.unwrap().task;
        assert_eq!(task.blocked_by.len(), 1);
        assert_eq!(task.blocked_by[0].thread_id, 104);
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM swarm_task_events WHERE task_id=103 AND kind='edges'",
                [],
                |r| r.get::<_, i64>(0),
            )?,
            1
        );
        Ok(())
    })
    .unwrap();
}

#[test]
fn dependency_insert_trigger_bounds_traversal_and_both_degrees() {
    let (_dir, db) = fixture();
    db.write_durable_blocking(|tx| {
        for id in (1000..=1512).chain(2000..=2130) {
            managed_post(tx, id)?;
        }
        let edge = |task, requires| {
            tx.conn().execute(
                "INSERT INTO swarm_dependencies VALUES (?,?,?,1,0)",
                params![ROOM, task, requires],
            )
        };
        let rejected = |result: rusqlite::Result<usize>| {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("Dependency rejected"),
                "the guard trigger must reject the edge"
            );
        };
        for id in 1000..1512 {
            edge(id, id + 1)?;
        }
        rejected(edge(TASK, 1000));
        edge(TASK, 1001)?;
        for id in 2000..2063 {
            edge(TASK, id)?;
        }
        rejected(edge(TASK, 2063));
        for id in 2001..=2127 {
            edge(id, 2000)?;
        }
        rejected(edge(2128, 2000));
        Ok(())
    })
    .unwrap();
}

#[test]
fn only_done_settlement_unblocks_a_dependant_and_reopen_fences_it() {
    use super::dependencies::replace;
    let (_dir, db) = fixture();
    db.write_durable_blocking(|tx| {
        managed_post(tx, 101)?;
        replace(tx, 101, 1, &[TASK])
    })
    .unwrap();

    for (kind, expected) in [
        (ReportKind::Infeasible, "blocked"),
        (ReportKind::Done, "planned"),
    ] {
        let claim = db
            .write_durable_blocking(|tx| leases::claim(tx, ROOM, 1, KEY))
            .unwrap()
            .unwrap();
        let claim = wire_claim(&db, claim);
        assert_eq!(claim["task_id"], TASK);
        let fence = claim["fence"].as_str().unwrap().to_owned();

        db.write_durable_blocking(move |tx| {
            let report = ReportSubmission {
                fence,
                kind,
                body: "Result".into(),
                evidence: (kind == ReportKind::Infeasible).then(|| Evidence {
                    obstacle: "Input unavailable".into(),
                    attempted: "Read the brief".into(),
                    alternatives: "Ask the manager".into(),
                }),
                idempotency_key: kind.as_str().into(),
            };
            reports::submit(tx, TASK, 1, KEY, &report)?;
            let task = tasks::state(tx.conn(), TASK)?;
            if let Some(id) = task.approval_id {
                let manager = crate::User::find(tx.conn(), 1)?;
                let mut approval = crate::AgentApproval::find(tx.conn(), id)?.unwrap();
                assert!(approval.decide(tx, "approved", &manager, None)?.is_empty());
            }
            assert_eq!(
                tasks::state(tx.conn(), TASK)?.phase,
                super::domain::Phase::Closed
            );
            assert_eq!(
                crate::ChannelThread::find(tx.conn(), 101)?
                    .work_status
                    .as_deref(),
                Some(expected)
            );
            assert_eq!(
                leases::readiness(tx.conn(), ROOM, 2, now_ms(tx.now()))?.1,
                kind == ReportKind::Done
            );
            if kind == ReportKind::Infeasible {
                tasks::reopen(tx, TASK, 1, task.attempt, None)?;
            }
            Ok(())
        })
        .unwrap();
    }

    let claim = db
        .write_durable_blocking(|tx| leases::claim(tx, ROOM, 2, KEY))
        .unwrap()
        .unwrap();
    let claim = wire_claim(&db, claim);
    assert_eq!(claim["task_id"], 101);
    let fence = claim["fence"].as_str().unwrap().to_owned();
    db.write_durable_blocking(move |tx| {
        tasks::reopen(tx, TASK, 1, 2, None)?;
        assert!(matches!(
            leases::renew(tx, 101, 2, &fence, KEY),
            Err(Error::Swarm(SwarmError::LeaseLost))
        ));
        assert_eq!(
            crate::ChannelThread::find(tx.conn(), 101)?
                .work_status
                .as_deref(),
            Some("blocked")
        );
        assert_eq!(
            tx.conn().query_row(
                "SELECT end_reason FROM swarm_leases WHERE task_id=101",
                [],
                |row| row.get::<_, String>(0),
            )?,
            "authority_lost"
        );
        Ok(())
    })
    .unwrap();
}
