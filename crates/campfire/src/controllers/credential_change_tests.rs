//! What a new password needs, what it and the other ways of signing a member out take with them,
//! what a removed member stops getting, and the limit on guessing a password.
use super::password_reset_tests::{app_with_smtp, start_mail_runner};
use crate::controllers::presenters::test_support::{
    ALL_TALK, Browser, DAVID, KEVIN, Reply, Req, SEED_NOW, TestApp, encode,
};
use axum::http::{Method, StatusCode};
use campfire_db::models::audit_log::Context;
use campfire_db::{PasswordDigest, PushSubscription, Session, Tx, User};
use campfire_runtime::authentication::{self, CurrentBrowser};
use jiff::SignedDuration;
use serde_json::{Value, json};
use std::sync::Arc;

/// The seed's deactivated member and its banned one.
const RITA: i64 = 773523954;
const MALLORY: i64 = 773523955;
const PASSWORD: &str = "secret123456";
const NEW_PASSWORD: &str = "a brand new passphrase";
const OWN_PUSH: &str = "https://push.example.com/this-browser";
const OTHER_PUSH: &str = "https://push.example.com/another-browser";
const PROFILE: &str = "/api/v1/settings/profile";

async fn app() -> (TestApp, Arc<campfire_kit::FrozenClock>) {
    let clock = Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let app = TestApp::boot_with_clock(clock.clone())
        .await
        .expect("restored default seed");
    (app, clock)
}

fn profile(body: Value) -> Req {
    Req::new(Method::PATCH, PROFILE).json_body(&body)
}

fn from(req: Req, address: usize) -> Req {
    req.header("x-forwarded-for", &format!("198.51.100.{address}"))
}

fn sudo_guess(password: &str) -> Req {
    Req::new(Method::POST, "/api/v1/sudo")
        .json_body(&json!({"kind": "password", "password": password}))
}

async fn digest(a: &TestApp, user_id: i64) -> Option<String> {
    a.db()
        .read(move |conn| Ok(User::find(conn, user_id)?.password_digest))
        .await
        .unwrap()
}

fn assert_sudo_required(reply: &Reply) {
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
    assert_eq!(reply.json()["error"]["_tag"], "SudoRequired");
}

fn subscribe(tx: &mut Tx<'_>, user_id: i64, endpoint: &str) -> campfire_db::Result<i64> {
    Ok(tx.conn().query_row(
        "INSERT INTO push_subscriptions(user_id,endpoint,p256dh_key,auth_key,created_at,updated_at)
         VALUES (?1,?2,'key','auth',?3,?3) RETURNING id",
        rusqlite::params![user_id, endpoint, tx.now()],
        |row| row.get(0),
    )?)
}

