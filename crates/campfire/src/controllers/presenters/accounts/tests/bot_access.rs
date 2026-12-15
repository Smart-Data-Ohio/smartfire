//! Seeded HTTP equivalents of Rails credential/grant administration cases.
use super::*;

#[tokio::test]
async fn legacy_admin_visits_create_agent_once_after_authorization() {
    let test = boot_seed("default").await.expect("default seed");
    let id = test
        .booted
        .app
        .db
        .write(|tx| Ok(campfire_db::User::create_bot(tx, "Legacy access management", None)?.id))
        .await
        .unwrap();
    let mut viewer = test.browser("198.51.100.226");
    viewer.sign_in(&test.label("emails.kevin")).await;
    assert_eq!(
        viewer
            .get(&format!("/api/v1/admin/bots/{id}/credentials"))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert!(
        test.booted
            .app
            .db
            .read(move |conn| campfire_db::Agent::for_user(conn, id))
            .await
            .unwrap()
            .is_none()
    );
    let mut admin = test.browser("198.51.100.227");
    admin.sign_in(&test.label("emails.david")).await;
    for kind in ["credentials", "grants", "credentials"] {
        assert_eq!(
            admin
                .get(&format!("/api/v1/admin/bots/{id}/{kind}"))
                .await
                .status,
            StatusCode::OK
        );
    }
    test.booted
        .app
        .db
        .read(move |conn| {
            let agent = campfire_db::Agent::for_user(conn, id)?.unwrap();
            assert_eq!(agent.owner_id, Some(127326141));
            assert_eq!(agent.kind, campfire_db::AgentKind::Workspace);
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM audit_logs WHERE action='agent.create' AND target_id=?",
                    [agent.id],
                    |r| r.get::<_, i64>(0)
                )?,
                1
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn credential_and_grant_revocation_are_scoped_to_requested_bot() {
    let test = boot_seed("default").await.expect("default seed");
    let (credential_id, grant_id) = test
        .booted
        .app
        .db
        .write(|tx| {
            let bot = campfire_db::User::create_bot(tx, "Other scoped bot", None)?;
            let agent = campfire_db::Agent::create(
                tx,
                campfire_db::NewAgent {
                    user_id: bot.id,
                    owner_id: Some(127326141),
                    kind: campfire_db::AgentKind::Workspace,
                    ..Default::default()
                },
            )?;
            let credential = campfire_db::AgentCredential::create_with_secret(
                tx,
                agent.id,
                "Other credential",
                127326141,
                None,
            )?
            .0;
            let grant = campfire_db::AgentGrant::create(
                tx,
                campfire_db::NewGrant {
                    agent_id: agent.id,
                    capability: "react".into(),
                    granted_by_id: 127326141,
                    ..Default::default()
                },
            )?;
            Ok((credential.id, grant.id))
        })
        .await
        .unwrap();
    let mut admin = test.browser("198.51.100.235");
    admin.sign_in(&test.label("emails.david")).await;
    admin.grant_sudo_access().await;
    for (kind, id) in [("credentials", credential_id), ("grants", grant_id)] {
        assert_eq!(
            admin
                .form(
                    "delete",
                    &format!("/account/bots/{}/{kind}/{id}", test.label("users.bender")),
                    &[]
                )
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    }
    test.booted
        .app
        .db
        .read(move |conn| {
            assert!(
                campfire_db::AgentCredential::find(conn, credential_id)?
                    .unwrap()
                    .revoked_at
                    .is_none()
            );
            assert!(
                campfire_db::AgentGrant::find(conn, grant_id)?
                    .unwrap()
                    .revoked_at
                    .is_none()
            );
            Ok(())
        })
        .await
        .unwrap();
}
