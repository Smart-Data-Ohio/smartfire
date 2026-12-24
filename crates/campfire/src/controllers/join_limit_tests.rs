//! The join link's limits: tries at its code, and the size of the avatar sent with the form.
use crate::controllers::presenters::test_support::{Req, SEED_NOW, TestApp};
use axum::http::{Method, StatusCode};
use jiff::SignedDuration;
use serde_json::json;
use std::sync::Arc;

const PASSWORD: &str = "secret123456";

async fn app() -> (TestApp, Arc<campfire_kit::FrozenClock>) {
    let clock = Arc::new(campfire_kit::FrozenClock::new(SEED_NOW.parse().unwrap()));
    let app = TestApp::boot_with_clock(clock.clone())
        .await
        .expect("restored default seed");
    (app, clock)
}

fn from(req: Req, address: usize) -> Req {
    req.header("x-forwarded-for", &format!("198.51.100.{address}"))
}

async fn join_code(a: &TestApp) -> String {
    a.db()
        .read(|conn| Ok(campfire_db::Account::first(conn)?.unwrap().join_code))
        .await
        .unwrap()
}

fn join_page(code: &str, address: usize) -> Req {
    from(
        Req::new(Method::GET, &format!("/api/v1/join/{code}")).header("accept", "application/json"),
        address,
    )
}

/// The page, its data and the form all check the code, and all count.
#[tokio::test]
async fn wrong_join_codes_are_limited_per_address() {
    let (a, clock) = app().await;
    let code = join_code(&a).await;
    let form =
        json!({"name": "New person", "emailAddress": "new@example.com", "password": PASSWORD});
    let mut visitor = a.anonymous();
    for attempt in 0..40 {
        let wrong = match attempt % 3 {
            0 => join_page("wrong", 1),
            1 => from(Req::new(Method::GET, "/app/join/wrong"), 1),
            _ => from(
                Req::new(Method::POST, "/api/v1/join/wrong").json_body(&form),
                1,
            ),
        };
        let reply = visitor.write(wrong).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{attempt}");
    }
    let limited = visitor.send(join_page(&code, 1)).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        limited.text().contains("Too many tries"),
        "{}",
        limited.text()
    );
    let submit = from(
        Req::new(Method::POST, &format!("/api/v1/join/{code}")).json_body(&form),
        1,
    );
    assert_eq!(
        visitor.write(submit).await.status,
        StatusCode::TOO_MANY_REQUESTS
    );
    let page = visitor
        .send(from(Req::new(Method::GET, &format!("/app/join/{code}")), 1))
        .await;
    assert_eq!(page.status, StatusCode::TOO_MANY_REQUESTS);

    let elsewhere = visitor.send(join_page(&code, 2)).await;
    assert_eq!(elsewhere.status, StatusCode::OK, "{}", elsewhere.text());
    clock.advance(SignedDuration::from_mins(16));
    let later = visitor.send(join_page(&code, 1)).await;
    assert_eq!(later.status, StatusCode::OK, "{}", later.text());
}

