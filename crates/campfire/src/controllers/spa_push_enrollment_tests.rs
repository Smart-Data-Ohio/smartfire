//! Browser enrollment uses the classic push controller over the same frozen database.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use campfire_kit::FrozenClock;
use serde_json::{Value, json};

use crate::controllers::presenters::test_support::{
    BENDER, BENDER_KEY, Browser, DAVID, KEVIN, Reply, Req, SEED_NOW, TestApp,
};
use crate::integrations::test_support::FakeResolver;

const ENDPOINT: &str = "https://fcm.googleapis.com/fcm/send/spa-enrollment";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:141.0) Gecko/20100101 Firefox/141.0";
const PATH: &str = "/api/v1/settings/push_subscriptions";
// Public P-256 generator point and scalar 1: deterministic test keys, never production keys.
const PUBLIC_KEY: &str =
    "BGsX0fLhLEJH-Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT-NC4v4af5uO5-tKfA-eFivOM1drMV7Oy7ZAaDe_UfU=";
const PRIVATE_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE=";

async fn app(extra: &[(&str, &str)]) -> Option<(TestApp, Arc<FrozenClock>, Arc<FakeResolver>)> {
    let clock = Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap()));
    let resolver = Arc::new(FakeResolver::new([(
        "fcm.googleapis.com",
        vec!["142.250.1.1"],
    )]));
    let mut network = crate::net::Network::system();
    network.resolver = resolver.clone();
    let vars = [&[("SPA_ENABLED", "1")][..], extra].concat();
    let app = TestApp::boot_with_network_clock_and_env(network, clock.clone(), &vars)
        .await?
        .without_job_runner()
        .await;
    Some((app, clock, resolver))
}

fn get(path: &str) -> Req {
    Req::new(Method::GET, path).header("accept", "application/json")
}

fn json_body(method: Method, path: &str, body: Value) -> Req {
    Req::new(method, path)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header("user-agent", USER_AGENT)
        .body(body.to_string())
}

fn body(endpoint: &str, p256dh: &str, auth: &str) -> Value {
    json!({"endpoint": endpoint, "p256dhKey": p256dh, "authKey": auth})
}

fn parse<T: serde::de::DeserializeOwned>(reply: &Reply) -> T {
    serde_json::from_slice(&reply.body).unwrap_or_else(|error| panic!("{error}: {}", reply.text()))
}

async fn rows(app: &TestApp) -> Value {
    app.db().read(|conn| {
        let strings = |sql: &str| -> rusqlite::Result<Vec<String>> {
            conn.prepare(sql)?.query_map([], |row| row.get(0))?.collect()
        };
        Ok(json!({
            "subscriptions": strings("SELECT json_array(id, user_id, endpoint, p256dh_key, auth_key, user_agent, created_at, updated_at) FROM push_subscriptions ORDER BY id")?,
            "audit": strings("SELECT json_array(action, details, actor_id, target_id, created_at) FROM audit_logs ORDER BY id")?,
            "jobs": conn.query_row("SELECT COUNT(*) FROM background_jobs", [], |row| row.get::<_, i64>(0))?,
        }))
    }).await.unwrap()
}

async fn create(browser: &mut Browser<'_>, endpoint: &str, p256dh: &str, auth: &str) -> Reply {
    let request = json_body(Method::POST, PATH, body(endpoint, p256dh, auth));
    browser.write(request).await
}

#[tokio::test]
async fn public_key_is_the_classic_presented_key_and_missing_or_invalid_config_is_null() {
    for vars in [
        vec![],
        vec![
            ("VAPID_PUBLIC_KEY", "invalid"),
            ("VAPID_PRIVATE_KEY", "invalid"),
        ],
        vec![
            ("VAPID_PUBLIC_KEY", PUBLIC_KEY),
            ("VAPID_PRIVATE_KEY", PRIVATE_KEY),
        ],
    ] {
        let Some((app, _, _)) = app(&vars).await else {
            return;
        };
        let mut browser = app.sign_in(DAVID).await;
        let reply = browser.send(get(&format!("{PATH}/key"))).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.header("cache-control"), Some("no-store"));
        let key: api::PushPublicKey = parse(&reply);
        assert_eq!(key.public_key, app.booted.app.vapid_public_key());
        assert_eq!(
            key.public_key.is_some(),
            vars.iter().any(|(_, value)| *value == PUBLIC_KEY)
        );
    }
}

