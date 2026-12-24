use super::super::jobs::tests::{run, setup, start};
use super::*;
use campfire_app::integrations::slack::runner::string;
use campfire_db::Connection;
use campfire_db::Result;
use campfire_db::Tx;
use campfire_db::models::slack_import::SlackImport;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use std::collections::HashSet;

thread_local! {
    static PREVIEW_SELECTS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}
struct PreviewTrace<'a>(&'a mut Connection);
impl<'a> PreviewTrace<'a> {
    fn start(conn: &'a mut Connection) -> Result<Self> {
        fn record(event: rusqlite::trace::TraceEvent<'_>) {
            if let rusqlite::trace::TraceEvent::Stmt(_, sql) = event
                && sql.trim_start().to_ascii_uppercase().starts_with("SELECT ")
            {
                PREVIEW_SELECTS.with(|queries| queries.borrow_mut().push(sql.into()));
            }
        }
        PREVIEW_SELECTS.with(|queries| queries.borrow_mut().clear());
        conn.trace_v2(
            rusqlite::trace::TraceEventCodes::SQLITE_TRACE_STMT,
            Some(record),
        )?;
        Ok(Self(conn))
    }
}
impl Drop for PreviewTrace<'_> {
    fn drop(&mut self) {
        self.0
            .trace_v2(
                rusqlite::trace::TraceEventCodes::empty(),
                None::<fn(rusqlite::trace::TraceEvent<'_>)>,
            )
            .expect("clear preview trace");
    }
}
async fn preview_read_count(size: usize) {
    use campfire_db::models::slack_import::{Kind, Mode, NewImport};
    let expected = crate::controllers::presenters::test_support::repo_json(
        "vectors/slack/google_claim_http.json",
    );
    let expected = expected["review"]["preview_queries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["size"] == size)
        .unwrap()
        .clone();
    let (db, _, _dir) = setup().await;
    let run = db
        .write(|tx| {
            SlackImport::create(
                tx,
                NewImport {
                    workspace_id: 1,
                    connection_id: None,
                    user_id: 1,
                    kind: Kind::Workspace,
                    mode: Mode::DryRun,
                    options: json!({}),
                },
            )
        })
        .await
        .unwrap();
    let members: Value = (0..size).map(|i| json!({"id":format!("UREVIEW{size}_{i}"),"profile":{"email":format!("preview-{size}-{i}@smartdata.net")}})).collect::<Vec<_>>().into();
    let (delta, queries) = db
        .configure_writer(move |conn, env| {
            let trace = PreviewTrace::start(conn)?;
            campfire_db::database::run_write(trace.0, env, |tx| {
                let delta = map_page(tx, &run, &members, true, &HashSet::new())?;
                Ok((
                    delta,
                    PREVIEW_SELECTS.with(|queries| queries.borrow().clone()),
                ))
            })
        })
        .await
        .unwrap();
    println!(
        "Slack preview members={size}: SELECTs={}; Rails={}",
        queries.len(),
        expected["selects"]
    );
    assert_eq!(delta, expected["delta"], "preview {size}: Rails decisions");
    // One more than Rails, for the members who connected Slack.
    assert_eq!(
        json!(queries.len() - 1),
        expected["selects"],
        "preview {size}: SELECT count"
    );
}
#[tokio::test]
async fn slack_preview_reads_match_rails_at_10_members() {
    preview_read_count(10).await;
}
#[tokio::test]
async fn slack_preview_reads_match_rails_at_200_members() {
    preview_read_count(200).await;
}

#[tokio::test]
async fn slack_users_preview_import_repeat_match_pinned_rails_fixture_rows() {
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    db.write(|tx|{
        tx.conn().execute("UPDATE slack_connections SET slack_user_id='UADMIN'",[])?;
        tx.conn().execute("INSERT INTO users (id,name,email_address,bio,status,google_email_link_allowed,created_at,updated_at) VALUES (2,'Existing Kevin','kevin@37signals.com','Programmer',1,1,?,?)",params![tx.now(),tx.now()])?;
        Ok(())
    }).await.unwrap();
    let run = run(&db, id).await;
    let members: Value = serde_json::from_str(include_str!("../fixtures/users.json")).unwrap();
    let run_copy = run.clone();
    let page = members["members"].clone();
    let preview = db
        .write(move |tx| {
            map_page(
                tx,
                &run_copy,
                &page,
                true,
                &["example.com".to_owned()].into(),
            )
        })
        .await
        .unwrap();
    assert_eq!(
        db.read(|c| Ok(
            c.query_row("SELECT COUNT(*) FROM slack_import_records", [], |r| r
                .get::<_, i64>(0))?
        ))
        .await
        .unwrap(),
        0
    );
    let page = members["members"].clone();
    let run_copy = run.clone();
    let delta = db
        .write(move |tx| {
            map_page(
                tx,
                &run_copy,
                &page,
                false,
                &["example.com".to_owned()].into(),
            )
        })
        .await
        .unwrap();
    let expected: Value =
        serde_json::from_str(include_str!("../../../../../../vectors/slack/users.json")).unwrap();
    assert_eq!(preview, expected["preview"]);
    assert_eq!(delta, expected["stats"]);
    let rows=db.read(|c|{
        let mut statement=c.prepare("SELECT r.slack_key,r.created_record,u.name,u.email_address,u.status,u.bio,u.time_zone,u.google_email_link_allowed FROM slack_import_records r JOIN users u ON u.id=r.record_id WHERE r.slack_kind='user' ORDER BY r.slack_key")?;
        Ok(statement.query_map([],|row|Ok(json!({"key":row.get::<_,String>(0)?,"created":row.get::<_,bool>(1)?,"name":row.get::<_,String>(2)?,"email":row.get::<_,Option<String>>(3)?,"status":if row.get::<_,i64>(4)?==0{"active"}else{"deactivated"},"bio":row.get::<_,Option<String>>(5)?,"zone":row.get::<_,Option<String>>(6)?,"claimable":row.get::<_,bool>(7)?})))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await.unwrap();
    assert_eq!(json!(rows), expected["users"]);
    let page = members["members"].clone();
    let run_copy = run.clone();
    let repeated = db
        .write(move |tx| map_page(tx, &run_copy, &page, false, &HashSet::new()))
        .await
        .unwrap();
    assert_eq!(repeated, expected["repeat"]);
}
#[tokio::test]
async fn slack_users_humans_receive_open_rooms_bots_guests_and_unknown_authors_do_not() {
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    db.write(|tx| {
        campfire_db::Room::create(tx, campfire_db::RoomType::Open, Some("everyone"), 1)?;
        Ok(())
    })
    .await
    .unwrap();
    let run = run(&db, id).await;
    db.write(move |tx|{
        map_page(tx,&run,&json!([{ "id":"UCLAIM","profile":{"real_name":"Claim","email":"claim@example.com"},"tz":"America/New_York"},
            {"id":"UGUEST","profile":{"email":"guest@example.com"},"is_restricted":true},
            {"id":"UNOMAIL","name":"No Mail"}]),false,&["example.com".into()].into())?;
        let unknown=ensure_author(tx,&run,"UUNKNOWN")?;
        let again=ensure_author(tx,&run,"UUNKNOWN")?;assert_eq!(unknown.id,again.id);
        let bot=bot_user(tx,&run,&json!({"bot_id":"B42","username":"builder"}))?;
        assert_eq!(bot_user(tx,&run,&json!({"bot_id":"B42","username":"new name"}))?.id,bot.id);
        Ok(())
    }).await.unwrap();
    let memberships = db
        .read(|c| {
            Ok(c.query_row("SELECT count(*) FROM memberships", [], |r| {
                r.get::<_, i64>(0)
            })?)
        })
        .await
        .unwrap();
    assert_eq!(memberships, 2); // original owner plus the active claimable human
    let zone: Option<String> = db
        .read(|c| {
            Ok(
                c.query_row("SELECT time_zone FROM users WHERE name='Claim'", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(zone.as_deref(), Some("America/New_York"));
    let issue: String = db
        .read(|c| Ok(c.query_row("SELECT message FROM slack_import_issues", [], |r| r.get(0))?))
        .await
        .unwrap();
    assert_eq!(
        issue,
        "Slack user No Mail has no email address; imported as deactivated"
    );
}
#[tokio::test]
async fn slack_users_duplicate_page_identity_rolls_back_all_users_and_mappings() {
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    let run = run(&db, id).await;
    let before = db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0))?))
        .await
        .unwrap();
    let result = db
        .write(move |tx| {
            map_page(
                tx,
                &run,
                &json!([{"id":"USAME","is_bot":true},{"id":"USAME","is_bot":true}]),
                false,
                &HashSet::new(),
            )
        })
        .await;
    assert!(result.unwrap_err().is_record_not_unique());
    assert_eq!(
        db.read(|c| Ok(c.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0))?))
            .await
            .unwrap(),
        before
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
async fn slack_review_email_matching_keeps_sqlite_lower_and_ruby_downcase() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../../../vectors/slack/review_regressions.json"
    ))
    .unwrap();
    for case in vectors["emails"].as_array().unwrap() {
        let (db, _, _dir) = setup().await;
        let id = start(&db).await;
        let run = run(&db, id).await;
        let case = case.clone();
        db.write(move |tx| {
            // Use Rails-recorded ids to compare the actual mapping and placeholder row.
            review_owner_id(tx)?;
            tx.conn().execute("INSERT INTO users(id,name,email_address,google_email_link_allowed,created_at,updated_at) VALUES(812,'Existing',?,1,?,?)",params![case["existing"].as_str().unwrap(),tx.now(),tx.now()])?;
            let members = json!([{"id":"UREVIEW","name":"Incoming","profile":{"email":case["incoming"]}}]);
            if case["smartfire_email_in_use"] == true {
                for dry in [true, false] {
                    let error = map_page(tx, &run, &members, dry, &HashSet::new()).unwrap_err();
                    assert_eq!(error.to_string(), "Slack user UREVIEW's email address is already in use");
                }
                let counts = tx.conn().query_row(
                    "SELECT (SELECT count(*) FROM slack_import_records), (SELECT count(*) FROM users)",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )?;
                assert_eq!(counts, (0, 2));
                return Ok(());
            }
            assert_eq!(map_page(tx,&run,&members,true,&HashSet::new())?,case["preview"],"{} preview",case["incoming"]);
            let imported = map_page(tx,&run,&members,false,&HashSet::new());
            assert_eq!(imported?,case["stats"],"{} import",case["incoming"]);
            let actual = tx.conn().query_row("SELECT u.id,u.name,u.email_address,r.created_record FROM slack_import_records r JOIN users u ON u.id=r.record_id WHERE r.slack_key='UREVIEW'",[],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"name":r.get::<_,String>(1)?,"email":r.get::<_,Option<String>>(2)?,"created":r.get::<_,bool>(3)?})))?;
            assert_eq!(actual,case["user"],"{} row",case["incoming"]);
            Ok(())
        }).await.unwrap();
    }
    println!("Slack review email checks: 4 Rails matches and 3 refused collisions");
}

