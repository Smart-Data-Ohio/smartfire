//! Committed approvals publish private activity, even when the subsequent audit fails.
use super::*;
use crate::controllers::spa::api_tests::Sync;
use campfire_api_types::SyncPayload;

async fn activity_socket(test: &Test, address: std::net::SocketAddr, viewer: i64) -> Sync {
    use campfire_kit::Crypto;
    let session = test
        .booted
        .app
        .db
        .write(move |tx| {
            campfire_db::Session::start_with(
                tx,
                viewer,
                campfire_db::NewSession {
                    two_factor_verified: true,
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let signed = campfire_kit::RailsCrypto::new(test.booted.app.secrets.clone()).sign_cookie(
        "session_token",
        &session.token,
        None,
    );

    let cookie = format!("session_token={}", campfire_kit::cookies::escape(&signed));
    let mut client = Sync::connect(address, &cookie, &[]).await;
    client.welcome().await;
    client
}

async fn receive(socket: &mut Sync) -> i64 {
    let frame = socket
        .until(
            |event| matches!(event.payload, SyncPayload::ActivityItem(_)),
            |_| false,
        )
        .await;
    let SyncPayload::ActivityItem(changed) = frame.payload else {
        unreachable!()
    };
    changed.item.unwrap().id
}

#[tokio::test]
async fn approval_activity_ids_follow_committed_http_decisions_without_cross_user_leaks() {
    use campfire_db::{Agent, AgentApproval, NewApproval};
    let test = boot_seed("default").await.expect("default seed");
    let bot: i64 = test.label("users.bender").parse().unwrap();
    let owner_id: i64 = test.label("users.kevin").parse().unwrap();
    let other_id: i64 = test.label("users.jz").parse().unwrap();
    let agent_id = test
        .booted
        .app
        .db
        .write(move |tx| {
            let mut agent = Agent::for_user(tx.conn(), bot)?.unwrap();
            agent.update(
                tx,
                campfire_db::AgentChanges {
                    owner_id: Some(Some(owner_id)),
                    ..Default::default()
                },
            )?;
            Ok(agent.id)
        })
        .await
        .unwrap();
    let listener = crate::test_support::bind_listener().await;
    let address = listener.local_addr().unwrap();
    let router = test.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut owner_socket = activity_socket(&test, address, owner_id).await;
    let mut other_socket = activity_socket(&test, address, other_id).await;
    let mut owner = test.browser("198.51.100.157");
    owner.sign_in(&test.label("emails.kevin")).await;
    for reject_audit in [false, true] {
        let approval_id = test.booted.app.db.write(move |tx| {
            let approval = AgentApproval::create(tx,NewApproval {
                agent_id,action:"deploy".into(),summary:"Private approval summary".into(),
                ..Default::default()
            })?;
            if reject_audit {
                tx.conn().execute_batch("CREATE TRIGGER reject_live_decision_audit BEFORE INSERT ON audit_logs WHEN NEW.action='agent.approval.decide' BEGIN SELECT RAISE(ABORT,'test audit rejection'); END;")?;
            }
            Ok(approval.id)
        }).await.unwrap();
        // WS11 now fans out in a separate after-commit writer, as Rails does.
        let item_id = test
            .booted
            .app
            .db
            .read(move |conn| {
                Ok(campfire_db::ActivityItem::find_by_user_and_source(
                    conn,
                    owner_id,
                    "AgentApproval",
                    approval_id,
                )?
                .expect("committed inbox fanout")
                .id)
            })
            .await
            .unwrap();
        assert_eq!(receive(&mut owner_socket).await, item_id);
        let response = owner
            .form(
                "patch",
                &format!("/agent_approvals/{approval_id}.json"),
                &[("decision", "denied"), ("note", "Private decision note")],
            )
            .await;
        if reject_audit {
            assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);
            test.booted
                .app
                .db
                .read(move |conn| {
                    assert_eq!(
                        AgentApproval::find(conn, approval_id)?.unwrap().status,
                        "denied"
                    );
                    assert!(
                        campfire_db::ActivityItem::find_by_user_and_source(
                            conn,
                            owner_id,
                            "AgentApproval",
                            approval_id
                        )?
                        .unwrap()
                        .handled_at
                        .is_some()
                    );
                    Ok(())
                })
                .await
                .unwrap();
        } else {
            assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        }
        // decide! committed before AuditLog.record!: even an HTTP 500 sends
        // the handled item's private frame exactly once, as the pinned oracle.
        assert_eq!(receive(&mut owner_socket).await, item_id);
        assert_eq!(
            owner
                .form(
                    "patch",
                    &format!("/agent_approvals/{approval_id}.json"),
                    &[("decision", "approved")]
                )
                .await
                .status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        test.booted.app.broadcasts.settle_sync().await;
        for (socket, user) in [(&mut owner_socket, owner_id), (&mut other_socket, other_id)] {
            campfire_app::cable::sync::room_read(&test.booted.app.cable, user, 1);
            socket
                .until(
                    |e| matches!(&e.payload,SyncPayload::RoomRead(read) if read.room_id==1),
                    |e| matches!(e.payload, SyncPayload::ActivityItem(_)),
                )
                .await;
        }
    }
    server.abort();
}