#[tokio::test]
async fn enrollment_preserves_exact_deduplication_user_agent_and_user_scope() {
    let Some((spa_app, spa_clock, _)) = app(&[]).await else {
        return;
    };
    let mut spa = spa_app.sign_in(DAVID).await;
    let spa_capture = spa_app.booted.app.cable.capture_every_publication();
    let before = rows(&spa_app).await;
    for (p256dh, auth) in [
        ("p256", "auth"),
        ("p256", "auth"),
        ("rotated", "auth"),
        ("rotated", "rotated"),
    ] {
        spa_clock.advance(jiff::SignedDuration::from_secs(60));

        let reply = create(&mut spa, ENDPOINT, p256dh, auth).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let list: api::PushSubscriptionList = parse(&reply);
        assert!(
            list.push_subscriptions
                .iter()
                .any(|row| row.endpoint == ENDPOINT && row.browser == "Firefox")
        );
    }
    let mut spa_other = spa_app.sign_in(KEVIN).await;
    create(&mut spa_other, ENDPOINT, "p256", "auth").await;
    let subscriptions = spa_app
        .db()
        .read(|conn| campfire_db::PushSubscription::for_user(conn, DAVID))
        .await
        .unwrap();
    let matches: Vec<_> = subscriptions
        .iter()
        .filter(|row| row.endpoint.as_deref() == Some(ENDPOINT))
        .collect();
    assert_eq!(
        matches.len(),
        3,
        "repeat enrollment touches; rotated keys create separate rows"
    );
    assert!(
        matches
            .iter()
            .all(|row| row.user_agent.as_deref() == Some(USER_AGENT))
    );
    assert!(matches.iter().any(|row| row.created_at != row.updated_at));
    let after = rows(&spa_app).await;
    assert_eq!(after["audit"], before["audit"]);
    assert_eq!(after["jobs"], before["jobs"]);
    tokio::task::yield_now().await;
    assert!(spa_capture.take().is_empty());
}

#[tokio::test]
async fn invalid_endpoints_and_repeated_enrollment_with_private_dns_refuse_invalid_addresses() {
    let Some((spa_app, _, spa_dns)) = app(&[]).await else {
        return;
    };
    let mut spa = spa_app.sign_in(DAVID).await;
    create(&mut spa, ENDPOINT, "p256", "auth").await;
    let before = rows(&spa_app).await;
    spa_dns.set(
        "fcm.googleapis.com",
        vec![vec!["127.0.0.1".parse().unwrap()]],
    );
    for endpoint in [
        "",
        "invalid",
        "http://fcm.googleapis.com/push",
        "https://fcm.googleapis.com:8443/push",
        "https://example.com/push",
        ENDPOINT,
    ] {
        let reply = create(&mut spa, endpoint, "p256", "auth").await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        let error: api::ApiErrorResponse = parse(&reply);
        assert!(matches!(error.error, api::ApiError::Validation { .. }));
        assert_eq!(rows(&spa_app).await, before);
    }
}

