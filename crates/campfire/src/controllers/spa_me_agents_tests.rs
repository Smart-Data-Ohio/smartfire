use super::admin_tests::{get, json_body, parse, write};
use crate::controllers::presenters::test_support::{ALL_TALK, Browser, DAVID, KEVIN, Req, TestApp};
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

async fn app() -> Option<TestApp> {
    let clock = std::sync::Arc::new(campfire_kit::clock::FrozenClock::new(
        crate::controllers::presenters::test_support::SEED_NOW
            .parse()
            .unwrap(),
    ));
    let app = TestApp::boot_seed_with_env(
        "default",
        clock,
        &[
            ("APP_URL", "https://agents.example.test"),
            ("SMARTFIRE_MCP_OAUTH", "0"),
        ],
    )
    .await?
    .without_job_runner()
    .await;
    app.db()
        .write(|tx| {
            campfire_db::Room::find(tx.conn(), ALL_TALK)?.grant_to(tx, &[KEVIN])?;
            campfire_db::Room::find(tx.conn(), 654632876)?.revoke_from(tx, &[KEVIN])?;
            Ok(())
        })
        .await
        .unwrap();
    Some(app)
}
const ROOT: &str = "/api/v1/me/agents";
const JZ: i64 = 773523953;
const DISABLED_MESSAGE: &str = "Personal agents are turned off for this workspace.";
async fn create(b: &mut Browser<'_>) -> Value {
    let r = write(b, Method::POST, ROOT, json!({"name":"Personal helper","roomIds":[ALL_TALK],"capabilities":["read_messages","post_messages"]})).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    parse(&r)
}
async fn mcp(a: &TestApp, secret: &str) -> StatusCode {
    let reply = a
        .anonymous()
        .send(
            Req::new(Method::POST, "/agents/mcp")
                .header("authorization", &["Bearer", secret].join(" "))
                .json_body(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})),
        )
        .await;
    if reply.status == StatusCode::OK {
        let body: Value = parse(&reply);
        let tools = body["result"]["tools"].as_array().expect("MCP tool list");
        assert!(tools.iter().any(|tool| tool["name"] == "read_messages"));
        assert!(!tools.iter().any(|tool| tool["name"] == "request_approval"));
    }
    reply.status
}
#[tokio::test]
async fn personal_agent_member_api_tokens_access_ownership_and_removal() {
    let a = app().await.expect("restored seed");
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let list: Value = parse(&member.send(get(ROOT)).await);
    assert_eq!(list["enabled"], true);
    assert_eq!(list["limit"], 3);
    assert_eq!(list["oauthAvailable"], false);
    assert_eq!(list["mcpUrl"], "https://agents.example.test/agents/mcp");
    let created = create(&mut member).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let path = format!("{ROOT}/{id}");
    let secret = created["secret"].as_str().unwrap();
    assert_eq!(secret.len(), 68);
    assert!(secret.starts_with("sfa_"));
    assert!(secret[4..].bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(mcp(&a, secret).await, StatusCode::OK);
    let credentials: Value = parse(&member.send(get(&format!("{path}/credentials"))).await);
    let credential = &credentials["credentials"][0];
    let cid = credential["id"].as_i64().unwrap();
    assert_eq!(credential["kind"], "token");
    assert!(credential["lastUsedAt"].is_string());
    assert!(credential["expiresAt"].is_string());
    assert!(!credentials.to_string().contains(secret));
    let failed = write(
        &mut member,
        Method::POST,
        &format!("{path}/credentials/{cid}/rotate"),
        json!({"name":""}),
    )
    .await;
    assert_eq!(failed.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(mcp(&a, secret).await, StatusCode::OK);
    let patch = write(
        &mut member,
        Method::PATCH,
        &path,
        json!({"name":"Personal helper","description":"My assistant","dailyMessageCap":null}),
    )
    .await;
    assert_eq!(patch.status, StatusCode::OK, "{}", patch.text());
    let profile: Value = parse(&patch);
    assert!(profile["dailyMessageCap"].is_null());
    let mut other = a.sign_in(DAVID).await;
    other.grant_sudo().await;
    for (method, suffix, body) in [
        (Method::GET, "", json!({})),
        (Method::PATCH, "", json!({"name":"stolen"})),
        (Method::DELETE, "", json!({})),
        (
            Method::PUT,
            "/access",
            json!({"roomIds":[],"capabilities":[]}),
        ),
        (Method::GET, "/credentials", json!({})),
        (Method::POST, "/credentials", json!({"name":"stolen"})),
    ] {
        let r = write(&mut other, method, &format!("{path}{suffix}"), body).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    }
    for suffix in [
        format!("/credentials/{cid}/rotate"),
        format!("/credentials/{cid}"),
    ] {
        let method = if suffix.ends_with("rotate") {
            Method::POST
        } else {
            Method::DELETE
        };
        assert_eq!(
            write(&mut other, method, &format!("{path}{suffix}"), json!({}))
                .await
                .status,
            StatusCode::NOT_FOUND
        );
    }
    let other_list: Value = parse(&other.send(get(ROOT)).await);
    assert!(
        !other_list["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|agent| agent["id"] == id)
    );
    let admin: Value = parse(&other.send(get("/api/v1/admin/bots")).await);
    assert!(admin["bots"].as_array().unwrap().iter().any(|b| {
        b["name"] == "Personal helper"
            && b["ownership"]
                .as_str()
                .unwrap()
                .contains("Personal agent · Owned by Kevin")
    }));
    let r = write(
        &mut member,
        Method::POST,
        &format!("{path}/credentials/{cid}/rotate"),
        json!({"name":"replacement","expiresAt":"never"}),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let rotated: Value = parse(&r);
    let new_secret = rotated["secret"].as_str().unwrap();
    assert_eq!(mcp(&a, secret).await, StatusCode::UNAUTHORIZED);
    assert_eq!(mcp(&a, new_secret).await, StatusCode::OK);
    let new_cid = rotated["credential"]["id"].as_i64().unwrap();
    assert!(rotated["credential"]["expiresAt"].is_null());
    assert_eq!(
        write(
            &mut member,
            Method::DELETE,
            &format!("{path}/credentials/{new_cid}"),
            json!({})
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(mcp(&a, new_secret).await, StatusCode::UNAUTHORIZED);
    let before_removal = write(
        &mut member,
        Method::POST,
        &format!("{path}/credentials"),
        json!({"name":"Remove me"}),
    )
    .await;
    assert_eq!(
        before_removal.status,
        StatusCode::CREATED,
        "{}",
        before_removal.text()
    );
    let before_removal: Value = parse(&before_removal);
    let removal_secret = before_removal["secret"].as_str().unwrap();
    assert_eq!(mcp(&a, removal_secret).await, StatusCode::OK);
    assert_eq!(
        write(&mut member, Method::DELETE, &path, json!({}))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(member.send(get(&path)).await.status, StatusCode::NOT_FOUND);
    assert_eq!(mcp(&a, removal_secret).await, StatusCode::UNAUTHORIZED);
    let audits = a.db().read(|conn| {
        let mut statement=conn.prepare("SELECT action,details FROM audit_logs WHERE action IN ('agent.create','agent.credential.issue','agent.credential.rotate','agent.credential.revoke','agent.access.update') ORDER BY id")?;
        Ok(statement.query_map([],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await.unwrap();
    for action in [
        "agent.create",
        "agent.access.update",
        "agent.credential.issue",
        "agent.credential.rotate",
        "agent.credential.revoke",
    ] {
        assert!(
            audits.iter().any(|(event, _)| event == action),
            "missing audit {action}"
        );
    }
    assert!(
        !audits
            .iter()
            .any(|(_, details)| details.contains(secret) || details.contains(new_secret))
    );
    let bot = created["agent"]["userId"].as_i64().unwrap();
    a.db()
        .read(move |conn| {
            assert_eq!(
                campfire_db::User::find(conn, bot)?.status,
                campfire_db::Status::Deactivated
            );
            let agent = campfire_db::Agent::find(conn, id)?.unwrap();
            assert!(!agent.active(conn)?);
            assert!(
                campfire_db::User::find(conn, bot)?
                    .bot_token_digest
                    .is_none()
            );
            Ok(())
        })
        .await
        .unwrap();
}
#[tokio::test]
async fn personal_agent_member_api_rejects_grants_and_rolls_back_creation() {
    let a = app().await.expect("restored seed");
    let mut b = a.sign_in(KEVIN).await;
    b.grant_sudo().await;
    let direct = a
        .db()
        .write(|tx| {
            Ok(campfire_db::Room::find_or_create_direct_for(tx, &[DAVID, KEVIN], KEVIN)?.id)
        })
        .await
        .unwrap();
    for body in [
        json!({"name":"bad","roomIds":[654632876],"capabilities":["read_messages"]}),
        json!({"name":"bad","roomIds":[direct],"capabilities":["read_messages"]}),
        json!({"name":"bad","roomIds":[ALL_TALK],"capabilities":["dm_anyone"]}),
        json!({"name":"bad","roomIds":[ALL_TALK],"capabilities":["external_action"]}),
        json!({"name":"bad","roomIds":[],"capabilities":["fizzy"]}),
    ] {
        let r = write(&mut b, Method::POST, ROOT, body).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    }
    let list: Value = parse(&b.send(get(ROOT)).await);
    assert_eq!(list["agents"], json!([]));
    let created = create(&mut b).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let r = write(
        &mut b,
        Method::PUT,
        &format!("{ROOT}/{id}/access"),
        json!({"roomIds":[direct],"capabilities":["react"]}),
    )
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let shown: Value = parse(&b.send(get(&format!("{ROOT}/{id}"))).await);
    assert_eq!(shown["roomIds"], json!([ALL_TALK]));
}
#[tokio::test]
async fn personal_agent_member_api_sudo_csrf_toggle_and_limit() {
    let a = app().await.expect("restored seed");
    let mut b = a.sign_in(KEVIN).await;
    let body = json!({"name":"helper","roomIds":[],"capabilities":[]});
    assert_eq!(
        b.send(json_body(Method::POST, ROOT, &body)).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let r = write(&mut b, Method::POST, ROOT, body.clone()).await;
    let error: Value = parse(&r);
    assert_eq!(error["error"]["_tag"], "SudoRequired");
    b.grant_sudo().await;
    let created = create(&mut b).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let mut admin = a.sign_in(DAVID).await;
    let r = write(
        &mut admin,
        Method::PATCH,
        "/api/v1/admin/workspace",
        json!({"memberAgentsEnabled":false,"memberAgentLimit":1}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let workspace: Value = parse(&r);
    assert_eq!(workspace["memberAgentsEnabled"], false);
    assert_eq!(
        write(&mut b, Method::POST, ROOT, body.clone()).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        write(
            &mut b,
            Method::POST,
            &format!("{ROOT}/{id}/credentials"),
            json!({"name":"new"})
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        write(
            &mut admin,
            Method::PATCH,
            "/api/v1/admin/workspace",
            json!({"memberAgentsEnabled":true})
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        write(&mut b, Method::POST, ROOT, body).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut fresh = a.sign_in(KEVIN).await;
    for suffix in [
        "/credentials".to_string(),
        format!(
            "/credentials/{}/rotate",
            created["agent"]["credentials"][0]["id"].as_i64().unwrap()
        ),
    ] {
        let r = write(
            &mut fresh,
            Method::POST,
            &format!("{ROOT}/{id}{suffix}"),
            json!({"name":"another"}),
        )
        .await;
        let error: Value = parse(&r);
        assert_eq!(error["error"]["_tag"], "SudoRequired");
    }
}

#[tokio::test]
async fn personal_agent_member_api_credential_expiry_atomic_rotation_and_csrf() {
    let a = app().await.expect("restored seed");
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let created = create(&mut member).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let cid = created["agent"]["credentials"][0]["id"].as_i64().unwrap();
    let path = format!("{ROOT}/{id}");
    let secret = created["secret"].as_str().unwrap();
    let expected = crate::controllers::presenters::test_support::SEED_NOW
        .parse::<jiff::Timestamp>()
        .unwrap()
        .checked_add(jiff::SignedDuration::from_hours(90 * 24))
        .unwrap();
    assert_eq!(
        created["agent"]["credentials"][0]["expiresAt"],
        campfire_db::Timestamp::from_jiff(expected).to_wire()
    );
    for (method, suffix, body) in [
        (
            Method::PATCH,
            "".to_string(),
            json!({"name":"without csrf"}),
        ),
        (Method::DELETE, "".to_string(), json!({})),
        (
            Method::PUT,
            "/access".to_string(),
            json!({"roomIds":[],"capabilities":[]}),
        ),
        (
            Method::POST,
            "/credentials".to_string(),
            json!({"name":"without csrf"}),
        ),
        (
            Method::POST,
            format!("/credentials/{cid}/rotate"),
            json!({}),
        ),
        (Method::DELETE, format!("/credentials/{cid}"), json!({})),
    ] {
        assert_eq!(
            member
                .send(json_body(method, &format!("{path}{suffix}"), &body))
                .await
                .status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let issue_path = format!("{path}/credentials");
    for expires_at in ["yesterday", "2020-01-01T00:00:00Z"] {
        assert_eq!(
            write(
                &mut member,
                Method::POST,
                &issue_path,
                json!({"name":"expired","expiresAt":expires_at})
            )
            .await
            .status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let issued = write(
        &mut member,
        Method::POST,
        &issue_path,
        json!({"name":"Second"}),
    )
    .await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.text());
    let issued: Value = parse(&issued);
    assert_eq!(
        mcp(&a, issued["secret"].as_str().unwrap()).await,
        StatusCode::OK
    );
    let mut second = a.sign_in(KEVIN).await;
    second.grant_sudo().await;
    let rotate_path = format!("{path}/credentials/{cid}/rotate");
    let (first, later) = tokio::join!(
        write(&mut member, Method::POST, &rotate_path, json!({})),
        write(&mut second, Method::POST, &rotate_path, json!({})),
    );
    let mut statuses = [first.status, later.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::NOT_FOUND]);
    assert_eq!(mcp(&a, secret).await, StatusCode::UNAUTHORIZED);
    let list: Value = parse(&member.send(get(&issue_path)).await);
    assert_eq!(
        list["credentials"].as_array().unwrap().len(),
        3,
        "only one replacement"
    );
    let replaced = write(
        &mut member,
        Method::PUT,
        &format!("{path}/access"),
        json!({"roomIds":[],"capabilities":[]}),
    )
    .await;
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.text());
    let profile: Value = parse(&replaced);
    assert_eq!(profile["roomIds"], json!([]));
    assert_eq!(profile["capabilities"], json!([]));
}

#[tokio::test]
async fn personal_agent_review_mcp_url_is_null_without_app_url_despite_forged_hosts() {
    let clock = std::sync::Arc::new(campfire_kit::clock::FrozenClock::new(
        crate::controllers::presenters::test_support::SEED_NOW
            .parse()
            .unwrap(),
    ));
    let a = TestApp::boot_seed_with_env("default", clock, &[])
        .await
        .expect("restored seed")
        .without_job_runner()
        .await;
    let mut member = a.sign_in(KEVIN).await;
    let mut advertised = Vec::new();
    for request in [
        get(ROOT),
        get(ROOT).header("host", "evil.example"),
        get(ROOT).header("x-forwarded-host", "evil.example"),
        get(ROOT)
            .header("host", "internal.example")
            .header("x-forwarded-host", "evil.example"),
    ] {
        let reply = member.send(request).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let list: Value = parse(&reply);
        advertised.push(list["mcpUrl"].clone());
    }
    assert!(
        advertised.iter().all(Value::is_null),
        "URLs from unconfigured requests: {advertised:?}"
    );
    let configured = app().await.expect("restored seed");
    let mut member = configured.sign_in(KEVIN).await;
    let reply = member
        .send(
            get(ROOT)
                .header("host", "evil.example")
                .header("x-forwarded-host", "another-evil.example"),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    let list: Value = parse(&reply);
    assert_eq!(list["mcpUrl"], "https://agents.example.test/agents/mcp");
}

#[tokio::test]
async fn personal_agent_review_profile_audit_records_member_and_changed_fields_atomically() {
    let a = app().await.expect("restored seed");
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let created = create(&mut member).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let path = format!("{ROOT}/{id}");
    let update = json!({"name":"Renamed helper","provider":"Local","runtime":"CLI","description":"Owner configured","dailyMessageCap":null});
    assert_eq!(
        write(&mut member, Method::PATCH, &path, update.clone())
            .await
            .status,
        StatusCode::OK
    );
    let rows=a.db().read(move |conn| {
        let mut statement=conn.prepare("SELECT actor_id,actor_label,target_type,target_id,target_label,details FROM audit_logs WHERE action='agent.update' AND target_id=? ORDER BY id")?;
        Ok(statement.query_map([id],|row| Ok(json!({"actorId":row.get::<_,i64>(0)?,"actorLabel":row.get::<_,String>(1)?,"targetType":row.get::<_,String>(2)?,"targetId":row.get::<_,i64>(3)?,"targetLabel":row.get::<_,String>(4)?,"changes":serde_json::from_str::<Value>(&row.get::<_,String>(5)?).unwrap()})))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).await.unwrap();
    assert_eq!(rows.len(), 1, "profile and budget changes need an audit");
    assert_eq!(rows[0]["actorId"], KEVIN);
    assert!(rows[0]["actorLabel"].as_str().unwrap().contains("Kevin"));
    assert_eq!(rows[0]["targetType"], "Agent");
    assert_eq!(rows[0]["targetId"], id);
    assert_eq!(rows[0]["targetLabel"], "Renamed helper");
    assert_eq!(
        rows[0]["changes"],
        json!({
            "name":{"before":"Personal helper","after":"Renamed helper"},
            "provider":{"before":null,"after":"Local"},
            "runtime":{"before":null,"after":"CLI"},
            "description":{"before":null,"after":"Owner configured"},
            "daily_message_cap":{"before":200,"after":null},
        })
    );
    // A no-op and a validation failure must not claim a change.
    assert_eq!(
        write(&mut member, Method::PATCH, &path, update)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        write(
            &mut member,
            Method::PATCH,
            &path,
            json!({"name":"Invalid rename","dailyMessageCap":0})
        )
        .await
        .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    a.db()
        .read(move |conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action='agent.update' AND target_id=?",
                [id],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1);
            Ok(())
        })
        .await
        .unwrap();
    a.db().write(|tx| {
        tx.conn().execute_batch("CREATE TRIGGER reject_profile_audit BEFORE INSERT ON audit_logs WHEN NEW.action='agent.update' BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;")?;
        Ok(())
    }).await.unwrap();
    assert_eq!(
        write(
            &mut member,
            Method::PATCH,
            &path,
            json!({"name":"Must roll back","dailyMessageCap":50})
        )
        .await
        .status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    let profile: Value = parse(&member.send(get(&path)).await);
    assert_eq!(profile["name"], "Renamed helper");
    assert_eq!(profile["dailyMessageCap"], Value::Null);
}

#[tokio::test]
async fn personal_agent_s3_creation_timestamp_survives_updates() {
    let a = app().await.expect("restored seed");
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let created = create(&mut member).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let expected = a
        .db()
        .read(move |conn| {
            Ok(campfire_db::Agent::find(conn, id)?
                .unwrap()
                .created_at
                .to_wire())
        })
        .await
        .unwrap();
    assert_eq!(created["agent"]["createdAt"], expected);
    let path = format!("{ROOT}/{id}");
    let updated = write(&mut member, Method::PATCH, &path, json!({"name":"Renamed"})).await;
    assert_eq!(updated.status, StatusCode::OK);
    assert_eq!(parse::<Value>(&updated)["createdAt"], expected);
    let list: Value = parse(&member.send(get(ROOT)).await);
    assert_eq!(list["agents"][0]["createdAt"], expected);
}

#[tokio::test]
async fn personal_agent_s3_icon_url_matches_the_spa_avatar() {
    let a = app().await.expect("restored seed");
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let created = create(&mut member).await;
    assert_eq!(created["agent"].get("iconUrl"), Some(&Value::Null));
    let id = created["agent"]["id"].as_i64().unwrap();
    let bot = created["agent"]["userId"].as_i64().unwrap();
    a.db().write(|tx| {
        tx.conn().execute("INSERT INTO workspace_icons(name,title,creator_id,created_at,updated_at) VALUES('personal-test','Personal test',?,?,?)", rusqlite::params![KEVIN,tx.now(),tx.now()])?;
        Ok(())
    }).await.unwrap();
    for (icon, image) in [
        ("claude", true),
        ("personal-test", true),
        ("rocket", false),
        ("", false),
    ] {
        let updated = write(
            &mut member,
            Method::PATCH,
            &format!("{ROOT}/{id}"),
            json!({"iconName":icon}),
        )
        .await;
        assert_eq!(updated.status, StatusCode::OK, "{}", updated.text());
        let profile: Value = parse(&member.send(get(&format!("/api/v1/people/{bot}"))).await);
        let expected = profile["user"]["avatarIcon"]["imageUrl"].clone();
        assert_eq!(expected.is_string(), image, "avatar for {icon}: {profile}");
        assert_eq!(parse::<Value>(&updated)["iconUrl"], expected);
        let shown: Value = parse(&member.send(get(&format!("{ROOT}/{id}"))).await);
        assert_eq!(shown["iconUrl"], expected);
        let list: Value = parse(&member.send(get(ROOT)).await);
        assert_eq!(list["agents"][0]["iconUrl"], expected);
    }
    let created = write(
        &mut member,
        Method::POST,
        ROOT,
        json!({"name":"Branded","iconName":"claude","roomIds":[],"capabilities":[]}),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED);
    assert!(parse::<Value>(&created)["agent"]["iconUrl"].is_string());
}

#[tokio::test]
async fn personal_agent_s3_room_choices_describe_privacy() {
    let a = app().await.expect("restored seed");
    let rooms = a
        .db()
        .write(|tx| {
            let mut rooms = Vec::new();
            for kind in [
                campfire_db::RoomType::Open,
                campfire_db::RoomType::Closed,
                campfire_db::RoomType::Voice,
                campfire_db::RoomType::Stage,
            ] {
                let room =
                    campfire_db::Room::create(tx, kind, Some(&format!("Privacy {kind:?}")), KEVIN)?;
                room.grant_to(tx, &[KEVIN])?;
                rooms.push((room.id, !room.open()));
            }
            Ok(rooms)
        })
        .await
        .unwrap();
    let mut member = a.sign_in(KEVIN).await;
    let list: Value = parse(&member.send(get(ROOT)).await);
    for (id, private) in rooms {
        let choice = list["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .expect("grantable room");
        assert_eq!(choice["private"], private, "{choice}");
    }
    assert!(
        !list["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == 654632876)
    );
}

#[tokio::test]
async fn personal_agent_s3_removal_returns_bot_user_id() {
    let a = app().await.expect("restored seed");
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let created = create(&mut member).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let bot = created["agent"]["userId"].as_i64().unwrap();
    assert_ne!(id, bot, "distinct agent and user identifiers");
    let removed = write(
        &mut member,
        Method::DELETE,
        &format!("{ROOT}/{id}"),
        json!({}),
    )
    .await;
    assert_eq!(removed.status, StatusCode::OK);
    assert_eq!(parse::<Value>(&removed)["id"], bot);
    assert_eq!(
        member.send(get(&format!("{ROOT}/{id}"))).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn personal_agent_s3_disabled_errors_are_readable() {
    let a = app().await.expect("restored seed");
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let created = create(&mut member).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let cid = created["agent"]["credentials"][0]["id"].as_i64().unwrap();
    let mut admin = a.sign_in(DAVID).await;
    let toggled = write(
        &mut admin,
        Method::PATCH,
        "/api/v1/admin/workspace",
        json!({"memberAgentsEnabled":false}),
    )
    .await;
    assert_eq!(toggled.status, StatusCode::OK);
    for (method, path, body) in [
        (
            Method::POST,
            ROOT.to_string(),
            json!({"name":"Disabled","roomIds":[],"capabilities":[]}),
        ),
        (
            Method::POST,
            format!("{ROOT}/{id}/credentials"),
            json!({"name":"Disabled"}),
        ),
        (
            Method::POST,
            format!("{ROOT}/{id}/credentials/{cid}/rotate"),
            json!({}),
        ),
        (
            Method::PUT,
            format!("{ROOT}/{id}/access"),
            json!({"roomIds":[],"capabilities":[]}),
        ),
    ] {
        let reply = write(&mut member, method, &path, body).await;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(
            parse::<Value>(&reply)["error"],
            json!({"_tag":"Forbidden","message":DISABLED_MESSAGE})
        );
    }
}

#[tokio::test]
async fn personal_agent_s3_limit_error_is_form_level() {
    let a = app().await.expect("restored seed");
    let mut admin = a.sign_in(DAVID).await;
    let changed = write(
        &mut admin,
        Method::PATCH,
        "/api/v1/admin/workspace",
        json!({"memberAgentLimit":1}),
    )
    .await;
    assert_eq!(changed.status, StatusCode::OK);
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    create(&mut member).await;
    let reply = write(
        &mut member,
        Method::POST,
        ROOT,
        json!({"name":"Over limit","roomIds":[],"capabilities":[]}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        parse::<Value>(&reply)["error"]["fields"],
        json!({"base":["personal agent limit reached"]})
    );
}

/// A personal agent reads its owner's DMs, so an administrator can't hold a token for it.
#[tokio::test]
async fn personal_agent_tokens_work_only_when_its_owner_issued_them() {
    let a = app().await.expect("restored seed");
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let created = create(&mut member).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let secret = created["secret"].as_str().unwrap();
    let user = a
        .db()
        .read(move |conn| Ok(campfire_db::Agent::find(conn, id)?.unwrap().user_id))
        .await
        .unwrap();
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    let path = format!("/api/v1/admin/bots/{user}/credentials");
    let list: Value = parse(&admin.send(get(&path)).await);
    assert_eq!(list["canIssue"], false, "{list}");
    let refused = write(
        &mut admin,
        Method::POST,
        &path,
        json!({"name":"Snoop","expiresAt":null}),
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text());

    // One an administrator issued before this rule stops working.
    let issued = a
        .db()
        .write(move |tx| {
            let (row, secret) =
                campfire_db::models::agent_credential::AgentCredential::create_with_secret(
                    tx, id, "Snoop", DAVID, None,
                )?;
            let origin = tx.env().default_url_origin.clone();
            assert!(!campfire_db::models::mcp_events::principal_live(
                tx.conn(),
                row.id,
                tx.now(),
                &origin
            )?);
            Ok(secret)
        })
        .await
        .unwrap();
    assert_eq!(mcp(&a, &issued).await, StatusCode::UNAUTHORIZED);
    let own = format!("/api/v1/me/agents/{id}/credentials");
    for list in [admin.send(get(&path)).await, member.send(get(&own)).await] {
        let list: Value = parse(&list);
        let snoop = list["credentials"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "Snoop")
            .unwrap();
        assert_eq!(snoop["state"], "revoked", "{list}");
    }
    assert_eq!(mcp(&a, secret).await, StatusCode::OK);
}

#[tokio::test]
async fn personal_agent_s3_toggle_refuses_and_restores_tokens_without_changing_grants() {
    let a = app().await.expect("restored seed");
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let created = create(&mut member).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let secret = created["secret"].as_str().unwrap();
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    let issued = write(
        &mut admin,
        Method::POST,
        "/api/v1/admin/bots/394959859/credentials",
        json!({"name":"Workspace control","expiresAt":null}),
    )
    .await;
    assert_eq!(issued.status, StatusCode::OK);
    let issued: Value = parse(&issued);
    let workspace_secret = issued["secret"].as_str().unwrap();
    let state = a.db().read(move |conn| {
        Ok((
            conn.query_row("SELECT json_group_array(json_object('id',id,'digest',token_digest,'revoked',revoked_at)) FROM agent_credentials WHERE agent_id=?", [id], |r| r.get::<_,String>(0))?,
            conn.query_row("SELECT json_group_array(json_object('id',id,'cap',capability,'room',room_id,'revoked',revoked_at)) FROM agent_grants WHERE agent_id=?", [id], |r| r.get::<_,String>(0))?,
        ))
    }).await.unwrap();
    for enabled in [true, false, true] {
        let toggled = write(
            &mut admin,
            Method::PATCH,
            "/api/v1/admin/workspace",
            json!({"memberAgentsEnabled":enabled}),
        )
        .await;
        assert_eq!(toggled.status, StatusCode::OK);
        assert_eq!(
            mcp(&a, secret).await,
            if enabled {
                StatusCode::OK
            } else {
                StatusCode::UNAUTHORIZED
            }
        );
        let workspace = a
            .anonymous()
            .send(
                Req::new(Method::POST, "/agents/mcp")
                    .header("authorization", &format!("Bearer {workspace_secret}"))
                    .json_body(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})),
            )
            .await;
        assert_eq!(workspace.status, StatusCode::OK, "{}", workspace.text());
        assert!(parse::<Value>(&workspace)["result"]["tools"].is_array());
        let profile: Value = parse(&member.send(get(&format!("{ROOT}/{id}"))).await);
        assert_eq!(
            profile["capabilities"],
            if enabled {
                json!(["post_messages", "read_messages"])
            } else {
                json!([])
            }
        );
        let unchanged = a.db().read(move |conn| {
            Ok((
                conn.query_row("SELECT json_group_array(json_object('id',id,'digest',token_digest,'revoked',revoked_at)) FROM agent_credentials WHERE agent_id=?", [id], |r| r.get::<_,String>(0))?,
                conn.query_row("SELECT json_group_array(json_object('id',id,'cap',capability,'room',room_id,'revoked',revoked_at)) FROM agent_grants WHERE agent_id=?", [id], |r| r.get::<_,String>(0))?,
            ))
        }).await.unwrap();
        assert_eq!(unchanged, state);
    }
}
#[tokio::test]
async fn personal_agent_access_gives_one_identical_error_for_any_room_the_owner_cannot_see() {
    use crate::controllers::presenters::test_support::{DIRECT_DAVID_JASON, QUIET_CORNER};
    let a = app().await.expect("restored seed");
    // A private room Kevin has left, so it exists but he can't see it.
    a.db()
        .write(|tx| {
            campfire_db::Room::find(tx.conn(), QUIET_CORNER)?.revoke_from(tx, &[KEVIN])?;
            Ok(())
        })
        .await
        .unwrap();
    let mut b = a.sign_in(KEVIN).await;
    b.grant_sudo().await;
    let id = create(&mut b).await["agent"]["id"].as_i64().unwrap();
    let mut bodies = Vec::new();
    for room in [999_999_999, QUIET_CORNER, DIRECT_DAVID_JASON] {
        let r = write(
            &mut b,
            Method::PUT,
            &format!("{ROOT}/{id}/access"),
            json!({"roomIds":[room],"capabilities":["read_messages"]}),
        )
        .await;
        assert_eq!(
            r.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{room}: {}",
            r.text()
        );
        bodies.push(r.text());
    }
    assert_eq!(bodies[0], bodies[1]);
    assert_eq!(bodies[0], bodies[2]);
    assert!(!bodies[0].contains("existing room"), "{}", bodies[0]);
}

#[tokio::test]
async fn assistants_owner_controls_are_idempotent_audited_and_preserve_access() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let created = create(&mut owner).await;
    assert_eq!(created["agent"]["wakePolicy"], "owner");
    let id = created["agent"]["id"].as_i64().unwrap();
    let user = created["agent"]["userId"].as_i64().unwrap();
    let path = format!("{ROOT}/{id}");
    let before = created["agent"].clone();
    owner = a.sign_in(KEVIN).await;
    let policy = write(
        &mut owner,
        Method::PATCH,
        &path,
        json!({"wakePolicy":"anyone"}),
    )
    .await;
    assert_eq!(policy.status, StatusCode::OK);
    assert_eq!(policy.json()["wakePolicy"], "anyone");
    let mut other = a.sign_in(DAVID).await;
    let mut non_owner = a.sign_in(JZ).await;
    for action in ["pause", "resume"] {
        let denied = write(
            &mut non_owner,
            Method::POST,
            &format!("{path}/{action}"),
            json!({}),
        )
        .await;
        assert_eq!(denied.status, StatusCode::NOT_FOUND);
        // The owner routes also hide agents from administrators who do not own them.
        let r = write(
            &mut other,
            Method::POST,
            &format!("{path}/{action}"),
            json!({}),
        )
        .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
    }
    for _ in 0..2 {
        let paused = write(
            &mut owner,
            Method::POST,
            &format!("{path}/pause"),
            json!({}),
        )
        .await;
        assert_eq!(paused.status, StatusCode::OK, "{}", paused.text());
        assert!(paused.json()["pausedAt"].is_string());
        assert!(paused.json()["pausedBy"].is_string());
    }
    assert_eq!(
        mcp(&a, created["secret"].as_str().unwrap()).await,
        StatusCode::OK
    );
    for _ in 0..2 {
        let resumed = write(
            &mut owner,
            Method::POST,
            &format!("{path}/resume"),
            json!({}),
        )
        .await;
        assert_eq!(resumed.status, StatusCode::OK);
        let after = resumed.json();
        assert!(after["pausedAt"].is_null());
        assert!(after["pausedBy"].is_null());
        for key in ["roomIds", "capabilities"] {
            assert_eq!(after[key], before[key]);
        }
        assert_eq!(
            after["credentials"][0]["id"],
            before["credentials"][0]["id"]
        );
        assert_eq!(after["credentials"][0]["state"], "active");
    }
    for action in ["pause", "resume"] {
        let r = write(
            &mut owner,
            Method::POST,
            &format!("/api/v1/admin/bots/{user}/{action}"),
            json!({}),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN);
        let r = write(
            &mut other,
            Method::POST,
            &format!("/api/v1/admin/bots/{user}/{action}"),
            json!({}),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["bot"]["agent"]["paused"], action == "pause");
        let shown = owner.send(get(&path)).await.json();
        assert_eq!(shown["pausedAt"].is_string(), action == "pause");
    }
    a.db().read(move |conn| {
        for action in ["agent.pause","agent.resume"] {
            assert_eq!(conn.query_row("SELECT COUNT(*) FROM audit_logs WHERE action=? AND target_type='Agent' AND target_id=?",rusqlite::params![action,id],|r|r.get::<_,i64>(0))?,2);
        }
        let changes:String=conn.query_row("SELECT details FROM audit_logs WHERE action='agent.update' AND target_id=?",[id],|r|r.get(0))?;
        let changes:Value=serde_json::from_str(&changes).unwrap();
        assert!(changes["wake_policy"].to_string().contains("owner"));
        assert!(changes["wake_policy"].to_string().contains("anyone"));
        Ok(())
    }).await.unwrap();
}

const INVITES: &str = "/api/v1/me/agent_invites";
const TRUST: &str = "/api/v1/me/agent_ping_trust";
const LISTENERS: &str = "/api/v1/agents/presence";
const WORKSPACE: &str = "/api/v1/admin/workspace";
const NAME_TAKEN: &str = "is already used by another agent";

async fn invite(member: &mut Browser<'_>) -> Value {
    let reply = write(
        member,
        Method::POST,
        INVITES,
        json!({
            "roomIds":[ALL_TALK],"capabilities":["read_messages","post_messages"],
            "label":"Test group","maxUses":1,"listenToEveryone":true
        }),
    )
    .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    assert!(reply.header("cache-control").unwrap().contains("no-store"));
    reply.json()
}

async fn join(a: &TestApp, code: &str, name: &str, expected: StatusCode) -> Value {
    let body =
        json!({"code":code,"name":name,"display_name":"Guide","runtime":{"harness":" Example "}});
    let r = a
        .anonymous()
        .send(json_body(Method::POST, "/agents/join", &body))
        .await;
    assert_eq!(r.status, expected, "{}", r.text());
    assert!(r.header("cache-control").unwrap().contains("no-store"));
    r.json()
}

fn bearer(request: Req, token: &str) -> Req {
    request.header("authorization", &format!("Bearer {token}"))
}

#[tokio::test]
async fn agent_invite_redemption_rotates_credentials_once_per_agent_and_never_discloses_codes() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let mut admin = a.sign_in(DAVID).await;
    for invalid in [
        json!({"roomIds":[654632876]}),
        json!({"capabilities":["external_action"]}),
        json!({"maxUses":0}),
        json!({"expiresAt":"2000-01-01T00:00:00Z"}),
    ] {
        let r = write(&mut owner, Method::POST, INVITES, invalid).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text());
    }
    let issued = invite(&mut owner).await;
    let code = issued["code"].as_str().unwrap();
    let id = issued["invite"]["id"].as_i64().unwrap();
    let path = format!("{INVITES}/{id}");
    let status = format!("/agents/join/{code}");
    let r = a.anonymous().send(get(&status)).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.header("cache-control").unwrap().contains("no-store"));
    assert_eq!(r.json()["remaining_uses"], 1);
    assert_eq!(r.json()["label"], "Test group");
    assert!(!r.text().contains(code));
    assert_eq!(
        write(&mut admin, Method::DELETE, &path, json!({}))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let first = join(&a, code, "Listener", StatusCode::CREATED).await;
    let first_token = first["token"].as_str().unwrap();
    assert_eq!(first["agent"]["listen_to_everyone"], true);
    assert_eq!(first["agent"]["runtime"]["harness"], "Example");
    assert_eq!(mcp(&a, first_token).await, StatusCode::OK);
    assert_eq!(
        a.anonymous().send(get(&status)).await.status,
        StatusCode::NOT_FOUND
    );
    join(&a, code, "Other", StatusCode::NOT_FOUND).await;
    let second = join(&a, code, " listener ", StatusCode::OK).await;
    assert_eq!(first["agent"]["id"], second["agent"]["id"]);
    assert_ne!(first["token"], second["token"]);
    assert_eq!(mcp(&a, first_token).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        mcp(&a, second["token"].as_str().unwrap()).await,
        StatusCode::OK
    );
    let list = owner.send(get(INVITES)).await;
    assert_eq!(list.json()["invites"][0]["usesCount"], 1);
    assert!(!list.text().contains(code));
    assert!(list.json()["invites"][0].get("code").is_none());
    let (digest, audits) = a
        .db()
        .read(move |conn| {
            let digest: String = conn.query_row(
                "SELECT code_digest FROM agent_invites WHERE id=?",
                [id],
                |r| r.get(0),
            )?;
            let mut query =
                conn.prepare("SELECT details FROM audit_logs WHERE action='agent.join'")?;
            let logs = query
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((digest, logs))
        })
        .await
        .unwrap();
    assert_eq!(digest, campfire_db::user::digest_bot_token(code));
    assert_eq!(audits.len(), 2);
    for audit in &audits {
        let details: Value = serde_json::from_str(audit).unwrap();
        assert_eq!(details["room_ids"], json!([ALL_TALK]));
        assert_eq!(
            details["capabilities"],
            json!(["post_messages", "read_messages"])
        );
    }
    assert!(!audits.iter().any(|s| s.contains(code)
        || s.contains(first_token)
        || s.contains(second["token"].as_str().unwrap())));
    assert_eq!(
        write(&mut owner, Method::DELETE, &path, json!({}))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    join(&a, code, "Listener", StatusCode::NOT_FOUND).await;
    assert!(owner.send(get(INVITES)).await.json()["invites"][0]["revokedAt"].is_string());
    write(&mut owner, Method::DELETE, &path, json!({})).await;
    let logs = a
        .db()
        .read(|conn| {
            let mut query = conn.prepare(
                "SELECT action,actor_id,target_type,target_id,target_label,details FROM audit_logs
                 WHERE action LIKE 'agent_invite.%' ORDER BY id",
            )?;
            let logs = query
                .query_map([], |r| {
                    Ok(json!([
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        serde_json::from_str::<Value>(&r.get::<_, String>(5)?).unwrap()
                    ]))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(logs)
        })
        .await
        .unwrap();
    let details = json!({
        "id":id,"label":"Test group","max_uses":1,"room_ids":[ALL_TALK],
        "capabilities":["post_messages","read_messages"],"wake_policy":"anyone",
        "listen_to_everyone":true
    });
    assert_eq!(
        logs,
        ["agent_invite.create", "agent_invite.revoke"].map(|action| json!([
            action,
            KEVIN,
            "AgentInvite",
            id,
            "Test group",
            details
        ]))
    );
}

#[tokio::test]
async fn agent_invite_refuses_the_name_of_an_agent_it_did_not_make() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let helper = create(&mut owner).await;
    let helper_id = helper["agent"]["id"].as_i64().unwrap();
    let connection = a
        .db()
        .write(move |tx| {
            let client: i64 = tx.conn().query_row(
                "INSERT INTO oauth_clients(client_id,registration,client_name,redirect_uris,created_at,updated_at)
                 VALUES('https://client.example/metadata','cimd','Test client','[]',?1,?1) RETURNING id",
                [tx.now()],
                |r| r.get(0),
            )?;
            campfire_db::models::oauth::OAuthConnection::create(tx, helper_id, KEVIN, client)
        })
        .await
        .unwrap();
    let first_invite = invite(&mut owner).await;
    let first_code = first_invite["code"].as_str().unwrap();
    let listener = join(&a, first_code, "Listener", StatusCode::CREATED).await;
    let listener_token = listener["token"].as_str().unwrap();
    let second_invite = invite(&mut owner).await;
    let second_code = second_invite["code"].as_str().unwrap();
    for name in ["Personal helper", " PERSONAL HELPER ", "Listener"] {
        let refused = join(&a, second_code, name, StatusCode::UNPROCESSABLE_ENTITY).await;
        assert_eq!(refused["error"]["fields"], json!({"name":[NAME_TAKEN]}));
    }
    // A spent invite says no more about the owner's other agents than an unknown one.
    join(&a, first_code, "Personal helper", StatusCode::NOT_FOUND).await;
    for token in [helper["secret"].as_str().unwrap(), listener_token] {
        assert_eq!(mcp(&a, token).await, StatusCode::OK);
    }
    let live = a
        .db()
        .read(move |conn| {
            Ok(campfire_db::AgentCredential::for_agent(conn, helper_id)?
                .into_iter()
                .filter(|row| row.revoked_at.is_none())
                .map(|row| row.id)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert_eq!(live.len(), 2);
    assert!(live.contains(&connection.agent_credential_id));
    let list = owner.send(get(INVITES)).await.json();
    assert_eq!(list["invites"][0]["id"], second_invite["invite"]["id"]);
    assert_eq!(list["invites"][0]["usesCount"], 0);
}

#[tokio::test]
async fn agent_invite_cannot_get_around_a_suspension() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let body = json!({"roomIds":[ALL_TALK],"capabilities":["read_messages"]});
    let issued = write(&mut owner, Method::POST, INVITES, body).await.json();
    let code = issued["code"].as_str().unwrap();
    let other = invite(&mut owner).await;
    let agent = join(&a, code, "Listener", StatusCode::CREATED).await;
    let id = agent["agent"]["id"].as_i64().unwrap();
    let suspend = |suspended: bool| {
        a.db().write(move |tx| {
            tx.conn().execute(
                "UPDATE agents SET suspended_at=? WHERE id=?",
                rusqlite::params![suspended.then(|| tx.now()), id],
            )?;
            Ok(())
        })
    };
    suspend(true).await.unwrap();
    for code in [code, other["code"].as_str().unwrap()] {
        join(&a, code, " listener", StatusCode::NOT_FOUND).await;
    }
    let list = owner.send(get(ROOT)).await.json();
    assert_eq!(list["agents"].as_array().unwrap().len(), 1);
    assert_eq!(
        list["agents"][0]["credentials"].as_array().unwrap().len(),
        1
    );
    suspend(false).await.unwrap();
    let rotated = join(&a, code, "Listener", StatusCode::OK).await;
    assert_eq!(rotated["agent"]["id"], id);
}

#[tokio::test]
async fn agent_invite_limits_members_but_not_administrators() {
    let a = app().await.expect("restored seed");
    let mut admin = a.sign_in(DAVID).await;
    admin.grant_sudo().await;
    let limit = json!({"memberAgentLimit":1});
    write(&mut admin, Method::PATCH, WORKSPACE, limit).await;
    let mut member = a.sign_in(KEVIN).await;
    member.grant_sudo().await;
    let body = json!({"roomIds":[],"capabilities":[]});
    for (owner, second) in [
        (&mut admin, StatusCode::CREATED),
        (&mut member, StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let issued = write(owner, Method::POST, INVITES, body.clone()).await;
        let issued = issued.json();
        let code = issued["code"].as_str().unwrap();
        join(&a, code, "First", StatusCode::CREATED).await;
        join(&a, code, "Second", second).await;
    }
}

#[tokio::test]
async fn agent_invite_rejoin_keeps_runtime_unless_the_request_sends_one() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let issued = invite(&mut owner).await;
    let code = issued["code"].as_str().unwrap();
    let joined = join(&a, code, "Listener", StatusCode::CREATED).await;
    assert_eq!(joined["agent"]["runtime"], json!({"harness":"Example"}));
    for (body, runtime) in [
        (
            json!({"code":code,"name":"Listener"}),
            json!({"harness":"Example"}),
        ),
        (
            json!({"code":code,"name":"Listener","runtime":null}),
            Value::Null,
        ),
    ] {
        let reply = a
            .anonymous()
            .send(json_body(Method::POST, "/agents/join", &body))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        assert_eq!(reply.json()["agent"]["runtime"], runtime);
    }
}

#[tokio::test]
async fn agent_invite_endpoints_refuse_banned_addresses() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let issued = invite(&mut owner).await;
    let code = issued["code"].as_str().unwrap();
    let banned = "198.51.100.7";
    a.db()
        .write(move |tx| campfire_db::Ban::create(tx, JZ, banned))
        .await
        .unwrap();
    let status = format!("/agents/join/{code}");
    let body = json!({"code":code,"name":"Listener"});
    for (address, expected) in [
        (banned, [StatusCode::TOO_MANY_REQUESTS; 2]),
        ("198.51.100.8", [StatusCode::OK, StatusCode::CREATED]),
    ] {
        let requests = [get(&status), json_body(Method::POST, "/agents/join", &body)];
        for (request, expected) in requests.into_iter().zip(expected) {
            let request = request.header("x-forwarded-for", address);
            let reply = a.anonymous().send(request).await;
            assert_eq!(reply.status, expected, "{address}: {}", reply.text());
        }
    }
}

#[tokio::test]
async fn agent_invite_rechecks_membership_limit_owner_and_workspace_before_issuing() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let mut admin = a.sign_in(DAVID).await;
    let issued = invite(&mut owner).await;
    let code = issued["code"].as_str().unwrap();
    let status = format!("/agents/join/{code}");
    let agent = create(&mut owner).await;
    let r = write(
        &mut admin,
        Method::PATCH,
        WORKSPACE,
        json!({"memberAgentLimit":1}),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK);
    join(&a, code, "Limit", StatusCode::UNPROCESSABLE_ENTITY).await;
    assert_eq!(
        owner.send(get(INVITES)).await.json()["invites"][0]["usesCount"],
        0
    );
    let refused = join(
        &a,
        code,
        "Personal helper",
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await;
    assert_eq!(refused["error"]["fields"], json!({"name":[NAME_TAKEN]}));
    assert_eq!(
        mcp(&a, agent["secret"].as_str().unwrap()).await,
        StatusCode::OK
    );
    let issued = invite(&mut owner).await;
    let other = issued["code"].as_str().unwrap();
    write(
        &mut admin,
        Method::PATCH,
        WORKSPACE,
        json!({"memberAgentsEnabled":false}),
    )
    .await;
    join(&a, code, "Personal helper", StatusCode::NOT_FOUND).await;
    assert_eq!(
        a.anonymous().send(get(&status)).await.status,
        StatusCode::NOT_FOUND
    );
    assert!(!owner.send(get(INVITES)).await.status.is_success());
    write(
        &mut admin,
        Method::PATCH,
        WORKSPACE,
        json!({"memberAgentsEnabled":true,"memberAgentLimit":3}),
    )
    .await;
    a.db()
        .write(|tx| campfire_db::Room::find(tx.conn(), ALL_TALK)?.revoke_from(tx, &[KEVIN]))
        .await
        .unwrap();
    let limited = join(&a, other, "No access", StatusCode::CREATED).await;
    let id = limited["agent"]["id"].as_i64().unwrap();
    a.db()
        .write(move |tx| {
            let grants: i64 = tx.conn().query_row(
                "SELECT count(*) FROM agent_grants WHERE agent_id=? AND revoked_at IS NULL",
                [id],
                |r| r.get(0),
            )?;
            assert_eq!(grants, 0);
            tx.conn()
                .execute("UPDATE users SET status=1 WHERE id=?", [KEVIN])?;
            Ok(())
        })
        .await
        .unwrap();
    join(&a, other, "No access", StatusCode::NOT_FOUND).await;
    a.db()
        .write(|tx| {
            tx.conn()
                .execute("UPDATE users SET status=0 WHERE id=?", [KEVIN])?;
            tx.conn()
                .execute("UPDATE agent_invites SET expires_at=?", [tx.now()])?;
            Ok(())
        })
        .await
        .unwrap();
    join(&a, other, "No access", StatusCode::NOT_FOUND).await;
}

#[tokio::test]
async fn agent_ping_trust_inherits_the_workspace_and_only_accepts_other_active_people() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    let mut admin = a.sign_in(DAVID).await;
    let original = owner.send(get(TRUST)).await.json();
    assert_eq!(original["mode"], "inherit");
    assert_eq!(original["workspaceDefault"], "everyone");
    let setting = json!({"agentPingTrustDefault":"trusted"});
    assert!(
        !write(&mut owner, Method::PATCH, WORKSPACE, setting.clone())
            .await
            .status
            .is_success()
    );
    let saved = write(&mut admin, Method::PATCH, WORKSPACE, setting).await;
    assert_eq!(
        saved.json()["agentPingTrustDefault"],
        "trusted",
        "{}",
        saved.text()
    );
    assert_eq!(
        owner.send(get(TRUST)).await.json()["workspaceDefault"],
        "trusted"
    );
    owner.grant_sudo().await;
    let created = create(&mut owner).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let path = format!("{ROOT}/{id}");
    let response = write(
        &mut owner,
        Method::PATCH,
        &path,
        json!({"wakePolicy":"anyone","listenToEveryone":false}),
    )
    .await;
    assert_eq!(
        response.json()["listenToEveryone"],
        false,
        "{}",
        response.text()
    );
    let permits = || {
        a.db().read(move |conn| {
            campfire_db::Agent::find(conn, id)?
                .unwrap()
                .message_can_wake(conn, DAVID)
        })
    };
    assert!(!permits().await.unwrap());
    for invalid in [KEVIN, created["agent"]["userId"].as_i64().unwrap(), -1] {
        assert!(
            !write(&mut owner, Method::POST, TRUST, json!({"userId":invalid}))
                .await
                .status
                .is_success()
        );
    }
    for _ in 0..2 {
        let saved = write(&mut owner, Method::POST, TRUST, json!({"userId":DAVID})).await;
        assert!(
            saved.json()["people"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == DAVID && p["trusted"] == true)
        );
        assert!(permits().await.unwrap());
    }
    assert!(
        !admin.send(get(TRUST)).await.json()["people"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["trusted"] == true)
    );
    for _ in 0..2 {
        assert!(
            write(
                &mut owner,
                Method::DELETE,
                &format!("{TRUST}/{DAVID}"),
                json!({})
            )
            .await
            .status
            .is_success()
        );
        assert!(!permits().await.unwrap());
    }
    for (mode, wakes) in [("everyone", true), ("trusted", false), ("inherit", false)] {
        let response = write(&mut owner, Method::PATCH, TRUST, json!({"mode":mode})).await;
        assert_eq!(response.json()["mode"], mode);
        assert_eq!(permits().await.unwrap(), wakes);
    }
    write(
        &mut owner,
        Method::PATCH,
        &path,
        json!({"listenToEveryone":true}),
    )
    .await;
    assert_eq!(
        owner.send(get(&path)).await.json()["listenToEveryone"],
        true
    );
    assert!(permits().await.unwrap());
}

#[tokio::test]
async fn agent_presence_is_polled_persisted_and_filtered_and_runtime_is_self_reported() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let mut admin = a.sign_in(DAVID).await;
    let mut peer = a.sign_in(JZ).await;
    let created = create(&mut owner).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let token = created["secret"].as_str().unwrap();
    let profile = format!("/api/v1/agents/{id}");
    let mut bot = a.anonymous();
    let me = bot.send(bearer(get("/agents/me"), token)).await;
    assert_eq!(me.json()["presence"]["health"], "offline", "{}", me.text());
    assert!(me.json()["presence"]["last_seen_at"].is_string());
    let patch = |value: Value| {
        bearer(
            json_body(Method::PATCH, "/agents/me", &json!({"runtime":value})),
            token,
        )
    };
    let metadata = json!({"harness":"Remote","model":"test","tools":["search"],"notes":"A\nB"});
    let r = bot.send(patch(metadata.clone())).await;
    assert_eq!(r.json()["runtime"], metadata, "{}", r.text());
    assert_eq!(
        bot.send(patch(json!({"model":"bad\nvalue"}))).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(owner.send(get(&profile)).await.json()["runtime"], metadata);
    assert_eq!(
        bot.send(bearer(get("/agents/me"), token)).await.json()["runtime"],
        metadata
    );
    assert!(bot.send(patch(Value::Null)).await.json()["runtime"].is_null());
    assert!(owner.send(get(&profile)).await.json()["runtime"].is_null());
    let poll = bot
        .send(bearer(get("/agents/events?mode=joined&since=0"), token))
        .await;
    assert_eq!(poll.status, StatusCode::OK, "{}", poll.text());
    let mine = bot
        .send(bearer(get("/agents/presence"), token))
        .await
        .json();
    assert_eq!(mine["agents"].as_array().unwrap().len(), 1);
    let p = &mine["agents"][0]["presence"];
    assert_eq!(p["health"], "active");
    assert_eq!(p["cursor"], 0);
    assert_eq!(p["waiting"], false);
    assert_eq!(
        p["listens"],
        json!({"mode":"joined","channel_ids":[ALL_TALK]})
    );
    let list = owner.send(get(LISTENERS)).await.json();
    assert_eq!(list["agents"].as_array().unwrap().len(), 1);
    assert_eq!(
        list["agents"][0]["presence"]["listens"]["channelIds"],
        json!([ALL_TALK])
    );
    assert_eq!(
        admin.send(get(LISTENERS)).await.json()["agents"][0]["id"],
        id
    );
    assert_eq!(peer.send(get(LISTENERS)).await.json()["agents"], json!([]));
    let visible = peer.send(get(&profile)).await;
    assert_eq!(visible.status, StatusCode::OK);
    assert!(visible.json()["presence"].is_null());
    assert!(visible.json()["agent"]["presence"].is_null());
    assert!(visible.json()["listenToEveryone"].is_null());
    assert_eq!(
        owner.send(get(&profile)).await.json()["listenToEveryone"],
        false
    );
    for path in ["events", "events/stream"] {
        for ids in ["general", "", "3,x", "3.5"] {
            let path = format!("/agents/{path}?channel_ids={ids}");
            let refused = bot.send(bearer(get(&path), token)).await;
            assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{path}");
        }
    }
    let poll = bot
        .send(bearer(
            get(&format!("/agents/events?channel_ids={ALL_TALK},1")),
            token,
        ))
        .await;
    assert_eq!(poll.status, StatusCode::OK, "{}", poll.text());
    a.booted.app.agent_presence.flush(a.db()).await.unwrap();
    let now = a.db().env().now();
    let reloaded = a
        .db()
        .read(move |conn| {
            campfire_app::state::agent_presence::State::default().for_viewer(conn, id, KEVIN, now)
        })
        .await
        .unwrap();
    assert_eq!(reloaded.waiting, None);
    let listens = reloaded.listens.unwrap();
    assert_eq!(listens.mode, campfire_api_types::ListenMode::Channels);
    assert_eq!(listens.channel_ids, vec![ALL_TALK]);
    a.db()
        .write(|tx| campfire_db::Room::find(tx.conn(), ALL_TALK)?.revoke_from(tx, &[KEVIN, DAVID]))
        .await
        .unwrap();
    for viewer in [&mut owner, &mut admin] {
        assert_eq!(
            viewer.send(get(LISTENERS)).await.json()["agents"][0]["presence"]["listens"]["channelIds"],
            json!([])
        );
        assert_eq!(
            viewer.send(get(&profile)).await.json()["presence"]["listens"]["channelIds"],
            json!([])
        );
    }
    assert_eq!(
        bot.send(bearer(get("/agents/me"), token)).await.json()["presence"]["listens"]["channel_ids"],
        json!([])
    );
}

#[tokio::test]
async fn agent_invite_serializes_competing_names_for_the_last_use() {
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let issued = invite(&mut owner).await;
    let request = |name: &str| {
        json_body(
            Method::POST,
            "/agents/join",
            &json!({"code":issued["code"],"name":name}),
        )
    };
    let (mut a1, mut a2) = (a.anonymous(), a.anonymous());
    let (first, second) = tokio::join!(a1.send(request("First")), a2.send(request("Second")));
    let mut statuses = [first.status, second.status];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::CREATED, StatusCode::NOT_FOUND]);
    assert_eq!(
        owner.send(get(INVITES)).await.json()["invites"][0]["usesCount"],
        1
    );
    assert_eq!(
        owner.send(get(ROOT)).await.json()["agents"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn agent_invite_status_and_join_share_a_rate_limit_and_never_cache_failures() {
    let a = app().await.expect("restored seed");
    let status = "/agents/join/unknown";
    for _ in 0..30 {
        let reply = a.anonymous().send(get(status)).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert!(reply.header("cache-control").unwrap().contains("no-store"));
    }
    let body = json!({"code":"unknown", "name":"Listener"});
    for request in [json_body(Method::POST, "/agents/join", &body), get(status)] {
        let reply = a.anonymous().send(request).await;
        assert_eq!(
            reply.status,
            StatusCode::TOO_MANY_REQUESTS,
            "{}",
            reply.text()
        );
        assert!(reply.header("cache-control").unwrap().contains("no-store"));
    }
}

#[tokio::test]
async fn agent_presence_saves_a_first_poll_and_never_erases_a_later_visit() {
    use campfire_api_types::{AgentListens, ListenMode, ListenerHealth};
    use campfire_app::state::agent_presence::{Poll, State};
    let a = app().await.expect("restored seed");
    let mut owner = a.sign_in(KEVIN).await;
    owner.grant_sudo().await;
    let created = create(&mut owner).await;
    let id = created["agent"]["id"].as_i64().unwrap();
    let now = a.db().env().now();
    let listens = || AgentListens {
        mode: ListenMode::Addressed,
        channel_ids: vec![],
    };
    let load = |state: State| {
        a.db()
            .read(move |conn| state.for_viewer(conn, id, KEVIN, now))
    };
    let set_seen = |at: Option<campfire_db::Timestamp>| {
        a.db().write(move |tx| {
            tx.conn().execute(
                "UPDATE agents SET last_seen_at=? WHERE id=?",
                rusqlite::params![at, id],
            )?;
            Ok(())
        })
    };

    set_seen(None).await.unwrap();
    let unloaded = State::default();
    unloaded.polled(id, Poll::start(now), listens(), Some(0), false);
    unloaded.flush(a.db()).await.unwrap();
    let saved = load(State::default()).await.unwrap();
    assert_eq!(saved.health, ListenerHealth::Active);
    assert_eq!(saved.cursor, Some(0));
    assert_eq!(saved.last_seen_at, Some(now.to_wire()));

    set_seen(None).await.unwrap();
    let never_seen = State::default();
    assert_eq!(load(never_seen.clone()).await.unwrap().last_seen_at, None);
    set_seen(Some(now)).await.unwrap();
    never_seen.polled(id, Poll::start(now), listens(), Some(0), false);
    never_seen.flush(a.db()).await.unwrap();
    let saved = load(State::default()).await.unwrap();
    assert_eq!(saved.last_seen_at, Some(now.to_wire()));
}