#[tokio::test]
async fn slack_review_bot_handles_remain_exact_case_sensitive_keys() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../../../vectors/slack/review_regressions.json"
    ))
    .unwrap();
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    let run = run(&db, id).await;
    db.write(move |tx| {
        review_owner_id(tx)?;
        let actual = vectors["handles"]
            .as_array()
            .unwrap()
            .iter()
            .map(|case| {
                bot_user(tx, &run, &json!({"username":case["name"]}))
                    .map(|user| json!({"name":case["name"],"id":user.id}))
            })
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(json!(actual), vectors["handles"]);
        Ok(())
    })
    .await
    .unwrap();
}

fn review_owner_id(tx: &mut Tx<'_>) -> Result<()> {
    tx.conn().execute_batch("PRAGMA defer_foreign_keys=ON; UPDATE users SET id=811 WHERE id=1; UPDATE slack_workspaces SET configured_by_id=811 WHERE configured_by_id=1; UPDATE slack_connections SET user_id=811 WHERE user_id=1; UPDATE slack_imports SET user_id=811 WHERE user_id=1")?;
    Ok(())
}

#[tokio::test]
async fn slack_query_order_matches_rails_before_and_after_analyze() {
    use sha2::Digest;

    let oracle =
        crate::controllers::presenters::test_support::repo_json("vectors/slack/query_order.json");
    let (db, _, _dir) = setup().await;
    let id = start(&db).await;
    db.write(|tx| {
        tx.conn().execute_batch("PRAGMA defer_foreign_keys=ON; UPDATE slack_workspaces SET id=851 WHERE id=1; UPDATE slack_connections SET slack_workspace_id=851 WHERE slack_workspace_id=1; UPDATE slack_imports SET slack_workspace_id=851 WHERE slack_workspace_id=1")?;
        Ok(())
    }).await.unwrap();
    let run = run(&db, id).await;
    let failures = db.write(move |tx| {
        for record in oracle["records"].as_array().unwrap().iter().rev() {
            tx.conn().execute("INSERT INTO users(id,name,created_at,updated_at) VALUES(?,?,?,?)",params![record["user_id"].as_i64().unwrap(),record["name"].as_str().unwrap(),tx.now(),tx.now()])?;
            tx.conn().execute("INSERT INTO slack_import_records(id,slack_workspace_id,slack_import_id,slack_kind,slack_key,record_type,record_id,created_record,created_at,updated_at) VALUES(?,?,?,'user',?,'User',?,1,?,?)",params![record["record_id"].as_i64().unwrap(),run.slack_workspace_id,run.id,record["key"].as_str().unwrap(),record["user_id"].as_i64().unwrap(),tx.now(),tx.now()])?;
        }
        let mut failures = Vec::new();
        let mut groups = Vec::new();
        let mut analyzed = false;
        for case in oracle["cases"].as_array().unwrap() {
            if case["analyzed"] == true && !analyzed {
                tx.conn().execute_batch("ANALYZE")?;
                analyzed = true;
            }
            let mut ids = case["mapped_ids"].as_array().unwrap().clone();
            ids.extend((0..case["missing_count"].as_u64().unwrap()).map(|i| json!(format!("MISSING{i:05}"))));
            let normalized = ids.iter().map(string).filter(|id| !id.trim().is_empty()).collect();
            let (sql, bindings) = users_query(run.slack_workspace_id, &normalized);
            assert_eq!(json!(format!("{:x}",sha2::Sha256::digest(sql.as_bytes()))),case["sql_sha256"],"{} SQL",case["name"]);
            let values: Vec<_> = bindings.iter().map(|value| match value {
                rusqlite::types::Value::Integer(value) => json!(value),
                rusqlite::types::Value::Text(value) => json!(value),
                _ => panic!("Unexpected mapping binding"),
            }).collect();
            assert_eq!(json!(values),case["binds"],"{} bindings",case["name"]);
            let mut statement = tx.conn().prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let plan = statement.query_map(rusqlite::params_from_iter(bindings),|row|row.get::<_,String>(3))?.collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(json!(plan),case["plan"],"{} plan",case["name"]);
            drop(statement);
            let mapped = users_for(tx.conn(), &run, &ids)?;
            let keys: Vec<_> = mapped.keys().cloned().collect();
            if json!(keys) != case["expected_keys"] {
                println!("Slack query mismatch {}: Rails={:?}; Rust={:?}",case["name"],case["expected_keys"].as_array().unwrap().iter().take(8).collect::<Vec<_>>(),keys.iter().take(8).collect::<Vec<_>>());
                failures.push(case["name"].as_str().unwrap().to_owned());
            }
            if case["name"].as_str().unwrap().ends_with("all_1600_real_mappings") {
                groups.push((case.clone(),ids,mapped));
            }
        }
        // Resolve only after ANALYZE/query checks: membership writes must not change
        // the 1600-row mapping table or its statistics before the plan comparisons.
        for (case,ids,mapped) in groups {
            let conversation = if case["analyzed"] == true { "GANALYZED" } else { "GFRESH" };
            let group = super::super::conversations::resolve(tx,&run,&json!({"id":conversation,"is_mpim":true}),&ids,&mapped,false)?;
            let name = group.room.unwrap().name.unwrap();
            println!("Slack query group {}: Rails={}; Rust={name:?}",case["name"],case["group_name"]);
            if json!(name) != case["group_name"] {
                failures.push(format!("{}_group",case["name"].as_str().unwrap()));
            }
        }
        println!("Slack executed SQL parity: 20 SQL fingerprints, bindings and query plans matched");
        println!("Slack query-order parity: 20 query cases; 2 group names; {} mismatches",failures.len());
        Ok(failures)
    }).await.unwrap();
    assert!(
        failures.is_empty(),
        "query-order mismatch: {}",
        failures.join(", ")
    );
}