#[tokio::test]
async fn enrollment_requires_csrf_a_typed_body_and_the_settings_body_limit() {
    let Some((app, _, _)) = app(&[]).await else {
        return;
    };
    let mut browser = app.sign_in(DAVID).await;
    browser.authenticity_token().await;
    let before = rows(&app).await;
    let reply = browser
        .send(json_body(
            Method::POST,
            PATH,
            body(ENDPOINT, "p256", "auth"),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(matches!(
        parse::<api::ApiErrorResponse>(&reply).error,
        api::ApiError::InvalidAuthenticityToken { .. }
    ));
    for body in [
        json!({}),
        json!({"endpoint": ENDPOINT, "p256dhKey": 2, "authKey": "auth"}),
        json!({"endpoint": ENDPOINT, "p256dhKey": "p256", "authKey": "auth", "userId": KEVIN}),
        body(ENDPOINT, &"a".repeat(65 * 1024), "auth"),
    ] {
        let reply = browser.write(json_body(Method::POST, PATH, body)).await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        assert!(matches!(
            parse::<api::ApiErrorResponse>(&reply).error,
            api::ApiError::Validation { .. }
        ));
        assert_eq!(rows(&app).await, before);
    }
}

#[tokio::test]
async fn every_push_personal_route_refuses_anonymous_bot_sessions_bot_keys_and_warmed_agent_tokens()
{
    use crate::controllers::agent_http_tests::{SECRET, initialize};
    let Some((app, _, _)) = app(&[]).await else {
        return;
    };
    initialize(&app).await;
    let mut anonymous = app.anonymous();
    let mut bot = app.sign_in(BENDER).await;
    let authorization = format!("Bearer {SECRET}");
    anonymous
        .send(get("/api/v1/me").header("authorization", &authorization))
        .await;
    let before = rows(&app).await;
    for (method, path) in [
        (Method::GET, PATH.to_string()),
        (Method::GET, format!("{PATH}/key")),
        (Method::POST, PATH.to_string()),
        (Method::DELETE, format!("{PATH}/1")),
    ] {
        for (kind, expected) in [
            ("anonymous", StatusCode::UNAUTHORIZED),
            ("bot_key", StatusCode::FORBIDDEN),
            ("agent", StatusCode::FORBIDDEN),
            ("bot_session", StatusCode::FORBIDDEN),
        ] {
            let path = if kind == "bot_key" {
                format!("{path}?bot_key={BENDER_KEY}")
            } else {
                path.clone()
            };
            let mut request = json_body(method.clone(), &path, body(ENDPOINT, "p256", "auth"));
            if kind == "agent" {
                request = request.header("authorization", &authorization);
            }
            let reply = if kind == "bot_session" {
                bot.write(request).await
            } else {
                anonymous.send(request).await
            };
            assert_eq!(reply.status, expected, "{kind} {path}: {}", reply.text());
            assert_eq!(rows(&app).await, before);
        }
    }
}

#[tokio::test]
async fn delete_is_classic_scoped_and_idempotent_without_audit_jobs_or_broadcasts() {
    let Some((spa_app, _, _)) = app(&[]).await else {
        return;
    };
    let mut spa = spa_app.sign_in(DAVID).await;
    create(&mut spa, ENDPOINT, "p256", "auth").await;
    let id = spa_app
        .db()
        .read(|conn| {
            Ok(campfire_db::PushSubscription::find_for_user_by_keys(
                conn, DAVID, ENDPOINT, "p256", "auth",
            )?
            .unwrap()
            .id)
        })
        .await
        .unwrap();
    let capture = spa_app.booted.app.cable.capture_every_publication();
    for viewer in [KEVIN, DAVID, DAVID] {
        let mut spa = spa_app.sign_in(viewer).await;
        let spa_reply = spa
            .write(json_body(
                Method::DELETE,
                &format!("{PATH}/{id}"),
                Value::Null,
            ))
            .await;
        assert_eq!(spa_reply.status, StatusCode::OK);
    }
    tokio::task::yield_now().await;
    assert!(capture.take().is_empty());
}

/// Holds the first two lookups until both have arrived, so two enrollments have both missed
/// the row before either saves it. The first to arrive then resolves publicly at once; the
/// second waits for `release` (sent once the first enrollment's row is committed), then answers
/// `second`. Later lookups resolve publicly at once.
struct OverlappingResolver {
    arrived: std::sync::atomic::AtomicUsize,
    both: tokio::sync::watch::Sender<bool>,
    release: tokio::sync::watch::Sender<bool>,
    second: Option<&'static str>,
}

const PUBLIC: &str = "142.250.1.1";

/// The second lookup's answer: resolution fails outright.
const UNRESOLVABLE: Option<&str> = None;

impl crate::net::Resolver for OverlappingResolver {
    fn lookup<'a>(
        &'a self,
        _host: &'a str,
    ) -> crate::net::BoxFuture<'a, std::io::Result<Vec<std::net::IpAddr>>> {
        Box::pin(async move {
            let mut both = self.both.subscribe();
            let mut release = self.release.subscribe();
            let arrival = self
                .arrived
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            if arrival >= 2 {
                self.both.send_replace(true);
            }
            let _ = both.wait_for(|ready| *ready).await;
            if arrival != 2 {
                return Ok(vec![PUBLIC.parse().unwrap()]);
            }
            let _ = release.wait_for(|released| *released).await;
            match self.second {
                Some(address) => Ok(vec![address.parse().unwrap()]),
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "no address",
                )),
            }
        })
    }
}

#[derive(Clone)]
struct LogCapture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Overlap {
    statuses: Vec<StatusCode>,
    saved: usize,
    log: String,
    device_class: Option<campfire_db::DeviceClass>,
}

/// The saved rows with this test's subscription tuple.
async fn saved_tuples(app: &TestApp) -> usize {
    app.db()
        .read(|conn| campfire_db::PushSubscription::for_user(conn, DAVID))
        .await
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.endpoint.as_deref() == Some(ENDPOINT)
                && row.p256dh_key.as_deref() == Some("p256")
                && row.auth_key.as_deref() == Some("auth")
        })
        .count()
}

