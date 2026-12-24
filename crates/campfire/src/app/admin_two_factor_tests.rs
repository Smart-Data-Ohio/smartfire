//! Real authorization, reset/audit atomicity, socket recovery and rate-limit windows.
use crate::controllers::presenters::test_support::{BENDER, Browser, DAVID, KEVIN, Req, TestApp};
use axum::http::{Method, StatusCode};
use campfire_db::{
    Session, TwoFactorBackupCode, TwoFactorCredential, TwoFactorRememberedDevice, User,
};
use std::sync::Arc;
fn path(id: i64) -> String {
    format!("/account/users/{id}/two_factor_reset")
}
async fn app() -> TestApp {
    TestApp::boot()
        .await
        .expect("build the pinned WS19 default seed")
}
async fn audit(a: &TestApp) -> i64 {
    a.db()
        .read(|c| {
            c.query_row(
                "SELECT count(*) FROM audit_logs WHERE action='two_factor.reset'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .await
        .unwrap()
}
async fn enabled(a: &TestApp, id: i64) -> bool {
    a.db()
        .read(move |c| User::find(c, id)?.two_factor_enabled(c))
        .await
        .unwrap()
}
#[tokio::test]
async fn reset_requires_admin_authentication_real_csrf_and_active_human_target() {
    let a = app().await;
    let mut anon = a.anonymous();
    assert_eq!(
        anon.write(Req::new(Method::POST, &path(KEVIN)))
            .await
            .location(),
        Some("http://campfire.test/app/session/new")
    );
    let mut member = a.sign_in(KEVIN).await;
    assert_eq!(
        member
            .write(Req::new(Method::POST, &path(DAVID)))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let mut admin = a.sign_in(DAVID).await;
    admin.get("/account/edit").await;
    assert_eq!(
        admin
            .send(Req::new(Method::POST, &path(KEVIN)))
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for id in [BENDER, -1] {
        assert_eq!(
            admin.write(Req::new(Method::POST, &path(id))).await.status,
            StatusCode::NOT_FOUND
        );
    }
    a.db()
        .write(|tx| {
            tx.conn()
                .execute("UPDATE users SET status=1 WHERE id=?", [KEVIN])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        admin
            .write(Req::new(Method::POST, &path(KEVIN)))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(audit(&a).await, 0);
    assert!(enabled(&a, DAVID).await);
    assert!(enabled(&a, KEVIN).await);
}
#[tokio::test]
async fn self_and_unenrolled_resets_change_nothing_and_have_exact_alerts() {
    let a = app().await;
    let mut admin = a.sign_in(DAVID).await;
    let before = a
        .db()
        .read(|c| Session::count_for_user(c, DAVID))
        .await
        .unwrap();
    assert_eq!(
        admin
            .write(Req::new(Method::POST, &path(DAVID)))
            .await
            .location(),
        Some("http://campfire.test/account/edit")
    );
    assert!(admin.boot_flash().await["message"].as_str().unwrap_or("").contains("Reset someone else's two-step sign-in from here. To change your own, use Disable on your profile."));
    assert!(enabled(&a, DAVID).await);
    assert_eq!(
        a.db()
            .read(|c| Session::count_for_user(c, DAVID))
            .await
            .unwrap(),
        before
    );
    a.db()
        .write(|tx| User::find(tx.conn(), KEVIN)?.reset_two_factor(tx))
        .await
        .unwrap();
    assert_eq!(
        admin
            .write(Req::new(Method::POST, &path(KEVIN)))
            .await
            .location(),
        Some("http://campfire.test/account/edit")
    );
    assert!(
        admin.boot_flash().await["message"]
            .as_str()
            .unwrap_or("")
            .contains("Kevin doesn't have two-step sign-in enabled.")
    );
    assert_eq!(audit(&a).await, 0);
}
#[tokio::test]
async fn reset_removes_all_auth_rows_records_actor_target_and_requires_enrollment_next_sign_in() {
    let a = app().await;
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    let id = a
        .db()
        .write(|tx| {
            let c = TwoFactorCredential::for_user(tx.conn(), KEVIN)?.unwrap();
            TwoFactorBackupCode::regenerate_set(tx, c.id)?;
            TwoFactorRememberedDevice::create_for(tx, KEVIN, Some("Browser"), None)?;
            Ok(c.id)
        })
        .await
        .unwrap();
    assert_eq!(
        admin
            .write(Req::new(Method::POST, &path(KEVIN)))
            .await
            .location(),
        Some("http://campfire.test/account/edit")
    );
    assert!(
        admin.boot_flash().await["message"]
            .as_str()
            .unwrap_or("")
            .contains(
                "Two-step sign-in reset for Kevin. They will set it up again at next sign-in."
            )
    );
    a.db()
        .read(move |c| {
            assert!(TwoFactorCredential::for_user(c, KEVIN)?.is_none());
            assert!(TwoFactorBackupCode::for_credential(c, id)?.is_empty());
            assert!(TwoFactorRememberedDevice::for_user(c, KEVIN)?.is_empty());
            assert!(Session::for_user(c, KEVIN)?.is_empty());
            let pair: (i64, i64) = c.query_row(
                "SELECT actor_id,target_id FROM audit_logs WHERE action='two_factor.reset'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(pair, (DAVID, KEVIN));
            Ok(())
        })
        .await
        .unwrap();
    let mut member = a.anonymous();
    assert_eq!(
        member
            .password_sign_in("kevin@37signals.com", "secret123456")
            .await
            .json(),
        serde_json::json!({"kind": "signedIn", "location": "http://campfire.test/app/"})
    );
    assert_eq!(
        member.get("/").await.location(),
        Some("http://campfire.test/app/two_factor/setup?required=true")
    );
}
/// The retained route and the SPA's: an administrator who hasn't confirmed is asked to, and
/// nothing is reset until they have.
#[tokio::test]
async fn reset_waits_for_a_fresh_confirmation() {
    let a = app().await;
    let mut admin = a.sign_in(DAVID).await;
    assert_eq!(
        admin
            .write(Req::new(Method::POST, &path(KEVIN)))
            .await
            .location(),
        Some("http://campfire.test/app/sudo/new")
    );
    let spa = format!("/api/v1/admin/people/{KEVIN}/two_factor_reset");
    let held = admin.write(Req::new(Method::POST, &spa)).await;
    assert_eq!(held.status, StatusCode::FORBIDDEN);
    assert_eq!(held.json()["error"]["_tag"], "SudoRequired");
    assert!(enabled(&a, KEVIN).await);
    assert_eq!(audit(&a).await, 0);
    assert_eq!(
        admin.confirm_sudo("secret123456").await.status,
        StatusCode::OK
    );
    let reset = admin.write(Req::new(Method::POST, &spa)).await;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.text());
    assert!(!enabled(&a, KEVIN).await);
}
#[tokio::test]
async fn failed_audit_rolls_back_reset_credentials_codes_devices_and_sessions() {
    let a = app().await;
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    let before = a
        .db()
        .read(|c| Session::count_for_user(c, KEVIN))
        .await
        .unwrap();
    let before_devices = a
        .db()
        .read(|c| Ok(TwoFactorRememberedDevice::for_user(c, KEVIN)?.len()))
        .await
        .unwrap();
    a.db().write(|tx|{TwoFactorRememberedDevice::create_for(tx,KEVIN,None,None)?;tx.conn().execute_batch("CREATE TRIGGER ws9_reject_reset_audit BEFORE INSERT ON audit_logs WHEN NEW.action='two_factor.reset' BEGIN SELECT RAISE(ABORT,'audit unavailable'); END")?;Ok(())}).await.unwrap();
    assert_eq!(
        admin
            .write(Req::new(Method::POST, &path(KEVIN)))
            .await
            .status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert!(enabled(&a, KEVIN).await);
    assert_eq!(
        a.db()
            .read(|c| Session::count_for_user(c, KEVIN))
            .await
            .unwrap(),
        before
    );
    assert_eq!(audit(&a).await, 0);
    assert_eq!(
        a.db()
            .read(|c| Ok(TwoFactorRememberedDevice::for_user(c, KEVIN)?.len()))
            .await
            .unwrap(),
        before_devices + 1
    );
}
#[tokio::test]
async fn admin_reset_disconnects_real_sockets_and_reset_still_works_without_a_listener() {
    let a = app().await;
    let listener = crate::test_support::bind_listener().await;
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let member = a.sign_in(KEVIN).await;
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    let cookie = member.cookie_header();
    let mut client = crate::controllers::spa::api_tests::Sync::connect(addr, &cookie, &[]).await;
    client.welcome().await;
    assert_eq!(
        admin
            .write(Req::new(Method::POST, &path(KEVIN)))
            .await
            .location(),
        Some("http://campfire.test/account/edit")
    );
    loop {
        match client.next().await {
            Some(campfire_api_types::ServerFrame::Bye {
                reconnect: true, ..
            }) => break,
            Some(
                campfire_api_types::ServerFrame::Ping
                | campfire_api_types::ServerFrame::Batch { .. },
            ) => {}
            frame => panic!("expected disconnect after admin reset, got {frame:?}"),
        }
    }
    server.abort();
    // There is no external realtime RPC in Rust: a stopped listener cannot prevent the reset.
    assert_eq!(
        admin
            .write(Req::new(
                Method::POST,
                &path(crate::controllers::presenters::test_support::JASON)
            ))
            .await
            .location(),
        Some("http://campfire.test/account/edit")
    );
    assert!(!enabled(&a, crate::controllers::presenters::test_support::JASON).await);
}
#[tokio::test]
async fn account_people_json_exposes_reset_facts_only_to_administrators() {
    let a = app().await;
    let mut admin = a.sign_in(DAVID).await;
    let reply = admin.get("/api/v1/admin/people").await;
    assert_eq!(reply.status, StatusCode::OK);
    let payload: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
    let rows = payload["people"].as_array().unwrap();
    let kevin = rows.iter().find(|row| row["id"] == KEVIN).unwrap();
    assert_eq!(kevin["twoFactorEnabled"], true);
    assert_eq!(kevin["you"], false);
    assert_eq!(
        rows.iter().find(|row| row["id"] == DAVID).unwrap()["you"],
        true
    );
    assert!(!rows.iter().any(|row| row["id"] == BENDER));
    let mut member = a.sign_in(KEVIN).await;
    let reply = member.get("/api/v1/admin/people").await;
    assert_eq!(reply.status, StatusCode::OK);
    let payload: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
    assert!(
        payload["people"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["twoFactorEnabled"] == false)
    );
    a.db()
        .write(|tx| User::find(tx.conn(), KEVIN)?.reset_two_factor(tx))
        .await
        .unwrap();
    let payload: serde_json::Value =
        serde_json::from_str(&admin.get("/api/v1/admin/people").await.text()).unwrap();
    assert_eq!(
        payload["people"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == KEVIN)
            .unwrap()["twoFactorEnabled"],
        false
    );
}

const RATE_ALERT: &str = "Too many attempts. Try again in a few minutes.";
const DEVICES: &str = "/api/v1/settings/two_factor/devices";
/// Self-service attempt `n` at `endpoint` from `ip`, and whether the limits refused it. The
/// security settings API answers a 429 `RateLimited`; the retained Google reauthentication
/// redirects to the SPA's security settings with the alert.
async fn self_service_limited(
    b: &mut Browser<'_>,
    method: &Method,
    endpoint: &str,
    n: usize,
    ip: &str,
) -> bool {
    let reauth = if n == 11 { "secret123456" } else { "wrong" };
    if endpoint == "/two_factor_reauthentication" {
        let reply = b
            .write(
                Req::new(method.clone(), endpoint)
                    .header("x-forwarded-for", ip)
                    .form(&[("reauth", reauth)]),
            )
            .await;
        assert_eq!(
            reply.location(),
            Some("http://campfire.test/app/settings/security")
        );
        return b.boot_flash().await["message"]
            .as_str()
            .unwrap_or("")
            .contains(RATE_ALERT);
    }
    // Forgetting one device and all of them share a bucket.
    let url = if endpoint == DEVICES && n.is_multiple_of(2) {
        format!("{DEVICES}/999")
    } else {
        endpoint.to_owned()
    };
    let reply = b
        .write(
            Req::new(method.clone(), &url)
                .header("x-forwarded-for", ip)
                .json_body(&serde_json::json!({"reauth": reauth})),
        )
        .await;
    let error = reply.json()["error"].clone();
    if reply.status == StatusCode::TOO_MANY_REQUESTS {
        assert_eq!(error["_tag"], "RateLimited");
        assert_eq!(error["message"], RATE_ALERT);
        return true;
    }
    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.text()
    );
    assert_eq!(error["_tag"], "Validation");
    false
}
#[tokio::test]
async fn self_service_limits_use_ip_and_user_windows_and_remembered_actions_share_a_bucket() {
    for (method, endpoint) in [
        (Method::POST, "/api/v1/settings/two_factor/backup_codes"),
        (Method::DELETE, "/api/v1/settings/two_factor"),
        (Method::DELETE, DEVICES),
        (Method::POST, "/two_factor_reauthentication"),
    ] {
        let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
            "2026-03-02T16:00:00Z".parse().unwrap(),
        ));
        let a = TestApp::boot_with_clock(clock.clone())
            .await
            .expect("default seed");
        let mut b = a.sign_in(DAVID).await;
        for n in 0..10 {
            assert!(
                !self_service_limited(&mut b, &method, endpoint, n, "198.18.0.1").await,
                "{endpoint} attempt {n} fits the IP bucket"
            );
        }
        assert!(
            self_service_limited(&mut b, &method, endpoint, 11, "198.18.0.1").await,
            "{endpoint} IP limit"
        );
        let mut other = a.sign_in(KEVIN).await;
        assert!(
            self_service_limited(&mut other, &method, endpoint, 11, "198.18.0.1").await,
            "{endpoint} IP bucket shared across users"
        );
        clock.advance(jiff::SignedDuration::from_secs(181));
        assert!(
            !self_service_limited(&mut other, &method, endpoint, 12, "198.18.0.1").await,
            "{endpoint} IP window resets after three minutes"
        );
        assert!(
            self_service_limited(&mut b, &method, endpoint, 12, "198.18.0.2").await,
            "{endpoint} user limit across IPs"
        );
        clock.advance(jiff::SignedDuration::from_secs(121));
        assert!(
            self_service_limited(&mut b, &method, endpoint, 12, "198.18.0.4").await,
            "{endpoint} user limit survives five minutes"
        );
        clock.advance(jiff::SignedDuration::from_secs(600));
        assert!(
            !self_service_limited(&mut b, &method, endpoint, 13, "198.18.0.3").await,
            "{endpoint} window expires"
        );
    }
}

#[tokio::test]
async fn challenge_ip_bucket_is_shared_and_rejects_valid_codes_until_three_minutes() {
    use rails_compat::{ar_encryption::ArEncryption, totp};
    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        "2026-03-02T16:00:00Z".parse().unwrap(),
    ));
    let a = TestApp::boot_with_clock(clock.clone())
        .await
        .expect("default seed");
    let secrets = a.booted.app.secrets.clone();
    let keys = a.db().write(move |tx| {
        tx.conn().execute("UPDATE two_factor_credentials SET last_totp_at=NULL,consecutive_failures=0,lockout_count=0,locked_until=NULL WHERE user_id IN (?,?)",[DAVID,KEVIN])?;
        [DAVID,KEVIN].into_iter().map(|id| TwoFactorCredential::for_user(tx.conn(),id)?.unwrap().secret(&ArEncryption::new(&secrets))).collect::<campfire_db::Result<Vec<_>>>()
    }).await.unwrap();
    let mut david = a.anonymous();
    let mut kevin = a.anonymous();
    for (browser, email) in [
        (&mut david, "david@37signals.com"),
        (&mut kevin, "kevin@37signals.com"),
    ] {
        assert_eq!(
            browser.password_sign_in(email, "secret123456").await.json()["kind"],
            "secondFactorRequired"
        );
    }
    let challenge = |code: &str| {
        Req::new(Method::POST, "/api/v1/two_factor/challenge")
            .header("x-forwarded-for", "198.18.0.100")
            .json_body(&serde_json::json!({"code": code, "rememberDevice": false}))
    };
    for _ in 0..10 {
        let reply = david.write(challenge("wrong")).await;
        assert!(
            !reply.text().contains("Too many attempts."),
            "ten attempts fit the IP bucket"
        );
    }
    let count = a
        .db()
        .read(|c| Ok(Session::for_user(c, DAVID)?.len() + Session::for_user(c, KEVIN)?.len()))
        .await
        .unwrap();
    for (browser, key) in [(&mut david, &keys[0]), (&mut kevin, &keys[1])] {
        let code = totp::at(key, a.booted.app.clock.now().as_second()).unwrap();
        let reply = browser.write(challenge(&code)).await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS);
        assert!(
            reply.text().contains("Too many attempts."),
            "valid code and a new user cannot bypass the shared IP bucket"
        );
    }
    assert_eq!(
        a.db()
            .read(|c| Ok(Session::for_user(c, DAVID)?.len() + Session::for_user(c, KEVIN)?.len()))
            .await
            .unwrap(),
        count
    );
    clock.advance(jiff::SignedDuration::from_secs(181));
    let code = totp::at(&keys[1], a.booted.app.clock.now().as_second()).unwrap();
    assert_eq!(
        kevin.write(challenge(&code)).await.json(),
        serde_json::json!({"kind": "signedIn", "location": "http://campfire.test/app/"})
    );
}
