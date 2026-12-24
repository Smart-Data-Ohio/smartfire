//! Which requests may send more than the kit's default body limit (`server::body_limits`).
use campfire_db::models::channel_webhook::ChannelWebhook;
use campfire_db::models::workspace_invite::{InviteExpiry, WorkspaceInvite};
use campfire_db::{AgentGrant, NewGrant};
use campfire_kit::body::{DEFAULT_BODY_LIMIT, MAX_BUFFERED_BODY};
use campfire_kit::{Method, StatusCode};
use serde_json::json;

use super::agent_http_tests::{AGENT, SECRET, setup};
use super::presenters::test_support::{ALL_TALK, BENDER_KEY, DAVID, HQ, KEVIN, Req, TestApp};

const TOO_LARGE: StatusCode = StatusCode::PAYLOAD_TOO_LARGE;

fn large() -> Vec<u8> {
    vec![b'x'; DEFAULT_BODY_LIMIT + 1024 * 1024]
}

fn form(method: Method, path: &str, field: &str, bytes: &[u8]) -> Req {
    Req::new(method, path)
        .header("accept", "application/json")
        .multipart(&[], (field, "large.txt", "text/plain", bytes))
}

fn signup(path: &str, bytes: &[u8]) -> Req {
    let fields = [
        ("name", "New Person"),
        ("emailAddress", "new.person@example.com"),
        ("password", "secret123456"),
    ];
    Req::new(Method::POST, path)
        .header("accept", "application/json")
        .multipart(&fields, ("avatar", "large.txt", "text/plain", bytes))
}