async fn limit_rows(a: &TestApp) -> Vec<(Option<i64>, String, String)> {
    a.db()
        .read(|conn| {
            let sql = "SELECT actor_id, ip_address, details FROM audit_logs WHERE action='account.join_code.limit'";
            let mut rows = conn.prepare(sql)?;
            let rows = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
        .unwrap()
}

/// Many addresses together run out of wrong codes. The generated link still opens, an
/// administrator sees it in the audit log, and the custom link works again after the window.
#[tokio::test]
async fn wrong_join_codes_are_limited_for_the_workspace() {
    let (a, clock) = app().await;
    let code = join_code(&a).await;
    a.db()
        .write(|tx| {
            let sql = "UPDATE accounts SET settings = ?";
            tx.conn().execute(sql, [r#"{"vanity_slug":"our-team"}"#])?;
            Ok(())
        })
        .await
        .unwrap();
    let mut visitor = a.anonymous();
    for attempt in 0..1000 {
        if attempt == 999 {
            let custom = visitor.send(join_page("our-team", 200)).await;
            assert_eq!(custom.status, StatusCode::OK, "{}", custom.text());
            assert!(limit_rows(&a).await.is_empty());
        }
        let reply = visitor.send(join_page("wrong", 1 + attempt / 40)).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{attempt}");
    }

    // A right custom code and a wrong one get the same answer.
    for custom in ["our-team", "wrong"] {
        let reply = visitor.send(join_page(custom, 201)).await;
        assert_eq!(reply.status, StatusCode::TOO_MANY_REQUESTS, "{custom}");
    }
    let generated = visitor.send(join_page(&code, 201)).await;
    assert_eq!(generated.status, StatusCode::OK, "{}", generated.text());
    let last = "198.51.100.25".to_string();
    let details = r#"{"wrong_codes":1000}"#.to_string();
    assert_eq!(limit_rows(&a).await, [(None, last, details)]);

    clock.advance(SignedDuration::from_mins(16));
    let later = visitor.send(join_page("our-team", 201)).await;
    assert_eq!(later.status, StatusCode::OK, "{}", later.text());
}

/// A form too large for the default body limit has its code checked before it's read.
#[tokio::test]
async fn oversized_forms_count_as_tries_at_the_code() {
    let (a, _) = app().await;
    let code = join_code(&a).await;
    let avatar = vec![b'a'; campfire_kit::body::DEFAULT_BODY_LIMIT + 1];
    let mut visitor = a.anonymous();
    let mut join = async |code: &str| {
        let form = Req::new(Method::POST, &format!("/api/v1/join/{code}"))
            .header("accept", "application/json")
            .multipart(&[], ("avatar", "avatar.txt", "text/plain", &avatar));
        visitor.write(from(form, 1)).await.status
    };
    assert_ne!(join(&code).await, StatusCode::PAYLOAD_TOO_LARGE);
    for attempt in 0..40 {
        assert_eq!(
            join("wrong").await,
            StatusCode::PAYLOAD_TOO_LARGE,
            "{attempt}"
        );
    }
    // Out of tries, the right code looks like a wrong one.
    assert_eq!(join(&code).await, StatusCode::PAYLOAD_TOO_LARGE);
    let page = a.anonymous().send(join_page(&code, 1)).await;
    assert_eq!(page.status, StatusCode::TOO_MANY_REQUESTS);
}

/// A whole team can join from one office, each opening the link and sending the form.
#[tokio::test]
async fn a_team_joins_from_one_address() {
    let (a, _) = app().await;
    let code = join_code(&a).await;
    let mut visitor = a.anonymous();
    for request in 0..300 {
        let reply = visitor.send(join_page(&code, 1)).await;
        assert_eq!(reply.status, StatusCode::OK, "{request}");
    }
}

#[tokio::test]
async fn a_joining_members_avatar_follows_the_upload_limit() {
    let (a, _) = app().await;
    let code = join_code(&a).await;
    a.db()
        .write(|tx| {
            tx.conn().execute(
                "UPDATE accounts SET settings = ?",
                [r#"{"upload_limit_bytes":1024}"#],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    for (size, status) in [
        (1025, StatusCode::PAYLOAD_TOO_LARGE),
        (1024, StatusCode::OK),
    ] {
        let form = Req::new(Method::POST, &format!("/api/v1/join/{code}"))
            .header("accept", "application/json")
            .multipart(
                &[
                    ("name", "New person"),
                    ("emailAddress", "new@example.com"),
                    ("password", PASSWORD),
                ],
                ("avatar", "avatar.txt", "text/plain", &vec![b'a'; size]),
            );
        let reply = a.anonymous().write(form).await;
        assert_eq!(reply.status, status, "{size}: {}", reply.text());
        let joined = a
            .db()
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM users WHERE email_address='new@example.com'",
                    [],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(joined == 1, status == StatusCode::OK);
    }
}