/// A classic post and an SPA post for one subscription, overlapping as two tabs would: both
/// miss the row, the first commits its insert, and only then does the second resolve and write.
async fn overlapping_enrollments(
    second: Option<&'static str>,
    device_class: Option<&'static str>,
) -> Option<Overlap> {
    let log = Arc::new(std::sync::Mutex::new(vec![]));
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || LogCapture(writer.clone()))
        .finish();
    // Current-thread test runtime: the capture covers every await below. A second registrar
    // keeps callsite interest computed from both live dispatches (see the Google log test).
    let _capture = tracing::subscriber::set_default(subscriber);
    let _other_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());

    let clock = Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap()));
    let resolver = Arc::new(OverlappingResolver {
        arrived: Default::default(),
        both: tokio::sync::watch::channel(false).0,
        release: tokio::sync::watch::channel(false).0,
        second,
    });
    let mut network = crate::net::Network::system();
    network.resolver = resolver.clone();
    let app =
        TestApp::boot_with_network_clock_and_env(network, clock, &[("SPA_ENABLED", "1")]).await?;
    let app = app.without_job_runner().await;
    let mut classic = app.sign_in(DAVID).await;
    let mut spa = app.sign_in(DAVID).await;
    let ((classic_reply, spa_reply), ()) =
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            tokio::join!(
                async {
                    tokio::join!(create(&mut classic, ENDPOINT, "p256", "auth"), async {
                        let mut input = body(ENDPOINT, "p256", "auth");
                        if let Some(class) = device_class {
                            input["deviceClass"] = json!(class);
                        }
                        spa.write(json_body(Method::POST, PATH, input)).await
                    },)
                },
                async {
                    // The second lookup answers only after the first insert is committed.
                    while saved_tuples(&app).await == 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                    resolver.release.send_replace(true);
                },
            )
        })
        .await
        .expect("both enrollments reach name resolution and finish");
    let mut statuses = vec![classic_reply.status, spa_reply.status];
    statuses.sort();
    let log = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    Some(Overlap {
        statuses,
        saved: saved_tuples(&app).await,
        device_class: app
            .db()
            .read(|conn| {
                Ok(campfire_db::PushSubscription::find_for_user_by_keys(
                    conn, DAVID, ENDPOINT, "p256", "auth",
                )?
                .and_then(|s| s.device_class))
            })
            .await
            .unwrap(),
        log,
    })
}

const OVERLAP_LOG: &str = "push subscription enrollment found the row an overlapping request saved";

#[tokio::test]
async fn overlapping_concurrent_enrollments_save_one_subscription() {
    let Some(overlap) = overlapping_enrollments(Some(PUBLIC), None).await else {
        return;
    };
    assert_eq!(overlap.statuses, [StatusCode::OK, StatusCode::OK]);
    assert_eq!(
        overlap.saved, 1,
        "the later enrollment touches the row the earlier one saved"
    );
    assert_eq!(
        overlap
            .log
            .matches(&format!("{OVERLAP_LOG} outcome=OverlapTouched"))
            .count(),
        1,
        "the later enrollment took the in-transaction recheck: {}",
        overlap.log
    );
}

#[tokio::test]
async fn an_overlapping_enrollment_that_fails_its_own_validation_is_refused() {
    // Sequentially, the second request would find the saved row, re-validate it with its own
    // resolution, and answer 422 when that resolution is private or fails. Overlapping must too.
    for second in [UNRESOLVABLE, Some("10.0.0.7"), Some("127.0.0.1")] {
        let Some(overlap) = overlapping_enrollments(second, None).await else {
            return;
        };
        assert_eq!(
            overlap.statuses,
            [StatusCode::OK, StatusCode::UNPROCESSABLE_ENTITY],
            "second resolution {second:?}"
        );
        assert_eq!(overlap.saved, 1, "second resolution {second:?}");
        assert_eq!(
            overlap
                .log
                .matches(&format!("{OVERLAP_LOG} outcome=OverlapRefused"))
                .count(),
            1,
            "second resolution {second:?} was refused by the in-transaction recheck: {}",
            overlap.log
        );
    }
}

