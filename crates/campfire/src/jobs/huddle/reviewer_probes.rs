use super::*;
use crate::controllers::presenters::test_support::{DAVID, DIRECT_DAVID_JASON, JASON, TestApp};
use campfire_db::models::huddle_grant::HuddleGrant;
use campfire_db::models::huddle_invitations::RingRequest;
use campfire_db::{Job, Membership, Session};
use campfire_jobs::Execution;

#[tokio::test]
async fn reviewer_legitimate_retry_survives_ended_call_cancellation() {
    for suppressed in [false, true] {
        let test = TestApp::boot().await.expect("parity seed required");
        test.booted
            .jobs
            .shutdown(std::time::Duration::from_secs(2))
            .await;
        let app = test.booted.app.clone();
        let grant = app.db.write(move |tx| {
            if suppressed { tx.conn().execute(r#"UPDATE users SET inbox_preferences='{"huddle_invitations":false}' WHERE id=?"#, [JASON])?; }
            let session = Session::start(tx, DAVID, None, None)?;
            let member = Membership::find_by_room_and_user(tx.conn(), DIRECT_DAVID_JASON, DAVID)?.unwrap();
            HuddleGrant::issue(tx, session.id, member.id, member.room_id, &campfire_db::models::room_delete::HuddleConfig {api_secret:Some("ws13b-review-fixture-value".into()), admin_configured:false})
        }).await.unwrap();
        app.db.write(|tx| {tx.conn().execute("UPDATE background_jobs SET arguments=json_remove(arguments,'$.delivered') WHERE job_class='Notifications::HuddleRingJob'", [])?; Ok(())}).await.unwrap();
        let rows = app.db.read(campfire_jobs::inspect::all).await.unwrap();
        let queued = rows.iter().find(|j| j.class == RingRequest::CLASS).unwrap();
        let retained = serde_json::from_value::<RingRequest>(queued.arguments.clone()).unwrap();
        let execution = Execution {
            id: queued.id,
            executions: 1,
            enqueued_at: queued.created_at,
            scheduled_at: queued.run_at,
        };
        let id = grant.id;
        app.db
            .write(move |tx| {
                let mut grant = HuddleGrant::find_by_id(tx.conn(), id)?.unwrap();
                grant.record_seen(tx)?;
                grant.mark_out_of_call(tx, None)?;
                Ok(())
            })
            .await
            .unwrap();
        let new_id = grant.id;
        app.db.write(move |tx| {
            let old = tx.now().ago(jiff::SignedDuration::from_secs(181));
            tx.conn().execute("UPDATE huddle_grants SET last_issued_at=? WHERE id=?", rusqlite::params![old, new_id])?;
            tx.conn().execute("UPDATE activity_items SET created_at=? WHERE source_type='HuddleGrant' AND source_id=?", rusqlite::params![old, new_id])?;
            let grant = HuddleGrant::find_by_id(tx.conn(), new_id)?.unwrap();
            HuddleGrant::issue(tx, grant.session_id, grant.membership_id, grant.room_id, &campfire_db::models::room_delete::HuddleConfig {api_secret:Some("review-value".into()),admin_configured:false})
        }).await.unwrap();
        app.db.write(|tx| {tx.conn().execute("UPDATE background_jobs SET arguments=json_remove(arguments,'$.delivered') WHERE job_class='Notifications::HuddleRingJob'", [])?; Ok(())}).await.unwrap();
        let rows = app.db.read(campfire_jobs::inspect::all).await.unwrap();
        let new_row = rows
            .into_iter()
            .find(|row| {
                row.class == RingRequest::CLASS
                    && row.id != execution.id
                    && row.arguments["cancelled"] != 1
                    && row.arguments["invitation"]["state"] == "unread"
            })
            .expect("fresh retry job");
        // Subscribe after the ended frame. A marker detects extra frames
        // deterministically, including a worker retaining its pre-leave payload.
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
        ring(app.clone(), Ring(retained), execution.clone())
            .await
            .unwrap();
        assert!(
            ring_matrix_tests::frames(&app, &mut client)
                .await
                .is_empty()
        );
        let execution_id = execution.id;
        let queued = app
            .db
            .read(move |conn| campfire_jobs::inspect::find(conn, execution_id))
            .await
            .unwrap()
            .unwrap();
        ring(
            app.clone(),
            Ring(serde_json::from_value(queued.arguments).unwrap()),
            execution,
        )
        .await
        .unwrap();
        assert!(
            ring_matrix_tests::frames(&app, &mut client)
                .await
                .is_empty()
        );
        let execution = Execution {
            id: new_row.id,
            executions: 1,
            enqueued_at: new_row.created_at,
            scheduled_at: new_row.run_at,
        };
        ring(
            app.clone(),
            Ring(serde_json::from_value(new_row.arguments).unwrap()),
            execution,
        )
        .await
        .unwrap();
        let frames = ring_matrix_tests::frames(&app, &mut client).await;
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].event,
            campfire_api_types::HuddleRingEvent::Started
        );
        assert_eq!(frames[0].state, campfire_api_types::HuddleRingState::Unread);
        drop(client);
        server.abort();
        let _ = server.await;
    }
}
