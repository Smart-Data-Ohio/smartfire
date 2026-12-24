use super::super::client::tests::fake;
use super::super::jobs::tests::{run, setup, start};
use super::super::{client::Client, jobs::perform_import, runner::Runner};
use super::*;
use crate::integrations::test_support::Route;
use campfire_app::integrations::slack::runner::Operation;
use campfire_app::integrations::slack::runner::Progress;
use campfire_app::integrations::slack::runner::Store;
use campfire_app::integrations::slack::runner::array;
use campfire_app::integrations::slack::users;
use campfire_app::integrations::slack::writer;
use campfire_db::Database;
use campfire_db::Room;
use campfire_db::Timestamp;
use campfire_db::models::slack_import::SlackImport;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[tokio::test]
async fn slack_ordering_missing_authors_append_after_rails_mapping_order() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../../../../vectors/slack/ordering.json"
    ))
    .unwrap();
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    let run = run(&db, id).await;
    db.write(move |tx| {
        for (key, name) in oracle["keys"]
            .as_array()
            .unwrap()
            .iter()
            .zip(oracle["names"].as_array().unwrap())
            .rev()
        {
            let user = campfire_db::User::create(
                tx,
                campfire_db::NewUser {
                    name: name.as_str().unwrap().into(),
                    ..Default::default()
                },
            )?;
            users::record(
                tx,
                &run,
                "user",
                key.as_str().unwrap(),
                "User",
                user.id,
                true,
            )?;
        }
        let mut progress = Progress::new(run);
        progress.state["convo"] = json!({"id":"GMAPPED","member_ids":oracle["missing_ids"]});
        let mapped = convo_users(tx, &progress)?;
        assert_eq!(
            json!(mapped.keys().collect::<Vec<_>>()),
            oracle["ensured_keys"]
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn slack_ordering_finishing_keeps_written_then_record_order_50_times() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../../../../vectors/slack/ordering.json"
    ))
    .unwrap();
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    let run = run(&db, id).await;
    db.write(move |tx| {
        tx.conn().execute_batch("CREATE TABLE finish_order (room_id INTEGER); CREATE TRIGGER record_finish_order AFTER UPDATE OF updated_at ON rooms BEGIN INSERT INTO finish_order VALUES (NEW.id); END;")?;
        let mut room_ids = Vec::new();
        // The Rails oracle inserted conversation mappings in this order.
        for conversation in ["GDIRECT", "GMAPPED", "CALIAS"] {
            let room = Room::create(tx, campfire_db::RoomType::Closed, Some(conversation), 1)?;
            users::record(tx, &run, "conversation", conversation, "Room", room.id, true)?;
            tx.conn().execute("INSERT INTO messages(room_id,creator_id,client_message_id,created_at,updated_at) VALUES(?,1,?,?,?)", params![room.id,conversation,tx.now(),tx.now()])?;
            let message_id = tx.conn().last_insert_rowid();
            users::record(tx, &run, "message", &format!("{conversation}:1"), "Message", message_id, true)?;
            room_ids.push((room.id, conversation));
        }
        let mut progress = Progress::new(run);
        progress.state["written_conversation_ids"] = oracle["written_ids"].clone();
        let mut mismatches = 0;
        for _ in 0..50 {
            tx.conn().execute("DELETE FROM finish_order", [])?;
            finish_rooms(tx, &progress)?;
            let mut stmt = tx.conn().prepare("SELECT room_id FROM finish_order ORDER BY rowid")?;
            let ids = stmt.query_map([], |r| r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let finished: Vec<_> = ids.iter().map(|id| room_ids.iter().find(|r| r.0 == *id).unwrap().1).collect();
            mismatches += usize::from(json!(finished) != oracle["finished_ids"]);
        }
        println!("Slack finishing-order probe: 50 repetitions; {mismatches} order mismatches");
        assert_eq!(mismatches, 0);
        Ok(())
    }).await.unwrap();
}

pub(crate) fn routes(personal: bool) -> Vec<Route> {
    let route = |path: &str, body: &str| {
        Route::new("GET", "slack.com", path, 200).body(body.as_bytes().to_vec())
    };
    let mut routes = vec![
        route(
            "/api/users.list?limit=200",
            include_str!("../fixtures/users.json"),
        ),
        if personal {
            route(
                "/api/conversations.list?types=im%2Cmpim%2Cprivate_channel&exclude_archived=false&limit=200",
                include_str!("../fixtures/conversations_personal.json"),
            )
        } else {
            route(
                "/api/conversations.list?types=public_channel%2Cprivate_channel&exclude_archived=false&limit=200",
                include_str!("../fixtures/conversations_workspace.json"),
            )
        },
    ];
    for (id, members, history) in [
        (
            "CARCH",
            include_str!("../fixtures/members_CARCH.json"),
            include_str!("../fixtures/history_CARCH.json"),
        ),
        (
            "CCHAN",
            include_str!("../fixtures/members_CCHAN.json"),
            include_str!("../fixtures/history_CCHAN_p1.json"),
        ),
        (
            "CPRIV",
            include_str!("../fixtures/members_CPRIV.json"),
            include_str!("../fixtures/history_CPRIV.json"),
        ),
        (
            "DIM",
            include_str!("../fixtures/members_DIM.json"),
            include_str!("../fixtures/history_DIM.json"),
        ),
        (
            "GMPIM",
            include_str!("../fixtures/members_GMPIM.json"),
            include_str!("../fixtures/history_GMPIM.json"),
        ),
    ] {
        routes.push(route(
            &format!("/api/conversations.members?channel={id}&limit=1000"),
            members,
        ));
        routes.push(route(
            &format!("/api/conversations.history?channel={id}&limit=200"),
            history,
        ));
    }
    routes.push(route(
        "/api/conversations.history?channel=CCHAN&cursor=cchan-page-2&limit=200",
        include_str!("../fixtures/history_CCHAN_p2.json"),
    ));
    routes.push(route(
        "/api/conversations.replies?channel=CCHAN&ts=1700000002.000002&limit=200",
        include_str!("../fixtures/replies_CCHAN_parent.json"),
    ));
    routes.push(route(
        "/api/conversations.replies?channel=GMPIM&ts=1700000050.000050&limit=200",
        include_str!("../fixtures/replies_GMPIM_parent.json"),
    ));
    routes
}
pub(crate) async fn import(
    db: &Database,
    crypto: std::sync::Arc<rails_compat::ar_encryption::ArEncryption>,
    id: i64,
    network: crate::net::Network,
) -> SlackImport {
    for _ in 0..100 {
        let store_db = db.clone();
        let network = network.clone();
        perform_import(
            db.clone(),
            crypto.clone(),
            id,
            move |run, lease, token| async move {
                Runner::new(
                    SqlStore {
                        db: store_db,
                        lease: Some(lease),
                        allowed_domains: ["example.com".into()].into(),
                    },
                    Client::with_network(token, None, false, network),
                    run,
                )
                .with_budget(Duration::ZERO)
                .step()
                .await
            },
        )
        .await
        .unwrap();
        let row = run(db, id).await;
        if row.status != "running" && row.status != "queued" {
            assert_eq!(row.status, "completed", "{}", row.error.unwrap_or_default());
            return row;
        }
    }
    panic!("fixture import did not finish");
}
#[tokio::test]
async fn slack_import_records_folded_email_collisions_without_creating_users() {
    use campfire_db::User;
    use campfire_db::user::email_addresses::{Confirmation, EmailAddress};

    for (stored, incoming, secondary) in [
        ("strasse@slack.example", "straße@slack.example", true),
        ("Équipe@example.com", "équipe@example.com", false),
    ] {
        let (db, crypto, _dir) = setup().await;
        let id = start(&db).await;
        db.write(move |tx| {
            if secondary {
                let user = User::find(tx.conn(), 1)?;
                assert_eq!(
                    EmailAddress::confirm(tx, &user, stored)?,
                    Confirmation::Added
                );
            } else {
                tx.conn()
                    .execute("UPDATE users SET email_address = ? WHERE id = 1", [stored])?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let before = db.read(User::count).await.unwrap();
        let (_server, network) = fake(vec![
            Route::new("GET", "slack.com", "/api/users.list?limit=200", 200).body(
                json!({"ok":true,"members":[{"id":"UCOLLISION","profile":{"email":incoming}}]})
                    .to_string()
                    .into_bytes(),
            ),
        ])
        .await;
        let store_db = db.clone();
        perform_import(db.clone(), crypto, id, |run, lease, token| async move {
            Runner::new(
                SqlStore {
                    db: store_db,
                    lease: Some(lease),
                    allowed_domains: HashSet::new(),
                },
                Client::with_network(token, None, false, network),
                run,
            )
            .with_budget(Duration::ZERO)
            .step()
            .await
        })
        .await
        .unwrap();

        let row = run(&db, id).await;
        assert_eq!(row.status, "failed", "{incoming}");
        let error = row.error.unwrap();
        assert!(error.contains("email address is already in use"), "{error}");
        assert_eq!(db.read(User::count).await.unwrap(), before);
        assert_eq!(
            db.read(move |conn| users::mapped_id(
                conn,
                row.slack_workspace_id,
                "user",
                "UCOLLISION"
            ))
            .await
            .unwrap(),
            None
        );
    }
}

#[tokio::test]
async fn slack_sql_store_full_workspace_import_persists_pages_and_finishes_all_rooms() {
    let (db, crypto, _dir) = setup().await;
    let id = start(&db).await;
    db.write(|tx| {
        tx.conn()
            .execute("UPDATE slack_connections SET slack_user_id='UADMIN'", [])?;
        Ok(())
    })
    .await
    .unwrap();
    let (server, network) = fake(routes(false)).await;
    let row = import(&db, crypto, id, network).await;
    assert_eq!(row.state["phase"], "done");
    assert!(row.state.get("step_lease_token").is_none());
    assert_eq!(row.stats["counts"]["rooms_created"], 3);
    assert!(
        array(&row.stats["conversations"])
            .iter()
            .all(|c| c["done"] == true)
    );
    assert_eq!(row.stats["api_calls"], server.received().len());
    db.read(|c|{
        let rooms=Room::all(c)?;assert_eq!(rooms.len(),3);
        for room in rooms{
            let last:Timestamp=c.query_row("SELECT MAX(created_at) FROM messages WHERE room_id=?",[room.id],|r|r.get(0))?;
            assert_eq!(room.updated_at,last);
            let unread:i64=c.query_row("SELECT count(*) FROM memberships WHERE room_id=? AND (unread_at IS NOT NULL OR last_read_message_id IS NULL)",[room.id],|r|r.get(0))?;assert_eq!(unread,0);
        }
        assert_eq!(c.query_row("SELECT count(*) FROM activity_items",[],|r|r.get::<_,i64>(0))?,0);
        assert_eq!(c.query_row("SELECT count(*) FROM channel_threads",[],|r|r.get::<_,i64>(0))?,1);
        Ok(())
    }).await.unwrap();
}
#[tokio::test]
async fn slack_sql_store_dry_run_collects_samples_without_domain_rows_or_reply_fetches() {
    let (db, crypto, _dir) = setup().await;
    let id = start(&db).await;
    db.write(move |tx| {
        tx.conn()
            .execute("UPDATE slack_imports SET mode='dry_run' WHERE id=?", [id])?;
        Ok(())
    })
    .await
    .unwrap();
    let (server, network) = fake(routes(false)).await;
    let row = import(&db, crypto, id, network).await;
    assert!(array(&row.stats["samples"]).len() <= 20);
    assert!(!array(&row.stats["samples"]).is_empty());
    let latest = |id: &str| {
        array(&row.stats["conversations"])
            .iter()
            .find(|c| c["id"] == id)
            .map(|c| c["latest"].clone())
    };
    assert_eq!(latest("CCHAN"), Some(json!("1700000011.000011")));
    assert_eq!(latest("CARCH"), Some(json!("1700000020.000020")));
    let dated = array(&row.stats["conversations"])
        .iter()
        .all(|c| c["dated"] == true);
    assert!(dated, "a dry run marks every channel it scans as dated");
    assert!(
        !server
            .received()
            .iter()
            .any(|r| r.target.starts_with("/api/conversations.replies"))
    );
    db.read(|c| {
        for table in [
            "rooms",
            "messages",
            "slack_import_records",
            "channel_threads",
        ] {
            assert_eq!(
                c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))?,
                0
            );
        }
        assert_eq!(
            c.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0))?,
            1
        );
        Ok(())
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn slack_sql_store_rejects_cancelled_or_replaced_lease_before_domain_writes() {
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    let lease = db
        .write(move |tx| {
            SlackImport::claim_running(tx, id)?;
            Ok(SlackImport::acquire_step_lease(
                tx,
                id,
                campfire_db::models::slack_import::StepStatus::Running,
            )?
            .unwrap())
        })
        .await
        .unwrap();
    let row = run(&db, id).await;
    let p = Progress::new(row);
    let wrong = SqlStore {
        db: db.clone(),
        lease: Some("wrong owner".into()),
        allowed_domains: HashSet::new(),
    };
    assert!(
        wrong
            .commit(
                p.clone(),
                Operation::Users(json!([{"id":"UWRITE","is_bot":true}]))
            )
            .await
            .unwrap()
            .is_none()
    );
    db.write(move |tx| SlackImport::cancel(tx, id))
        .await
        .unwrap();
    let store = SqlStore {
        db: db.clone(),
        lease: Some(lease),
        allowed_domains: HashSet::new(),
    };
    assert!(
        store
            .commit(p, Operation::Users(json!([{"id":"UWRITE","is_bot":true}])))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        db.read(|c| Ok(
            c.query_row("SELECT count(*) FROM slack_import_records", [], |r| r
                .get::<_, i64>(0))?
        ))
        .await
        .unwrap(),
        0
    );
}
#[tokio::test]
async fn slack_sql_store_stops_before_domain_writes_once_the_owner_is_not_an_administrator() {
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    let lease = db
        .write(move |tx| {
            SlackImport::claim_running(tx, id)?;
            let status = campfire_db::models::slack_import::StepStatus::Running;
            Ok(SlackImport::acquire_step_lease(tx, id, status)?.unwrap())
        })
        .await
        .unwrap();
    let progress = Progress::new(run(&db, id).await);
    let store = SqlStore {
        db: db.clone(),
        lease: Some(lease),
        allowed_domains: HashSet::new(),
    };
    let page = |id: &str| Operation::Users(json!([{"id":id,"is_bot":true}]));
    let progress = store.commit(progress, page("UFIRST")).await.unwrap();
    db.write(|tx| {
        Ok(tx
            .conn()
            .execute("UPDATE users SET role=0 WHERE id=1", [])?)
    })
    .await
    .unwrap();
    let stopped = store.commit(progress.unwrap(), page("USECOND")).await;
    assert!(stopped.unwrap().is_none());
    let stopped = run(&db, id).await;
    assert_eq!(stopped.status, "cancelled");
    assert!(stopped.undo_eligible());
    let imported: Vec<String> = db
        .read(|c| {
            Ok(c.prepare("SELECT slack_key FROM slack_import_records")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    assert_eq!(imported, ["UFIRST"]);
}

async fn selected_run(db: &Database, options: Value) -> i64 {
    let id = start(db).await;
    db.write(move |tx| {
        tx.conn()
            .execute("UPDATE slack_connections SET slack_user_id='UADMIN'", [])?;
        tx.conn().execute(
            "UPDATE slack_imports SET options=? WHERE id=?",
            params![options.to_string(), id],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    id
}
fn window_routes(oldest: Option<&str>, latest: Option<&str>) -> Vec<Route> {
    let mut result = routes(false);
    result.retain(|route| {
        !route
            .path
            .starts_with("/api/conversations.history?channel=CCHAN")
    });
    for (cursor, next, ts, text) in [
        (None, Some("page-2"), "1719792000.000001", "summer 2024"),
        (
            Some("page-2"),
            Some("page-3"),
            "1685577600.000002",
            "summer 2023",
        ),
        (Some("page-3"), None, "1640995200.000003", "new year 2022"),
    ] {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("channel", "CCHAN");
        if let Some(oldest) = oldest {
            query.append_pair("oldest", oldest);
        }
        if let Some(latest) = latest {
            query.append_pair("latest", latest);
        }
        if let Some(cursor) = cursor {
            query.append_pair("cursor", cursor);
        }
        query.append_pair("limit", "200");
        result.push(Route::new("GET","slack.com",&format!("/api/conversations.history?{}",query.finish()),200).body(json!({"ok":true,"messages":[{"type":"message","user":"U001","ts":ts,"text":text}],"has_more":next.is_some(),"response_metadata":{"next_cursor":next.unwrap_or("")}}).to_string()));
    }
    result
}
fn middle_window() -> Value {
    json!({"conversation_ids":["CCHAN"],"oldest":"2023-05-01T00:00:00Z","latest":"2023-07-01T00:00:00Z"})
}
#[tokio::test]
async fn slack_history_windows_full_catchup_finish_earlier_room_and_keep_forward_unread_pointers() {
    let (db, crypto, _dir) = setup().await;
    let bounded = selected_run(&db, middle_window()).await;
    let (_server, network) = fake(window_routes(
        Some("1682899200.000000"),
        Some("1688169600.000000"),
    ))
    .await;
    let first = import(&db, crypto.clone(), bounded, network).await;
    assert_eq!(first.stats["counts"]["messages"], 1);
    let (room, newer_member, unread_member, newer) = db
        .write(move |tx| {
            let room = users::mapped_id(tx.conn(), 1, "conversation", "CCHAN")?.unwrap();
            let mut members = Room::find(tx.conn(), room)?.memberships(tx.conn())?;
            members.sort_by_key(|m| m.id);
            let newer = campfire_db::Message::create_imported(
                tx,
                campfire_db::NewMessage {
                    room_id: room,
                    creator_id: 1,
                    markdown_source: Some("newer live chat".into()),
                    ..Default::default()
                },
                tx.now(),
                None,
            )?;
            tx.conn().execute(
                "UPDATE memberships SET last_read_message_id=? WHERE id=?",
                params![newer.id, members[0].id],
            )?;
            tx.conn().execute(
                "UPDATE memberships SET unread_at=? WHERE id=?",
                params![tx.now(), members[1].id],
            )?;
            Ok((room, members[0].id, members[1].id, newer.id))
        })
        .await
        .unwrap();
    let full = selected_run(&db, json!({"conversation_ids":["CCHAN"]})).await;
    let (server, network) = fake(window_routes(None, None)).await;
    let second = import(&db, crypto.clone(), full, network).await;
    assert_eq!(second.stats["counts"]["messages"], 2);
    assert_eq!(
        server
            .received()
            .iter()
            .filter(|request| request.target.starts_with("/api/conversations.history"))
            .count(),
        3
    );
    db.read(move |conn| {
        assert_eq!(
            Room::find(conn, room)?.updated_at,
            writer::slack_time("1719792000.000001")?
        );
        let newest = users::mapped_id(conn, 1, "message", "CCHAN:1719792000.000001")?.unwrap();
        for member in Room::find(conn, room)?.memberships(conn)? {
            if member.id == newer_member {
                assert_eq!(member.last_read_message_id, Some(newer));
            } else if member.id == unread_member {
                assert!(member.unread_at.is_some());
                assert_ne!(member.last_read_message_id, Some(newest));
            } else {
                assert_eq!(member.last_read_message_id, Some(newest));
                assert!(member.unread_at.is_none());
            }
        }
        Ok(())
    })
    .await
    .unwrap();
    let catchup = selected_run(&db, json!({"conversation_ids":["CCHAN"]})).await;
    let (_server, network) = fake(window_routes(Some("1717200000.000001"), None)).await;
    let third = import(&db, crypto.clone(), catchup, network).await;
    assert_eq!(third.stats["counts"]["messages"], 0);
    let scanned_from = |row: &SlackImport| {
        array(&row.stats["conversations"])
            .iter()
            .find(|c| c["id"] == "CCHAN")
            .map(|c| c["scanned_from"].as_f64())
    };
    assert_eq!(
        scanned_from(&first),
        Some(None),
        "imports keep their recorded rows"
    );
    // A dry run after the full import reads only from the catch-up start, and says so.
    let dry = selected_run(&db, json!({"conversation_ids":["CCHAN"]})).await;
    db.write(move |tx| {
        tx.conn()
            .execute("UPDATE slack_imports SET mode='dry_run' WHERE id=?", [dry])?;
        Ok(())
    })
    .await
    .unwrap();
    let (_server, network) = fake(window_routes(Some("1717200000.000001"), None)).await;
    let checked = import(&db, crypto, dry, network).await;
    assert_eq!(scanned_from(&checked), Some(Some(1717200000.000001)));
}
#[tokio::test]
async fn slack_catchup_coverage_is_invalidated_by_undoing_an_earlier_bounded_run() {
    let (db, crypto, _dir) = setup().await;
    let bounded = selected_run(&db, middle_window()).await;
    let (_server, network) = fake(window_routes(
        Some("1682899200.000000"),
        Some("1688169600.000000"),
    ))
    .await;
    import(&db, crypto.clone(), bounded, network).await;
    let full = selected_run(&db, json!({"conversation_ids":["CCHAN"]})).await;
    let (_server, network) = fake(window_routes(None, None)).await;
    import(&db, crypto.clone(), full, network).await;
    db.write(move |tx| {
        tx.conn().execute("UPDATE slack_imports SET started_at=?,status='undoing',state='{\"phase\":\"undo\"}',finished_at=NULL WHERE id=?",params![tx.now().ago(jiff::SignedDuration::from_secs(120)),bounded])?;
        tx.conn().execute("UPDATE slack_imports SET finished_at=? WHERE id=?",params![tx.now().ago(jiff::SignedDuration::from_secs(60)),full])?;Ok(())
    }).await.unwrap();
    for _ in 0..50 {
        let work_db = db.clone();
        super::super::jobs::perform_undo(db.clone(), bounded, move |_, lease| async move {
            super::super::undoer::Undoer {
                db: work_db,
                id: bounded,
                lease,
            }
            .step()
            .await
        })
        .await
        .unwrap();
        if run(&db, bounded).await.status == "undone" {
            break;
        }
    }
    assert_eq!(run(&db, bounded).await.status, "undone");
    let again = selected_run(&db, json!({"conversation_ids":["CCHAN"]})).await;
    let (server, network) = fake(window_routes(None, None)).await;
    let row = import(&db, crypto, again, network).await;
    assert_eq!(row.stats["counts"]["messages"], 1);
    assert!(
        server
            .received()
            .iter()
            .filter(|request| request.target.starts_with("/api/conversations.history"))
            .all(|request| !request.target.contains("oldest="))
    );
}
#[tokio::test]
async fn slack_catchup_new_message_late_reply_and_deleted_mapped_thread_match_rails() {
    for deleted in [false, true] {
        let (db, crypto, _dir) = setup().await;
        let first = selected_run(&db, json!({"conversation_ids":["CCHAN"]})).await;
        let (_server, network) = fake(routes(false)).await;
        import(&db, crypto.clone(), first, network).await;
        let thread = db
            .read(|conn| users::mapped_id(conn, 1, "thread", "CCHAN:1700000002.000002"))
            .await
            .unwrap()
            .unwrap();
        if deleted {
            db.write(move |tx| {
                campfire_db::ChannelThread::find(tx.conn(), thread)?.destroy_imported(tx)
            })
            .await
            .unwrap();
        }
        let mut responses = routes(false);
        responses.retain(|route| {
            !route
                .path
                .starts_with("/api/conversations.history?channel=CCHAN")
                && !route
                    .path
                    .starts_with("/api/conversations.replies?channel=CCHAN")
        });
        let original: Value =
            serde_json::from_str(include_str!("../fixtures/history_CCHAN_p2.json")).unwrap();
        let parent = original["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["ts"] == "1700000002.000002")
            .unwrap();
        responses.push(Route::new("GET","slack.com","/api/conversations.history?channel=CCHAN&oldest=1697408102.000102&limit=200",200).body(json!({"ok":true,"messages":[{"type":"message","user":"U001","text":"Fresh news","ts":"1700000099.000099"},parent],"has_more":false}).to_string()));
        responses.push(Route::new("GET","slack.com","/api/conversations.replies?channel=CCHAN&ts=1700000002.000002&oldest=1697408102.000102&limit=200",200).body(json!({"ok":true,"messages":[{"type":"message","user":"U002","text":"parent","ts":"1700000002.000002"},{"type":"message","user":"U001","text":"Late reply","ts":"1700000200.000200","thread_ts":"1700000002.000002"}],"has_more":false}).to_string()));
        let second = selected_run(&db, json!({"conversation_ids":["CCHAN"]})).await;
        let (_server, network) = fake(responses).await;
        let row = import(&db, crypto, second, network).await;
        assert_eq!(row.stats["counts"]["messages"], 1);
        assert_eq!(row.stats["counts"]["replies"], if deleted { 0 } else { 1 });
        db.read(move |conn| {
            if deleted {assert!(campfire_db::ChannelThread::find_by_id(conn,thread)?.is_none());assert_eq!(conn.query_row("SELECT count(*) FROM slack_import_issues WHERE slack_import_id=? AND message LIKE '%was deleted%'",[second],|row|row.get::<_,i64>(0))?,1);}
            else {let thread=campfire_db::ChannelThread::find(conn,thread)?;assert_eq!(thread.messages_count,3);assert_eq!(thread.last_activity_at,writer::slack_time("1700000200.000200")?);}
            Ok(())
        }).await.unwrap();
    }
}
#[tokio::test]
async fn slack_finishing_per_conversation_seeks_identity_index_and_renews_heartbeat_lease() {
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    db.write(move |tx| {
        SlackImport::claim_running(tx,id)?;
        let lease=SlackImport::acquire_step_lease(tx,id,campfire_db::models::slack_import::StepStatus::Running)?.unwrap();
        tx.conn().execute("UPDATE slack_imports SET heartbeat_at=? WHERE id=?",params![tx.now().ago(jiff::SignedDuration::from_secs(600)),id])?;
        let mut p=Progress::new(SlackImport::find(tx.conn(),id)?.unwrap());p.state["written_conversation_ids"]=json!(["C1","C2"]);
        finish_rooms(tx,&p)?;
        let row=SlackImport::find(tx.conn(),id)?.unwrap();assert_eq!(row.heartbeat_at,Some(tx.now()));assert_eq!(row.state["step_lease_token"],lease);
        let mut explain=tx.conn().prepare("EXPLAIN QUERY PLAN SELECT record_id FROM slack_import_records WHERE slack_workspace_id=1 AND slack_kind='message' AND slack_key>='C1:' AND slack_key<'C1;'")?;
        let details=explain.query_map([],|row|row.get::<_,String>(3))?.collect::<rusqlite::Result<Vec<_>>>()?.join(" ");assert!(details.contains("USING INDEX index_slack_import_records_on_slack_identity"),"{details}");assert!(details.contains("slack_key"));Ok(())
    }).await.unwrap();
}
#[tokio::test]
async fn slack_dry_run_resumed_across_the_upgrade_records_only_what_it_can_know() {
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    let lease = db
        .write(move |tx| {
            tx.conn()
                .execute("UPDATE slack_imports SET mode='dry_run' WHERE id=?", [id])?;
            SlackImport::claim_running(tx, id)?;
            Ok(SlackImport::acquire_step_lease(
                tx,
                id,
                campfire_db::models::slack_import::StepStatus::Running,
            )?
            .unwrap())
        })
        .await
        .unwrap();
    let store = SqlStore {
        db: db.clone(),
        lease: Some(lease),
        allowed_domains: HashSet::new(),
    };
    let mut p = Progress::new(run(&db, id).await);
    // CRESUMED counted messages before this version recorded dates; CFRESH starts now.
    p.stats["conversations"] = json!([
        {"id":"CRESUMED","name":"resumed","messages":5,"threads":0},
        {"id":"CFRESH","name":"fresh","messages":0,"threads":0},
    ]);
    let page = json!([{"ts":"1600000000.000100","text":"An older page"}]);
    let mut latest = HashMap::new();
    for conversation in ["CRESUMED", "CFRESH"] {
        p.state["convo"] =
            json!({"id":conversation,"bounds":{"oldest":null,"latest":null},"thread_queue":[]});
        p = store
            .commit(p, Operation::History(page.clone()))
            .await
            .unwrap()
            .unwrap();
        latest.insert(conversation, p.entry_mut()["latest"].clone());
    }
    assert_eq!(latest["CRESUMED"], Value::Null);
    assert_eq!(latest["CFRESH"], json!("1600000000.000100"));
    // A run resumed from saved bounds skips `Bounds`, so the page records the catch-up start.
    p.stats["conversations"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"CCAUGHT","name":"caught","messages":0,"threads":0}));
    p.state["convo"] =
        json!({"id":"CCAUGHT","bounds":{"oldest":1599000000.0,"latest":null},"thread_queue":[]});
    p = store
        .commit(p, Operation::History(page))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p.entry_mut()["scanned_from"], json!(1599000000.0));
    assert_eq!(
        p.entry_mut()["dated"],
        Value::Null,
        "a run resumed past `Bounds` from an older version stays undated"
    );
}

#[tokio::test]
async fn slack_finishing_preserves_live_unread_and_ahead_cursors_on_new_memberships() {
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    let import = run(&db, id).await;
    db.write(move |tx| {
        let other = campfire_db::User::create(
            tx,
            campfire_db::NewUser {
                name: "Other reader".into(),
                ..Default::default()
            },
        )?;
        let room = Room::create_for(
            tx,
            campfire_db::RoomType::Closed,
            Some("Imported"),
            1,
            &[1, other.id],
        )?;
        users::record(tx, &import, "conversation", "CCHAN", "Room", room.id, true)?;
        let unread =
            campfire_db::Membership::find_by_room_and_user(tx.conn(), room.id, 1)?.unwrap();
        let ahead =
            campfire_db::Membership::find_by_room_and_user(tx.conn(), room.id, other.id)?.unwrap();
        for member in [&unread, &ahead] {
            users::record(
                tx,
                &import,
                "membership",
                &format!("CCHAN:user-{}", member.user_id),
                "Membership",
                member.id,
                true,
            )?;
        }
        let imported = campfire_db::Message::create_imported(
            tx,
            campfire_db::NewMessage {
                room_id: room.id,
                creator_id: 1,
                markdown_source: Some("Imported message".into()),
                ..Default::default()
            },
            writer::slack_time("1700000000.000000")?,
            None,
        )?;
        users::record(
            tx,
            &import,
            "message",
            "CCHAN:1700000000.000000",
            "Message",
            imported.id,
            true,
        )?;
        let live = campfire_db::Message::create_imported(
            tx,
            campfire_db::NewMessage {
                room_id: room.id,
                creator_id: 1,
                markdown_source: Some("New live message".into()),
                ..Default::default()
            },
            tx.now(),
            None,
        )?;
        tx.conn().execute(
            "UPDATE memberships SET unread_at=?,last_read_message_id=NULL WHERE id=?",
            params![tx.now(), unread.id],
        )?;
        tx.conn().execute(
            "UPDATE memberships SET unread_at=NULL,last_read_message_id=? WHERE id=?",
            params![live.id, ahead.id],
        )?;
        finish_rooms(tx, &Progress::new(import))?;
        let unread =
            campfire_db::Membership::find_by_room_and_user(tx.conn(), room.id, 1)?.unwrap();
        let ahead =
            campfire_db::Membership::find_by_room_and_user(tx.conn(), room.id, other.id)?.unwrap();
        assert_eq!(unread.unread_at, Some(tx.now()));
        assert_eq!(unread.last_read_message_id, None);
        assert_eq!(ahead.unread_at, None);
        assert_eq!(ahead.last_read_message_id, Some(live.id));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn slack_file_only_parents_are_anchored_only_for_importable_replies() {
    let (db, crypto, _dir) = setup().await;
    let id = selected_run(&db, json!({"conversation_ids":["CCHAN"]})).await;
    let mut responses = routes(false);
    responses.retain(|route| {
        !route
            .path
            .starts_with("/api/conversations.history?channel=CCHAN")
            && !route
                .path
                .starts_with("/api/conversations.replies?channel=CCHAN")
    });
    let file = |ts, reply_count| {
        json!({
            "type":"message", "subtype":"file_share", "ts":ts, "user":"U001",
            "text":"<https://team.slack.com/files/U/F/spec.pdf|the spec>", "reply_count":reply_count
        })
    };
    let no_thread = "1700000001.000000";
    let empty_thread = "1700000002.000000";
    let text_thread = "1700000003.000000";
    let reply = "1700000005.000000";
    let respond = |path: &str, payload: Value| {
        Route::new("GET", "slack.com", path, 200).body(payload.to_string())
    };
    responses.push(respond(
        "/api/conversations.history?channel=CCHAN&limit=200",
        json!({
            "ok":true,"messages":[file(no_thread,0),file(empty_thread,1),file(text_thread,2)]
        }),
    ));
    for ts in [empty_thread, text_thread] {
        let path = format!("/api/conversations.replies?channel=CCHAN&ts={ts}");
        responses.push(respond(
            &format!("{path}&limit=200"),
            json!({
                "ok":true,"messages":[file(ts,1),file("1700000004.000000",0)],
                "response_metadata":{"next_cursor":if ts == text_thread {"next"} else {""}}
            }),
        ));
        if ts == text_thread {
            responses.push(respond(&format!("{path}&cursor=next&limit=200"), json!({
                "ok":true,"messages":[{"type":"message","ts":reply,"user":"U001","text":"A surviving reply"}]
            })));
        }
    }
    let (server, network) = fake(responses).await;
    let result = import(&db, crypto, id, network).await;
    assert_eq!(result.stats["counts"]["messages"], 1);
    assert_eq!(result.stats["counts"]["threads"], 1);
    assert_eq!(result.stats["counts"]["replies"], 1);
    assert!(
        server
            .received()
            .iter()
            .all(|call| !call.target.contains(&format!("&ts={no_thread}")))
    );
    db.read(move |conn| {
        let mapped = |ts| users::mapped_id(conn, 1, "message", &format!("CCHAN:{ts}"));
        assert_eq!(mapped(no_thread)?, None);
        assert_eq!(mapped(empty_thread)?, None);
        let parent = campfire_db::Message::find(conn, mapped(text_thread)?.unwrap())?;
        let child = campfire_db::Message::find(conn, mapped(reply)?.unwrap())?;
        assert_eq!(parent.markdown_source.as_deref(), Some("[File omitted]"));
        assert_eq!(child.markdown_source.as_deref(), Some("A surviving reply"));
        let thread = campfire_db::ChannelThread::find(conn, child.thread_id.unwrap())?;
        assert_eq!(thread.parent_message_id, Some(parent.id));
        Ok(())
    })
    .await
    .unwrap();
}

/// The directory a catalog scan saved a while before the import.
pub(crate) fn save_directory(
    tx: &campfire_db::Tx<'_>,
    workspace: i64,
    members: &Value,
) -> campfire_db::Result<()> {
    let scanned = tx.now().ago(jiff::SignedDuration::from_hours(1));
    for member in members.as_array().unwrap() {
        tx.conn().execute(
            "INSERT INTO slack_workspace_users
             (slack_workspace_id,slack_user_id,display_name,email,is_bot,is_deleted,raw_json,synced_at)
             VALUES (?,?,?,?,?,?,?,?)",
            rusqlite::params![
                workspace,
                member["id"].as_str(),
                "Slack user",
                member["profile"]["email"].as_str(),
                member["is_bot"] == true,
                member["deleted"] == true,
                member.to_string(),
                scanned,
            ],
        )?;
    }
    // Rails had no such table, and the recorded rows include every table's sequence.
    tx.conn().execute(
        "DELETE FROM sqlite_sequence WHERE name='slack_workspace_users'",
        [],
    )?;
    Ok(())
}