#[tokio::test]
async fn push_device_class_updates_on_enrollment_without_changing_subscription_identity() {
    let Some((app, _, _)) = app(&[]).await else {
        return;
    };
    let mut browser = app.sign_in(DAVID).await;
    for reported in [Some("mobile"), None, Some("desktop"), Some("unknown")] {
        let mut input = body(ENDPOINT, "p256", "auth");
        if let Some(class) = reported {
            input["deviceClass"] = json!(class);
        }
        let reply = browser.write(json_body(Method::POST, PATH, input)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let saved = app
            .db()
            .read(|conn| campfire_db::PushSubscription::for_user(conn, DAVID))
            .await
            .unwrap();
        let saved: Vec<_> = saved
            .iter()
            .filter(|s| s.endpoint.as_deref() == Some(ENDPOINT))
            .collect();
        assert_eq!(saved.len(), 1);
        assert_eq!(
            saved[0].device_class.unwrap().name(),
            reported.unwrap_or("mobile")
        );
    }
    let reply = browser.write(json_body(Method::POST, PATH,
        json!({"endpoint": ENDPOINT, "p256dhKey": "p256", "authKey": "auth", "deviceClass": "watch"}))).await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    let error: api::ApiErrorResponse = parse(&reply);
    assert!(matches!(error.error, api::ApiError::Validation { .. }));
}

#[tokio::test]
async fn push_device_class_survives_overlapping_implicit_and_explicit_enrollment() {
    let Some(overlap) = overlapping_enrollments(Some(PUBLIC), Some("mobile")).await else {
        return;
    };
    assert_eq!(overlap.statuses, [StatusCode::OK, StatusCode::OK]);
    assert_eq!(overlap.saved, 1);
    assert_eq!(overlap.device_class, Some(campfire_db::DeviceClass::Mobile));
}

#[tokio::test]
async fn push_device_class_refresh_reclassifies_existing_subscription_and_skips_unchanged_writes() {
    let Some((app, clock, _)) = app(&[]).await else {
        return;
    };
    let mut browser = app.sign_in(DAVID).await;
    let mut saved = Vec::new();
    for class in ["desktop", "mobile", "mobile"] {
        clock.advance(jiff::SignedDuration::from_secs(60));
        let mut input = body(ENDPOINT, "p256", "auth");
        input["deviceClass"] = json!(class);
        let reply = browser.write(json_body(Method::POST, PATH, input)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let rows = app
            .db()
            .read(|conn| campfire_db::PushSubscription::for_user(conn, DAVID))
            .await
            .unwrap();
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|row| row.endpoint.as_deref() == Some(ENDPOINT))
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].device_class.unwrap().name(), class);
        saved.push(rows.into_iter().next().unwrap());
    }
    assert_eq!(saved[0].id, saved[1].id);
    assert_eq!(saved[1].id, saved[2].id);
    assert_eq!(saved[0].created_at, saved[2].created_at);
    assert_ne!(saved[0].updated_at, saved[1].updated_at);
    assert_eq!(saved[1].updated_at, saved[2].updated_at);
}

/// David's saved subscriptions: `(id, endpoint, p256dh_key)`.
async fn davids_subscriptions(app: &TestApp) -> Vec<(i64, String, String)> {
    app.db()
        .read(|conn| campfire_db::PushSubscription::for_user(conn, DAVID))
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.id,
                row.endpoint.unwrap_or_default(),
                row.p256dh_key.unwrap_or_default(),
            )
        })
        .collect()
}

/// Signs David in with none of his seeded subscriptions saved.
async fn without_davids_subscriptions(app: &TestApp) {
    app.db()
        .write(|tx| {
            tx.conn()
                .execute("DELETE FROM push_subscriptions WHERE user_id=?", [DAVID])?;
            Ok(())
        })
        .await
        .unwrap();
}

fn replacing(endpoint: &str, p256dh: &str, replaced: i64) -> Value {
    let mut body = body(endpoint, p256dh, "auth");
    body["replaceSubscriptionId"] = json!(replaced);
    body
}

