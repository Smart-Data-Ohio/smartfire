use super::*;
use crate::controllers::presenters::test_support::{DAVID, DIRECT_DAVID_JASON, JASON, TestApp};
use campfire_db::models::huddle_grant::HuddleGrant;
use campfire_db::models::huddle_invitations::RingRequest;
use campfire_db::{Job, Membership, Session};
use campfire_jobs::Execution;

#[tokio::test]
async fn reviewer_r3_real_handler_keeps_pending_ring_after_deduped_reissue() {
    for suppressed in [false, true] {
        let clock = std::sync::Arc::new(campfire_kit::clock::FrozenClock::new(
            "2026-01-01T12:00:00Z".parse().unwrap(),
        ));
        let test =
            TestApp::boot_with_huddle_and_clock(crate::huddle::Config::default(), clock.clone())
                .await
                .expect("parity seed required");
        test.booted
            .jobs
            .shutdown(std::time::Duration::from_secs(2))
            .await;
        let app = test.booted.app.clone();
        let grant=app.db.write(move |tx| {
            if suppressed { tx.conn().execute(r#"UPDATE users SET inbox_preferences='{"huddle_invitations":false}' WHERE id=?"#, [JASON])?; }
            let session=Session::start(tx,DAVID,None,None)?;
            let member=Membership::find_by_room_and_user(tx.conn(),DIRECT_DAVID_JASON,DAVID)?.unwrap();
            HuddleGrant::issue(tx,session.id,member.id,member.room_id,&campfire_db::models::room_delete::HuddleConfig {api_secret:Some("review-fixture-value".into()),admin_configured:false})
        }).await.unwrap();
        app.db.write(|tx| {tx.conn().execute("UPDATE background_jobs SET arguments=json_remove(arguments,'$.delivered') WHERE job_class='Notifications::HuddleRingJob'", [])?; Ok(())}).await.unwrap();
        let rows = app.db.read(campfire_jobs::inspect::all).await.unwrap();
        let queued = rows
            .into_iter()
            .find(|j| j.class == RingRequest::CLASS)
            .unwrap();
        let retained = serde_json::from_value::<RingRequest>(queued.arguments.clone()).unwrap();
        let execution = Execution {
            id: queued.id,
            executions: 1,
            enqueued_at: queued.created_at,
            scheduled_at: queued.run_at,
        };
        clock.advance(jiff::SignedDuration::from_secs(1));
        app.db
            .write(move |tx| {
                HuddleGrant::issue(
                    tx,
                    grant.session_id,
                    grant.membership_id,
                    grant.room_id,
                    &campfire_db::models::room_delete::HuddleConfig {
                        api_secret: Some("review-fixture-value".into()),
                        admin_configured: false,
                    },
                )
            })
            .await
            .unwrap();
        app.db.write(|tx| {tx.conn().execute("UPDATE background_jobs SET arguments=json_remove(arguments,'$.delivered') WHERE job_class='Notifications::HuddleRingJob'", [])?; Ok(())}).await.unwrap();
        let rows = app.db.read(campfire_jobs::inspect::all).await.unwrap();
        assert_eq!(
            rows.iter()
                .filter(|j| j.class == RingRequest::CLASS)
                .count(),
            1,
            "no replacement ring job"
        );
        assert!(rows.iter().find(|j| j.id == queued.id).unwrap().arguments["cancelled"] != 1);

        use campfire_kit::Crypto;

        let session = app
            .db
            .write(|tx| {
                Session::start_with(
                    tx,
                    JASON,
                    campfire_db::NewSession {
                        two_factor_verified: true,
                        ..Default::default()
                    },
                )
            })
            .await
            .unwrap();
        let signed = campfire_kit::RailsCrypto::new(app.secrets.clone()).sign_cookie(
            "session_token",
            &session.token,
            None,
        );
        let (mut client, server) = ring_matrix_tests::activity_client(&app, &signed).await;
        ring(app.clone(), Ring(retained), execution).await.unwrap();
        let rings = ring_matrix_tests::frames(&app, &mut client).await;
        let delivered = rings.len();
        for ring in rings {
            assert_eq!(ring.event, campfire_api_types::HuddleRingEvent::Started);
            assert_eq!(ring.state, campfire_api_types::HuddleRingState::Unread);
        }
        server.abort();
        let _ = server.await;
        assert_eq!(
            delivered, 1,
            "suppressed={suppressed}: a deduped issuance discarded the only durable ring"
        );
    }
}