async fn set_upload_limit(app: &TestApp, bytes: usize) {
    app.db()
        .write(move |tx| {
            tx.conn().execute(
                "UPDATE accounts SET settings=json_set(COALESCE(settings,'{}'),'$.upload_limit_bytes',?)",
                [bytes as i64],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn bots_and_agents_can_post_files_larger_than_the_default_body() {
    let app = setup().await.without_job_runner().await;
    app.db()
        .write(|tx| {
            AgentGrant::create(
                tx,
                NewGrant {
                    agent_id: AGENT,
                    capability: "post_messages".into(),
                    granted_by_id: DAVID,
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let mut guest = app.anonymous();
    let bot = |key: &str| format!("/rooms/{ALL_TALK}/{key}/messages");

    let posted = guest
        .send(form(Method::POST, &bot(BENDER_KEY), "attachment", &large()))
        .await;
    assert_eq!(posted.status, StatusCode::CREATED, "{}", posted.text());
    let message = posted.location().unwrap().rsplit('/').next().unwrap();
    let message = format!("{}/{message}", bot(BENDER_KEY));
    let replaced = guest
        .send(form(Method::PUT, &message, "attachment", &large()))
        .await;
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.text());
    // A form that names its method in `_method` is a POST until it's read.
    let overridden = Req::new(Method::POST, &message)
        .header("accept", "application/json")
        .multipart(
            &[("_method", "patch")],
            ("attachment", "large.txt", "text/plain", &large()),
        );
    let overridden = guest.send(overridden).await;
    assert_eq!(overridden.status, StatusCode::OK, "{}", overridden.text());
    for path in [bot("394959859-wrong"), message.replace("Bender", "Other")] {
        let refused = guest
            .send(form(Method::POST, &path, "attachment", &large()))
            .await;
        assert_eq!(refused.status, TOO_LARGE, "{path}");
    }

    let agent = format!("/rooms/{ALL_TALK}/agents/messages");
    for (secret, status) in [(SECRET, StatusCode::CREATED), ("unknown", TOO_LARGE)] {
        let reply = guest
            .send(
                form(Method::POST, &agent, "message[attachment]", &large())
                    .header("authorization", &["Bearer", secret].join(" ")),
            )
            .await;
        assert_eq!(reply.status, status, "{}", reply.text());
    }

    // A signed-in person can use the bot address too.
    let mut david = app.sign_in(DAVID).await;
    let reply = david
        .write(form(Method::POST, &bot("anything"), "attachment", &large()))
        .await;
    assert_ne!(reply.status, TOO_LARGE);
}

#[tokio::test]
async fn webhooks_can_send_files_larger_than_the_default_body() {
    let app = TestApp::boot().await.unwrap().without_job_runner().await;
    set_upload_limit(&app, 1024 * 1024).await;
    let (hook, token) = app
        .db()
        .write(|tx| ChannelWebhook::create(tx, HQ, DAVID, "Deployments"))
        .await
        .unwrap();
    let mut files = String::new();
    let file = "x".repeat(1024 * 1024);
    for i in 0..10 {
        files.push_str(&format!("--B\r\nContent-Disposition: form-data; name=\"files[{i}]\"; filename=\"{i}.txt\"\r\nContent-Type: text/plain\r\n\r\n{file}\r\n"));
    }
    files.push_str("--B--\r\n");
    for (id, token, status) in [
        (hook.id, token.as_str(), StatusCode::NO_CONTENT),
        (hook.id + 1, token.as_str(), TOO_LARGE),
        (hook.id, "unknown", TOO_LARGE),
    ] {
        let reply = app
            .anonymous()
            .send(
                Req::new(Method::POST, &format!("/api/webhooks/{id}/{token}"))
                    .header("content-type", "multipart/form-data; boundary=B")
                    .body(files.clone()),
            )
            .await;
        assert_eq!(reply.status, status, "{}", reply.text());
    }
}

#[tokio::test]
async fn avatars_larger_than_the_default_body_need_a_usable_link() {
    let app = TestApp::boot().await.unwrap().without_job_runner().await;
    let (code, invite, revoked) = app
        .db()
        .write(|tx| {
            let account = campfire_db::Account::first(tx.conn())?.unwrap();
            let (_, invite) = WorkspaceInvite::create(tx, DAVID, InviteExpiry::OneHour, None)?;
            let (old, revoked) = WorkspaceInvite::create(tx, DAVID, InviteExpiry::OneHour, None)?;
            WorkspaceInvite::revoke(tx, old.id)?;
            Ok((account.join_code, invite, revoked))
        })
        .await
        .unwrap();
    for (path, accepted) in [
        (format!("/api/v1/join/{code}"), true),
        (format!("/api/v1/invite/{invite}"), true),
        ("/api/v1/join/unknown".into(), false),
        (format!("/api/v1/invite/{revoked}"), false),
        ("/api/v1/invite/unknown".into(), false),
        // The workspace is already set up.
        ("/api/v1/first_run".into(), false),
    ] {
        let mut guest = app.anonymous();
        let reply = guest.write(signup(&path, &large())).await;
        assert_eq!(reply.status != TOO_LARGE, accepted, "{path}");
    }

    let new = TestApp::boot_seed("first_run").await.unwrap();
    let reply = new
        .anonymous()
        .send(signup("/api/v1/first_run", &large()))
        .await;
    assert_ne!(reply.status, TOO_LARGE);
}

#[tokio::test]
async fn every_file_in_a_form_has_the_workspace_limit() {
    let app = TestApp::boot().await.unwrap().without_job_runner().await;
    set_upload_limit(&app, 1024 * 1024).await;
    let mut guest = app.anonymous();
    let path = format!("/rooms/{ALL_TALK}/{BENDER_KEY}/messages");
    let bytes = vec![b'x'; 1024 * 1024 + 1];
    for field in ["attachment", "picture", "deeply[nested][file]"] {
        let refused = guest.send(form(Method::POST, &path, field, &bytes)).await;
        assert_eq!(refused.status, TOO_LARGE, "{field}");
    }
    let kept = guest
        .send(form(Method::POST, &path, "attachment", &bytes[1..]))
        .await;
    assert_eq!(kept.status, StatusCode::CREATED, "{}", kept.text());
}

#[tokio::test]
async fn forms_for_other_routes_have_the_default_limit() {
    let app = TestApp::boot().await.unwrap();
    let mut david = app.sign_in(DAVID).await;
    for path in ["/", "/nowhere", "/session", "/account/icons"] {
        let reply = david
            .write(form(Method::POST, path, "attachment", &large()))
            .await;
        assert_eq!(reply.status, TOO_LARGE, "{path}");
    }
    for path in ["/csp_reports", "/api/v1/session", "/oauth/token"] {
        let reply = app
            .anonymous()
            .send(
                Req::new(Method::POST, path)
                    .header("content-type", "application/json")
                    .body(large()),
            )
            .await;
        assert_eq!(reply.status, TOO_LARGE, "{path}");
    }
}

#[tokio::test]
async fn administrators_can_send_templates_larger_than_the_default_body() {
    let app = TestApp::boot().await.unwrap();
    for path in ["preview", "import"] {
        let path = format!("/api/v1/admin/templates/{path}");
        let request = |bytes: usize| {
            Req::new(Method::POST, &path).json_body(&json!({"contents": "x".repeat(bytes)}))
        };
        let mut david = app.sign_in(DAVID).await;
        david.grant_sudo().await;
        let reply = david.write(request(DEFAULT_BODY_LIMIT + 1)).await;
        assert_ne!(reply.status, TOO_LARGE, "{path}");
        // The endpoint has a limit of its own, and says so.
        let reply = david
            .write(request(campfire_api::templates::REQUEST_LIMIT))
            .await;
        assert!(
            reply.text().contains("Template request is too large"),
            "{path}: {}",
            reply.text()
        );
        for mut other in [app.anonymous(), app.sign_in(KEVIN).await] {
            let refused = other.write(request(DEFAULT_BODY_LIMIT + 1)).await;
            assert_eq!(refused.status, TOO_LARGE, "{path}");
        }
        // Neither can he once banned, or before finishing two-step verification.
        for change in [
            format!("UPDATE users SET status=2 WHERE id={DAVID}"),
            format!(
                "UPDATE users SET status=0 WHERE id={DAVID};
                 UPDATE sessions SET two_factor_verified_at=NULL WHERE user_id={DAVID}"
            ),
        ] {
            app.db()
                .write(move |tx| Ok(tx.conn().execute_batch(&change)?))
                .await
                .unwrap();
            let refused = david.write(request(DEFAULT_BODY_LIMIT + 1)).await;
            assert_eq!(refused.status, TOO_LARGE, "{path}");
        }
    }
}

#[tokio::test]
async fn the_mail_relay_can_send_messages_larger_than_the_default_body() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let app = TestApp::boot_frozen_with_env(&[
        ("INBOUND_EMAIL_DOMAIN", "mail.test"),
        ("RAILS_INBOUND_EMAIL_PASSWORD", "relay-password"),
    ])
    .await
    .unwrap()
    .without_job_runner()
    .await;
    let head =
        "Message-ID: <large@example.com>\r\nFrom: person@example.com\r\nTo: room@mail.test\r\n\r\n";
    for (password, bytes, status) in [
        (
            "relay-password",
            DEFAULT_BODY_LIMIT + 1,
            StatusCode::NO_CONTENT,
        ),
        (
            "relay-password",
            MAX_BUFFERED_BODY - head.len(),
            StatusCode::NO_CONTENT,
        ),
        ("relay-password", MAX_BUFFERED_BODY, TOO_LARGE),
        ("wrong", DEFAULT_BODY_LIMIT + 1, TOO_LARGE),
        ("wrong", 1, StatusCode::UNAUTHORIZED),
    ] {
        let credentials = STANDARD.encode(format!("actionmailbox:{password}"));
        let mut mail = head.as_bytes().to_vec();
        mail.resize(head.len() + bytes, b'x');
        let reply = app
            .anonymous()
            .send(
                Req::new(Method::POST, "/rails/action_mailbox/relay/inbound_emails")
                    .header("content-type", "message/rfc822")
                    .header("authorization", &format!("Basic {credentials}"))
                    .body(mail),
            )
            .await;
        assert_eq!(reply.status, status, "{password}, {bytes} bytes");
    }
}