#[tokio::test]
async fn a_refresh_after_the_device_was_removed_elsewhere_is_not_found_and_saves_nothing() {
    let Some((app, _, _)) = app(&[]).await else {
        return;
    };
    without_davids_subscriptions(&app).await;
    let mut spa = app.sign_in(DAVID).await;
    create(&mut spa, ENDPOINT, "p256", "auth").await;
    let [(id, ..)] = davids_subscriptions(&app).await[..] else {
        panic!("one subscription");
    };
    // Removed from another device between this browser's GET and its refresh.
    let removed = spa
        .write(Req::new(Method::DELETE, &format!("{PATH}/{id}")))
        .await;
    assert_eq!(removed.status, StatusCode::OK);

    for endpoint in [ENDPOINT, "https://fcm.googleapis.com/fcm/send/rotated"] {
        let reply = spa
            .write(json_body(
                Method::POST,
                PATH,
                replacing(endpoint, "p256", id),
            ))
            .await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
        let error: api::ApiErrorResponse = parse(&reply);
        assert!(matches!(error.error, api::ApiError::NotFound { .. }));
        assert!(
            davids_subscriptions(&app).await.is_empty(),
            "nothing resurrected"
        );
    }

    // Someone else's subscription can't be replaced either.
    let mut kevin = app.sign_in(KEVIN).await;
    create(&mut kevin, ENDPOINT, "kevin", "auth").await;
    let kevins = app
        .db()
        .read(|conn| campfire_db::PushSubscription::for_user(conn, KEVIN))
        .await
        .unwrap()[0]
        .id;
    let reply = spa
        .write(json_body(
            Method::POST,
            PATH,
            replacing(ENDPOINT, "p256", kevins),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    assert!(davids_subscriptions(&app).await.is_empty());
}

#[tokio::test]
async fn a_save_expecting_someone_else_conflicts_and_saves_nothing() {
    let Some((app, _, _)) = app(&[]).await else {
        return;
    };
    without_davids_subscriptions(&app).await;
    let mut spa = app.sign_in(DAVID).await;
    let expecting = |user: i64| {
        let mut body = body(ENDPOINT, "p256", "auth");
        body["expectedUserId"] = json!(user);
        body
    };

    // A stale tab still showing Kevin, under David's session.
    let reply = spa
        .write(json_body(Method::POST, PATH, expecting(KEVIN)))
        .await;
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.text());
    let error: api::ApiErrorResponse = parse(&reply);
    assert!(matches!(error.error, api::ApiError::Conflict { .. }));
    let saved = app
        .db()
        .read(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM push_subscriptions WHERE endpoint=?",
                [ENDPOINT],
                |row| row.get::<_, i64>(0),
            )
            .map_err(Into::into)
        })
        .await
        .unwrap();
    assert_eq!(saved, 0, "no one enrolled");

    let reply = spa
        .write(json_body(Method::POST, PATH, expecting(DAVID)))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let [(_, endpoint, _)] = &davids_subscriptions(&app).await[..] else {
        panic!("one subscription");
    };
    assert_eq!(endpoint, ENDPOINT);
}

#[tokio::test]
async fn a_list_expecting_someone_else_conflicts_and_without_it_lists_as_before() {
    let Some((app, _, _)) = app(&[]).await else {
        return;
    };
    let mut spa = app.sign_in(DAVID).await;
    let reply = create(&mut spa, ENDPOINT, "p256", "auth").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let listed = |reply: &Reply| {
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let list: api::PushSubscriptionList = parse(reply);
        list.push_subscriptions
            .iter()
            .any(|subscription| subscription.endpoint == ENDPOINT)
    };

    assert!(listed(&spa.send(get(PATH)).await));
    let davids = spa
        .send(get(&format!("{PATH}?expectedUserId={DAVID}")))
        .await;
    assert!(listed(&davids));

    // A stale tab still showing Kevin, or naming no account at all, under David's session. A bare
    // key, an array or a hash is present but names no one, so it conflicts rather than lists.
    for query in [
        format!("expectedUserId={KEVIN}"),
        format!("expectedUserId={DAVID}x"),
        "expectedUserId=".to_string(),
        "expectedUserId".to_string(),
        format!("expectedUserId[]={DAVID}"),
        format!("expectedUserId[a]={DAVID}"),
    ] {
        let reply = spa.send(get(&format!("{PATH}?{query}"))).await;
        assert_eq!(
            reply.status,
            StatusCode::CONFLICT,
            "{query}: {}",
            reply.text()
        );
        let error: api::ApiErrorResponse = parse(&reply);
        assert!(matches!(error.error, api::ApiError::Conflict { .. }));
    }
}

