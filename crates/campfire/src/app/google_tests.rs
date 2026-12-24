//! Google callbacks through the real router, cookie session, JWT verifier and SQLite writer.
use crate::{
    controllers::presenters::test_support::{Browser, DAVID, JASON, KEVIN, Req, TestApp},
    integrations::{
        google::{
            client::{Client, Unavailable},
            sign_in::{Config, SignIn},
        },
        net::BoxFuture,
    },
};
use axum::http::{Method, StatusCode};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type HttpResult = Result<(u16, Vec<u8>), ()>;
struct Recorded {
    response: Mutex<Result<(u16, Vec<u8>), ()>>,
    calls: Mutex<Vec<(String, String, Vec<u8>)>>,
    certs: Mutex<Option<HttpResult>>,
    /// Runs while the next code is exchanged for a token.
    meanwhile: Mutex<Option<BoxFuture<'static, ()>>>,
}
impl Client for Recorded {
    fn request<'a>(
        &'a self,
        host: &'a str,
        method: Method,
        target: &'a str,
        _headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> BoxFuture<'a, Result<(u16, Vec<u8>), Unavailable>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((method.to_string(), format!("{host}{target}"), body));
            if host == "www.googleapis.com" && target == "/oauth2/v3/certs" {
                return self
                    .certs
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| {
                        Ok((
                            200,
                            include_bytes!("../integrations/google/test-jwks.json").to_vec(),
                        ))
                    })
                    .map_err(|_| crate::net::http::HttpError::OpenTimeout.into());
            }
            assert_eq!(
                (host, method, target),
                ("oauth2.googleapis.com", Method::POST, "/token")
            );
            let meanwhile = self.meanwhile.lock().unwrap().take();
            if let Some(meanwhile) = meanwhile {
                meanwhile.await;
            }
            self.response
                .lock()
                .unwrap()
                .clone()
                .map_err(|_| crate::net::http::HttpError::OpenTimeout.into())
        })
    }
}
async fn app() -> (TestApp, Arc<Recorded>) {
    app_with_env(&[]).await
}
async fn app_with_env(env: &[(&str, &str)]) -> (TestApp, Arc<Recorded>) {
    app_with_clock(
        crate::controllers::presenters::test_support::seed_clock(),
        env,
    )
    .await
}
async fn app_with_clock(
    clock: campfire_kit::SharedClock,
    env: &[(&str, &str)],
) -> (TestApp, Arc<Recorded>) {
    let app = TestApp::boot_seed_with_env("default", clock, env)
        .await
        .expect("pinned default seed required");
    let recorded = Arc::new(Recorded {
        response: Mutex::new(Err(())),
        calls: Mutex::new(vec![]),
        certs: Mutex::new(None),
        meanwhile: Mutex::new(None),
    });
    app.booted.app.google.install(SignIn::with_client(
        Config {
            client_id: "test-client-id".into(),
            client_secret: "FAKE-google-client-secret".into(),
            domains: vec!["smartdata.net".into()],
        },
        recorded.clone(),
    ));
    app.db()
        .write(|tx| {
            tx.conn().execute("DELETE FROM audit_logs", [])?;
            tx.conn().execute("DELETE FROM google_identities", [])?;
            Ok(())
        })
        .await
        .unwrap();
    (app, recorded)
}
fn token(claims: Value) -> String {
    token_with_key(
        claims,
        "fixture",
        include_bytes!("../integrations/google/signing.der"),
    )
}
fn token_with_key(claims: Value, kid: &str, key_bytes: &[u8]) -> String {
    use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
    let key = RsaKeyPair::from_pkcs8(key_bytes).unwrap();
    let input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"alg":"RS256","kid":kid})).unwrap()),
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap())
    );
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        input.as_bytes(),
        &mut signature,
    )
    .unwrap();
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature))
}
/// Linking a Google account, which needs a fresh confirmation first.
const LINK: &str = "/user/profile/google_sign_in_link";
async fn start(b: &mut Browser<'_>, path: &str) -> std::collections::BTreeMap<String, String> {
    if path == LINK {
        b.grant_sudo().await;
    }
    let r = b.write(Req::new(Method::POST, path)).await;
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.text());
    let u = url::Url::parse(r.location().unwrap()).unwrap();
    assert_eq!(u.host_str(), Some("accounts.google.com"));
    u.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}
