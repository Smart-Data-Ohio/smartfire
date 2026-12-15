use crate::controllers::presenters::test_support::{DAVID, Req, SEED_NOW, TestApp};
use axum::http::Method;
use campfire_db::Timestamp;

#[tokio::test]
async fn tour_touch_matches_rails_and_refreshes_on_repeated_completion() {
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };
    #[derive(Debug)]
    struct Clock(AtomicI64);
    impl campfire_kit::Clock for Clock {
        fn now(&self) -> jiff::Timestamp {
            jiff::Timestamp::from_second(self.0.load(Ordering::SeqCst)).unwrap()
        }
    }
    let now: jiff::Timestamp = SEED_NOW.parse().unwrap();
    let clock = Arc::new(Clock(AtomicI64::new(now.as_second())));
    let Some(app) = TestApp::boot_seed_with_env("default", clock.clone(), &[]).await else {
        return;
    };
    app.db().write(|tx| { tx.conn().execute("UPDATE users SET tour_completed_at=NULL,updated_at='2026-03-02 15:00:00',theme='invalid' WHERE id=?", [DAVID])?; Ok(()) }).await.unwrap();
    let mut browser = app.david();
    let vectors: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../vectors/users_preferences.json"
    ))
    .unwrap();
    for offset in [0, 3600] {
        clock.0.store(now.as_second() + offset, Ordering::SeqCst);
        let response = browser
            .write(Req::new(Method::PATCH, "/users/me/tour"))
            .await;
        assert_eq!(
            response.status.as_u16(),
            vectors["tour"]["status"].as_u64().unwrap() as u16
        );
        assert!(response.body.is_empty());
        let timestamps: (Timestamp, Timestamp) = app
            .db()
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT tour_completed_at,updated_at FROM users WHERE id=?",
                    [DAVID],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?)
            })
            .await
            .unwrap();
        let expected = now + jiff::SignedDuration::from_secs(offset);
        assert_eq!(timestamps.0.jiff(), expected);
        assert_eq!(timestamps.1.jiff(), expected);
    }
}