#[tokio::test]
async fn a_replacing_save_swaps_the_saved_row_in_one_write() {
    let Some((app, _, _)) = app(&[]).await else {
        return;
    };
    without_davids_subscriptions(&app).await;
    let mut spa = app.sign_in(DAVID).await;
    create(&mut spa, ENDPOINT, "p256", "auth").await;
    let [(old, ..)] = davids_subscriptions(&app).await[..] else {
        panic!("one subscription");
    };

    // The same subscription refreshed: the row is touched, not replaced.
    let reply = spa
        .write(json_body(
            Method::POST,
            PATH,
            replacing(ENDPOINT, "p256", old),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(
        davids_subscriptions(&app).await,
        [(old, ENDPOINT.to_string(), "p256".to_string())]
    );

    // A new application server key: a new endpoint replaces the old row.
    let rotated = "https://fcm.googleapis.com/fcm/send/rotated";
    let reply = spa
        .write(json_body(
            Method::POST,
            PATH,
            replacing(rotated, "fresh", old),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let list: api::PushSubscriptionList = parse(&reply);
    let saved = davids_subscriptions(&app).await;
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert_ne!(saved[0].0, old);
    assert_eq!(
        (saved[0].1.as_str(), saved[0].2.as_str()),
        (rotated, "fresh")
    );
    assert_eq!(
        list.push_subscriptions
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>(),
        [saved[0].0]
    );

    // A refused endpoint keeps the row it would have replaced.
    let reply = spa
        .write(json_body(
            Method::POST,
            PATH,
            replacing("https://example.com/not-a-push-service", "p256", saved[0].0),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(davids_subscriptions(&app).await, saved);
}

/// A browser that signs in again keeps its subscription, which then goes with the new session.
#[tokio::test]
async fn a_subscription_enrolled_again_goes_with_the_session_that_did_it() {
    let Some((app, clock, _)) = app(&[]).await else {
        return;
    };
    without_davids_subscriptions(&app).await;
    let mut input = body(ENDPOINT, "p256", "auth");
    input["deviceClass"] = json!("desktop");
    let enroll = async |browser: &mut Browser<'_>| {
        let reply = browser
            .write(json_body(Method::POST, PATH, input.clone()))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    };
    enroll(&mut app.sign_in(DAVID).await).await;
    clock.advance(jiff::SignedDuration::from_hours(1));
    let mut again = app.sign_in(DAVID).await;
    clock.advance(jiff::SignedDuration::from_mins(1));
    enroll(&mut again).await;
    let left = app
        .db()
        .write(|tx| {
            let session = campfire_db::Session::for_user(tx.conn(), DAVID)?
                .into_iter()
                .max_by_key(|session| session.id)
                .unwrap();
            campfire_db::PushSubscription::destroy_for_session(tx, &session, None)?;
            campfire_db::PushSubscription::for_user(tx.conn(), DAVID)
        })
        .await
        .unwrap();
    assert!(left.is_empty(), "{left:?}");
}

/// Answers once released, so a test can act while an enrollment waits on DNS.
#[derive(Default)]
struct HeldResolver {
    reached: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl crate::net::Resolver for HeldResolver {
    fn lookup<'a>(
        &'a self,
        _host: &'a str,
    ) -> crate::net::BoxFuture<'a, std::io::Result<Vec<std::net::IpAddr>>> {
        Box::pin(async move {
            self.reached.notify_one();
            self.release.notified().await;
            Ok(vec![PUBLIC.parse().unwrap()])
        })
    }
}

/// A browser signed out while its endpoint resolves saves no subscription: new, saved before, or
/// replacing another.
#[tokio::test]
async fn a_session_that_ends_during_enrollment_saves_no_subscription() {
    for enrolling in ["new", "saved", "replacing"] {
        let resolver = Arc::new(HeldResolver::default());
        let mut network = crate::net::Network::system();
        network.resolver = resolver.clone();
        let clock = Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap()));
        let Some(app) = TestApp::boot_with_network_clock_and_env(network, clock, &[]).await else {
            return;
        };
        let app = app.without_job_runner().await;
        let mut browser = app.sign_in(DAVID).await;
        let mut input = body(ENDPOINT, "p256", "auth");
        let (reply, kept) = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            // The saved one outlives the sign-out, as the subscription of the browser making it does.
            match enrolling {
                "saved" => {
                    saved_subscription(&app).await;
                    input = body(KEPT_ENDPOINT, "key", "auth");
                }
                "replacing" => {
                    input["replaceSubscriptionId"] = json!(saved_subscription(&app).await);
                }
                _ => {}
            }
            tokio::join!(browser.write(json_body(Method::POST, PATH, input)), async {
                resolver.reached.notified().await;
                app.db()
                    .write(|tx| {
                        for session in campfire_db::Session::for_user(tx.conn(), DAVID)? {
                            session.destroy(tx)?;
                        }
                        Ok(())
                    })
                    .await
                    .unwrap();
                let kept = rows(&app).await["subscriptions"].clone();
                resolver.release.notify_one();
                kept
            },)
        })
        .await
        .expect("the enrollment reached name resolution and finished");
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());
        assert_eq!(rows(&app).await["subscriptions"], kept, "{enrolling}");
    }
}

const KEPT_ENDPOINT: &str = "https://fcm.googleapis.com/fcm/send/kept";

