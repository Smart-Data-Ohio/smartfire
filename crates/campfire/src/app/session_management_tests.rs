//! Seeded session/device requests, durable mail jobs, and actual ordered socket revocation.
use crate::controllers::presenters::test_support::{DAVID, KEVIN, Req, TestApp};
use axum::http::{Method, StatusCode};
use campfire_db::{NewSession, Session, User, UserDevice};
use std::sync::Arc;
const CHROME: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const FIREFOX: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:121.0) Gecko/20100101 Firefox/121.0";
async fn app() -> TestApp {
    TestApp::boot()
        .await
        .expect("build the pinned WS19 default seed")
}
async fn new_other(a: &TestApp, user_id: i64, days: i64) -> Session {
    a.db()
        .write(move |tx| {
            let s = Session::start_with(
                tx,
                user_id,
                NewSession {
                    user_agent: Some(FIREFOX),
                    ip_address: Some("192.0.2.20"),
                    ..Default::default()
                },
            )?;
            tx.conn().execute(
                "UPDATE sessions SET last_active_at=? WHERE id=?",
                rusqlite::params![
                    tx.now().ago(jiff::SignedDuration::from_secs(days * 86400)),
                    s.id
                ],
            )?;
            Ok(s)
        })
        .await
        .unwrap()
}
#[tokio::test]
async fn session_descriptions_match_rails_browser_os_and_unknown_cases() {
    let a = app().await;
    let mut s = new_other(&a, KEVIN, 0).await;
    let safari = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1";
    let edge = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36 Edg/120.0.0.0";
    for (ua, expected) in [
        (Some(CHROME), "Chrome on macOS"),
        (Some(FIREFOX), "Firefox on Windows"),
        (Some(safari), "Safari on iPhone"),
        (Some(edge), "Edge on Windows"),
        (None, "Unknown browser on Unknown device"),
        (Some("Rails Testing"), "Unknown browser on Unknown device"),
    ] {
        s.user_agent = ua.map(str::to_string);
        assert_eq!(crate::authentication::device_description(&s), expected);
    }
}
async fn password(
    b: &mut crate::controllers::presenters::test_support::Browser<'_>,
) -> crate::controllers::presenters::test_support::Reply {
    let body =
        serde_json::json!({"emailAddress": "david@37signals.com", "password": "secret123456"});
    b.write(
        Req::new(Method::POST, "/api/v1/session")
            .header("user-agent", CHROME)
            .json_body(&body),
    )
    .await
}
/// Where a completed sign-in sends the SPA (`None` for any other answer).
fn signed_in(reply: &crate::controllers::presenters::test_support::Reply) -> Option<String> {
    let body = reply.json();
    (body["kind"] == "signedIn").then(|| body["location"].as_str().unwrap().to_string())
}
async fn stats(a: &TestApp) -> (i64, i64, i64) {
    a.db().read(|c|Ok((Session::count_for_user(c,DAVID)?,UserDevice::for_user(c,DAVID)?.len() as i64,c.query_row("SELECT count(*) FROM activity_items WHERE user_id=? AND event_type='new_sign_in'",[DAVID],|r|r.get(0))?))).await.unwrap()
}
#[tokio::test]
async fn completed_sign_ins_record_devices_first_and_known_are_quiet_new_alerts_survive_sign_out() {
    let a = app().await.without_job_runner().await;
    a.db()
        .write(|tx| {
            User::find(tx.conn(), DAVID)?.reset_two_factor(tx)?;
            tx.conn()
                .execute("DELETE FROM user_devices WHERE user_id=?", [DAVID])?;
            tx.conn().execute(
                "DELETE FROM activity_items WHERE user_id=? AND event_type='new_sign_in'",
                [DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut first = a.anonymous();
    let reply = password(&mut first).await;
    assert_eq!(
        signed_in(&reply).as_deref(),
        Some("http://campfire.test/app/")
    );
    let cookie = reply
        .headers
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|s| s.starts_with("device_id="))
        .unwrap()
        .to_lowercase();
    assert!(cookie.contains("httponly") && cookie.contains("samesite=lax"));
    assert_eq!((stats(&a).await.1, stats(&a).await.2), (1, 0));
    first.write(Req::new(Method::DELETE, "/session")).await;
    password(&mut first).await;
    assert_eq!((stats(&a).await.1, stats(&a).await.2), (1, 0));
    a.db()
        .write(|tx| {
            for s in Session::for_user(tx.conn(), DAVID)? {
                s.destroy(tx)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let mut second = a.anonymous();
    assert_eq!(
        signed_in(&password(&mut second).await).as_deref(),
        Some("http://campfire.test/app/")
    );
    assert_eq!((stats(&a).await.1, stats(&a).await.2), (2, 1));
    a.db().read(|c|{let session=latest_row(c)?;let (source,id):(String,i64)=c.query_row("SELECT source_type,source_id FROM activity_items WHERE user_id=? AND event_type='new_sign_in' ORDER BY id DESC LIMIT 1",[DAVID],|r|Ok((r.get(0)?,r.get(1)?)))?;assert_eq!((source,id),("Session".into(),session.id));assert_eq!(session.user_agent.as_deref(),Some(CHROME));assert!(!session.two_factor_verified());assert_eq!(c.query_row("SELECT count(*) FROM background_jobs WHERE job_class='Smartfire::MailDeliveryJob'",[],|r|r.get::<_,i64>(0))?,0);Ok(())}).await.unwrap();
}
fn latest_row(c: &campfire_db::Connection) -> campfire_db::Result<Session> {
    Ok(Session::for_user(c, DAVID)?
        .into_iter()
        .max_by_key(|s| s.id)
        .unwrap())
}

#[tokio::test]
async fn pending_first_factor_records_nothing_until_challenge_completes() {
    let a = app().await;
    a.db()
        .write(|tx| {
            UserDevice::record_sign_in(tx, DAVID, Some("previous-device"), Some(CHROME)).map(|_| ())
        })
        .await
        .unwrap();
    let before = stats(&a).await;
    let mut b = a.anonymous();
    assert_eq!(
        password(&mut b).await.json()["kind"],
        "secondFactorRequired"
    );
    assert_eq!(stats(&a).await, before);
    let enc = rails_compat::ar_encryption::ArEncryption::new(&a.booted.app.secrets);
    let secret = a
        .db()
        .write(move |tx| {
            let c = campfire_db::TwoFactorCredential::for_user(tx.conn(), DAVID)?.unwrap();
            tx.conn().execute(
                "UPDATE two_factor_credentials SET last_totp_at=NULL WHERE id=?",
                [c.id],
            )?;
            c.secret(&enc)
        })
        .await
        .unwrap();
    let code = rails_compat::totp::at(&secret, a.booted.app.clock.now().as_second()).unwrap();
    assert_eq!(
        b.answer_challenge(&code, false).await.json()["kind"],
        "signedIn"
    );
    assert_eq!(stats(&a).await, (before.0 + 1, before.1 + 1, before.2 + 1));
}
#[tokio::test]
async fn configured_sign_in_uses_ws10_and_enqueue_failure_rolls_back_every_auth_row() {
    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        "2026-03-02T16:00:00Z".parse().unwrap(),
    ));
    let a = TestApp::boot_with_clock_and_env(
        clock,
        &[
            ("SMTP_ADDRESS", "smtp.invalid"),
            ("MAILER_FROM", "alerts@example.com"),
            ("APP_URL", "http://campfire.test"),
        ],
    )
    .await
    .expect("default seed");
    a.db().write(|tx|{User::find(tx.conn(),DAVID)?.reset_two_factor(tx)?;tx.conn().execute_batch("CREATE TABLE ws9_sign_in_mail(args TEXT NOT NULL); CREATE TRIGGER ws9_capture_sign_in_mail BEFORE INSERT ON background_jobs WHEN NEW.job_class='Smartfire::MailDeliveryJob' BEGIN INSERT INTO ws9_sign_in_mail VALUES(NEW.arguments); END; CREATE TRIGGER ws9_reject_sign_in_mail BEFORE INSERT ON background_jobs WHEN NEW.job_class='Smartfire::MailDeliveryJob' BEGIN SELECT RAISE(ABORT,'mail unavailable'); END;")?;Ok(())}).await.unwrap();
    a.db()
        .write(|tx| {
            UserDevice::record_sign_in(tx, DAVID, Some("previous-device"), Some(CHROME)).map(|_| ())
        })
        .await
        .unwrap();
    let before = stats(&a).await;
    let mut b = a.anonymous();
    assert_eq!(
        password(&mut b).await.status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(stats(&a).await, before);
    a.db()
        .write(|tx| {
            tx.conn()
                .execute_batch("DROP TRIGGER ws9_reject_sign_in_mail")?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        signed_in(&password(&mut b).await).as_deref(),
        Some("http://campfire.test/app/")
    );
    a.db().read(|c|{let args:String=c.query_row("SELECT args FROM ws9_sign_in_mail",[],|r|r.get(0))?;let value:serde_json::Value=serde_json::from_str(&args).unwrap();let id=c.query_row("SELECT id FROM activity_items WHERE user_id=? AND event_type='new_sign_in' ORDER BY id DESC LIMIT 1",[DAVID],|r|r.get::<_,i64>(0))?;assert_eq!(value,serde_json::json!({"notification":{"NewSignIn":{"activity_item_id":id}}}));Ok(())}).await.unwrap();
}
