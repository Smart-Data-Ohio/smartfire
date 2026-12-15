//! Real lifecycle routes, encrypted credentials and queue, with pinned recorded Google HTTP.
use super::{
    google_api_tests as support, google_connection_tests, google_test_support::QueueDrain,
};
use crate::{
    controllers::presenters::test_support::{DAVID, JASON, Req, TestApp},
    integrations::{
        google::{
            api,
            client::{Client, Unavailable},
            entry_sync,
        },
        net::BoxFuture,
    },
};
use campfire_db::{
    Database, Timestamp, Tx,
    models::{
        google_account::{ConnectionGrant, GoogleAccount},
        google_calendar::{self, DisconnectCleanupJob},
        google_entry,
    },
};
use campfire_kit::FrozenClock;
use hyper::{Method, StatusCode};
use rails_compat::ar_encryption::ArEncryption;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

struct RecordedStop {
    db: Database,
    calls: Mutex<Vec<Value>>,
}
impl Client for RecordedStop {
    fn request<'a>(
        &'a self,
        host: &'a str,
        method: Method,
        target: &'a str,
        _headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> BoxFuture<'a, Result<(u16, Vec<u8>), Unavailable>> {
        Box::pin(async move {
            assert_eq!(host, "www.googleapis.com");
            assert_eq!(method, Method::POST);
            assert_eq!(target, "/calendar/v3/channels/stop");
            let snapshot = self
                .db
                .read(|c| {
                    Ok((
                        campfire_db::User::find(c, DAVID)?.status.name(),
                        c.query_row(
                            "SELECT EXISTS(SELECT 1 FROM calendar_meeting_caches WHERE user_id=?)",
                            [DAVID],
                            |r| r.get::<_, bool>(0),
                        )?,
                    ))
                })
                .await
                .unwrap();
            self.calls.lock().unwrap().push(json!({"path":target,"body":serde_json::from_slice::<Value>(&body).unwrap(),"status":snapshot.0,"cache":snapshot.1}));
            Ok((200, b"{}".to_vec()))
        })
    }
}
fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../../vectors/google_lifecycle.json")).unwrap()
}
async fn fixture(case: &Value) -> (TestApp, Arc<RecordedStop>) {
    let at = "2026-03-02T16:00:00Z".parse().unwrap();
    let mut a = TestApp::boot_with_clock_and_env(
        Arc::new(FrozenClock::new(at)),
        &[("APP_URL", "http://campfire.test")],
    )
    .await
    .unwrap();
    a.booted.jobs.stop(Duration::from_secs(5)).await;
    let client = Arc::new(RecordedStop {
        db: a.db().clone(),
        calls: Mutex::new(vec![]),
    });
    a.booted.app.google.install_api(api::Api::new(
        api::Config {
            client_secret: "FAKE-lifecycle-secret".into(),
            ..support::config()
        },
        client.clone(),
    ));
    a.db().write(|tx| {tx.conn().execute_batch("DELETE FROM google_accounts;DELETE FROM event_calendar_entries;DELETE FROM calendar_push_channels;DELETE FROM calendar_meeting_caches;DELETE FROM background_jobs;")?;Ok(())}).await.unwrap();
    let id = case["account_id"].as_i64().unwrap_or(9_800_000_000);
    if case["spec"]["account"] != false {
        support::grant(
            &a,
            DAVID,
            Timestamp::from_jiff(at).since(jiff::SignedDuration::from_hours(1)),
            false,
        )
        .await;
    }
    let input = case.clone();
    a.db().write(move |tx| {
  let spec=&input["spec"];
  tx.conn().execute("UPDATE users SET meeting_status_enabled=1,ooo_calendar_enabled=1,ooo_until=?,ooo_note=?,ooo_broadcast=1 WHERE id=?",rusqlite::params![(spec["manual"]==true).then_some(tx.now().since(jiff::SignedDuration::from_hours(24))),(spec["manual"]==true).then_some("Own note"),DAVID])?;
  tx.conn().execute("UPDATE google_accounts SET id=?,email=?,scopes=NULL,disconnected_reason=? WHERE user_id=?",rusqlite::params![id,if spec["invalid"]==true {""}else{"fixture@example.test"},spec["reason"].as_str(),DAVID])?;
  if spec["unreadable"]==true {tx.conn().execute("UPDATE google_accounts SET refresh_token='unreadable' WHERE user_id=?",[DAVID])?;}
  tx.conn().execute("INSERT INTO calendar_push_channels(user_id,channel_id,token_digest,resource_id,created_at,updated_at) VALUES(?,'lifecycle-channel','fixture','lifecycle-resource',?,?)",rusqlite::params![DAVID,tx.now(),tx.now()])?;
  if spec["cache"]!=false {
   let busy=json!([["2026-03-02T15:59:00Z","2026-03-02T17:00:00Z"]]).to_string();
   tx.conn().execute("INSERT INTO calendar_meeting_caches(user_id,busy_intervals,ooo_intervals,fetched_at,in_meeting_broadcast,created_at,updated_at) VALUES(?,?,?,?,1,?,?)",rusqlite::params![DAVID,busy,busy,tx.now(),tx.now(),tx.now()])?;
  }
  for event in input["entry_event_ids"].as_array().unwrap() {let event=event.as_i64().unwrap();tx.conn().execute("INSERT INTO event_calendar_entries(event_id,user_id,google_event_id,synced_at,created_at,updated_at) VALUES(?,?,?,?,?,?)",rusqlite::params![event,DAVID,format!("lifecycle-{event}"),tx.now(),tx.now(),tx.now()])?;}
  Ok(())
 }).await.unwrap();
    (a, client)
}
async fn exercise(
    a: &TestApp,
    case: &Value,
) -> crate::controllers::presenters::test_support::Reply {
    let deactivation = case["spec"]["kind"] == "deactivate";
    let mut browser = a.sign_in(if deactivation { JASON } else { DAVID }).await;
    browser.get("/users/me/profile").await;
    google_connection_tests::sudo(a, &mut browser).await;
    browser
        .write(Req::new(
            Method::DELETE,
            &if deactivation {
                format!("/api/v1/admin/people/{DAVID}")
            } else {
                "/google/connection".into()
            },
        ))
        .await
}
#[tokio::test]
async fn google_lifecycle_matches_pinned_rails_state_jobs_and_remote_stop_order() {
    let v = vectors();
    for case in v["cases"].as_array().unwrap() {
        let (a, client) = fixture(case).await;
        let name = case["spec"]["name"].as_str().unwrap();
        let response = exercise(&a, case).await;
        let expected = if name == "deactivate_invalid" {
            StatusCode::UNPROCESSABLE_ENTITY
        } else if case["error"].is_null() && case["spec"]["kind"] == "deactivate" {
            StatusCode::OK
        } else if case["error"].is_null() {
            StatusCode::FOUND
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        assert_eq!(response.status, expected, "{name}: {}", response.text());
        if expected == StatusCode::INTERNAL_SERVER_ERROR {
            assert_eq!(
                response.text(),
                std::fs::read_to_string(campfire_db::fixtures::reference_path("public/500.html"))
                    .unwrap()
            );
        }
        let state=a.db().read(|c| {
   let account=campfire_db::models::google_account::GoogleAccount::for_user(c,DAVID)?.map(|a|json!({"id":a.id,"email":a.email,"disconnected_reason":a.disconnected_reason}));
   let row=c.query_row("SELECT ooo_until,ooo_broadcast FROM users WHERE id=?",[DAVID],|r|Ok((r.get::<_,Option<Timestamp>>(0)?,r.get::<_,Option<bool>>(1)?)))?;
   let entries=c.prepare("SELECT event_id FROM event_calendar_entries WHERE user_id=? ORDER BY id")?.query_map([DAVID],|r|r.get::<_,i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
   let jobs=c.prepare("SELECT job_class,arguments FROM background_jobs WHERE job_class LIKE 'Calendar::%' ORDER BY id")?.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
   Ok((json!({"account":account,"user_status":campfire_db::User::find(c,DAVID)?.status.name(),"cache":c.query_row("SELECT EXISTS(SELECT 1 FROM calendar_meeting_caches WHERE user_id=?)",[DAVID],|r|r.get::<_,bool>(0))?,"channel":c.query_row("SELECT EXISTS(SELECT 1 FROM calendar_push_channels WHERE user_id=?)",[DAVID],|r|r.get::<_,bool>(0))?,"ooo_until":row.0.map(|t|t.jiff().to_string()),"ooo_broadcast":row.1,"entry_ids":entries}),jobs))
  }).await.unwrap();
        for key in [
            "account",
            "user_status",
            "cache",
            "channel",
            "ooo_until",
            "ooo_broadcast",
            "entry_ids",
        ] {
            assert_eq!(state.0[key], case[key], "{name}: {key}");
        }
        let jobs=state.1.into_iter().map(|(class,args)| {
   let mut args:Value=serde_json::from_str(&args).unwrap();
   if class=="Calendar::DisconnectCleanupJob" {
    // Rails queued three arguments; the fourth names whose calendar held the copies.
    let owner=args.as_array_mut().unwrap().remove(3);
    assert_eq!(owner,json!({"user_id":DAVID,"google_subject":"sub-david"}),"{name}: cleanup owner");
    let credentials=rails_compat::calendar_credentials::decrypt_snapshot(&a.booted.app.secrets,args[1].as_str().unwrap(),a.booted.app.clock.now()).unwrap();
    args[1]=json!({"access_token":credentials.access_token,"refresh_token":credentials.refresh_token,"access_token_expires_at":credentials.access_token_expires_at.map(|t|t.to_string())});
   } else {args=json!([args["event_id"],args["user_id"]]);}
   json!({"class":class,"args":args})
  }).collect::<Vec<_>>();
        let mut expected_jobs = case["jobs"].clone();
        for job in expected_jobs.as_array_mut().unwrap() {
            if job["class"] == "Calendar::DisconnectCleanupJob"
                && let Some(s) = job["args"][1]["access_token_expires_at"].as_str()
            {
                job["args"][1]["access_token_expires_at"] =
                    json!(s.parse::<jiff::Timestamp>().unwrap().to_string());
            }
        }
        assert_eq!(
            json!(jobs),
            expected_jobs,
            "{name}: durable jobs and decrypted snapshot"
        );
        assert_eq!(
            json!(*client.calls.lock().unwrap()),
            case["calls"],
            "{name}: observed committed state at Google HTTP"
        );
    }
    println!("Pinned Rails Google lifecycle: 8 exercised; 0 skipped");
}

#[tokio::test]
async fn google_user_deactivation_and_its_cleanup_jobs_rollback_on_late_enqueue_failure() {
    let v = vectors();
    let case = &v["cases"][0];
    let (a, client) = fixture(case).await;
    let event = case["entry_event_ids"][1].as_i64().unwrap();
    a.db().write(move |tx| {tx.conn().execute_batch(&format!("CREATE TRIGGER reject_lifecycle_sync BEFORE INSERT ON background_jobs WHEN NEW.job_class='Calendar::SyncEntryJob' AND json_extract(NEW.arguments,'$.event_id')={event} BEGIN SELECT RAISE(ABORT,'late lifecycle queue failure'); END"))?;Ok(())}).await.unwrap();
    assert_eq!(
        exercise(&a, case).await.status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    a.db()
        .read(|c| {
            assert_eq!(
                campfire_db::User::find(c, DAVID)?.status,
                campfire_db::Status::Active
            );
            assert!(
                campfire_db::models::google_account::GoogleAccount::for_user(c, DAVID)?
                    .unwrap()
                    .connected()
            );
            for table in ["calendar_push_channels", "calendar_meeting_caches"] {
                assert_eq!(
                    c.query_row(
                        &format!("SELECT count(*) FROM {table} WHERE user_id=?"),
                        [DAVID],
                        |r| r.get::<_, i64>(0)
                    )?,
                    1
                );
            }
            assert_eq!(
                c.query_row(
                    "SELECT count(*) FROM background_jobs WHERE job_class LIKE 'Calendar::%'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                0
            );
            assert_eq!(
                c.query_row(
                    "SELECT count(*) FROM event_calendar_entries WHERE user_id=?",
                    [DAVID],
                    |r| r.get::<_, i64>(0)
                )?,
                2
            );
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        json!(*client.calls.lock().unwrap()),
        case["calls"],
        "remote stop precedes the rolled-back writer"
    );
}

/// The local disconnect and its durable cleanup commit together: a rejected cleanup job keeps the
/// grant, its entries, meeting cache, Meet links and channel, records nothing, and stops nothing
/// remotely.
#[tokio::test]
async fn google_disconnect_queue_rejection_rolls_back_entries_cache_links_and_channel() {
    let (a, client) = fixture(&disconnect_case()).await;
    a.db().write(|tx| {
        tx.conn().execute("UPDATE events SET meet_link_requested=1,meet_link='https://meet.google.com/fixture-link' WHERE organizer_id=?", [DAVID])?;
        Ok(())
    }).await.unwrap();
    let mut b = a.sign_in(DAVID).await;
    b.get("/users/me/profile").await;
    google_connection_tests::sudo(&a, &mut b).await;
    a.db().write(|tx| {
        tx.conn().execute_batch("CREATE TRIGGER reject_disconnect_cleanup BEFORE INSERT ON background_jobs WHEN NEW.job_class='Calendar::DisconnectCleanupJob' BEGIN SELECT RAISE(ABORT,'fixture cleanup queue failure'); END;")?;
        Ok(())
    }).await.unwrap();
    async fn snapshot(a: &TestApp) -> Value {
        a.db().read(|conn| {
            let mut state = serde_json::Map::new();
            let links = format!("SELECT id,meet_link FROM events WHERE organizer_id={DAVID} AND meet_link IS NOT NULL ORDER BY id");
            for (name, sql) in [
                ("accounts", "SELECT * FROM google_accounts ORDER BY id"),
                ("entries", "SELECT * FROM event_calendar_entries ORDER BY id"),
                ("cache", "SELECT * FROM calendar_meeting_caches ORDER BY id"),
                ("channels", "SELECT * FROM calendar_push_channels ORDER BY id"),
                ("links", links.as_str()),
                ("cleanups", "SELECT * FROM background_jobs WHERE job_class='Calendar::DisconnectCleanupJob' ORDER BY id"),
                ("audits", "SELECT * FROM audit_logs ORDER BY id"),
            ] {
                let mut statement = conn.prepare(sql)?;
                let columns = statement.column_count();
                let rows = statement.query_map([], |row| {
                    (0..columns).map(|column| Ok(match row.get_ref(column)? {
                        rusqlite::types::ValueRef::Null => Value::Null,
                        rusqlite::types::ValueRef::Integer(v) => json!(v),
                        rusqlite::types::ValueRef::Real(v) => json!(v),
                        rusqlite::types::ValueRef::Text(v) => json!(std::str::from_utf8(v).unwrap()),
                        rusqlite::types::ValueRef::Blob(_) => panic!("unexpected blob in disconnect state"),
                    })).collect::<rusqlite::Result<Vec<_>>>()
                })?.collect::<rusqlite::Result<Vec<_>>>()?;
                state.insert(name.into(), json!(rows));
            }
            Ok(Value::Object(state))
        }).await.unwrap()
    }
    let before = snapshot(&a).await;
    assert_eq!(before["entries"].as_array().unwrap().len(), 2);
    assert!(!before["cache"].as_array().unwrap().is_empty());
    assert!(!before["links"].as_array().unwrap().is_empty());
    let reply = b
        .write(Req::new(Method::DELETE, "/google/connection"))
        .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        snapshot(&a).await,
        before,
        "rejected durable cleanup must roll back every source change"
    );
    assert!(
        client.calls.lock().unwrap().is_empty(),
        "the remote stop follows the committed disconnect"
    );
}

type Meanwhile = dyn Fn(&mut Tx<'_>, &ArEncryption) -> campfire_db::Result<()> + Send + Sync;

/// Answers Google requests, recording each with the access token it carried, and runs
/// `meanwhile` (another request's reconnect) when the first request to `target` is sent.
/// [`Self::reject_first_delete`] answers the first DELETE 401, as for a revoked access token.
struct Interleaved {
    db: Database,
    secrets: Arc<rails_compat::Secrets>,
    target: &'static str,
    meanwhile: Arc<Meanwhile>,
    done: AtomicBool,
    reject_delete: AtomicBool,
    calls: Mutex<Vec<Value>>,
}
impl Interleaved {
    fn install(
        a: &TestApp,
        target: &'static str,
        meanwhile: impl Fn(&mut Tx<'_>, &ArEncryption) -> campfire_db::Result<()>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        let client = Arc::new(Self {
            db: a.db().clone(),
            secrets: a.booted.app.secrets.clone(),
            target,
            meanwhile: Arc::new(meanwhile),
            done: false.into(),
            reject_delete: false.into(),
            calls: Mutex::new(vec![]),
        });
        a.booted
            .app
            .google
            .install_api(api::Api::new(support::config(), client.clone()));
        client
    }
    /// Answers and records every request, with nothing in between.
    fn recording(a: &TestApp) -> Arc<Self> {
        Self::install(a, "", |_, _| Ok(()))
    }
    fn reject_first_delete(&self) {
        self.reject_delete.store(true, Ordering::SeqCst);
    }
    fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }
    /// Every request, as "METHOD path".
    fn requests(&self) -> Vec<String> {
        self.calls()
            .iter()
            .map(|call| {
                format!(
                    "{} {}",
                    call["method"].as_str().unwrap(),
                    call["path"].as_str().unwrap()
                )
            })
            .collect()
    }
}
impl Client for Interleaved {
    fn request<'a>(
        &'a self,
        _host: &'a str,
        method: Method,
        target: &'a str,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> BoxFuture<'a, Result<(u16, Vec<u8>), Unavailable>> {
        Box::pin(async move {
            if target == self.target && !self.done.swap(true, Ordering::SeqCst) {
                let enc = ArEncryption::new(&self.secrets);
                let meanwhile = self.meanwhile.clone();
                self.db.write(move |tx| meanwhile(tx, &enc)).await.unwrap();
            }
            let body = serde_json::from_slice::<Value>(&body).unwrap_or_else(|_| {
                json!(
                    url::form_urlencoded::parse(&body)
                        .into_owned()
                        .collect::<std::collections::BTreeMap<_, _>>()
                )
            });
            let authorization = headers
                .iter()
                .find(|(name, _)| name == "Authorization")
                .map(|(_, value)| value.clone());
            self.calls.lock().unwrap().push(json!({
                "method": method.to_string(),
                "path": target,
                "body": body,
                "authorization": authorization,
            }));
            if method == Method::DELETE && self.reject_delete.swap(false, Ordering::SeqCst) {
                return Ok((401, b"{}".to_vec()));
            }
            Ok(match target {
                "/token" => (
                    200,
                    json!({"access_token":"late-access-token","expires_in":3600})
                        .to_string()
                        .into_bytes(),
                ),
                _ => (200, b"{}".to_vec()),
            })
        })
    }
}
/// Another grant for David, saved as the OAuth callback saves one.
fn reconnect(
    tx: &mut Tx<'_>,
    enc: &ArEncryption,
    subject: &str,
    refresh_token: Option<&str>,
) -> campfire_db::Result<()> {
    let expires = tx.now().since(jiff::SignedDuration::from_hours(1));
    GoogleAccount::save_connection(
        tx,
        enc,
        ConnectionGrant {
            user_id: DAVID,
            email: format!("{subject}@gmail.test"),
            google_subject: Some(subject.into()),
            access_token: Some(format!("{subject}-access-token")),
            refresh_token: refresh_token.map(str::to_owned),
            access_token_expires_at: Some(expires),
            scopes: None,
        },
    )?;
    Ok(())
}
/// Records `google_event_id` as the member's published copy of `event`, as a sync after a
/// reconnect does.
fn republish(tx: &mut Tx<'_>, event: i64, google_event_id: &str) -> campfire_db::Result<()> {
    tx.conn().execute("INSERT INTO event_calendar_entries(event_id,user_id,google_event_id,synced_at,created_at,updated_at) VALUES(?,?,?,?,?,?)",rusqlite::params![event,DAVID,google_event_id,tx.now(),tx.now(),tx.now()])?;
    Ok(())
}
async fn expire_access_token(a: &TestApp) {
    a.db()
        .write(|tx| {
            let expired = tx.now().ago(jiff::SignedDuration::from_hours(1));
            tx.conn().execute(
                "UPDATE google_accounts SET access_token_expires_at=? WHERE user_id=?",
                rusqlite::params![expired, DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}
/// The disconnect through the route, with the notice it leaves.
async fn disconnect(a: &TestApp) -> (StatusCode, String) {
    let mut browser = a.sign_in(DAVID).await;
    browser.get("/users/me/profile").await;
    google_connection_tests::sudo(a, &mut browser).await;
    let reply = browser
        .write(Req::new(Method::DELETE, "/google/connection"))
        .await;
    let notice = browser.boot_flash().await["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    (reply.status, notice)
}
/// What a disconnect left: the grant, the channel rows, the calendar copies, the disconnect
/// audits and the durable cleanups.
async fn left(a: &TestApp) -> (Option<GoogleAccount>, Value, i64, i64, i64) {
    a.db()
        .read(|c| {
            let count = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
            let channels = c
                .prepare("SELECT channel_id,resource_id FROM calendar_push_channels WHERE user_id=?")?
                .query_map([DAVID], |r| {
                    Ok(json!([r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?]))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((
                GoogleAccount::for_user(c, DAVID)?,
                json!(channels),
                count("SELECT COUNT(*) FROM event_calendar_entries")?,
                count("SELECT COUNT(*) FROM audit_logs WHERE action='google.account.disconnect'")?,
                count("SELECT COUNT(*) FROM background_jobs WHERE job_class='Calendar::DisconnectCleanupJob'")?,
            ))
        })
        .await
        .unwrap()
}
const DISCONNECTED: &str = "Google Calendar disconnected.";
const STOP: &str = "/calendar/v3/channels/stop";
const OLD_CHANNEL: &str = "lifecycle-channel";
fn disconnect_case() -> Value {
    vectors()["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["spec"]["name"] == "disconnect_meeting")
        .unwrap()
        .clone()
}
/// The fixture's copies, under the deterministic IDs a publish reserves, so a republish after a
/// reconnect reuses them.
async fn deterministic_copies(a: &TestApp, case: &Value) -> Vec<String> {
    let events = case["entry_event_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event.as_i64().unwrap())
        .collect::<Vec<_>>();
    a.db()
        .write(move |tx| {
            events
                .into_iter()
                .map(|event| {
                    let id = google_entry::google_id(event, DAVID);
                    tx.conn().execute(
                        "UPDATE event_calendar_entries SET google_event_id=? WHERE event_id=? AND user_id=?",
                        rusqlite::params![id, event, DAVID],
                    )?;
                    Ok(id)
                })
                .collect()
        })
        .await
        .unwrap()
}
/// The arguments of the cleanup the disconnect queued, as stored.
async fn queued_cleanup(a: &TestApp) -> Value {
    a.db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT arguments FROM background_jobs WHERE job_class='Calendar::DisconnectCleanupJob'",
                [],
                |r| r.get::<_, String>(0),
            )?)
        })
        .await
        .map(|arguments| serde_json::from_str(&arguments).unwrap())
        .unwrap()
}
/// Runs the queued cleanup through the job runner, which completes it without a retry.
async fn run_cleanup(a: &TestApp) {
    let mut drain = QueueDrain::install(a).await;
    let runner = campfire_jobs::start(
        a.db().clone(),
        a.booted.app.jobs.queue.clone(),
        crate::jobs::registry(),
        a.booted.app.clone(),
        crate::queue::runner_config(&a.booted.app.config),
    );
    let retry = tokio::time::timeout(Duration::from_secs(5), drain.cleanup_attempt(a, 1))
        .await
        .expect("the queued cleanup ran");
    runner.shutdown(Duration::from_secs(5)).await;
    assert_eq!(retry, None, "the cleanup completed");
}
fn delete(google_event_id: &str) -> String {
    format!("DELETE {}/{google_event_id}", api::EVENTS)
}
fn stops(client: &Interleaved) -> Vec<Value> {
    client
        .calls()
        .into_iter()
        .filter(|call| call["path"] == STOP)
        .map(|call| call["body"].clone())
        .collect()
}

/// The disconnect commits before its remote stop, so a reconnect to another Google account that
/// lands during the stop is a new connection: the disconnect is complete and recorded, and the
/// new grant stays.
#[tokio::test]
async fn google_disconnect_commits_before_a_reconnect_during_the_remote_stop() {
    let (a, _) = fixture(&disconnect_case()).await;
    let client = Interleaved::install(&a, STOP, |tx, enc| {
        reconnect(tx, enc, "sub-other", Some("other-refresh-token"))
    });
    let (status, notice) = disconnect(&a).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(notice, DISCONNECTED);
    let (account, channels, entries, audits, cleanups) = left(&a).await;
    let account = account.expect("the reconnected grant stays");
    let enc = ArEncryption::new(&a.booted.app.secrets);
    assert!(account.connected());
    assert_eq!(account.google_subject.as_deref(), Some("sub-other"));
    assert_eq!(
        account.refresh_token(&enc).unwrap().as_deref(),
        Some("other-refresh-token")
    );
    assert_eq!(
        stops(&client),
        vec![json!({"id":OLD_CHANNEL,"resourceId":"lifecycle-resource"})]
    );
    assert_eq!(channels, json!([]), "the channel row went with the grant");
    assert_eq!(entries, 0, "the copies went with the grant");
    assert_eq!(
        (audits, cleanups),
        (1, 1),
        "the disconnect is recorded and its cleanup queued"
    );
}

/// The remote stop uses the grant the disconnect removed, refreshed with its own refresh token,
/// even when a reconnect stores another grant and a newer watch while that refresh is in flight.
/// It stops the channel the disconnect removed and leaves the reconnect's grant and channel be.
#[tokio::test]
async fn google_disconnect_stops_its_own_channel_with_its_own_grant() {
    let (a, _) = fixture(&disconnect_case()).await;
    expire_access_token(&a).await;
    let client = Interleaved::install(&a, "/token", |tx, enc| {
        reconnect(tx, enc, "sub-david", Some("rewatched-refresh-token"))?;
        google_calendar::replace_watch(
            tx,
            DAVID,
            "replacement-channel",
            "replacement-digest",
            Some("replacement-resource"),
            None,
        )
    });
    let (status, notice) = disconnect(&a).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(notice, DISCONNECTED);
    let calls = client.calls();
    assert_eq!(
        calls.iter().map(|call| &call["path"]).collect::<Vec<_>>(),
        vec!["/token", STOP]
    );
    assert_eq!(
        calls[0]["body"]["refresh_token"], "refresh-token",
        "the refresh used the removed grant's refresh token"
    );
    assert_eq!(
        calls[1]["authorization"], "Bearer late-access-token",
        "the stop used the removed grant's refreshed token, not the reconnect's"
    );
    assert_eq!(
        stops(&client),
        vec![json!({"id":OLD_CHANNEL,"resourceId":"lifecycle-resource"})],
        "the stop names the channel the disconnect removed"
    );
    let (account, channels, _, audits, cleanups) = left(&a).await;
    let account = account.expect("the reconnect stays");
    let enc = ArEncryption::new(&a.booted.app.secrets);
    assert_eq!(
        account.refresh_token(&enc).unwrap().as_deref(),
        Some("rewatched-refresh-token")
    );
    assert_eq!(
        account.access_token(&enc).unwrap().as_deref(),
        Some("sub-david-access-token"),
        "the stop's refresh is not stored over the reconnect"
    );
    assert_eq!(
        channels,
        json!([["replacement-channel", "replacement-resource"]]),
        "the new watch is intact"
    );
    assert_eq!((audits, cleanups), (1, 1));
}

/// A second disconnect, overtaken by the first, finds no grant: it changes nothing, records
/// nothing and stops nothing.
#[tokio::test]
async fn google_disconnect_without_a_grant_records_and_stops_nothing() {
    let (a, _) = fixture(&disconnect_case()).await;
    let client = Interleaved::recording(&a);
    assert_eq!(
        disconnect(&a).await,
        (StatusCode::FOUND, DISCONNECTED.to_owned())
    );
    assert_eq!(
        disconnect(&a).await,
        (StatusCode::FOUND, DISCONNECTED.to_owned())
    );
    assert_eq!(stops(&client).len(), 1, "only the first disconnect stops");
    let (account, channels, entries, audits, cleanups) = left(&a).await;
    assert!(account.is_none());
    assert_eq!((channels, entries, audits, cleanups), (json!([]), 0, 1, 1));
}

/// The member disconnects, then reconnects the same Google account before the queued cleanup
/// runs, and the reconnect republishes a copy under its deterministic ID. The cleanup, run from
/// the queue, deletes none of the copies in that calendar and does not revoke the grant: Google
/// would end the reconnected one with it.
#[tokio::test]
async fn google_disconnect_cleanup_spares_a_same_account_reconnect_and_its_copies() {
    let case = disconnect_case();
    let (a, _) = fixture(&case).await;
    let client = Interleaved::recording(&a);
    assert_eq!(
        disconnect(&a).await,
        (StatusCode::FOUND, DISCONNECTED.to_owned())
    );
    let (removed, ..) = left(&a).await;
    assert!(removed.is_none());
    let queued = queued_cleanup(&a).await;
    let copies = case["entry_event_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| format!("lifecycle-{event}"))
        .collect::<Vec<_>>();
    assert_eq!(queued[0], json!(copies));
    assert_eq!(
        queued[3],
        json!({"user_id":DAVID,"google_subject":"sub-david"})
    );
    let removed_id = queued[2].as_i64().unwrap();

    let enc = ArEncryption::new(&a.booted.app.secrets);
    let event = case["entry_event_ids"][0].as_i64().unwrap();
    let republished = copies[0].clone();
    a.db()
        .write(move |tx| {
            reconnect(tx, &enc, "sub-david", Some("refresh-token"))?;
            republish(tx, event, &republished)
        })
        .await
        .unwrap();
    let reconnected = left(&a).await.0.expect("the reconnected grant");
    assert_ne!(reconnected.id, removed_id, "the reconnect is a new row");

    run_cleanup(&a).await;
    assert_eq!(
        client.requests(),
        vec![format!("POST {STOP}")],
        "no copy deleted and no grant revoked"
    );
    let (account, _, entries, ..) = left(&a).await;
    let account = account.expect("the reconnected grant stays");
    let enc = ArEncryption::new(&a.booted.app.secrets);
    assert_eq!(account.id, reconnected.id);
    assert!(account.connected());
    assert_eq!(
        account.refresh_token(&enc).unwrap().as_deref(),
        Some("refresh-token")
    );
    assert_eq!(entries, 1, "the republished copy's entry stays");
}

/// The same with a new refresh token, and the copy republished by the production sync. The
/// tokens differ, but Google revokes a grant for the whole account, so the cleanup still keeps it.
#[tokio::test]
async fn google_disconnect_cleanup_spares_a_same_account_reconnect_with_a_new_token() {
    let case = disconnect_case();
    let (a, _) = fixture(&case).await;
    let copies = deterministic_copies(&a, &case).await;
    let client = Interleaved::recording(&a);
    assert_eq!(
        disconnect(&a).await,
        (StatusCode::FOUND, DISCONNECTED.to_owned())
    );
    assert_eq!(queued_cleanup(&a).await[0], json!(copies));
    let enc = ArEncryption::new(&a.booted.app.secrets);
    a.db()
        .write(move |tx| reconnect(tx, &enc, "sub-david", Some("new-refresh-token")))
        .await
        .unwrap();
    let event = case["entry_event_ids"][0].as_i64().unwrap();
    entry_sync::sync(&a.booted.app, event, DAVID).await.unwrap();
    assert_eq!(
        published(&a).await,
        vec![copies[0].clone()],
        "the sync republished the copy under its deterministic ID"
    );

    run_cleanup(&a).await;
    assert_eq!(
        client.requests(),
        vec![format!("POST {STOP}"), format!("POST {}", api::EVENTS)],
        "no copy deleted and no grant revoked"
    );
    let account = left(&a).await.0.expect("the reconnected grant stays");
    let enc = ArEncryption::new(&a.booted.app.secrets);
    assert!(account.connected());
    assert_eq!(
        account.refresh_token(&enc).unwrap().as_deref(),
        Some("new-refresh-token")
    );
    assert_eq!(published(&a).await, vec![copies[0].clone()]);
}

/// A reconnect to another Google account leaves the removed account's calendar behind. The
/// delayed cleanup deletes the copies there, even under the IDs the new calendar reuses, and
/// revokes the removed grant, both with that grant's own credentials.
#[tokio::test]
async fn google_disconnect_cleanup_clears_the_old_calendar_after_a_reconnect_to_another_account() {
    let case = disconnect_case();
    let (a, _) = fixture(&case).await;
    let copies = deterministic_copies(&a, &case).await;
    let client = Interleaved::recording(&a);
    assert_eq!(
        disconnect(&a).await,
        (StatusCode::FOUND, DISCONNECTED.to_owned())
    );
    let enc = ArEncryption::new(&a.booted.app.secrets);
    a.db()
        .write(move |tx| reconnect(tx, &enc, "sub-other", Some("other-refresh-token")))
        .await
        .unwrap();
    let event = case["entry_event_ids"][0].as_i64().unwrap();
    entry_sync::sync(&a.booted.app, event, DAVID).await.unwrap();
    assert_eq!(published(&a).await, vec![copies[0].clone()]);

    run_cleanup(&a).await;
    let calls = client.calls();
    assert_eq!(
        client.requests(),
        vec![
            format!("POST {STOP}"),
            format!("POST {}", api::EVENTS),
            delete(&copies[0]),
            delete(&copies[1]),
            "POST /revoke".into(),
        ]
    );
    for call in &calls[2..4] {
        assert_eq!(
            call["authorization"], "Bearer access-token",
            "the delete used the removed grant"
        );
    }
    assert_eq!(calls[4]["body"]["token"], "refresh-token");
    let account = left(&a).await.0.expect("the new grant stays");
    assert!(account.connected());
    assert_eq!(account.google_subject.as_deref(), Some("sub-other"));
    assert_eq!(
        published(&a).await,
        vec![copies[0].clone()],
        "the new calendar's entry stays"
    );
}

/// A reconnect to the same Google account can land while the cleanup refreshes the removed
/// grant's expired access token. The cleanup checks again once the refresh returns, so no delete
/// reaches the reconnected calendar, and the grant stays.
#[tokio::test]
async fn google_disconnect_cleanup_rechecks_a_reconnect_after_its_token_refresh() {
    let case = disconnect_case();
    let (a, _) = fixture(&case).await;
    expire_access_token(&a).await;
    Interleaved::recording(&a);
    assert_eq!(
        disconnect(&a).await,
        (StatusCode::FOUND, DISCONNECTED.to_owned())
    );
    let client = reconnect_during_refresh(&a, &case).await;

    run_cleanup(&a).await;
    assert_eq!(
        client.requests(),
        vec!["POST /token"],
        "no delete follows the refresh, and no revoke"
    );
    assert_eq!(
        client.calls()[0]["body"]["refresh_token"],
        "refresh-token",
        "the refresh used the removed grant"
    );
    assert!(left(&a).await.0.expect("the reconnect stays").connected());
}

/// The same for the refresh a 401 triggers: the rejected delete is not replayed into the
/// calendar a reconnect restored meanwhile.
#[tokio::test]
async fn google_disconnect_cleanup_rechecks_a_reconnect_before_replaying_a_rejected_delete() {
    let case = disconnect_case();
    let (a, _) = fixture(&case).await;
    Interleaved::recording(&a);
    assert_eq!(
        disconnect(&a).await,
        (StatusCode::FOUND, DISCONNECTED.to_owned())
    );
    let copies = queued_cleanup(&a).await[0].clone();
    let client = reconnect_during_refresh(&a, &case).await;
    client.reject_first_delete();

    run_cleanup(&a).await;
    assert_eq!(
        client.requests(),
        vec![delete(copies[0].as_str().unwrap()), "POST /token".into()],
        "the delete is not replayed, the second copy is kept, and the grant isn't revoked"
    );
    assert!(left(&a).await.0.expect("the reconnect stays").connected());
}

/// A cleanup queued by a release that didn't record its owner names only the removed account
/// row. Once a disconnect deleted that row, a reconnect's new row can hold the same calendar and
/// even the same token, so the cleanup deletes nothing and revokes nothing.
#[tokio::test]
async fn google_legacy_disconnect_cleanup_without_its_account_row_deletes_and_revokes_nothing() {
    let case = disconnect_case();
    let (a, _) = fixture(&case).await;
    let client = Interleaved::recording(&a);
    assert_eq!(
        disconnect(&a).await,
        (StatusCode::FOUND, DISCONNECTED.to_owned())
    );
    let legacy = legacy_cleanup(&a).await;
    let removed_id = legacy[2].as_i64().unwrap();
    let enc = ArEncryption::new(&a.booted.app.secrets);
    let event = case["entry_event_ids"][0].as_i64().unwrap();
    let republished = legacy[0][0].as_str().unwrap().to_owned();
    a.db()
        .write(move |tx| {
            reconnect(tx, &enc, "sub-david", Some("refresh-token"))?;
            republish(tx, event, &republished)
        })
        .await
        .unwrap();
    let reconnected = left(&a).await.0.expect("the reconnected grant");
    assert_ne!(reconnected.id, removed_id, "the reconnect is a new row");

    run_cleanup(&a).await;
    assert_eq!(
        client.requests(),
        vec![format!("POST {STOP}")],
        "no copy deleted and no grant revoked"
    );
    let account = left(&a).await.0.expect("the reconnected grant stays");
    assert_eq!(account.id, reconnected.id);
    assert!(account.connected());
}

/// A legacy cleanup whose account row a deactivation kept finds its owner in that row, and
/// revokes the deactivated member's grant.
#[tokio::test]
async fn google_legacy_deactivation_cleanup_revokes_with_its_kept_account_row() {
    let v = vectors();
    let case = v["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["spec"]["name"] == "deactivate_connected")
        .unwrap();
    let (a, _) = fixture(case).await;
    let client = Interleaved::recording(&a);
    assert_eq!(exercise(&a, case).await.status, StatusCode::OK);
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "DELETE FROM background_jobs WHERE job_class!='Calendar::DisconnectCleanupJob'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let legacy = legacy_cleanup(&a).await;
    let kept = left(&a).await.0.expect("the deactivation keeps the row");
    assert_eq!(legacy[2], json!(kept.id));
    assert!(!kept.connected());

    run_cleanup(&a).await;
    assert_eq!(
        client.requests(),
        vec![format!("POST {STOP}"), "POST /revoke".into()]
    );
    assert_eq!(client.calls()[1]["body"]["token"], "refresh-token");
}

/// Rewrites the queued cleanup as a release that didn't record its owner queued it, with three
/// arguments, and returns them.
async fn legacy_cleanup(a: &TestApp) -> Value {
    let mut legacy = queued_cleanup(a).await;
    legacy.as_array_mut().unwrap().truncate(3);
    let job: DisconnectCleanupJob = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(
        (job.0.2, job.0.3),
        (legacy[2].as_i64(), None),
        "a legacy payload decodes without an owner"
    );
    let arguments = legacy.to_string();
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE background_jobs SET arguments=? WHERE job_class='Calendar::DisconnectCleanupJob'",
                [arguments],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    legacy
}

/// Installs a client that reconnects David to the same Google account, and republishes the
/// case's first copy, while the first token refresh is in flight.
async fn reconnect_during_refresh(a: &TestApp, case: &Value) -> Arc<Interleaved> {
    let copy = queued_cleanup(a).await[0][0].as_str().unwrap().to_owned();
    let event = case["entry_event_ids"][0].as_i64().unwrap();
    Interleaved::install(a, "/token", move |tx, enc| {
        reconnect(tx, enc, "sub-david", Some("rewatched-refresh-token"))?;
        republish(tx, event, &copy)
    })
}

/// David's published copies, by Google event ID.
async fn published(a: &TestApp) -> Vec<String> {
    a.db()
        .read(|c| {
            Ok(c.prepare(
                "SELECT google_event_id FROM event_calendar_entries WHERE user_id=? ORDER BY id",
            )?
            .query_map([DAVID], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}