async fn saved_subscription(app: &TestApp) -> i64 {
    app.db()
        .write(|tx| {
            Ok(tx.conn().query_row(
                "INSERT INTO push_subscriptions(user_id,endpoint,p256dh_key,auth_key,created_at,updated_at)
                 VALUES (?1,?3,'key','auth',?2,?2) RETURNING id",
                rusqlite::params![DAVID, tx.now(), KEPT_ENDPOINT],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// The id of the newest session David has.
async fn newest_session(app: &TestApp) -> i64 {
    app.db()
        .read(|conn| {
            Ok(campfire_db::Session::for_user(conn, DAVID)?
                .into_iter()
                .map(|session| session.id)
                .max()
                .unwrap())
        })
        .await
        .unwrap()
}

async fn endpoints(app: &TestApp) -> Vec<String> {
    davids_subscriptions(app)
        .await
        .into_iter()
        .map(|(_, endpoint, _)| endpoint)
        .collect()
}

const PHONE: &str = "https://fcm.googleapis.com/fcm/send/phone";
const TABLET: &str = "https://fcm.googleapis.com/fcm/send/tablet";

async fn revoke(browser: &mut Browser<'_>, session: i64) -> api::SessionList {
    let reply = browser
        .write(Req::new(
            Method::DELETE,
            &format!("/api/v1/settings/sessions/{session}"),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    parse(&reply)
}

/// Three browsers in use at the same time. Ending one takes its own subscription only.
#[tokio::test]
async fn signing_out_a_session_removes_exactly_what_it_enrolled() {
    let Some((app, clock, _)) = app(&[]).await else {
        return;
    };
    without_davids_subscriptions(&app).await;
    let mut laptop = app.sign_in(DAVID).await;
    let mut phone = app.sign_in(DAVID).await;
    let phones = newest_session(&app).await;
    let mut tablet = app.sign_in(DAVID).await;
    let tablets = newest_session(&app).await;
    clock.advance(jiff::SignedDuration::from_mins(1));
    create(&mut laptop, ENDPOINT, "p256", "auth").await;
    create(&mut phone, PHONE, "p256", "auth").await;
    create(&mut tablet, TABLET, "p256", "auth").await;

    let list = revoke(&mut laptop, phones).await;
    assert_eq!(list.notice.as_deref(), Some("Signed out that session."));
    assert_eq!(endpoints(&app).await, [ENDPOINT, TABLET]);

    // The laptop's browser enrolls the tablet's subscription again: it's the laptop's now.
    create(&mut laptop, TABLET, "p256", "auth").await;
    revoke(&mut laptop, tablets).await;
    assert_eq!(endpoints(&app).await, [ENDPOINT, TABLET]);
}

/// A browser that signs itself out without naming its endpoint leaves nothing behind either.
#[tokio::test]
async fn signing_out_removes_what_the_session_enrolled() {
    let Some((app, _, _)) = app(&[]).await else {
        return;
    };
    without_davids_subscriptions(&app).await;
    let mut laptop = app.sign_in(DAVID).await;
    let mut phone = app.sign_in(DAVID).await;
    create(&mut laptop, ENDPOINT, "p256", "auth").await;
    create(&mut phone, PHONE, "p256", "auth").await;
    let phones = newest_session(&app).await;
    let reply = phone
        .write(Req::new(
            Method::DELETE,
            &format!("/api/v1/settings/sessions/{phones}"),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());
    assert_eq!(endpoints(&app).await, [ENDPOINT]);
}

/// A subscription saved before sessions were recorded, or whose session is gone, goes with any
/// session that was in use when it was made.
#[tokio::test]
async fn a_subscription_without_a_live_session_keeps_the_time_rule() {
    for unlinked in ["NULL", "999999999"] {
        let Some((app, clock, _)) = app(&[]).await else {
            return;
        };
        without_davids_subscriptions(&app).await;
        let mut laptop = app.sign_in(DAVID).await;
        create(&mut laptop, ENDPOINT, "p256", "auth").await;
        clock.advance(jiff::SignedDuration::from_mins(1));
        let mut phone = app.sign_in(DAVID).await;
        let phones = newest_session(&app).await;
        clock.advance(jiff::SignedDuration::from_mins(1));
        create(&mut phone, PHONE, "p256", "auth").await;
        app.db()
            .write(move |tx| {
                tx.conn().execute(
                    &format!("UPDATE push_subscriptions SET session_id={unlinked} WHERE user_id=?"),
                    [DAVID],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let list = revoke(&mut laptop, phones).await;
        assert_eq!(
            list.notice.as_deref(),
            Some(
                "Signed out that session. Your other devices may need notifications turned on again."
            )
        );
        // Made before the phone signed in.
        assert_eq!(endpoints(&app).await, [ENDPOINT], "{unlinked}");
    }
}
