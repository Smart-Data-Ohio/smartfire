//! Real second-factor and sensitive self-service requests over the pinned seed. Sign-in and the
//! challenge go through the SPA's JSON API (`/api/v1/session`, `/api/v1/two_factor/challenge`),
//! and two-step management through the account settings API (`/api/v1/settings/two_factor`).
use crate::controllers::presenters::test_support::{Browser, DAVID, JASON, Reply, Req, TestApp};
use axum::http::{Method, StatusCode};
use campfire_db::{Session, TwoFactorBackupCode, TwoFactorCredential, TwoFactorRememberedDevice};
use rails_compat::{ar_encryption::ArEncryption, totp};
use serde_json::json;
const CHALLENGE: &str = "/api/v1/two_factor/challenge";
const BACKUP_CODES: &str = "/api/v1/settings/two_factor/backup_codes";
const TWO_FACTOR: &str = "/api/v1/settings/two_factor";
const DEVICES: &str = "/api/v1/settings/two_factor/devices";
const REFUSED: &str = "Enter your authenticator code or password to continue.";
async fn app() -> TestApp {
    TestApp::boot()
        .await
        .expect("build the current pinned WS19 default parity seed")
}
async fn prepare(a: &TestApp) -> (i64, String, Vec<String>) {
    let enc = ArEncryption::new(&a.booted.app.secrets);
    a.db().write(move |tx| {
        let c = TwoFactorCredential::for_user(tx.conn(), DAVID)?.unwrap();
        tx.conn().execute("UPDATE two_factor_credentials SET last_totp_at=NULL, consecutive_failures=0, lockout_count=0, locked_until=NULL WHERE id=?", [c.id])?;
        Ok((c.id, c.secret(&enc)?, TwoFactorBackupCode::regenerate_set(tx,c.id)?))
    }).await.unwrap()
}
async fn sign_in(b: &mut Browser<'_>) -> Reply {
    b.password_sign_in("david@37signals.com", "secret123456")
        .await
}
/// A JSON sign-in or challenge reply as its `kind`, followed by its `location` when it has one.
fn outcome(reply: &Reply) -> String {
    let body = reply.json();
    let kind = body["kind"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", reply.text()));
    match body["location"].as_str() {
        Some(location) => format!("{kind} {location}"),
        None => kind.to_owned(),
    }
}
/// The pending sign-in's state, as the SPA's challenge page loads it.
async fn challenge_state(b: &mut Browser<'_>) -> Reply {
    b.send(Req::new(Method::GET, CHALLENGE).header("accept", "application/json"))
        .await
}
fn challenge(code: &str) -> Req {
    Req::new(Method::POST, CHALLENGE).json_body(&json!({"code": code, "rememberDevice": false}))
}
/// A two-step management write from the security settings, confirmed with `reauth`.
fn manage(method: Method, path: &str, reauth: &str) -> Req {
    Req::new(method, path).json_body(&json!({"reauth": reauth}))
}
/// The settings API's error, as `(status, _tag, message)`.
fn refusal(reply: &Reply) -> (StatusCode, String, String) {
    let error = &reply.json()["error"];
    (
        reply.status,
        error["_tag"].as_str().unwrap_or_default().to_owned(),
        error["message"].as_str().unwrap_or_default().to_owned(),
    )
}
async fn regenerations(a: &TestApp) -> i64 {
    a.db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM audit_logs WHERE action='two_factor.backup_codes.regenerate'",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap()
}
fn refused() -> (StatusCode, String, String) {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        "Validation".into(),
        REFUSED.into(),
    )
}
#[tokio::test]
async fn challenge_first_factor_grants_no_session_and_totp_starts_verified_session() {
    let a = app().await;
    let (_, secret, _) = prepare(&a).await;
    let before_ids = a
        .db()
        .read(|c| {
            Ok(Session::for_user(c, DAVID)?
                .into_iter()
                .map(|s| s.id)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    let mut b = a.anonymous();
    assert_eq!(outcome(&sign_in(&mut b).await), "secondFactorRequired");
    assert!(
        crate::controllers::spa::signed_out_contracts_tests::browser_session(&a, &b)
            .get("sudo_verified_at")
            .is_none(),
        "pending 2FA challenge must not set sudo_verified_at"
    );
    assert_eq!(
        a.db()
            .read(|c| Ok(Session::for_user(c, DAVID)?.len()))
            .await
            .unwrap(),
        before_ids.len()
    );
    assert_eq!(
        b.get("/").await.location(),
        Some("http://campfire.test/app/two_factor/challenge")
    );
    assert_eq!(
        b.get("/two_factor_challenge").await.location(),
        Some("http://campfire.test/app/two_factor/challenge"),
        "the retained page sends the pending sign-in to the SPA's challenge"
    );
    let prompt = challenge_state(&mut b).await;
    assert_eq!(prompt.status, StatusCode::OK);
    assert_eq!(prompt.header("cache-control"), Some("no-store"));
    assert_eq!(outcome(&prompt), "secondFactorRequired");
    let code = totp::at(&secret, a.booted.app.clock.now().as_second()).unwrap();
    let ok = b.answer_challenge(&code, false).await;
    assert_eq!(outcome(&ok), "signedIn http://campfire.test/app/");
    assert_eq!(b.get("/api/v1/sudo").await.json()["kind"], "confirmed");
    a.db().read(move |c| {
        let created = Session::for_user(c,DAVID)?.into_iter().filter(|s| !before_ids.contains(&s.id)).collect::<Vec<_>>();
        assert_eq!(created.len(), 1);
        assert!(created[0].two_factor_verified(), "verify the newly created session, not a seeded session");
        assert_eq!(c.query_row("SELECT details FROM audit_logs WHERE action='session.sign_in.success' ORDER BY id DESC LIMIT 1",[],|r|r.get::<_,String>(0))?,"{\"method\":\"password\",\"two_factor\":\"totp\"}");
        Ok(())
    }).await.unwrap();
    assert_eq!(
        outcome(&challenge_state(&mut b).await),
        "navigate http://campfire.test/"
    );
    b.write(Req::new(Method::DELETE, "/session")).await;
    assert_eq!(outcome(&sign_in(&mut b).await), "secondFactorRequired");
    assert_eq!(
        b.answer_challenge(&code, false).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}
#[tokio::test]
async fn challenge_backup_is_single_use_and_locked_attempts_spend_nothing() {
    let a = app().await;
    let (id, secret, codes) = prepare(&a).await;
    let mut b = a.anonymous();
    assert_eq!(outcome(&sign_in(&mut b).await), "secondFactorRequired");
    assert!(
        crate::controllers::spa::signed_out_contracts_tests::browser_session(&a, &b)
            .get("sudo_verified_at")
            .is_none(),
        "pending 2FA challenge must not set sudo_verified_at"
    );
    assert_eq!(
        outcome(&b.answer_challenge(&codes[0], false).await),
        "signedIn http://campfire.test/app/"
    );
    b.write(Req::new(Method::DELETE, "/session")).await;
    assert_eq!(outcome(&sign_in(&mut b).await), "secondFactorRequired");
    for n in 1..=5 {
        let response = b.answer_challenge(&codes[0], false).await;
        assert_eq!(
            response.status,
            if n == 5 {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            }
        );
    }
    let code = totp::at(&secret, a.booted.app.clock.now().as_second()).unwrap();
    for code in [&code, &codes[1]] {
        assert_eq!(
            b.answer_challenge(code, false).await.status,
            StatusCode::TOO_MANY_REQUESTS
        );
    }
    a.db().read(move |c| {
        assert_eq!(TwoFactorBackupCode::for_credential(c,id)?.iter().filter(|v|v.used_at.is_none()).count(),9);
        assert!(TwoFactorCredential::find(c,id)?.last_totp_at.is_none());
        assert_eq!(c.query_row("SELECT count(*) FROM activity_items WHERE user_id=? AND event_type='two_factor_lockout'",[DAVID],|r|r.get::<_,i64>(0))?,1);
        assert_eq!(c.query_row("SELECT count(*) FROM audit_logs WHERE action='sign_in.two_factor.lockout'",[],|r|r.get::<_,i64>(0))?,1);
        Ok(())
    }).await.unwrap();
}
#[tokio::test]
async fn challenge_requires_live_pending_user_and_csrf() {
    let a = app().await;
    let (_, secret, _) = prepare(&a).await;
    let mut b = a.anonymous();
    assert_eq!(
        outcome(&challenge_state(&mut b).await),
        "navigate http://campfire.test/app/session/new"
    );
    assert_eq!(outcome(&sign_in(&mut b).await), "secondFactorRequired");
    let code = totp::at(&secret, a.booted.app.clock.now().as_second()).unwrap();
    assert_eq!(
        b.send(challenge(&code)).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    a.db()
        .write(|tx| {
            tx.conn()
                .execute("UPDATE users SET status=1 WHERE id=?", [DAVID])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        outcome(&b.answer_challenge(&code, false).await),
        "navigate http://campfire.test/app/session/new"
    );
}
#[tokio::test]
async fn self_service_requires_fresh_credentials_and_scopes_devices() {
    let a = app().await;
    let (id, _, codes) = prepare(&a).await;
    let mut b = a.sign_in(DAVID).await;
    let (device, _) = a
        .db()
        .write(|tx| TwoFactorRememberedDevice::create_for(tx, JASON, Some("Other"), None))
        .await
        .unwrap();
    let device_id = device.id;
    for code in ["", "wrong", &codes[0]] {
        assert_eq!(
            refusal(&b.write(manage(Method::POST, BACKUP_CODES, code)).await),
            refused()
        );
    }
    assert!(
        a.db()
            .write(move |tx| TwoFactorBackupCode::consume(tx, id, &codes[0]))
            .await
            .unwrap(),
        "reauthentication never consumes backups"
    );
    let retained = b
        .write(
            Req::new(Method::POST, "/two_factor_backup_codes").form(&[("reauth", "secret123456")]),
        )
        .await;
    assert_eq!(retained.status, StatusCode::SEE_OTHER);
    assert_eq!(
        retained.location(),
        Some("http://campfire.test/app/settings/security"),
        "the retained profile form replaces no codes"
    );
    assert_eq!(regenerations(&a).await, 0);
    let regenerated = b
        .write(manage(Method::POST, BACKUP_CODES, "secret123456"))
        .await;
    assert_eq!(regenerated.status, StatusCode::OK, "{}", regenerated.text());
    assert_eq!(regenerated.json()["codes"].as_array().unwrap().len(), 10);
    // Someone else's device id is no device of David's: the write succeeds and forgets nothing.
    let forgotten = b
        .write(manage(
            Method::DELETE,
            &format!("{DEVICES}/{}", device.id),
            "secret123456",
        ))
        .await;
    assert_eq!(forgotten.status, StatusCode::OK, "{}", forgotten.text());
    assert_eq!(
        forgotten.json()["notice"],
        "Device forgotten. It will ask for a code at next sign-in."
    );
    assert!(
        a.db()
            .read(move |c| Ok(TwoFactorRememberedDevice::for_user(c, JASON)?
                .iter()
                .any(|d| d.id == device_id)))
            .await
            .unwrap()
    );
}
#[tokio::test]
async fn disable_refuses_unverified_session_even_with_correct_password() {
    let a = app().await;
    prepare(&a).await;
    let mut b = a.sign_in(DAVID).await;
    b.authenticity_token().await; // establish CSRF before deliberately making this session stale
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE sessions SET two_factor_verified_at=NULL WHERE user_id=?",
                [DAVID],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let response = b
        .write(manage(Method::DELETE, TWO_FACTOR, "secret123456"))
        .await;
    assert_eq!(
        refusal(&response).0,
        StatusCode::UNAUTHORIZED,
        "{}",
        response.text()
    );
    assert!(
        a.db()
            .read(|c| Ok(TwoFactorCredential::for_user(c, DAVID)?.unwrap().enabled()))
            .await
            .unwrap()
    );
}
#[tokio::test]
async fn disable_resets_all_verification_remembered_devices_and_audits() {
    let a = app().await;
    prepare(&a).await;
    let mut b = a.sign_in(DAVID).await;
    a.db()
        .write(|tx| TwoFactorRememberedDevice::create_for(tx, DAVID, None, None))
        .await
        .unwrap();
    let retained = b
        .write(Req::new(Method::DELETE, "/two_factor_setup").form(&[("reauth", "secret123456")]))
        .await;
    assert_eq!(retained.status, StatusCode::SEE_OTHER);
    assert_eq!(
        retained.location(),
        Some("http://campfire.test/app/settings/security")
    );
    assert!(
        a.db()
            .read(|c| Ok(TwoFactorCredential::for_user(c, DAVID)?.unwrap().enabled()))
            .await
            .unwrap(),
        "the retained profile form leaves two-step sign-in on"
    );
    assert_eq!(
        refusal(&b.write(manage(Method::DELETE, TWO_FACTOR, "wrong")).await),
        refused()
    );
    let disabled = b
        .write(manage(Method::DELETE, TWO_FACTOR, "secret123456"))
        .await;
    assert_eq!(disabled.status, StatusCode::OK, "{}", disabled.text());
    assert_eq!(
        disabled.json()["notice"],
        "Two-step sign-in is off. Set it up again to keep signing in."
    );
    assert_eq!(
        b.get("/").await.location(),
        Some("http://campfire.test/app/two_factor/setup?required=true")
    );
    a.db().read(|c| {
        assert!(TwoFactorCredential::for_user(c,DAVID)?.is_none());
        assert!(TwoFactorRememberedDevice::for_user(c,DAVID)?.is_empty());
        assert!(Session::for_user(c,DAVID)?.iter().all(|s|!s.two_factor_verified()));
        assert_eq!(c.query_row("SELECT count(*) FROM audit_logs WHERE action='two_factor.disable' AND target_id=?",[DAVID],|r|r.get::<_,i64>(0))?,1);Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn challenge_pending_expires_at_ten_minutes_and_reset_cannot_complete() {
    use std::sync::Arc;
    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        "2026-03-02T16:00:00Z".parse().unwrap(),
    ));
    let a = TestApp::boot_with_clock(clock.clone())
        .await
        .expect("build the default parity seed");
    prepare(&a).await;
    let mut b = a.anonymous();
    assert_eq!(outcome(&sign_in(&mut b).await), "secondFactorRequired");
    assert!(
        crate::controllers::spa::signed_out_contracts_tests::browser_session(&a, &b)
            .get("sudo_verified_at")
            .is_none(),
        "pending 2FA challenge must not set sudo_verified_at"
    );
    clock.advance(jiff::SignedDuration::from_secs(600));
    assert_eq!(
        outcome(&challenge_state(&mut b).await),
        "secondFactorRequired",
        "the expiry second remains valid in Rails"
    );
    clock.advance(jiff::SignedDuration::from_secs(1));
    assert_eq!(
        outcome(&challenge_state(&mut b).await),
        "navigate http://campfire.test/app/session/new"
    );
    assert_eq!(outcome(&sign_in(&mut b).await), "secondFactorRequired");
    a.db()
        .write(|tx| campfire_db::User::find(tx.conn(), DAVID)?.reset_two_factor(tx))
        .await
        .unwrap();
    assert_eq!(
        outcome(&challenge_state(&mut b).await),
        "navigate http://campfire.test/app/session/new"
    );
}
#[tokio::test]
async fn challenge_lockouts_escalate_refresh_one_item_and_limits_block_across_ips() {
    use std::sync::Arc;
    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        "2026-03-02T16:00:00Z".parse().unwrap(),
    ));
    let a = TestApp::boot_with_clock(clock.clone())
        .await
        .expect("build the default parity seed");
    let (id, secret, _) = prepare(&a).await;
    let mut b = a.anonymous();
    sign_in(&mut b).await;
    for window in 0..2 {
        for n in 0..5 {
            let response = b
                .write(
                    challenge("invalid").header("x-forwarded-for", &format!("198.18.{window}.{n}")),
                )
                .await;
            assert_eq!(
                response.status,
                if n == 4 {
                    StatusCode::TOO_MANY_REQUESTS
                } else {
                    StatusCode::UNPROCESSABLE_ENTITY
                }
            );
        }
        a.db().write(|tx| {tx.conn().execute("UPDATE activity_items SET read_at=? WHERE user_id=? AND event_type='two_factor_lockout'",rusqlite::params![tx.now(),DAVID])?;Ok(())}).await.unwrap();
        if window == 0 {
            clock.advance(jiff::SignedDuration::from_secs(120));
        }
    }
    let response = b
        .write(challenge("invalid").header("x-forwarded-for", "198.18.7.7"))
        .await;
    assert_eq!(response.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        response.text().contains("Too many attempts."),
        "per-user limiter fires across all IPs"
    );
    a.db().read(move |c| {
        assert_eq!(TwoFactorCredential::find(c,id)?.lockout_count,2);
        assert_eq!(c.query_row("SELECT count(*) FROM activity_items WHERE user_id=? AND event_type='two_factor_lockout'",[DAVID],|r|r.get::<_,i64>(0))?,1);Ok(())
    }).await.unwrap();
    clock.advance(jiff::SignedDuration::from_secs(15 * 60));
    sign_in(&mut b).await;
    let code = totp::at(&secret, a.booted.app.clock.now().as_second()).unwrap();
    assert_eq!(
        outcome(&b.answer_challenge(&code, false).await),
        "signedIn http://campfire.test/app/"
    );
    a.db()
        .read(move |c| {
            let credential = TwoFactorCredential::find(c, id)?;
            assert_eq!(credential.lockout_count, 0);
            assert_eq!(credential.consecutive_failures, 0);
            assert!(credential.locked_until.is_none());
            Ok(())
        })
        .await
        .unwrap();
}
/// The people recorded as out of tries at the challenge, in order.
async fn limited_rows(a: &TestApp) -> Vec<Option<i64>> {
    a.db()
        .read(|c| {
            let sql = "SELECT actor_id FROM audit_logs WHERE action='sign_in.two_factor.failure' AND json_extract(details,'$.rate_limited') ORDER BY id";
            let mut rows = c.prepare(sql)?;
            let actors = rows.query_map([], |r| r.get(0))?;
            Ok(actors.collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
}
#[tokio::test]
async fn attempts_past_the_limit_are_recorded_once_for_the_person_waiting() {
    let a = app().await;
    prepare(&a).await;
    // Nobody is waiting for a second factor here: the address runs out, and nothing is recorded.
    let mut visitor = a.anonymous();
    for attempt in 0..15 {
        let response = visitor.write(challenge("invalid")).await;
        let limited = response.status == StatusCode::TOO_MANY_REQUESTS;
        assert_eq!(limited, attempt >= 10, "{attempt}");
    }
    assert!(limited_rows(&a).await.is_empty());

    let mut b = a.anonymous();
    sign_in(&mut b).await;
    for n in 0..15 {
        let request = challenge("invalid").header("x-forwarded-for", &format!("198.18.0.{n}"));
        b.write(request).await;
    }
    assert_eq!(limited_rows(&a).await, [Some(DAVID)]);
}
#[tokio::test]
async fn visitors_without_a_sign_in_do_not_share_their_attempts() {
    let a = app().await;
    for n in 0..15 {
        let request = challenge("invalid").header("x-forwarded-for", &format!("198.18.0.{n}"));
        let response = a.anonymous().write(request).await;
        assert_eq!(
            outcome(&response),
            "navigate http://campfire.test/app/session/new",
            "{n}"
        );
    }
}
#[tokio::test]
async fn remembered_cookie_is_secure_and_revocation_restores_challenge() {
    let a = app().await;
    let (_, secret, _) = prepare(&a).await;
    let mut b = a.anonymous();
    let https_sign_in = || {
        Req::new(Method::POST, "/api/v1/session")
            .header("x-forwarded-proto", "https")
            .json_body(&json!({"emailAddress": "david@37signals.com", "password": "secret123456"}))
    };
    assert_eq!(
        outcome(&b.write(https_sign_in()).await),
        "secondFactorRequired"
    );
    let code = totp::at(&secret, a.booted.app.clock.now().as_second()).unwrap();
    let result = b
        .write(
            Req::new(Method::POST, CHALLENGE)
                .header("x-forwarded-proto", "https")
                .json_body(&json!({"code": code, "rememberDevice": true})),
        )
        .await;
    assert_eq!(outcome(&result), "signedIn https://campfire.test/app/");
    let cookie = result
        .headers
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap())
        .find(|s| s.starts_with("two_factor_remember="))
        .expect("remember cookie");
    for flag in ["secure", "httponly", "samesite=lax", "expires="] {
        assert!(cookie.to_lowercase().contains(flag));
    }
    b.write(Req::new(Method::DELETE, "/session").header("x-forwarded-proto", "https"))
        .await;
    assert_eq!(
        outcome(&b.write(https_sign_in()).await),
        "signedIn https://campfire.test/app/"
    );
    let remembered = || async {
        a.db()
            .read(|c| Ok(TwoFactorRememberedDevice::for_user(c, DAVID)?.len()))
            .await
            .unwrap()
    };
    let before = remembered().await;
    let retained = b
        .write(
            Req::new(Method::DELETE, "/two_factor_remembered_devices")
                .form(&[("reauth", "secret123456")]),
        )
        .await;
    assert_eq!(retained.status, StatusCode::SEE_OTHER);
    assert_eq!(
        retained.location(),
        Some("http://campfire.test/app/settings/security")
    );
    assert_eq!(
        remembered().await,
        before,
        "the retained profile form forgets nothing"
    );
    let forgotten = b
        .write(manage(Method::DELETE, DEVICES, "secret123456"))
        .await;
    assert_eq!(forgotten.status, StatusCode::OK, "{}", forgotten.text());
    assert_eq!(
        forgotten.json()["notice"],
        "All devices forgotten. Every browser will ask for a code at next sign-in."
    );
    b.write(Req::new(Method::DELETE, "/session")).await;
    assert_eq!(outcome(&sign_in(&mut b).await), "secondFactorRequired");
}
#[tokio::test]
async fn totp_reauthentication_is_spent_and_never_accepts_backup_or_wrong_password() {
    let a = app().await;
    let (id, secret, _) = prepare(&a).await;
    let mut b = a.sign_in(DAVID).await;
    let code = totp::at(&secret, a.booted.app.clock.now().as_second()).unwrap();
    let result = b.write(manage(Method::POST, BACKUP_CODES, &code)).await;
    assert_eq!(result.status, StatusCode::OK, "{}", result.text());
    assert_eq!(result.header("cache-control"), Some("no-store"));
    assert_eq!(
        refusal(&b.write(manage(Method::POST, BACKUP_CODES, &code)).await),
        refused()
    );
    assert!(
        a.db()
            .read(move |c| Ok(TwoFactorCredential::find(c, id)?.last_totp_at.is_some()))
            .await
            .unwrap()
    );
}

// The external verifier belongs to WS14. This route supplies already-verified claims to the
// production hand-off; it does not model Google signatures or browser-bound OAuth state.
async fn google_probe(c: &mut campfire_kit::Ctx) -> campfire_kit::Result {
    crate::concerns::before_actions(c, crate::concerns::Before::default()).await?;
    let owner = c.param_str("owner").unwrap().parse().unwrap();
    let subject = c.param_str("sub").unwrap().to_string();
    // The flow's session: this one unless the probe names another.
    let flow_session = c
        .param_str("flow_session")
        .map(|id| id.parse().unwrap())
        .or_else(|| crate::concerns::current_session(c).map(|session| session.id));
    crate::controllers::two_factor::finish_google_reauthentication(c, owner, flow_session, &subject)
        .await
}
#[tokio::test]
async fn google_step_up_seam_checks_owner_and_subject_and_consumes_once() {
    use axum::{body::Body, http::Request};
    use campfire_kit::{Crypto, Kit, KitConfig, RailsCrypto};
    use std::sync::Arc;
    use tower::ServiceExt;
    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        "2026-03-02T16:00:00Z".parse().unwrap(),
    ));
    let a = TestApp::boot_with_clock(clock.clone())
        .await
        .expect("build the default parity seed");
    prepare(&a).await;
    a.db().write(|tx| {
        tx.conn().execute("DELETE FROM google_identities WHERE user_id=?",[DAVID])?;
        tx.conn().execute("INSERT INTO google_identities(user_id,subject,email,created_at,updated_at) VALUES(?, 'ws9-sub', 'david@smartdata.net', ?, ?)",rusqlite::params![DAVID,tx.now(),tx.now()])?;Ok(())
    }).await.unwrap();
    let start = || {
        a.db().write(|tx| {
            Session::start_with(
                tx,
                DAVID,
                campfire_db::NewSession {
                    two_factor_verified: true,
                    ..Default::default()
                },
            )
        })
    };
    let session = start().await.unwrap();
    let other_session = start().await.unwrap();
    let crypto = RailsCrypto::new(a.booted.app.secrets.clone());
    let session_cookie = format!(
        "session_token={}",
        campfire_kit::cookies::escape(&crypto.sign_cookie("session_token", &session.token, None))
    );
    let router = campfire_kit::app(
        axum::Router::new().route("/callback", campfire_kit::get(google_probe)),
        Kit::new(
            KitConfig::production(true),
            Arc::new(RailsCrypto::new(a.booted.app.secrets.clone())),
            clock.clone(),
            a.booted.app.clone(),
        ),
    );
    let other = format!("&flow_session={}", other_session.id);
    for (owner, subject, flow_session, armed) in [
        (DAVID, "wrong", "", false),
        (JASON, "ws9-sub", "", false),
        (DAVID, "", "", false),
        // A flow another database session started has expired here.
        (DAVID, "ws9-sub", other.as_str(), false),
        (DAVID, "ws9-sub", "", true),
    ] {
        let path = format!("/callback?owner={owner}&sub={subject}{flow_session}");
        let response = router
            .clone()
            .oneshot(
                Request::get(path)
                    .header("host", "campfire.test")
                    .header("cookie", &session_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response.headers()["location"],
            "http://campfire.test/app/settings/security"
        );
        let state_cookie = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .map(|h| h.to_str().unwrap())
            .find(|s| s.starts_with("_campfire_session="))
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let state = crypto
            .decrypt_cookie(
                "_campfire_session",
                &rails_compat::cookies::unescape(state_cookie.split_once('=').unwrap().1),
                a.booted.app.clock.now(),
            )
            .unwrap();
        assert_eq!(state.get("two_factor_reauthenticated_at").is_some(), armed);
        if armed {
            // The confirmation belongs to the database session that earned it: carried to
            // another session of the same member, it confirms nothing.
            let other_cookie = format!(
                "session_token={}",
                campfire_kit::cookies::escape(&crypto.sign_cookie(
                    "session_token",
                    &other_session.token,
                    None
                ))
            );
            let mut elsewhere = a.anonymous();
            elsewhere.absorb_cookie_header(&format!("{other_cookie}; {state_cookie}"));
            elsewhere.authenticity_token().await;
            assert_eq!(
                refusal(
                    &elsewhere
                        .write(manage(Method::POST, BACKUP_CODES, ""))
                        .await
                )
                .0,
                StatusCode::UNPROCESSABLE_ENTITY
            );
            let mut b = a.anonymous();
            b.absorb_cookie_header(&format!("{session_cookie}; {state_cookie}"));
            b.authenticity_token().await;
            let incorrect = b
                .write(manage(Method::POST, BACKUP_CODES, "incorrect"))
                .await;
            assert_eq!(refusal(&incorrect).0, StatusCode::UNPROCESSABLE_ENTITY);
            // A blank confirmation spends the Google step-up, as the classic empty form did.
            let response = b.write(manage(Method::POST, BACKUP_CODES, "")).await;
            assert_eq!(
                response.status,
                StatusCode::OK,
                "a wrong in-request credential preserves the pending Google step-up: {}",
                response.text()
            );
            assert_eq!(
                refusal(&b.write(manage(Method::POST, BACKUP_CODES, "")).await).0,
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
    }
}
#[tokio::test]
async fn self_service_limits_and_google_unavailability_are_enforced() {
    let a = app().await;
    prepare(&a).await;
    let mut b = a.sign_in(DAVID).await;
    let result = b
        .write(Req::new(Method::POST, "/two_factor_reauthentication"))
        .await;
    assert_eq!(
        result.location(),
        Some("http://campfire.test/app/settings/security")
    );
    for n in 0..10 {
        assert_eq!(
            refusal(
                &b.write(
                    manage(Method::POST, BACKUP_CODES, "wrong")
                        .header("x-forwarded-for", &format!("198.18.1.{n}"))
                )
                .await
            ),
            refused()
        );
    }
    let result = b
        .write(
            manage(Method::POST, BACKUP_CODES, "secret123456")
                .header("x-forwarded-for", "198.18.3.3"),
        )
        .await;
    assert_eq!(
        refusal(&result),
        (
            StatusCode::TOO_MANY_REQUESTS,
            "RateLimited".into(),
            "Too many attempts. Try again in a few minutes.".into()
        ),
        "the per-user limit holds across IPs"
    );
    assert_eq!(regenerations(&a).await, 0);
}

#[tokio::test]
async fn account_json_lists_only_live_devices_and_reauthentication_options() {
    let a = app().await;
    prepare(&a).await;
    let (live, _) = a
        .db()
        .write(|tx| {
            TwoFactorRememberedDevice::create_for(tx, DAVID, Some("WS9Browser"), Some("1.2.3.4"))
        })
        .await
        .unwrap();
    let (expired, _) = a
        .db()
        .write(|tx| {
            let (device, token) =
                TwoFactorRememberedDevice::create_for(tx, DAVID, Some("ExpiredBrowser"), None)?;
            tx.conn().execute(
                "UPDATE two_factor_remembered_devices SET expires_at=? WHERE id=?",
                rusqlite::params![tx.now(), device.id],
            )?;
            Ok((device, token))
        })
        .await
        .unwrap();
    let mut b = a.sign_in(DAVID).await;
    let page = b.get("/api/v1/settings/account").await;
    assert_eq!(page.status, StatusCode::OK);
    let payload: serde_json::Value = serde_json::from_str(&page.text()).unwrap();
    let panel = &payload["twoFactor"];
    let devices = panel["devices"].as_array().unwrap();
    assert!(devices.iter().any(|device| device["id"] == live.id));
    assert!(!devices.iter().any(|device| device["id"] == expired.id));
    assert_eq!(panel["google"], false);
    assert_eq!(panel["hasPassword"], true);
}

#[tokio::test]
async fn password_change_revokes_remembered_devices_but_name_change_keeps_them() {
    let a = app().await;
    prepare(&a).await;
    a.db()
        .write(|tx| TwoFactorRememberedDevice::create_for(tx, DAVID, None, None))
        .await
        .unwrap();
    let mut b = a.sign_in(DAVID).await;
    let changed = b
        .write(
            Req::new(Method::PATCH, "/api/v1/settings/profile")
                .json_body(&json!({"name":"David WS9"})),
        )
        .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.text());
    assert!(
        !a.db()
            .read(|c| Ok(TwoFactorRememberedDevice::for_user(c, DAVID)?.is_empty()))
            .await
            .unwrap()
    );
    let changed = b
        .write(
            Req::new(Method::PATCH, "/api/v1/settings/profile").json_body(
                &json!({"currentPassword":"secret123456","password":"new-secret-123456"}),
            ),
        )
        .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.text());
    a.db().read(|c| {
        assert!(TwoFactorRememberedDevice::for_user(c,DAVID)?.is_empty());
        assert_eq!(c.query_row("SELECT details FROM audit_logs WHERE action='user.password.change' AND target_id=?",[DAVID],|r|r.get::<_,String>(0))?,"{}");Ok(())
    }).await.unwrap();
}

#[tokio::test]
async fn configured_lockout_uses_ws10_queue_and_enqueue_failure_rolls_back_lockout() {
    let clock = std::sync::Arc::new(campfire_kit::clock::FrozenClock::new(
        "2026-03-02T16:00:00Z".parse().unwrap(),
    ));
    let a = TestApp::boot_with_clock_and_env(
        clock,
        &[
            ("SMTP_ADDRESS", "127.0.0.1"),
            ("SMTP_PORT", "9"),
            ("SMTP_ENABLE_STARTTLS", "false"),
            ("MAILER_FROM", "security@campfire.test"),
            ("APP_URL", "http://campfire.test"),
        ],
    )
    .await
    .expect("build the default parity seed");
    let (credential_id, _, _) = prepare(&a).await;
    let mut b = a.anonymous();
    sign_in(&mut b).await;
    for _ in 0..4 {
        assert_eq!(
            b.answer_challenge("wrong", false).await.status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    a.db()
        .write(|tx| {
            tx.conn().execute_batch(
                "CREATE TABLE ws9_mail_observed(args TEXT NOT NULL);
            CREATE TRIGGER observe_ws9_mail AFTER INSERT ON background_jobs
            WHEN NEW.job_class='Smartfire::MailDeliveryJob'
            BEGIN INSERT INTO ws9_mail_observed VALUES(NEW.arguments); END;
            CREATE TRIGGER reject_ws9_mail BEFORE INSERT ON background_jobs
            WHEN NEW.job_class='Smartfire::MailDeliveryJob'
            BEGIN SELECT RAISE(ABORT, 'queue unavailable'); END",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        b.answer_challenge("wrong", false).await.status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    a.db().read(move |conn| {
        let credential = TwoFactorCredential::find(conn, credential_id)?;
        assert_eq!(credential.consecutive_failures, 4);
        assert!(credential.locked_until.is_none());
        assert_eq!(conn.query_row("SELECT count(*) FROM activity_items WHERE user_id=? AND event_type='two_factor_lockout'", [DAVID], |r| r.get::<_,i64>(0))?, 0);
        assert_eq!(conn.query_row("SELECT count(*) FROM audit_logs WHERE action='sign_in.two_factor.lockout'", [], |r| r.get::<_,i64>(0))?, 0);
        Ok(())
    }).await.unwrap();
    a.db()
        .write(|tx| {
            tx.conn().execute_batch("DROP TRIGGER reject_ws9_mail")?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        b.answer_challenge("wrong", false).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    a.db()
        .read(move |conn| {
            assert!(
                TwoFactorCredential::find(conn, credential_id)?
                    .locked_until
                    .is_some()
            );
            let args: String =
                conn.query_row("SELECT args FROM ws9_mail_observed", [], |r| r.get(0))?;
            let args: serde_json::Value = serde_json::from_str(&args).unwrap();
            assert_eq!(
                args,
                serde_json::json!({"notification":{"Lockout":{"user_id":DAVID}}})
            );
            assert_eq!(
                conn.query_row("SELECT count(*) FROM ws9_mail_observed", [], |r| r
                    .get::<_, i64>(0))?,
                1
            );
            Ok(())
        })
        .await
        .unwrap();
}