/// The endpoints stored for a member, active or not.
async fn endpoints(a: &TestApp, user_id: i64) -> Vec<String> {
    a.db()
        .read(move |conn| {
            Ok(conn
                .prepare("SELECT endpoint FROM push_subscriptions WHERE user_id=? ORDER BY id")?
                .query_map([user_id], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap()
}

async fn session_ids(a: &TestApp, user_id: i64) -> Vec<i64> {
    a.db()
        .read(move |conn| {
            Ok(Session::for_user(conn, user_id)?
                .into_iter()
                .map(|session| session.id)
                .collect())
        })
        .await
        .unwrap()
}

/// No sessions or subscriptions from the seed, so that a test counts only its own.
async fn clear_devices(a: &TestApp, user_id: i64) {
    a.db()
        .write(move |tx| {
            for session in Session::for_user(tx.conn(), user_id)? {
                session.destroy(tx)?;
            }
            PushSubscription::destroy_for_user(tx, user_id, None)?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn end_every_session(a: &TestApp, user_id: i64) {
    a.db()
        .write(move |tx| {
            let user = User::find(tx.conn(), user_id)?;
            authentication::revoke_other_sessions(
                tx,
                &user,
                CurrentBrowser::default(),
                &Default::default(),
            )
        })
        .await
        .unwrap();
}

async fn follow_link(a: &TestApp, token: &str) -> Reply {
    a.anonymous()
        .write(
            Req::new(Method::PUT, &format!("/api/v1/session/transfers/{token}"))
                .json_body(&json!({})),
        )
        .await
}

#[tokio::test]
async fn a_new_password_needs_the_current_one_or_a_fresh_confirmation() {
    let (a, _) = app().await;
    let before = digest(&a, DAVID).await;
    let mut david = a.sign_in(DAVID).await;

    let refused = david
        .write(profile(json!({"password": NEW_PASSWORD})))
        .await;
    assert_sudo_required(&refused);
    let wrong = david
        .write(profile(
            json!({"password": NEW_PASSWORD, "currentPassword": "not this"}),
        ))
        .await;
    assert_eq!(wrong.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        wrong.json()["error"]["fields"]["currentPassword"],
        json!(["is incorrect"]),
        "{}",
        wrong.text()
    );
    assert_eq!(digest(&a, DAVID).await, before);

    let saved = david
        .write(profile(
            json!({"password": NEW_PASSWORD, "currentPassword": PASSWORD}),
        ))
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    let changed = digest(&a, DAVID).await;
    assert_ne!(changed, before);

    let confirmed = david.confirm_sudo(NEW_PASSWORD).await;
    assert_eq!(confirmed.status, StatusCode::OK, "{}", confirmed.text());
    let saved = david.write(profile(json!({"password": PASSWORD}))).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    assert_ne!(digest(&a, DAVID).await, changed);

    // Everything else on the form still saves without either.
    let mut again = a.sign_in(DAVID).await;
    let bio = again.write(profile(json!({"bio": "Still here"}))).await;
    assert_eq!(bio.status, StatusCode::OK, "{}", bio.text());
}

/// Somebody who has no password confirms another way, then sets their first one.
#[tokio::test]
async fn a_member_without_a_password_confirms_another_way() {
    let (a, _) = app().await;
    a.db()
        .write(|tx| {
            tx.conn()
                .execute("UPDATE users SET password_digest=NULL WHERE id=?", [DAVID])?;
            Ok(())
        })
        .await
        .unwrap();
    let mut david = a.sign_in(DAVID).await;
    for change in [
        json!({"password": NEW_PASSWORD}),
        json!({"password": NEW_PASSWORD, "currentPassword": "anything"}),
        json!({"emailAddress": "elsewhere@example.com"}),
    ] {
        assert_sudo_required(&david.write(profile(change)).await);
    }
    assert_eq!(digest(&a, DAVID).await, None);

    david.grant_sudo().await;
    let saved = david
        .write(profile(json!({"password": NEW_PASSWORD})))
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    assert!(digest(&a, DAVID).await.is_some());
}

/// The confirmation prompt and the profile form check the same password, so they share a limit,
/// wherever the requests come from. Signing in keeps working.
#[tokio::test]
async fn password_checks_are_limited_per_account() {
    for prompt in [true, false] {
        let (a, clock) = app().await;
        let mut david = a.sign_in(DAVID).await;
        for attempt in 0..10 {
            let guess = if prompt {
                sudo_guess("not this")
            } else {
                profile(json!({"password": NEW_PASSWORD, "currentPassword": "not this"}))
            };
            let reply = david.write(from(guess, attempt)).await;
            assert_ne!(
                reply.status,
                StatusCode::TOO_MANY_REQUESTS,
                "{attempt}: {}",
                reply.text()
            );
        }
        // The right password no longer helps, in another session of the account either.
        let mut elsewhere = a.sign_in(DAVID).await;
        for (address, browser) in [(20, &mut david), (21, &mut elsewhere)] {
            let sudo = browser.write(from(sudo_guess(PASSWORD), address)).await;
            assert_eq!(
                sudo.status,
                StatusCode::TOO_MANY_REQUESTS,
                "{}",
                sudo.text()
            );
            let change = json!({"password": NEW_PASSWORD, "currentPassword": PASSWORD});
            let saved = browser.write(from(profile(change), address)).await;
            assert_eq!(
                saved.status,
                StatusCode::TOO_MANY_REQUESTS,
                "{}",
                saved.text()
            );
        }
        let mut kevin = a.sign_in(KEVIN).await;
        let other = kevin.write(from(sudo_guess(PASSWORD), 22)).await;
        assert_eq!(other.status, StatusCode::OK, "{}", other.text());
        let signed_in = a
            .anonymous()
            .password_sign_in("david@37signals.com", PASSWORD)
            .await;
        assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.text());

        clock.advance(SignedDuration::from_mins(16));
        let sudo = elsewhere.write(from(sudo_guess(PASSWORD), 23)).await;
        assert_eq!(sudo.status, StatusCode::OK, "{}", sudo.text());
    }
}

/// Every way to end a member's sessions ends their push subscriptions and open sign-in links too.
#[tokio::test]
async fn signing_devices_out_ends_their_subscriptions_and_links() {
    for way in [
        "password",
        "password reset",
        "revoke others",
        "revoke one",
        "two-step reset",
        "ban",
        "deactivate",
    ] {
        let (a, _) = app().await;
        clear_devices(&a, DAVID).await;
        let mut current = a.sign_in(DAVID).await;
        let own = session_ids(&a, DAVID).await;
        a.sign_in(DAVID).await;
        let other = session_ids(&a, DAVID).await[1];
        a.db()
            .write(|tx| {
                subscribe(tx, DAVID, OWN_PUSH)?;
                subscribe(tx, DAVID, OTHER_PUSH)
            })
            .await
            .unwrap();
        let link = a.sign_in_link(DAVID, a.db().env().now()).await;
        let named = format!("push_subscription_endpoint={}", encode(OWN_PUSH));
        let mut request = async |method: Method, path: String, body: Value| {
            let reply = current
                .write(Req::new(method, &path).json_body(&body))
                .await;
            assert_eq!(reply.status, StatusCode::OK, "{way}: {}", reply.text());
        };
        let keeps_current = match way {
            "password" => {
                let change = json!({"password": NEW_PASSWORD, "currentPassword": PASSWORD});
                request(Method::PATCH, format!("{PROFILE}?{named}"), change).await;
                true
            }
            "revoke others" => {
                let path = format!("/api/v1/settings/sessions/revoke_others?{named}");
                request(Method::POST, path, json!({})).await;
                true
            }
            "revoke one" => {
                let path = format!("/api/v1/settings/sessions/{other}?{named}");
                request(Method::DELETE, path, json!({})).await;
                true
            }
            _ => {
                a.db()
                    .write(move |tx| {
                        let mut user = User::find(tx.conn(), DAVID)?;
                        let context = Context::default();
                        // A ban also bans the addresses of the member's sessions: a public one.
                        tx.conn().execute(
                            "UPDATE sessions SET ip_address='203.0.113.9' WHERE user_id=?",
                            [DAVID],
                        )?;
                        match way {
                            "password reset" => {
                                let digest = PasswordDigest::create(NEW_PASSWORD, 4)?;
                                authentication::reset_password(tx, &mut user, digest, &context)
                            }
                            "two-step reset" => {
                                authentication::reset_two_factor(tx, &user, &context)
                            }
                            // Active again, so only the link itself can refuse.
                            "ban" => {
                                authentication::set_user_banned(tx, &mut user, true, &context)?;
                                authentication::set_user_banned(tx, &mut user, false, &context)
                            }
                            _ => {
                                authentication::deactivate_user(tx, &mut user, &context)?;
                                tx.conn()
                                    .execute("UPDATE users SET status=0 WHERE id=?", [DAVID])?;
                                Ok(())
                            }
                        }
                    })
                    .await
                    .unwrap();
                false
            }
        };
        if keeps_current {
            assert_eq!(session_ids(&a, DAVID).await, own, "{way}");
            assert_eq!(endpoints(&a, DAVID).await, [OWN_PUSH], "{way}");
            let page = current.get("/api/v1/settings/sessions").await;
            assert_eq!(page.status, StatusCode::OK, "{way}: {}", page.text());
        } else {
            assert!(session_ids(&a, DAVID).await.is_empty(), "{way}");
            assert!(endpoints(&a, DAVID).await.is_empty(), "{way}");
        }
        let followed = follow_link(&a, &link).await;
        assert_ne!(
            followed.status,
            StatusCode::OK,
            "{way}: {}",
            followed.text()
        );
    }
}

/// A subscription doesn't name its session, so ending one session takes those made while it was
/// in use, and leaves the ones made before it.
#[tokio::test]
async fn revoking_one_session_keeps_older_subscriptions() {
    let (a, clock) = app().await;
    clear_devices(&a, DAVID).await;
    a.db()
        .write(|tx| subscribe(tx, DAVID, OWN_PUSH))
        .await
        .unwrap();
    clock.advance(SignedDuration::from_hours(1));
    let mut current = a.sign_in(DAVID).await;
    let own = session_ids(&a, DAVID).await;
    a.sign_in(DAVID).await;
    let other = session_ids(&a, DAVID).await[1];
    a.db()
        .write(|tx| subscribe(tx, DAVID, OTHER_PUSH))
        .await
        .unwrap();
    let reply = current
        .write(
            Req::new(
                Method::DELETE,
                &format!("/api/v1/settings/sessions/{other}"),
            )
            .json_body(&json!({})),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(session_ids(&a, DAVID).await, own);
    assert_eq!(endpoints(&a, DAVID).await, [OWN_PUSH]);
}

/// A link followed as far as its second step stops there once the member signs their devices out.
#[tokio::test]
async fn a_sign_in_waiting_for_its_second_step_ends_with_its_link() {
    let (a, _) = app().await;
    let link = a.sign_in_link(DAVID, a.db().env().now()).await;
    let path = format!("/api/v1/session/transfers/{link}");
    let mut waiting = a.anonymous();
    let followed = waiting
        .write(Req::new(Method::PUT, &path).json_body(&json!({})))
        .await;
    assert_eq!(
        followed.json()["kind"],
        "secondFactorRequired",
        "{}",
        followed.text()
    );
    let challenge = async |browser: &mut Browser<'_>| {
        browser
            .send(
                Req::new(Method::GET, "/api/v1/two_factor/challenge")
                    .header("accept", "application/json"),
            )
            .await
            .text()
    };
    let before = challenge(&mut waiting).await;
    assert!(!before.contains("/app/session/new"), "{before}");
    end_every_session(&a, DAVID).await;
    let after = challenge(&mut waiting).await;
    assert!(after.contains("/app/session/new"), "{after}");
}

/// A link request authorized just before its session ended gets no link.
#[tokio::test]
async fn an_ended_session_gets_no_sign_in_link() {
    let (a, _) = app().await;
    let mut browser = a.sign_in(DAVID).await;
    let hold = campfire_api::test_hooks::hold_before_sign_in_link(a.db().path(), DAVID);
    let (reply, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(browser.get("/api/v1/settings/account"), async {
            hold.reached.wait().await;
            end_every_session(&a, DAVID).await;
            hold.release.wait().await;
        })
    })
    .await
    .expect("the request reached its link");
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.text());
}

/// Subscriptions stored before removal ended them are never sent to, whichever way they're found.
#[tokio::test]
async fn removed_members_get_no_notifications() {
    let (a, _) = app().await;
    for user_id in [RITA, MALLORY] {
        let id = a
            .db()
            .write(move |tx| {
                tx.conn().execute(
                    "INSERT INTO memberships(user_id,room_id,involvement,created_at,updated_at)
                     VALUES (?1,?2,'everything',?3,?3) ON CONFLICT DO UPDATE SET involvement='everything'",
                    rusqlite::params![user_id, ALL_TALK, tx.now()],
                )?;
                subscribe(tx, user_id, OTHER_PUSH)
            })
            .await
            .unwrap();
        for active in [false, true] {
            let now = a.db().env().now();
            let found = a
                .db()
                .write(move |tx| {
                    if active {
                        tx.conn()
                            .execute("UPDATE users SET status=0 WHERE id=?", [user_id])?;
                    }
                    let conn = tx.conn();
                    let count = |found: Vec<PushSubscription>| {
                        found.iter().filter(|found| found.id == id).count()
                    };
                    let involved = PushSubscription::for_users_involved_in_everything(
                        conn, ALL_TALK, DAVID, now,
                    )?;
                    conn.execute(
                        "UPDATE memberships SET involvement='mentions' WHERE user_id=? AND room_id=?",
                        [user_id, ALL_TALK],
                    )?;
                    let mentioned = PushSubscription::for_mentioned_users(
                        conn,
                        ALL_TALK,
                        DAVID,
                        &[user_id],
                        now,
                    )?;
                    conn.execute(
                        "UPDATE memberships SET involvement='everything' WHERE user_id=? AND room_id=?",
                        [user_id, ALL_TALK],
                    )?;
                    Ok([
                        count(PushSubscription::for_user(conn, user_id)?),
                        count(PushSubscription::for_users(conn, &[user_id])?),
                        count(PushSubscription::for_ids(conn, &[id])?),
                        count(involved),
                        count(mentioned),
                    ])
                })
                .await
                .unwrap();
            assert_eq!(
                found,
                [usize::from(active); 5],
                "{user_id} active: {active}"
            );
        }
    }
}

/// Mail queued before somebody was removed is discarded.
#[tokio::test]
async fn removed_members_get_no_account_mail() {
    use campfire_jobs::{Job, JobRequest};
    use campfire_mail::jobs::{DeliveryJob, Notification};
    use std::time::Duration;

    let (a, _, mut received, smtp) = app_with_smtp().await;
    let runner = start_mail_runner(&a);
    let queue = a.booted.app.jobs.queue.clone();
    // Delivered in order on one worker: the last, to an active member, is the only one to arrive.
    a.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE users SET email_address='removed-'||id||'@example.com' WHERE id IN (?,?)",
                [RITA, MALLORY],
            )?;
            for user_id in [RITA, MALLORY, DAVID] {
                for notification in [
                    Notification::Lockout { user_id },
                    Notification::OAuthRefreshReuse { user_id },
                ] {
                    queue.enqueue(tx, &JobRequest::new(&DeliveryJob { notification }))?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
    a.booted.app.jobs.queue.wake(DeliveryJob::CLASS);
    for _ in 0..2 {
        let mail = tokio::time::timeout(Duration::from_secs(20), received.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(mail.contains("david@37signals.com"), "{mail}");
    }
    assert!(received.try_recv().is_err());
    runner.shutdown(Duration::from_secs(1)).await;
    smtp.abort();
}

#[tokio::test]
async fn a_ban_ends_the_members_stream() {
    let (a, _) = app().await;
    let open = a
        .db()
        .write(|tx| {
            tx.conn().execute(
                "INSERT INTO streams(user_id,room_id,membership_id,quality,started_at,created_at,updated_at)
                 SELECT user_id,room_id,id,'720p15',?2,?2,?2 FROM memberships WHERE user_id=?1 LIMIT 1",
                rusqlite::params![KEVIN, tx.now()],
            )?;
            tx.conn().execute(
                "UPDATE sessions SET ip_address='203.0.113.9' WHERE user_id=?",
                [KEVIN],
            )?;
            User::find(tx.conn(), KEVIN)?.ban_with_audit(tx, &Context::default())?;
            Ok(tx.conn().query_row(
                "SELECT COUNT(*) FILTER (WHERE ended_at IS NULL), COUNT(*) FROM streams WHERE user_id=?",
                [KEVIN],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(open, (0, 1));
}

/// An account that nobody can confirm, with no password, authenticator or linked Google account,
/// can still set its first password.
#[tokio::test]
async fn an_account_with_nothing_to_confirm_with_sets_a_password() {
    let (a, _) = app().await;
    a.db()
        .write(|tx| {
            User::find(tx.conn(), KEVIN)?.reset_two_factor(tx)?;
            tx.conn()
                .execute("UPDATE users SET password_digest=NULL WHERE id=?", [KEVIN])?;
            tx.conn()
                .execute("DELETE FROM google_identities WHERE user_id=?", [KEVIN])?;
            Ok(())
        })
        .await
        .unwrap();
    let mut kevin = a.sign_in(KEVIN).await;
    let saved = kevin
        .write(profile(json!({"password": NEW_PASSWORD})))
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    assert!(digest(&a, KEVIN).await.is_some());
}