fn claims(
    a: &TestApp,
    q: &std::collections::BTreeMap<String, String>,
    subject: &str,
    email: &str,
) -> Value {
    let now = a.booted.app.clock.now().as_second();
    json!({"iss":"https://accounts.google.com","aud":"test-client-id","sub":subject,"email":email,"email_verified":true,"hd":"smartdata.net","name":"Alice","nonce":q["nonce"],"exp":now+3600,"iat":now,"auth_time":now})
}
fn answer(r: &Recorded, v: Value) {
    *r.response.lock().unwrap() = Ok((
        200,
        serde_json::to_vec(&json!({"id_token":token(v)})).unwrap(),
    ));
}
async fn callback(
    b: &mut Browser<'_>,
    state: &str,
) -> crate::controllers::presenters::test_support::Reply {
    b.get(&format!(
        "/session/google/callback?state={}&code=fixture-code",
        crate::controllers::presenters::test_support::encode(state)
    ))
    .await
}
/// Starts Google confirmation as the SPA's sudo page does (`POST /api/v1/sudo/google`): the
/// retained page's form post (`POST /sudo/google`) now goes to that page without starting one.
async fn start_sudo(b: &mut Browser<'_>) -> std::collections::BTreeMap<String, String> {
    let reply = b
        .write(Req::new(Method::POST, "/api/v1/sudo/google").header("accept", "application/json"))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.json()["kind"], "navigate");
    url::Url::parse(reply.json()["location"].as_str().unwrap())
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}
/// The notice or alert the SPA's sign-in page shows, from its inline signed-out boot (the
/// retained sign-in page rendered it in its HTML).
async fn sign_in_flash(b: &mut Browser<'_>) -> String {
    sign_in_boot(b).await["flash"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}
/// The SPA sign-in page's inline signed-out boot.
async fn sign_in_boot(b: &mut Browser<'_>) -> Value {
    let page = b.get("/app/session/new").await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    crate::controllers::spa::signed_out_contracts_tests::inline_boot(&page)
}
async fn actions(a: &TestApp) -> Vec<String> {
    a.db()
        .read(|c| {
            Ok(c.prepare("SELECT action FROM audit_logs ORDER BY id")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}
async fn sessions(a: &TestApp) -> i64 {
    a.db()
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?))
        .await
        .unwrap()
}

#[tokio::test]
async fn sudo_review_google_flow_survives_a_second_gated_request() {
    for second_json in [false, true] {
        let (a, r) = app().await;
        a.db().write(|tx| {
            tx.conn().execute("INSERT INTO google_identities (user_id,subject,email,created_at,updated_at) VALUES (?, 'david', 'david@smartdata.net', ?, ?)", rusqlite::params![DAVID,tx.now(),tx.now()])?;
            Ok(())
        }).await.unwrap();
        let mut b = a.sign_in(DAVID).await;
        b.write(
            Req::new(Method::POST, "/api/v1/admin/workspace/join_code")
                .header("accept", "application/json"),
        )
        .await;
        let started = b
            .write(
                Req::new(Method::POST, "/api/v1/sudo/google").header("accept", "application/json"),
            )
            .await;
        assert_eq!(started.status, StatusCode::OK);
        let q = url::Url::parse(started.json()["location"].as_str().unwrap())
            .unwrap()
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect::<std::collections::BTreeMap<_, _>>();
        let path = if second_json {
            "/api/v1/admin/custom_styles"
        } else {
            "/account/bots/394959859/github_connection"
        };
        let method = if second_json {
            Method::PATCH
        } else {
            Method::POST
        };
        let mut req = Req::new(method.clone(), path)
            .header("referer", "http://campfire.test/app/admin")
            .form(&[("account[custom_styles]", "body{}")]);
        if second_json {
            req = req.header("accept", "application/json");
        }
        let gated = b.write(req).await;
        assert_eq!(
            gated.status,
            if second_json {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::FOUND
            }
        );
        answer(&r, claims(&a, &q, "david", "david@smartdata.net"));
        let reply = callback(&mut b, &q["state"]).await;
        assert_eq!(
            reply.location(),
            Some("http://campfire.test/app/sudo/continue")
        );
        assert_eq!(
            without_session(b.get("/api/v1/sudo/continue").await.json()),
            json!({"kind":"confirmed","retry":{"method":method.as_str(),"path":path,"returnTo":"/app/admin"}})
        );
        assert_eq!(
            without_session(b.get("/api/v1/sudo/continue").await.json()),
            json!({"kind":"confirmed","retry":null})
        );
        assert_eq!(actions(&a).await, vec!["sudo.confirm.success"]);
    }
}

#[tokio::test]
async fn sudo_contract_google_round_trip_resumes_json_once_with_identical_audit() {
    let mut outcomes = Vec::new();
    for json_mode in [false, true] {
        let (a, r) = app_with_clock(
            Arc::new(campfire_kit::FrozenClock::new(
                crate::controllers::presenters::test_support::SEED_NOW
                    .parse()
                    .unwrap(),
            )),
            &[],
        )
        .await;
        a.db().write(|tx| {
            tx.conn().execute("INSERT INTO google_identities (user_id,subject,email,created_at,updated_at) VALUES (?, 'david', 'david@smartdata.net', ?, ?)", rusqlite::params![DAVID,tx.now(),tx.now()])?;
            Ok(())
        }).await.unwrap();
        let mut b = a.sign_in(DAVID).await;
        let path = if json_mode {
            "/api/v1/admin/workspace/join_code"
        } else {
            "/account/bots/394959859/github_connection"
        };
        let mut req =
            Req::new(Method::POST, path).header("referer", "http://campfire.test/app/admin");
        if json_mode {
            req = req.header("accept", "application/json");
        }
        let gate = b.write(req).await;
        assert_eq!(
            gate.status,
            if json_mode {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::FOUND
            }
        );
        if json_mode {
            assert_eq!(
                gate.json()["error"]["reauthentication"]["methods"],
                json!(["password", "totp", "google"])
            );
        }
        if !json_mode {
            // SPA cutover: the retained sudo page's Google form now goes to the SPA's sudo page
            // without starting a flow, and that page confirms the held form post as below.
            let retained = b.write(Req::new(Method::POST, "/sudo/google")).await;
            assert_eq!(retained.status, StatusCode::SEE_OTHER);
            assert_eq!(
                retained.location(),
                Some("http://campfire.test/app/sudo/new")
            );
            assert!(r.calls.lock().unwrap().is_empty());
        }
        let q = start_sudo(&mut b).await;
        assert_eq!(q["prompt"], "select_account");
        assert_eq!(q["max_age"], "0");
        answer(&r, claims(&a, &q, "david", "david@smartdata.net"));
        let reply = callback(&mut b, &q["state"]).await;
        assert_eq!(
            reply.location(),
            Some("http://campfire.test/app/sudo/continue")
        );
        let resumed = b.get("/api/v1/sudo/continue").await;
        assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.text());
        assert_eq!(
            without_session(resumed.json()),
            json!({"kind":"confirmed","retry":{"method":"POST","path":path,"returnTo":"/app/admin"}})
        );
        assert_eq!(
            without_session(b.get("/api/v1/sudo/continue").await.json()),
            json!({"kind":"confirmed","retry":null})
        );
        let cookies = b.cookie_header();
        let raw = cookies
            .split("; ")
            .find_map(|p| p.strip_prefix("_campfire_session="))
            .unwrap();
        use campfire_kit::Crypto;
        let session = campfire_kit::RailsCrypto::new(a.booted.app.secrets.clone())
            .decrypt_cookie(
                "_campfire_session",
                &rails_compat::cookies::unescape(raw),
                a.booted.app.clock.now(),
            )
            .unwrap();
        assert!(session.get("sudo_pending_request").is_none());
        let audit = a.db().read(|conn| {
            let mut rows = conn.prepare("SELECT action,actor_id,target_id,details,ip_address,user_agent,created_at FROM audit_logs ORDER BY id")?;
            Ok(rows.query_map([], |r| Ok(json!([r.get::<_,String>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,Option<i64>>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,Option<String>>(5)?,r.get::<_,String>(6)?])))?.collect::<rusqlite::Result<Vec<_>>>()?)
        }).await.unwrap();
        assert_eq!(actions(&a).await, vec!["sudo.confirm.success"]);
        outcomes.push((session["sudo_verified_at"].clone(), audit));
    }
    assert_eq!(outcomes[0], outcomes[1]);
}

#[tokio::test]
async fn sudo_contract_google_refusals_keep_pending_write_and_never_mark_confirmation() {
    for json_mode in [false, true] {
        let (a, r) = app_with_clock(
            Arc::new(campfire_kit::FrozenClock::new(
                crate::controllers::presenters::test_support::SEED_NOW
                    .parse()
                    .unwrap(),
            )),
            &[],
        )
        .await;
        a.db().write(|tx| {
            tx.conn().execute("INSERT INTO google_identities (user_id,subject,email,created_at,updated_at) VALUES (?, 'david', 'david@smartdata.net', ?, ?)", rusqlite::params![DAVID,tx.now(),tx.now()])?;
            Ok(())
        }).await.unwrap();
        for refusal in [
            "cancelled",
            "expired",
            "stale",
            "future",
            "missing_iat",
            "nonce",
            "subject",
            "future_auth",
            "invalid_auth",
            "unavailable",
        ] {
            let mut b = a.sign_in(DAVID).await;
            let mut gate = Req::new(
                Method::POST,
                if json_mode {
                    "/api/v1/admin/workspace/join_code"
                } else {
                    "/account/bots/394959859/github_connection"
                },
            );
            if json_mode {
                gate = gate.header("accept", "application/json");
            }
            b.write(gate).await;
            // SPA cutover: a held form post is confirmed from the SPA's sudo page too, so both
            // modes start Google there and come back to its continuation.
            let q = start_sudo(&mut b).await;
            let mut v = claims(
                &a,
                &q,
                if refusal == "subject" {
                    "wrong"
                } else {
                    "david"
                },
                "david@smartdata.net",
            );
            let now = a.booted.app.clock.now().as_second();
            match refusal {
                "stale" => v["iat"] = json!(now - 331),
                "future" => v["iat"] = json!(now + 31),
                "missing_iat" => {
                    v.as_object_mut().unwrap().remove("iat");
                }
                "nonce" => v["nonce"] = json!("different-flow"),
                "future_auth" => v["auth_time"] = json!(now + 31),
                "invalid_auth" => v["auth_time"] = json!("not a timestamp"),
                _ => {}
            }
            answer(&r, v);
            if refusal == "unavailable" {
                *r.response.lock().unwrap() = Err(());
            }
            let reply = if refusal == "cancelled" {
                b.get(&format!(
                    "/session/google/callback?state={}&error=access_denied",
                    crate::controllers::presenters::test_support::encode(&q["state"])
                ))
                .await
            } else {
                callback(
                    &mut b,
                    if refusal == "expired" {
                        "forged"
                    } else {
                        &q["state"]
                    },
                )
                .await
            };
            assert_eq!(
                reply.location(),
                Some("http://campfire.test/app/sudo/continue"),
                "{refusal}: {}",
                reply.text()
            );
            let message = match refusal {
                "cancelled" => "Google confirmation was cancelled.",
                "expired" => "Confirmation expired. Try again.",
                "subject" => "That Google account is not the one linked to your account.",
                "unavailable" => "Google is unavailable right now. Try again.",
                _ => "Google confirmation failed. Try again.",
            };
            assert_eq!(b.flash()["alert"], message);
            use campfire_kit::Crypto;
            let cookies = b.cookie_header();
            let raw = cookies
                .split("; ")
                .find_map(|p| p.strip_prefix("_campfire_session="))
                .unwrap();
            let session = campfire_kit::RailsCrypto::new(a.booted.app.secrets.clone())
                .decrypt_cookie(
                    "_campfire_session",
                    &rails_compat::cookies::unescape(raw),
                    a.booted.app.clock.now(),
                )
                .unwrap();
            assert!(session.get("sudo_verified_at").is_none(), "{refusal}");
            assert!(session.get("sudo_pending_request").is_some(), "{refusal}");
            assert!(
                session
                    .get(crate::integrations::google::sign_in::FLOW_SESSION_KEY)
                    .is_none(),
                "flow consumed"
            );
            assert_eq!(
                b.get("/api/v1/sudo/continue").await.status,
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(actions(&a).await, vec!["sudo.confirm.failure"]);
    }
}
#[tokio::test]
async fn sudo_contract_api_gate_google_continuation_goes_through_the_spa() {
    let (a, r) = app().await;
    a.db().write(|tx| {
        tx.conn().execute("INSERT INTO google_identities (user_id,subject,email,created_at,updated_at) VALUES (?, 'david', 'david@smartdata.net', ?, ?)", rusqlite::params![DAVID,tx.now(),tx.now()])?;
        Ok(())
    }).await.unwrap();
    for cancelled in [true, false] {
        let mut b = a.sign_in(DAVID).await;
        assert_eq!(
            b.write(
                Req::new(Method::POST, "/api/v1/admin/workspace/join_code")
                    .header("referer", "http://campfire.test/app/admin")
            )
            .await
            .status,
            StatusCode::FORBIDDEN
        );
        // SPA cutover: the retained sudo page's Google form goes to the SPA's sudo page without
        // starting a flow; the SPA starts it, and the callback returns to its continuation.
        let retained = b.write(Req::new(Method::POST, "/sudo/google")).await;
        assert_eq!(retained.status, StatusCode::SEE_OTHER);
        assert_eq!(
            retained.location(),
            Some("http://campfire.test/app/sudo/new")
        );
        let q = start_sudo(&mut b).await;
        answer(&r, claims(&a, &q, "david", "david@smartdata.net"));
        let reply = if cancelled {
            b.get(&format!(
                "/session/google/callback?state={}&error=access_denied",
                crate::controllers::presenters::test_support::encode(&q["state"])
            ))
            .await
        } else {
            callback(&mut b, &q["state"]).await
        };
        assert_eq!(
            reply.location(),
            Some("http://campfire.test/app/sudo/continue")
        );
        let resumed = b.get("/api/v1/sudo/continue").await;
        if cancelled {
            assert_eq!(b.flash()["alert"], "Google confirmation was cancelled.");
            assert_eq!(resumed.status, StatusCode::FORBIDDEN);
        } else {
            assert_eq!(
                without_session(resumed.json()),
                json!({"kind":"confirmed","retry":{"method":"POST","path":"/api/v1/admin/workspace/join_code","returnTo":"/app/admin"}})
            );
        }
    }
}

#[tokio::test]
async fn sudo_contract_google_callback_rejects_changed_or_signed_out_user() {
    // SPA cutover: only the SPA's sudo page starts Google confirmation now, so there is no
    // retained-page mode to repeat this in.
    for signed_out in [false, true] {
        let (a, r) = app().await;
        a.db().write(|tx| {
            tx.conn().execute("INSERT INTO google_identities (user_id,subject,email,created_at,updated_at) VALUES (?, 'david', 'david@smartdata.net', ?, ?)", rusqlite::params![DAVID,tx.now(),tx.now()])?;
            Ok(())
        }).await.unwrap();
        let mut b = a.sign_in(DAVID).await;
        b.write(Req::new(Method::POST, "/api/v1/admin/workspace/join_code"))
            .await;
        let q = start_sudo(&mut b).await;
        if signed_out {
            a.db()
                .write(|tx| {
                    tx.conn()
                        .execute("DELETE FROM sessions WHERE user_id=?", [DAVID])?;
                    Ok(())
                })
                .await
                .unwrap();
        } else {
            b.absorb_cookie_header(&a.sign_in(JASON).await.cookie_header());
        }
        answer(&r, claims(&a, &q, "david", "david@smartdata.net"));
        let reply = callback(&mut b, &q["state"]).await;
        assert_eq!(
            reply.location(),
            Some(if signed_out {
                "http://campfire.test/app/session/new"
            } else {
                "http://campfire.test/app/sudo/continue"
            })
        );
        assert_eq!(b.flash()["alert"], "Confirmation expired. Try again.");
        use campfire_kit::Crypto;
        let cookies = b.cookie_header();
        let raw = cookies
            .split("; ")
            .find_map(|p| p.strip_prefix("_campfire_session="))
            .unwrap();
        let session = campfire_kit::RailsCrypto::new(a.booted.app.secrets.clone())
            .decrypt_cookie(
                "_campfire_session",
                &rails_compat::cookies::unescape(raw),
                a.booted.app.clock.now(),
            )
            .unwrap();
        assert!(session.get("sudo_verified_at").is_none());
        assert!(
            session
                .get(crate::integrations::google::sign_in::FLOW_SESSION_KEY)
                .is_none()
        );
        assert!(r.calls.lock().unwrap().is_empty());
        assert!(actions(&a).await.is_empty());
    }
}
#[tokio::test]
async fn provisions_then_subject_signs_in_without_repeating_link_audit() {
    let (a, r) = app().await;
    let mut b = a.anonymous();
    b.get("/app/session/new").await;
    let before = sessions(&a).await;
    let q = start(&mut b, "/session/google").await;
    assert_eq!(q["scope"], "openid email profile");
    assert!(!q.contains_key("prompt"));
    answer(&r, claims(&a, &q, "alice", "alice@smartdata.net"));
    assert_eq!(
        callback(&mut b, &q["state"]).await.location(),
        Some("http://campfire.test/app/")
    );
    assert_eq!(sessions(&a).await, before + 1);
    assert_eq!(
        actions(&a).await,
        vec!["user.create", "session.sign_in.success"]
    );
    let mut b = a.anonymous();
    b.get("/app/session/new").await;
    let q = start(&mut b, "/session/google").await;
    answer(&r, claims(&a, &q, "alice", "new@smartdata.net"));
    callback(&mut b, &q["state"]).await;
    assert_eq!(
        actions(&a).await,
        vec![
            "user.create",
            "session.sign_in.success",
            "session.sign_in.success"
        ]
    );
    let body = r.calls.lock().unwrap()[0].2.clone();
    let form = url::form_urlencoded::parse(&body).collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        form["redirect_uri"],
        "http://campfire.test/session/google/callback"
    );
    assert_eq!(form["grant_type"], "authorization_code");
    assert!(form.contains_key("code_verifier"));
}
#[tokio::test]
async fn security_wrong_state_consumes_flow_without_google_or_failure_audit() {
    let (a, r) = app().await;
    let mut b = a.anonymous();
    b.get("/app/session/new").await;
    let q = start(&mut b, "/session/google").await;
    assert_eq!(
        callback(&mut b, "forged").await.location(),
        Some("http://campfire.test/app/session/new")
    );
    answer(&r, claims(&a, &q, "alice", "alice@smartdata.net"));
    callback(&mut b, &q["state"]).await;
    assert!(r.calls.lock().unwrap().is_empty());
    assert!(actions(&a).await.is_empty());
}
#[tokio::test]
async fn security_signed_tokens_with_bad_nonce_audience_domain_or_expiry_never_create_session() {
    let (a, r) = app().await;
    for (key, value) in [
        ("nonce", json!("wrong")),
        ("aud", json!("other")),
        ("hd", json!("evil.test")),
        ("exp", json!(1)),
    ] {
        let mut b = a.anonymous();
        b.get("/app/session/new").await;
        let q = start(&mut b, "/session/google").await;
        let before = sessions(&a).await;
        let mut v = claims(&a, &q, "alice", "alice@smartdata.net");
        v[key] = value;
        answer(&r, v);
        assert_eq!(
            callback(&mut b, &q["state"]).await.location(),
            Some("http://campfire.test/app/session/new")
        );
        assert_eq!(sessions(&a).await, before);
    }
    assert_eq!(actions(&a).await, vec!["session.sign_in.failure"; 4]);
}
#[tokio::test]
async fn link_owns_flow_and_sudo_and_reauth_require_fresh_matching_subject() {
    let (a, r) = app().await;
    let mut b = a.sign_in(DAVID).await;
    b.get("/users/me/profile").await;
    let q = start(&mut b, "/user/profile/google_sign_in_link").await;
    answer(&r, claims(&a, &q, "david", "different@smartdata.net"));
    assert_eq!(
        callback(&mut b, &q["state"]).await.location(),
        Some("http://campfire.test/app/settings/integrations")
    );
    assert_eq!(actions(&a).await, vec!["google.sign_in.link"]);
    // A session that hasn't confirmed yet.
    let mut b = a.sign_in(DAVID).await;
    b.get("/users/me/profile").await;
    a.db()
        .write(|tx| {
            tx.conn()
                .execute("UPDATE users SET password_digest=NULL WHERE id=?", [DAVID])?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(
        b.get("/api/v1/sudo").await.json()["reauthentication"]["methods"],
        json!(["totp", "google"])
    );
    for (path, action) in [
        ("/two_factor_reauthentication", "two_factor.reauthenticate"),
        ("/api/v1/sudo/google", "sudo.confirm.success"),
    ] {
        // SPA cutover: sudo's Google confirmation starts from the SPA's sudo page.
        let q = if path == "/api/v1/sudo/google" {
            start_sudo(&mut b).await
        } else {
            start(&mut b, path).await
        };
        assert_eq!(q["prompt"], "select_account");
        assert_eq!(q["max_age"], "0");
        assert!(!q.contains_key("claims"));
        // Without `auth_time` the fresh `iat` stands in; an `auth_time` Google sends must be
        // fresh too (the clock skew allows one slightly ahead).
        for auth_time_case in [None, Some(-3600_i64), Some(30_i64)] {
            let q = if auth_time_case.is_some() {
                if path == "/api/v1/sudo/google" {
                    start_sudo(&mut b).await
                } else {
                    start(&mut b, path).await
                }
            } else {
                q.clone()
            };
            let now = a.booted.app.clock.now().as_second();
            let mut v = claims(&a, &q, "david", "different@smartdata.net");
            // Fresh with margin: the seed clock keeps running while the callback is served.
            v["iat"] = json!(now - 290);
            if let Some(delta) = auth_time_case {
                v["auth_time"] = json!(now + delta);
            } else {
                v.as_object_mut().unwrap().remove("auth_time");
            }
            let before = actions(&a).await.len();
            answer(&r, v);
            callback(&mut b, &q["state"]).await;
            let expected: &[&str] = if auth_time_case == Some(-3600) {
                &[]
            } else {
                &[action]
            };
            assert_eq!(&actions(&a).await[before..], expected, "{auth_time_case:?}");
        }
    }
    let q = start_sudo(&mut b).await;
    answer(&r, claims(&a, &q, "other", "other@smartdata.net"));
    assert_eq!(
        callback(&mut b, &q["state"]).await.location(),
        Some("http://campfire.test/app/sudo/continue")
    );
    assert_eq!(
        b.flash()["alert"],
        "That Google account is not the one linked to your account."
    );
    assert_eq!(actions(&a).await.last().unwrap(), "sudo.confirm.failure");
    let mut b = a.sign_in(JASON).await;
    b.get("/users/me/profile").await;
    assert_eq!(
        callback(&mut b, &q["state"]).await.location(),
        Some("http://campfire.test/")
    );
}
#[tokio::test]
async fn session_insert_failure_rolls_back_provision_identity_and_audits() {
    let (a, r) = app().await;
    let mut b = a.anonymous();
    b.get("/app/session/new").await;
    let q = start(&mut b, "/session/google").await;
    a.db().write(|tx| {tx.conn().execute_batch("CREATE TRIGGER reject_google_session BEFORE INSERT ON sessions BEGIN SELECT RAISE(ABORT,'fixture rollback'); END;")?;Ok(())}).await.unwrap();
    answer(&r, claims(&a, &q, "rollback", "rollback@smartdata.net"));
    assert_eq!(
        callback(&mut b, &q["state"]).await.status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let count = a
        .db()
        .read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM users WHERE email_address='rollback@smartdata.net'",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(actions(&a).await.is_empty());
}
#[tokio::test]
async fn admin_trust_and_unlink_audit_only_actual_changes_and_deny_members() {
    let (a, _) = app().await;
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE users SET email_self_changed_at=?,google_email_link_allowed=0 WHERE id=?",
                rusqlite::params![tx.now(), JASON],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let path = format!("/account/users/{JASON}/google_link");
    let mut member = a.sign_in(KEVIN).await;
    member.get("/users/me/profile").await;
    assert_eq!(
        member.write(Req::new(Method::POST, &path)).await.status,
        StatusCode::FORBIDDEN
    );
    let mut admin = a.sign_in(DAVID).await;
    admin.get("/users/me/profile").await;
    admin.grant_sudo().await;
    for _ in 0..2 {
        assert_eq!(
            admin.write(Req::new(Method::POST, &path)).await.location(),
            Some("http://campfire.test/account/edit")
        );
    }
    assert_eq!(actions(&a).await, vec!["google.sign_in.link_allow"]);
    for _ in 0..2 {
        admin.write(Req::new(Method::DELETE, &path)).await;
    }
    assert_eq!(actions(&a).await, vec!["google.sign_in.link_allow"]);
}
#[tokio::test]
async fn enrolled_google_sign_in_is_pending_until_second_factor_and_remembered_device_skips_challenge()
 {
    let clock = Arc::new(campfire_kit::FrozenClock::new(
        crate::controllers::presenters::test_support::SEED_NOW
            .parse()
            .unwrap(),
    ));
    let (a, r) = app_with_clock(clock.clone(), &[]).await;
    a.db()
        .write(|tx| {
            campfire_db::models::google_identity::GoogleIdentity::link_to_user(
                tx,
                json!({"sub":"david","email":"david@smartdata.net","hd":"smartdata.net"})
                    .as_object()
                    .unwrap(),
                DAVID,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut b = a.anonymous();
    b.get("/app/session/new").await;
    let q = start(&mut b, "/session/google").await;
    let before = sessions(&a).await;
    answer(&r, claims(&a, &q, "david", "david@smartdata.net"));
    assert_eq!(
        callback(&mut b, &q["state"]).await.location(),
        Some("http://campfire.test/app/two_factor/challenge")
    );
    assert_eq!(sessions(&a).await, before);
    assert!(actions(&a).await.is_empty());
    // SPA cutover: the retained challenge page is the SPA's, which reads the pending challenge.
    assert_eq!(
        b.get("/two_factor_challenge").await.location(),
        Some("http://campfire.test/app/two_factor/challenge")
    );
    assert_eq!(
        b.get("/app/two_factor/challenge").await.status,
        StatusCode::OK
    );
    assert_eq!(
        b.send(
            Req::new(Method::GET, "/api/v1/two_factor/challenge")
                .header("accept", "application/json")
        )
        .await
        .status,
        StatusCode::OK
    );
    let token = a
        .db()
        .write(|tx| {
            Ok(campfire_db::TwoFactorRememberedDevice::create_for(tx, DAVID, None, None)?.1)
        })
        .await
        .unwrap();
    use campfire_kit::Crypto;
    let signed = campfire_kit::RailsCrypto::new(a.booted.app.secrets.clone()).sign_cookie(
        "two_factor_remember",
        &token,
        None,
    );
    let mut b = a.anonymous();
    b.absorb_cookie_header(&format!(
        "two_factor_remember={}",
        campfire_kit::cookies::escape(&signed)
    ));
    b.get("/app/session/new").await;
    let q = start(&mut b, "/session/google").await;
    answer(&r, claims(&a, &q, "david", "david@smartdata.net"));
    assert_eq!(
        callback(&mut b, &q["state"]).await.location(),
        Some("http://campfire.test/app/")
    );
    assert_eq!(sessions(&a).await, before + 1);
    assert_eq!(actions(&a).await, vec!["session.sign_in.success"]);
    assert_eq!(b.get("/api/v1/sudo").await.json()["kind"], "confirmed");
    clock.advance(crate::concerns::session_keys::SUDO_TIMEOUT);
    assert_eq!(b.get("/api/v1/sudo").await.json()["kind"], "ready");
}
/// Linking waits for a fresh confirmation, and Google's answer links only in the session that
/// confirmed.
#[tokio::test]
async fn link_waits_for_a_fresh_confirmation_and_stays_with_its_session() {
    let (a, r) = app().await;
    let mut b = a.sign_in(DAVID).await;
    b.get("/app/").await;
    let held = b.write(Req::new(Method::POST, LINK)).await;
    assert_eq!(held.location(), Some("http://campfire.test/app/sudo/new"));

    let q = start(&mut b, LINK).await;
    let flow_cookie = b
        .cookie_header()
        .split(';')
        .find(|pair| pair.trim().starts_with("_campfire_session="))
        .unwrap()
        .trim()
        .to_owned();
    // The same person, signed in again elsewhere.
    let mut another = a.sign_in(DAVID).await;
    another.absorb_cookie_header(&flow_cookie);
    callback(&mut another, &q["state"]).await;
    assert!(r.calls.lock().unwrap().is_empty());
    assert!(actions(&a).await.is_empty());

    answer(&r, claims(&a, &q, "david", "david@smartdata.net"));
    callback(&mut b, &q["state"]).await;
    assert_eq!(actions(&a).await, vec!["google.sign_in.link"]);
}
/// A session that ends while Google answers links nothing.
#[tokio::test]
async fn an_ended_session_links_no_google_account() {
    let (a, r) = app().await;
    let mut b = a.sign_in(DAVID).await;
    b.get("/app/").await;
    let q = start(&mut b, LINK).await;
    answer(&r, claims(&a, &q, "david", "david@smartdata.net"));
    let db = a.db().clone();
    *r.meanwhile.lock().unwrap() = Some(Box::pin(async move {
        db.write(|tx| {
            for session in campfire_db::Session::for_user(tx.conn(), DAVID)? {
                session.destroy(tx)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    }));
    callback(&mut b, &q["state"]).await;
    assert!(!r.calls.lock().unwrap().is_empty());
    assert!(actions(&a).await.is_empty());
    let linked = a
        .db()
        .read(|conn| campfire_db::models::google_identity::GoogleIdentity::for_user(conn, DAVID))
        .await
        .unwrap();
    assert!(linked.is_none());
}
/// A member whose only way in was a Google account that has been unlinked links another.
#[tokio::test]
async fn a_member_with_nothing_to_confirm_with_links_google() {
    let (a, _) = app().await;
    a.db()
        .write(|tx| {
            campfire_db::User::find(tx.conn(), DAVID)?.reset_two_factor(tx)?;
            tx.conn()
                .execute("UPDATE users SET password_digest=NULL WHERE id=?", [DAVID])?;
            Ok(())
        })
        .await
        .unwrap();
    let mut b = a.sign_in(DAVID).await;
    let started = b.write(Req::new(Method::POST, LINK)).await;
    let location = started.location().unwrap();
    assert!(
        location.starts_with("https://accounts.google.com/"),
        "{location}"
    );
}
#[tokio::test]
async fn security_link_and_step_up_flow_cannot_move_to_another_signed_in_member() {
    let (a, r) = app().await;
    let mut owner = a.sign_in(DAVID).await;
    owner.get("/users/me/profile").await;
    let q = start(&mut owner, "/user/profile/google_sign_in_link").await;
    let flow_cookie = owner
        .cookie_header()
        .split(';')
        .find(|pair| pair.trim().starts_with("_campfire_session="))
        .unwrap()
        .trim()
        .to_owned();
    let mut other = a.sign_in(KEVIN).await;
    other.absorb_cookie_header(&flow_cookie);
    assert_eq!(
        callback(&mut other, &q["state"]).await.location(),
        Some("http://campfire.test/app/settings/integrations")
    );
    assert!(r.calls.lock().unwrap().is_empty());
    assert!(actions(&a).await.is_empty());
}

async fn counts(a: &TestApp) -> (i64, i64, i64) {
    a.db()
        .read(|c| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM google_identities", [], |r| r.get(0))?,
            ))
        })
        .await
        .unwrap()
}
fn config(domains: &[&str]) -> Config {
    Config {
        client_id: "test-client-id".into(),
        client_secret: "FAKE-google-client-secret".into(),
        domains: domains.iter().map(|s| (*s).into()).collect(),
    }
}
#[tokio::test]
async fn google_sessions_configured_page_and_disabled_credentials_or_domains_keep_password_login() {
    let (a, r) = app().await;
    a.db()
        .write(|tx| {
            if let Some(c) = campfire_db::TwoFactorCredential::for_user(tx.conn(), DAVID)? {
                c.destroy(tx)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    a.booted.app.google.install(SignIn::with_client(
        config(&["smartdata.net", "cnbssoftware.com"]),
        r.clone(),
    ));
    let mut b = a.anonymous();
    // SPA cutover: the sign-in page is the SPA's. Its signed-out boot names Google and the
    // domains the retained page listed, beside the password form.
    assert_eq!(
        b.get("/session/new").await.location(),
        Some("http://campfire.test/app/session/new")
    );
    assert_eq!(
        sign_in_boot(&mut b).await["signInMethods"],
        json!({"password":true,"google":true,"googleDomains":["smartdata.net","cnbssoftware.com"],"passwordReset":false})
    );
    // Each app-scoped config installation models Rails' current env for that request.
    for mode in 0..2 {
        let mut cfg = config(&[]);
        if mode == 0 {
            cfg = config(&["smartdata.net"]);
            cfg.client_secret.clear();
        }
        a.booted
            .app
            .google
            .install(SignIn::with_client(cfg, r.clone()));
        let mut b = a.anonymous();
        assert_eq!(
            sign_in_boot(&mut b).await["signInMethods"],
            json!({"password":true,"google":false,"googleDomains":[],"passwordReset":false})
        );
        assert_eq!(
            b.write(Req::new(Method::POST, "/session/google"))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            callback(&mut b, "unused").await.status,
            StatusCode::NOT_FOUND
        );
        let signed_in = b
            .password_sign_in("david@37signals.com", "secret123456")
            .await;
        assert_eq!(
            signed_in.json(),
            json!({"kind":"signedIn","location":"http://campfire.test/app/"}),
            "{}",
            signed_in.text()
        );
    }
    assert!(r.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn google_sessions_csrf_pkce_and_signed_in_guards_match_rails() {
    let (a, r) = app().await;
    let mut b = a.anonymous();
    b.get("/app/session/new").await;
    assert_eq!(
        b.send(Req::new(Method::POST, "/session/google"))
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let q = start(&mut b, "/session/google").await;
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["client_id"], "test-client-id");
    assert_eq!(
        q["redirect_uri"],
        "http://campfire.test/session/google/callback"
    );
    assert_eq!(q["code_challenge_method"], "S256");
    for key in [
        "access_type",
        "prompt",
        "max_age",
        "hd",
        "include_granted_scopes",
    ] {
        assert!(!q.contains_key(key), "{key}");
    }
    let mut signed = a.sign_in(DAVID).await;
    signed.get("/users/me/profile").await;
    assert_eq!(
        signed
            .write(Req::new(Method::POST, "/session/google"))
            .await
            .location(),
        Some("http://campfire.test/")
    );
    assert_eq!(
        callback(&mut signed, "unused").await.location(),
        Some("http://campfire.test/")
    );
    assert!(r.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn google_sessions_first_run_cannot_be_bypassed() {
    let (a, r) = app().await;
    a.db()
        .write(|tx| {
            tx.conn().execute("DELETE FROM accounts", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let mut b = a.anonymous();
    b.get("/app/session/new").await;
    assert_eq!(
        b.write(Req::new(Method::POST, "/session/google"))
            .await
            .location(),
        Some("http://campfire.test/app/first_run")
    );
    assert_eq!(
        callback(&mut b, "unused").await.location(),
        Some("http://campfire.test/app/first_run")
    );
    assert!(r.calls.lock().unwrap().is_empty());
}
#[tokio::test]
async fn google_sessions_claim_rejections_preserve_all_rows_and_audit_each_attempt() {
    let (a, r) = app().await;
    let cases = [
        ("nonce", Value::Null),
        ("nonce", json!("wrong")),
        ("aud", json!("other")),
        ("aud", json!(["test-client-id", "other"])),
        ("azp", json!("other")),
        ("iss", json!("https://evil.test")),
        ("hd", Value::Null),
        ("hd", json!("evil.test")),
        ("email", json!("member@evil.test")),
        ("email", Value::Null),
        ("email_verified", json!(false)),
        ("sub", Value::Null),
        ("exp", json!(1)),
    ];
    let before = counts(&a).await;
    for (key, value) in cases {
        let mut b = a.anonymous();
        b.get("/app/session/new").await;
        let q = start(&mut b, "/session/google").await;
        let mut c = claims(&a, &q, "member", "member@smartdata.net");
        c[key] = value;
        answer(&r, c);
        assert_eq!(
            callback(&mut b, &q["state"]).await.location(),
            Some("http://campfire.test/app/session/new"),
            "{key}"
        );
        assert_eq!(counts(&a).await, before, "{key}");
    }
    assert_eq!(actions(&a).await, vec!["session.sign_in.failure"; 13]);
}
#[tokio::test]
async fn google_sessions_denied_missing_token_and_transport_outages_have_exact_notices() {
    let (a, r) = app().await;
    let before = counts(&a).await;
    for (response, keys, message) in [
        (
            Ok((
                400,
                serde_json::to_vec(&json!({"error":"invalid_grant"})).unwrap(),
            )),
            false,
            "Google sign-in failed. Try again or sign in with email and password.",
        ),
        (
            Ok((200, serde_json::to_vec(&json!({"id_token":null})).unwrap())),
            false,
            "Google sign-in failed. Try again or sign in with email and password.",
        ),
        (
            Err(()),
            false,
            "Google sign-in is unavailable right now. Try again or sign in with email and password.",
        ),
        (
            Ok((200, vec![])),
            true,
            "Google sign-in is unavailable right now. Try again or sign in with email and password.",
        ),
    ] {
        let mut b = a.anonymous();
        b.get("/app/session/new").await;
        let q = start(&mut b, "/session/google").await;
        if keys {
            answer(&r, claims(&a, &q, "outage", "outage@smartdata.net"));
            *r.certs.lock().unwrap() = Some(Err(()));
        } else {
            *r.response.lock().unwrap() = response;
        }
        assert_eq!(
            callback(&mut b, &q["state"]).await.location(),
            Some("http://campfire.test/app/session/new")
        );
        assert_eq!(sign_in_flash(&mut b).await, message);
        assert_eq!(counts(&a).await, before);
    }
    let body = r.calls.lock().unwrap()[0].2.clone();
    let form = url::form_urlencoded::parse(&body).collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(form["grant_type"], "authorization_code");
    assert!(!form["code_verifier"].is_empty());
    assert_eq!(actions(&a).await, vec!["session.sign_in.failure"; 2]);
}
#[tokio::test]
async fn google_sessions_cancel_missing_code_expired_and_replaced_flow_do_not_contact_google() {
    let (a, r) = app().await;
    let before = counts(&a).await;
    for cancel in [true, false] {
        let mut b = a.anonymous();
        b.get("/app/session/new").await;
        let q = start(&mut b, "/session/google").await;
        let path = format!(
            "/session/google/callback?state={}{}",
            crate::controllers::presenters::test_support::encode(&q["state"]),
            if cancel { "&error=access_denied" } else { "" }
        );
        assert_eq!(
            b.get(&path).await.location(),
            Some("http://campfire.test/app/session/new")
        );
        assert!(sign_in_flash(&mut b).await.starts_with(if cancel {
            "Google sign-in was cancelled."
        } else {
            "Google sign-in failed."
        }));
    }
    let mut b = a.anonymous();
    b.get("/app/session/new").await;
    let old = start(&mut b, "/session/google").await;
    start(&mut b, "/session/google").await;
    assert_eq!(
        callback(&mut b, &old["state"]).await.location(),
        Some("http://campfire.test/app/session/new")
    );
    let q = start(&mut b, "/session/google").await;
    use campfire_kit::Crypto;
    let crypto = campfire_kit::RailsCrypto::new(a.booted.app.secrets.clone());
    let raw = b
        .cookie_header()
        .split(';')
        .find(|s| s.trim().starts_with("_campfire_session="))
        .unwrap()
        .trim()
        .split_once('=')
        .unwrap()
        .1
        .to_owned();
    let mut value = crypto
        .decrypt_cookie(
            "_campfire_session",
            &rails_compat::cookies::unescape(&raw),
            a.booted.app.clock.now(),
        )
        .unwrap();
    value["google_sign_in_request"]["exp"] = json!(a.booted.app.clock.now().as_second() - 1);
    let encrypted = crypto.encrypt_cookie("_campfire_session", &value, None);
    b.absorb_cookie_header(&format!(
        "_campfire_session={}",
        campfire_kit::cookies::escape(&encrypted)
    ));
    assert_eq!(
        callback(&mut b, &q["state"]).await.location(),
        Some("http://campfire.test/app/session/new")
    );
    assert!(
        sign_in_flash(&mut b)
            .await
            .starts_with("Google sign-in expired.")
    );
    assert_eq!(counts(&a).await, before);
    assert!(r.calls.lock().unwrap().is_empty());
    assert!(actions(&a).await.is_empty());
}
#[tokio::test]
async fn google_sign_in_refuses_folded_collisions_and_matches_ascii_case() {
    use campfire_db::models::google_identity::GoogleIdentity;
    use campfire_db::user::email_addresses::{Confirmation, EmailAddress};
    use campfire_db::{User, UserChanges};

    let (a, recorded) = app().await;
    a.db()
        .write(|tx| {
            let mut user = User::find(tx.conn(), DAVID)?;
            user.update(
                tx,
                UserChanges {
                    email_address: Some(Some("Équipe@smartdata.net".into())),
                    allow_google_email_link: true,
                    ..Default::default()
                },
            )?;
            assert_eq!(
                EmailAddress::confirm(tx, &user, "strasse@smartdata.net")?,
                Confirmation::Added
            );
            Ok(())
        })
        .await
        .unwrap();
    let before = counts(&a).await;
    for email in ["straße@smartdata.net", "équipe@smartdata.net"] {
        let mut browser = a.anonymous();
        let query = start(&mut browser, "/session/google").await;
        answer(&recorded, claims(&a, &query, email, email));

        let reply = callback(&mut browser, &query["state"]).await;
        assert_eq!(reply.status, StatusCode::FOUND, "{}", reply.text());
        assert_eq!(
            reply.location(),
            Some("http://campfire.test/app/session/new")
        );
        assert!(sign_in_flash(&mut browser).await.contains("already in use"));
        assert_eq!(counts(&a).await, before);
    }

    let mut browser = a.anonymous();
    let query = start(&mut browser, "/session/google").await;
    answer(
        &recorded,
        claims(&a, &query, "ascii-address", "STRASSE@smartdata.net"),
    );
    let reply = callback(&mut browser, &query["state"]).await;
    assert_eq!(
        reply.location(),
        Some("http://campfire.test/app/two_factor/challenge")
    );
    let identity = a
        .db()
        .read(|conn| GoogleIdentity::for_user(conn, DAVID))
        .await
        .unwrap()
        .expect("Google links to the existing member");
    assert_eq!(identity.subject, "ascii-address");
    assert_eq!(counts(&a).await.0, before.0);
}

#[tokio::test]
async fn google_sessions_secondary_domains_multi_audience_and_return_path_provision_only_identity()
{
    let (a, r) = app().await;
    a.booted.app.google.install(SignIn::with_client(
        config(&["smartdata.net", "cnbssoftware.com"]),
        r.clone(),
    ));
    let mut b = a.anonymous();
    let path = format!(
        "/rooms/{}",
        crate::controllers::presenters::test_support::ALL_TALK
    );
    assert_eq!(
        b.get(&path).await.location(),
        Some("http://campfire.test/app/session/new")
    );
    b.get("/app/session/new").await;
    let q = start(&mut b, "/session/google").await;
    let mut c = claims(&a, &q, "secondary", "secondary@cnbssoftware.com");
    c["aud"] = json!(["test-client-id", "other"]);
    c["azp"] = json!("test-client-id");
    answer(&r, c);
    let before = counts(&a).await;
    assert_eq!(
        callback(&mut b, &q["state"]).await.location(),
        Some("http://campfire.test/app/r/486777696")
    );
    assert_eq!(counts(&a).await, (before.0 + 1, before.1 + 1, before.2 + 1));
    let user = a
        .db()
        .read(|conn| campfire_db::User::find_by_email_address(conn, "secondary@cnbssoftware.com"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.role, campfire_db::Role::Member);
    assert!(user.password_digest.is_none());
    // Newly provisioned humans must finish mandatory 2FA enrollment before receiving sudo.
    assert!(
        crate::controllers::spa::signed_out_contracts_tests::browser_session(&a, &b)
            .get("sudo_verified_at")
            .is_none()
    );
    let setup = b.get("/api/v1/sudo").await;
    assert_eq!(setup.status, StatusCode::FORBIDDEN);
    assert_eq!(setup.json()["error"]["_tag"], "TwoFactorRequired");
    let id = user.id;
    assert!(
        !a.db()
            .read(move |conn| Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM google_accounts WHERE user_id=?)",
                [id],
                |r| r.get::<_, bool>(0)
            )?))
            .await
            .unwrap()
    );
    b.write(Req::new(Method::DELETE, "/session")).await;
    assert_eq!(
        b.password_sign_in("secondary@cnbssoftware.com", "anything")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn google_sessions_ineligible_users_and_ambiguous_emails_never_create_identity_or_session() {
    use campfire_db::{NewUser, Role, User, UserChanges};
    for kind in [
        "deactivated",
        "retained",
        "banned",
        "bot",
        "agent",
        "ambiguous",
        "taken",
    ] {
        let (a, r) = app().await;
        a.db().write(move|tx| {
            let mut user=User::create(tx,NewUser{name:"Restricted".into(),email_address:Some("restricted@smartdata.net".into()),role:if kind=="bot"{Role::Bot}else{Role::Member},..Default::default()})?;
            user.update(tx,UserChanges{allow_google_email_link:true,..Default::default()})?;
            if matches!(kind,"retained"|"taken") {campfire_db::models::google_identity::GoogleIdentity::link_to_user(tx,json!({"sub":"original","email":"restricted@smartdata.net","hd":"smartdata.net"}).as_object().unwrap(),user.id)?;}
            match kind {
                "deactivated"|"retained"=>user.deactivate(tx)?,"banned"=>user.ban(tx)?,
                "agent"=>{tx.conn().execute("INSERT INTO agents(user_id,owner_id,created_at,updated_at) VALUES(?,?,?,?)",rusqlite::params![user.id,DAVID,tx.now(),tx.now()])?;},
                "ambiguous" => {
                    // Historical primaries could differ only by ASCII case.
                    tx.conn().execute(
                        "INSERT INTO users (name, email_address, created_at, updated_at)
                         VALUES ('Case duplicate', 'Restricted@smartdata.net', ?1, ?1)",
                        [tx.now()],
                    )?;
                }
                _ => {}
            }
            Ok(())
        }).await.unwrap();
        let before = counts(&a).await;
        let mut expected_actions = actions(&a).await;
        expected_actions.push("session.sign_in.failure".into());
        let mut b = a.anonymous();
        b.get("/app/session/new").await;
        let q = start(&mut b, "/session/google").await;
        answer(
            &r,
            claims(
                &a,
                &q,
                if kind == "retained" {
                    "original"
                } else {
                    "attempt"
                },
                "restricted@smartdata.net",
            ),
        );
        assert_eq!(
            callback(&mut b, &q["state"]).await.location(),
            Some("http://campfire.test/app/session/new"),
            "{kind}"
        );
        assert_eq!(counts(&a).await, before, "{kind}");
        let notices = sign_in_flash(&mut b).await;
        assert!(
            notices.contains(match kind {
                "deactivated" | "retained" | "banned" => "This account is no longer active.",
                "ambiguous" | "taken" => "Google sign-in could not pick your account.",
                _ => "Google sign-in failed.",
            }),
            "{kind}"
        );
        assert_eq!(actions(&a).await, expected_actions);
    }
}
#[tokio::test]
async fn google_sessions_malformed_signature_algorithm_and_unknown_key_fail_closed_through_router()
{
    let (a, r) = app().await;
    let before = counts(&a).await;
    for kind in ["malformed", "signature", "algorithm", "unknown-key"] {
        let mut b = a.anonymous();
        b.get("/app/session/new").await;
        let q = start(&mut b, "/session/google").await;
        let good = token(claims(&a, &q, "forged", "forged@smartdata.net"));
        let mut parts = good.split('.').map(str::to_owned).collect::<Vec<_>>();
        let bad = match kind {
            "malformed" => "not-a-jwt".to_string(),
            "signature" => {
                let mut bytes = URL_SAFE_NO_PAD.decode(&parts[2]).unwrap();
                bytes[0] ^= 1;
                parts[2] = URL_SAFE_NO_PAD.encode(bytes);
                parts.join(".")
            }
            "algorithm" => {
                parts[0] = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","kid":"fixture"}"#);
                parts.join(".")
            }
            _ => {
                parts[0] = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","kid":"unknown"}"#);
                parts.join(".")
            }
        };
        // Rails' cold unknown-key case fetches twice; give this attempt a cold cache too.
        if kind == "unknown-key" {
            a.booted
                .app
                .google
                .install(SignIn::with_client(config(&["smartdata.net"]), r.clone()));
        }
        let calls = r.calls.lock().unwrap().len();
        *r.response.lock().unwrap() =
            Ok((200, serde_json::to_vec(&json!({"id_token":bad})).unwrap()));
        assert_eq!(
            callback(&mut b, &q["state"]).await.location(),
            Some("http://campfire.test/app/session/new"),
            "{kind}"
        );
        assert_eq!(counts(&a).await, before);
        if kind == "unknown-key" {
            assert_eq!(
                r.calls.lock().unwrap()[calls..]
                    .iter()
                    .filter(|(_, path, _)| path.ends_with("/certs"))
                    .count(),
                2
            );
        }
    }
    assert_eq!(actions(&a).await, vec!["session.sign_in.failure"; 4]);
}

#[derive(Clone)]
pub(super) struct LogCapture(pub(super) Arc<Mutex<Vec<u8>>>);
impl std::io::Write for LogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn google_sessions_rejection_log_names_reason_without_token_or_authorization_code() {
    let log = Arc::new(Mutex::new(vec![]));
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || LogCapture(writer.clone()))
        .finish();
    // This Tokio test uses the current-thread runtime. Keep capture installed
    // through router setup and all awaits, as the queue log tests do.
    let _capture = tracing::subscriber::set_default(subscriber);
    // tracing-core's single-dispatch shortcut registers a callsite against the
    // registering thread's subscriber. Parallel tests have no local subscriber;
    // retain a second registrar so interest is computed from both live dispatches.
    let _other_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let (a, r) = app().await;
    let mut b = a.anonymous();
    b.get("/app/session/new").await;
    let q = start(&mut b, "/session/google").await;
    let signed = token(claims(&a, &q, "log", "log@evil.test"));
    *r.response.lock().unwrap() = Ok((
        200,
        serde_json::to_vec(&json!({"id_token":signed})).unwrap(),
    ));
    let path = format!(
        "/session/google/callback?state={}&code=secret-auth-code",
        crate::controllers::presenters::test_support::encode(&q["state"])
    );
    assert_eq!(
        b.get(&path).await.location(),
        Some("http://campfire.test/app/session/new")
    );
    let output = String::from_utf8(log.lock().unwrap().clone()).unwrap();
    assert!(
        output.contains("Google sign-in rejected: wrong_domain"),
        "rejection log assertion: {output}"
    );
    assert!(!output.contains(&signed));
    assert!(!output.contains("secret-auth-code"));
}

mod parity_cases;

mod security_cases;

// WS16 owner comparison uses WS14g's real verifier and signing/JWKS fixtures.
mod slack_claim;

mod ui_return;

// --- Attempt-scoped Google confirmations (the SPA's hand-off) ----------------------------------

const ATTEMPT: &str = "attempt-0000000000000001";
const OTHER_ATTEMPT: &str = "attempt-0000000000000002";

/// A frozen clock the test can move, and an app where DAVID has a linked Google identity.
async fn linked_app() -> (TestApp, Arc<Recorded>, Arc<campfire_kit::FrozenClock>) {
    let clock = Arc::new(campfire_kit::FrozenClock::new(
        crate::controllers::presenters::test_support::SEED_NOW
            .parse()
            .unwrap(),
    ));
    let (a, r) = app_with_clock(clock.clone(), &[]).await;
    a.db().write(|tx| {
        tx.conn().execute("INSERT INTO google_identities (user_id,subject,email,created_at,updated_at) VALUES (?, 'david', 'david@smartdata.net', ?, ?)", rusqlite::params![DAVID,tx.now(),tx.now()])?;
        Ok(())
    }).await.unwrap();
    (a, r, clock)
}

fn json_request(method: Method, path: &str, body: Value) -> Req {
    Req::new(method, path)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header("referer", "http://campfire.test/app/admin")
        .body(serde_json::to_vec(&body).unwrap())
}

/// Holds a guarded JSON write at `path` for a fresh confirmation.
async fn hold(b: &mut Browser<'_>, method: Method, path: &str) {
    let held = b.write(json_request(method, path, json!({}))).await;
    assert_eq!(held.status, StatusCode::FORBIDDEN, "{}", held.text());
}

/// Starts a JSON Google confirmation for `attempt`; the authorization request's query.
async fn start_attempt(
    b: &mut Browser<'_>,
    attempt: &str,
) -> std::collections::BTreeMap<String, String> {
    let reply = b
        .write(json_request(
            Method::POST,
            "/api/v1/sudo/google",
            json!({ "attempt": attempt }),
        ))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    url::Url::parse(reply.json()["location"].as_str().unwrap())
        .unwrap()
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Google answers for DAVID and the browser follows the callback back to the SPA.
async fn finish(
    a: &TestApp,
    r: &Recorded,
    b: &mut Browser<'_>,
    q: &std::collections::BTreeMap<String, String>,
) {
    answer(r, claims(a, q, "david", "david@smartdata.net"));
    let reply = callback(b, &q["state"]).await;
    assert_eq!(
        reply.location(),
        Some("http://campfire.test/app/sudo/continue")
    );
}

/// The continuation's answer for `attempt`, less the session it names (see `sudo_session`).
async fn continuation(b: &mut Browser<'_>, attempt: &str) -> Value {
    let reply = b
        .get(&format!("/api/v1/sudo/continue?attempt={attempt}"))
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    without_session(reply.json())
}

/// A sudo reply less the signed-in session it names.
fn without_session(mut reply: Value) -> Value {
    assert!(reply["session"].is_i64(), "no session in {reply}");
    reply.as_object_mut().unwrap().remove("session");
    reply
}

/// The signed-in session a sudo reply names.
fn sudo_session(reply: &Value) -> i64 {
    reply["session"]
        .as_i64()
        .unwrap_or_else(|| panic!("no session in {reply}"))
}

fn named(attempt: &str, path: &str) -> Value {
    json!({"kind":"confirmed","retry":{"method":"POST","path":path,"returnTo":"/app/admin"},"attempt":attempt})
}

#[tokio::test]
async fn sudo_attempt_continuation_names_its_attempt_and_reads_again_until_acknowledged() {
    let (a, r, _) = linked_app().await;
    let mut b = a.sign_in(DAVID).await;
    hold(&mut b, Method::POST, "/api/v1/admin/workspace/join_code").await;
    for bad in ["short", "attempt with spaces 0000", &"x".repeat(65)] {
        let refused = b
            .write(json_request(
                Method::POST,
                "/api/v1/sudo/google",
                json!({ "attempt": bad }),
            ))
            .await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    let q = start_attempt(&mut b, ATTEMPT).await;
    finish(&a, &r, &mut b, &q).await;

    let first = continuation(&mut b, ATTEMPT).await;
    assert_eq!(first, named(ATTEMPT, "/api/v1/admin/workspace/join_code"));
    // A read whose answer was lost is answered the same way again.
    assert_eq!(continuation(&mut b, ATTEMPT).await, first);
    assert_eq!(
        continuation(&mut b, OTHER_ATTEMPT).await,
        json!({"kind":"confirmed","retry":null})
    );
    assert_eq!(continuation(&mut b, ATTEMPT).await, first);

    let acknowledged = b
        .write(json_request(
            Method::DELETE,
            &format!("/api/v1/sudo/continue?attempt={ATTEMPT}"),
            json!({}),
        ))
        .await;
    assert_eq!(
        acknowledged.status,
        StatusCode::NO_CONTENT,
        "{}",
        acknowledged.text()
    );
    assert_eq!(
        continuation(&mut b, ATTEMPT).await,
        json!({"kind":"confirmed","retry":null})
    );
    assert_eq!(actions(&a).await, vec!["sudo.confirm.success"]);
}

#[tokio::test]
async fn sudo_attempt_an_abandoned_attempt_never_takes_a_later_confirmation() {
    let (a, r, _) = linked_app().await;
    let mut b = a.sign_in(DAVID).await;
    // Tab one holds a write and leaves for Google, then never comes back.
    hold(&mut b, Method::POST, "/api/v1/admin/workspace/join_code").await;
    start_attempt(&mut b, ATTEMPT).await;
    // Tab two, same session, holds another and finishes its own Google confirmation.
    hold(&mut b, Method::PATCH, "/api/v1/admin/custom_styles").await;
    let q = start_attempt(&mut b, OTHER_ATTEMPT).await;
    finish(&a, &r, &mut b, &q).await;

    assert_eq!(
        continuation(&mut b, ATTEMPT).await,
        json!({"kind":"confirmed","retry":null})
    );
    assert_eq!(
        continuation(&mut b, OTHER_ATTEMPT).await,
        json!({"kind":"confirmed","retry":{"method":"PATCH","path":"/api/v1/admin/custom_styles","returnTo":"/app/admin"},"attempt":OTHER_ATTEMPT})
    );
}

#[tokio::test]
async fn sudo_attempt_belongs_to_the_session_that_started_it() {
    let (a, r, _) = linked_app().await;
    let mut b = a.sign_in(DAVID).await;
    hold(&mut b, Method::POST, "/api/v1/admin/workspace/join_code").await;
    let q = start_attempt(&mut b, ATTEMPT).await;
    finish(&a, &r, &mut b, &q).await;

    // Another session of the same person, freshly confirmed by password.
    let mut other = a.sign_in(DAVID).await;
    let confirmed = other
        .write(json_request(
            Method::POST,
            "/api/v1/sudo",
            json!({"kind":"password","password":"secret123456"}),
        ))
        .await;
    assert_eq!(confirmed.status, StatusCode::OK, "{}", confirmed.text());
    assert_eq!(
        continuation(&mut other, ATTEMPT).await,
        json!({"kind":"confirmed","retry":null})
    );
    // Its acknowledgement doesn't reach the first session's attempt either.
    other
        .write(json_request(
            Method::DELETE,
            &format!("/api/v1/sudo/continue?attempt={ATTEMPT}"),
            json!({}),
        ))
        .await;
    assert_eq!(
        continuation(&mut b, ATTEMPT).await,
        named(ATTEMPT, "/api/v1/admin/workspace/join_code")
    );
}

#[tokio::test]
async fn sudo_attempt_expires_after_ten_minutes() {
    let (a, r, clock) = linked_app().await;
    let mut b = a.sign_in(DAVID).await;
    hold(&mut b, Method::POST, "/api/v1/admin/workspace/join_code").await;
    let q = start_attempt(&mut b, ATTEMPT).await;
    finish(&a, &r, &mut b, &q).await;

    clock.advance(jiff::SignedDuration::from_mins(9));
    assert_eq!(
        continuation(&mut b, ATTEMPT).await,
        named(ATTEMPT, "/api/v1/admin/workspace/join_code")
    );
    clock.advance(jiff::SignedDuration::from_mins(2));
    // Still a fresh confirmation (15 minutes), but no longer this attempt's.
    assert_eq!(
        continuation(&mut b, ATTEMPT).await,
        json!({"kind":"confirmed","retry":null})
    );
}

#[tokio::test]
async fn sudo_attempt_retained_form_and_unnamed_google_flows_record_no_attempt() {
    let (a, r, _) = linked_app().await;
    let mut b = a.sign_in(DAVID).await;
    b.write(
        Req::new(Method::POST, "/account/bots/394959859/github_connection")
            .header("referer", "http://campfire.test/app/admin"),
    )
    .await;
    // SPA cutover: the retained page's Google form goes to the SPA's sudo page and starts nothing.
    let retained = b.write(Req::new(Method::POST, "/sudo/google")).await;
    assert_eq!(retained.status, StatusCode::SEE_OTHER);
    assert_eq!(
        retained.location(),
        Some("http://campfire.test/app/sudo/new")
    );
    // A Google start that names no attempt ends at the plain continuation.
    let q = start_sudo(&mut b).await;
    finish(&a, &r, &mut b, &q).await;
    assert_eq!(
        continuation(&mut b, ATTEMPT).await,
        json!({"kind":"confirmed","retry":{"method":"POST","path":"/account/bots/394959859/github_connection","returnTo":"/app/admin"}})
    );
    assert_eq!(
        continuation(&mut b, ATTEMPT).await,
        json!({"kind":"confirmed","retry":null})
    );
    let cookies = b.cookie_header();
    assert!(!cookies.is_empty());
    use campfire_kit::Crypto;
    let raw = cookies
        .split("; ")
        .find_map(|p| p.strip_prefix("_campfire_session="))
        .unwrap();
    let session = campfire_kit::RailsCrypto::new(a.booted.app.secrets.clone())
        .decrypt_cookie(
            "_campfire_session",
            &rails_compat::cookies::unescape(raw),
            a.booted.app.clock.now(),
        )
        .unwrap();
    assert!(session.get("sudo_google_attempt").is_none());
}

/// Replaces `b`'s sign-in with a new session of the same person, keeping the rest of its cookie
/// session: the browser signed in again (after the first session was revoked, say).
async fn sign_in_again(a: &TestApp, b: &mut Browser<'_>) {
    let again = a.sign_in(DAVID).await;
    b.absorb_cookie_header(&session_token(&again));
}

/// `b`'s sign-in cookie, as a `Cookie` header pair.
fn session_token(b: &Browser<'_>) -> String {
    b.cookie_header()
        .split("; ")
        .find(|pair| pair.starts_with("session_token="))
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn sudo_attempt_a_google_flow_finished_under_another_session_records_nothing() {
    let (a, r, _) = linked_app().await;
    let mut b = a.sign_in(DAVID).await;
    hold(&mut b, Method::PATCH, "/api/v1/admin/custom_styles").await;
    let q = start_attempt(&mut b, ATTEMPT).await;

    // Same person, same browser, a new session before Google comes back.
    sign_in_again(&a, &mut b).await;
    answer(&r, claims(&a, &q, "david", "david@smartdata.net"));
    let reply = callback(&mut b, &q["state"]).await;
    assert_eq!(
        reply.location(),
        Some("http://campfire.test/app/sudo/continue")
    );

    // The new session isn't confirmed by it, and the attempt is never named.
    let read = b
        .get(&format!("/api/v1/sudo/continue?attempt={ATTEMPT}"))
        .await;
    assert_eq!(read.status, StatusCode::FORBIDDEN, "{}", read.text());
    assert!(read.json().get("attempt").is_none());
}

#[tokio::test]
async fn sudo_attempt_a_record_answers_only_the_session_that_finished_it() {
    let (a, r, _) = linked_app().await;
    let mut b = a.sign_in(DAVID).await;
    hold(&mut b, Method::POST, "/api/v1/admin/workspace/join_code").await;
    let q = start_attempt(&mut b, ATTEMPT).await;
    finish(&a, &r, &mut b, &q).await;
    let first_cookies = b.cookie_header();

    sign_in_again(&a, &mut b).await;
    let confirmed = b
        .write(json_request(
            Method::POST,
            "/api/v1/sudo",
            json!({"kind":"password","password":"secret123456"}),
        ))
        .await;
    assert_eq!(confirmed.status, StatusCode::OK, "{}", confirmed.text());
    let read = continuation(&mut b, ATTEMPT).await;
    assert!(read.get("attempt").is_none(), "{read}");
    // Nor does the other session's acknowledgement remove it.
    b.write(json_request(
        Method::DELETE,
        &format!("/api/v1/sudo/continue?attempt={ATTEMPT}"),
        json!({}),
    ))
    .await;
    b.absorb_cookie_header(&first_cookies);
    assert_eq!(
        continuation(&mut b, ATTEMPT).await,
        named(ATTEMPT, "/api/v1/admin/workspace/join_code")
    );
}

#[tokio::test]
async fn sudo_attempt_replies_name_the_signed_in_session() {
    let (a, r, _) = linked_app().await;
    let mut b = a.sign_in(DAVID).await;
    hold(&mut b, Method::POST, "/api/v1/admin/workspace/join_code").await;
    let started = b
        .write(json_request(
            Method::POST,
            "/api/v1/sudo/google",
            json!({ "attempt": ATTEMPT }),
        ))
        .await
        .json();
    let session = sudo_session(&started);
    let q: std::collections::BTreeMap<String, String> =
        url::Url::parse(started["location"].as_str().unwrap())
            .unwrap()
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
    finish(&a, &r, &mut b, &q).await;
    let read = b
        .get(&format!("/api/v1/sudo/continue?attempt={ATTEMPT}"))
        .await
        .json();
    assert_eq!(sudo_session(&read), session);

    // Signed in again: the page can tell its hand-off came from another session.
    sign_in_again(&a, &mut b).await;
    let again = b
        .get(&format!("/api/v1/sudo/continue?attempt={ATTEMPT}"))
        .await
        .json();
    assert_ne!(sudo_session(&again), session);
    assert!(again.get("attempt").is_none(), "{again}");
}

#[tokio::test]
async fn transfer_sign_in_never_grants_post_login_sudo() {
    let (a, _r) = app().await;
    // Transfer link on a remembered device must NOT mint sudo without a fresh factor.
    let mut b = a.anonymous();
    assert_eq!(
        b.password_sign_in("david@37signals.com", "secret123456")
            .await
            .json()["kind"],
        "secondFactorRequired"
    );
    let encryption = a.booted.app.ar_encryption.clone();
    let now_secs = a.booted.app.clock.now().as_second();
    let code = a
        .db()
        .read(move |conn| {
            let factor = campfire_db::TwoFactorCredential::for_user(conn, DAVID)?.unwrap();
            let secret = factor.secret(&encryption)?;
            Ok(rails_compat::totp::at(&secret, now_secs).unwrap())
        })
        .await
        .unwrap();
    let verified = b
        .write(
            Req::new(Method::POST, "/api/v1/two_factor/challenge")
                .header("x-forwarded-proto", "https")
                .json_body(&json!({"code": code, "rememberDevice": true})),
        )
        .await;
    assert_eq!(verified.status, StatusCode::OK, "{}", verified.text());
    assert!(b.cookie_header().contains("two_factor_remember="));
    let account = b.get("/api/v1/settings/account").await;
    assert_eq!(account.status, StatusCode::OK, "{}", account.text());
    let transfer_url = account.json()["transferUrl"].as_str().unwrap().to_owned();
    let transfer_id = transfer_url.rsplit('/').next().unwrap().to_owned();

    // Redeem the transfer link directly on the remembered device (without a fresh factor).
    let transferred = b
        .write(Req::new(
            Method::PUT,
            &format!("/api/v1/session/transfers/{transfer_id}"),
        ))
        .await;
    assert_eq!(transferred.status, StatusCode::OK, "{}", transferred.text());
    assert_eq!(transferred.json()["kind"], "signedIn");
    assert!(
        crate::controllers::spa::signed_out_contracts_tests::browser_session(&a, &b)
            .get("sudo_verified_at")
            .is_none(),
        "transfer sign-in must not mint sudo_verified_at"
    );
    let gated = b
        .write(
            Req::new(Method::POST, "/api/v1/admin/workspace/join_code")
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(gated.status, StatusCode::FORBIDDEN, "{}", gated.text());
    assert_eq!(gated.json()["error"]["_tag"], "SudoRequired");
}