#[tokio::test]
async fn slack_import_maps_a_confirmed_secondary_to_the_existing_user() {
    use campfire_db::user::email_addresses::{Confirmation, EmailAddress};

    let (db, _, _dir) = setup().await;
    let job = start(&db).await;
    let run = run(&db, job).await;
    db.write(move |tx| {
        let user = campfire_db::User::find(tx.conn(), 1)?;
        assert_eq!(
            EmailAddress::confirm(tx, &user, "Former@slack.example")?,
            Confirmation::Added
        );
        let page = json!([{"id":"UALIAS","profile":{"email":"former@slack.example"}}]);
        let delta = map_page(tx, &run, &page, false, &HashSet::new())?;
        assert_eq!(delta["matched"], 1);
        let record: (i64, bool) = tx.conn().query_row(
            "SELECT record_id, created_record FROM slack_import_records WHERE slack_key = 'UALIAS'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(record, (user.id, false));
        Ok(())
    })
    .await
    .unwrap();
}

fn member_with_address(tx: &Tx<'_>, id: i64, name: &str, address: &str) -> Result<()> {
    tx.conn().execute(
        "INSERT INTO users (id,name,email_address,created_at,updated_at) VALUES (?,?,?,?,?)",
        params![id, name, address, tx.now(), tx.now()],
    )?;
    Ok(())
}

fn connect_to_slack(tx: &Tx<'_>, user: i64, slack_id: &str) -> Result<()> {
    tx.conn().execute(
        "INSERT INTO slack_connections (slack_workspace_id,user_id,slack_user_id,access_token,created_at,updated_at)
         VALUES (1,?,?,'token',?,?)",
        params![user, slack_id, tx.now(), tx.now()],
    )?;
    Ok(())
}

#[tokio::test]
async fn slack_import_matches_only_addresses_known_to_belong_to_the_member() {
    let (db, _, _dir) = setup().await;
    let job = start(&db).await;
    let run = run(&db, job).await;
    db.write(move |tx| {
        for (id, name) in [
            (10, "typed"),
            (11, "google"),
            (12, "allowed"),
            (13, "changed"),
            (14, "connected"),
            (15, "elsewhere"),
            (16, "unlisted"),
            (17, "left"),
            (18, "banned"),
        ] {
            member_with_address(tx, id, name, &format!("{name}@example.test"))?;
        }
        tx.conn().execute(
            "INSERT INTO google_identities (user_id,subject,email,created_at,updated_at)
             VALUES (11,'subject','google@example.test',?1,?1)",
            [tx.now()],
        )?;
        tx.conn().execute(
            "UPDATE users SET google_email_link_allowed=1 WHERE id IN (12, 13)",
            [],
        )?;
        tx.conn().execute(
            "UPDATE users SET email_self_changed_at=? WHERE id=13",
            [tx.now()],
        )?;
        for (id, key) in [
            (14, "UCONNECTED"),
            (15, "UELSEWHERE"),
            (16, "UUNLISTED"),
            (17, "ULEFT"),
            (18, "UBANNED"),
        ] {
            connect_to_slack(tx, id, key)?;
        }
        for (id, status) in [
            (17, campfire_db::user::Status::Deactivated),
            (18, campfire_db::user::Status::Banned),
        ] {
            tx.conn().execute(
                "UPDATE users SET status=? WHERE id=?",
                params![status, id],
            )?;
        }
        let mut page: Value = ["typed", "google", "allowed", "changed", "connected"]
            .iter()
            .map(|name| {
                json!({"id":format!("U{}", name.to_uppercase()),"profile":{
                    "real_name":name,"email":format!("{name}@example.test")
                }})
            })
            .collect::<Vec<_>>()
            .into();
        page.as_array_mut().unwrap().extend([
            json!({"id":"UELSEWHERE","profile":{"real_name":"elsewhere","email":"other@work.test"}}),
            json!({"id":"UUNLISTED","profile":{"real_name":"unlisted"}}),
            json!({"id":"ULEFT","profile":{"real_name":"left","email":"back@work.test"}}),
            json!({"id":"UBANNED","profile":{"real_name":"banned","email":"banned@work.test"}}),
        ]);
        let expected = json!({"matched":6,"placeholders":3,"deactivated":0,"bots":0,"total":9});
        let domains = ["example.test".to_owned()].into();
        assert_eq!(map_page(tx, &run, &page, true, &domains)?, expected);
        assert_eq!(map_page(tx, &run, &page, false, &domains)?, expected);

        for (key, member) in [
            ("UGOOGLE", 11),
            ("UALLOWED", 12),
            ("UCONNECTED", 14),
            ("UELSEWHERE", 15),
            ("UUNLISTED", 16),
            ("UBANNED", 18),
        ] {
            assert_eq!(mapped_id(tx.conn(), 1, "user", key)?, Some(member), "{key}");
        }
        let returned = mapped_id(tx.conn(), 1, "user", "ULEFT")?.unwrap();
        assert!(
            campfire_db::user::slack_placeholder::is_unclaimed_slack_placeholder(
                tx.conn(),
                returned
            )?,
            "someone whose account was deactivated gets one to claim"
        );
        for (key, member) in [("UTYPED", 10), ("UCHANGED", 13)] {
            let id = mapped_id(tx.conn(), 1, "user", key)?.unwrap();
            assert_ne!(id, member);
            let placeholder = campfire_db::User::find(tx.conn(), id)?;
            assert!(placeholder.is_active());
            assert_eq!(placeholder.email_address, None);
            assert!(
                campfire_db::user::slack_placeholder::is_unclaimed_slack_placeholder(
                    tx.conn(),
                    id
                )?,
                "{key} can still be claimed"
            );
            let issues: i64 = tx.conn().query_row(
                "SELECT count(*) FROM slack_import_issues WHERE slack_ref=?",
                [format!("user:{key}")],
                |row| row.get(0),
            )?;
            assert_eq!(issues, 1);
        }
        let repeated = map_page(tx, &run, &page, false, &domains)?;
        assert_eq!(repeated["total"], 0);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn slack_labels_a_historical_author_whose_name_fills_the_limit() {
    let (db, _, _dir) = setup().await;
    let job = start(&db).await;
    let mut run = run(&db, job).await;
    run.kind = "personal".into();
    run.options = json!({"modal_workflow":true});
    db.write(move |tx| {
        tx.conn().execute(
            "INSERT INTO slack_workspace_users (slack_workspace_id,slack_user_id,display_name,raw_json,synced_at)
             VALUES (1,'ULONG',?,'{}',?)",
            params!["n".repeat(campfire_db::user::NAME_LIMIT), tx.now()],
        )?;
        let name = import_author(tx, &run, "ULONG")?.name;
        assert_eq!(name.chars().count(), campfire_db::user::NAME_LIMIT);
        assert!(name.ends_with("n (Slack)"), "{name}");
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn slack_suggestions_use_only_addresses_known_to_belong_to_the_member() {
    use campfire_app::integrations::slack::catalog;
    use campfire_db::models::slack::SlackConnection;
    use campfire_db::models::slack_catalog::SlackWorkspaceProfile;

    let (db, _, _dir) = setup().await;
    let job = start(&db).await;
    let run = run(&db, job).await;
    db.write(move |tx| {
        member_with_address(tx, 10, "Typed", "typed@example.test")?;
        member_with_address(tx, 11, "Allowed", "allowed@example.test")?;
        member_with_address(tx, 12, "Mapped", "mapped@example.test")?;
        member_with_address(tx, 13, "Imported", "imported@example.test")?;
        member_with_address(tx, 14, "Revoked", "revoked@example.test")?;
        member_with_address(tx, 15, "Former", "former@example.test")?;
        connect_to_slack(tx, 14, "UREVOKED")?;
        connect_to_slack(tx, 15, "UALLOWED")?;
        tx.conn().execute(
            "UPDATE slack_connections SET disconnected_reason='token_revoked'
             WHERE user_id IN (14, 15)",
            [],
        )?;
        // Someone who came back with a new account.
        member_with_address(tx, 16, "Earlier", "earlier@example.test")?;
        connect_to_slack(tx, 16, "UIMPORTED")?;
        tx.conn()
            .execute("UPDATE users SET status=1 WHERE id=16", [])?;
        tx.conn().execute(
            "UPDATE users SET google_email_link_allowed=1 WHERE id=11",
            [],
        )?;
        record(tx, &run, "user", "UMAPPED", "User", 12, false)?;
        record(tx, &run, "user", "UIMPORTED", "User", 13, true)?;
        // The imported account has since been claimed.
        tx.conn()
            .execute("UPDATE users SET password_digest='digest' WHERE id=13", [])?;
        let directory: Vec<_> = ["typed", "allowed", "mapped", "imported", "revoked"]
            .iter()
            .map(|name| SlackWorkspaceProfile {
                slack_user_id: format!("U{}", name.to_uppercase()),
                display_name: format!("{name} in Slack"),
                email: Some(format!("{name}@example.test")),
                is_bot: false,
                is_deleted: false,
            })
            .collect();
        let ids: HashSet<&str> = directory
            .iter()
            .map(|user| user.slack_user_id.as_str())
            .collect();
        let grant = SlackConnection::find(tx.conn(), 1)?.unwrap();
        let eligible = catalog::human_users(tx.conn())?;
        let peers = catalog::peers(tx.conn(), &grant, &ids, &directory, &eligible)?;
        let suggested = |id: &str| {
            let peer = &peers[id];
            (peer.suggested_user_id, peer.match_source.clone())
        };
        assert_eq!(suggested("UTYPED"), (None, None));
        assert_eq!(suggested("UMAPPED"), (None, None));
        assert_eq!(suggested("UALLOWED"), (Some(11), Some("email".into())));
        assert_eq!(suggested("UIMPORTED"), (Some(13), Some("verified".into())));
        assert_eq!(suggested("UREVOKED"), (Some(14), Some("verified".into())));
        assert!(!peers["UREVOKED"].verified);

        tx.conn()
            .execute("UPDATE users SET status=2 WHERE id=16", [])?;
        let peers = catalog::peers(tx.conn(), &grant, &ids, &directory, &eligible)?;
        assert_eq!(peers["UIMPORTED"].suggested_user_id, None);
        Ok(())
    })
    .await
    .unwrap();
}
