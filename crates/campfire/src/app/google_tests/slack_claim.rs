//! WS16 owner handoff: WS14g callbacks through HTTP, then Slack opt-in and ownership.
use super::*;
use crate::{
    controllers::presenters::test_support::{
        Reply, spa_auth_location, spa_auth_locations, with_fixed_render_secrets,
    },
    integrations::{
        slack::{self, conversations, users, writer},
        test_support::{FakeServer, Route},
    },
};
use campfire_db::models::slack::{SlackConnection, SlackWorkspace};
use campfire_db::models::slack_import::{Kind, Mode, NewImport, SlackImport};
use campfire_kit::{Crypto, RailsCrypto};
use http_body_util::BodyExt;
use std::net::SocketAddr;

const INPUT: &str = include_str!("slack_claim.json");
const NOW: &str = "2026-03-02T16:00:00Z";
mod boundaries;
mod review;
fn grant() -> String {
    ["fixture", "claim", "grant"].join("-")
}
const MODAL_OLDEST: &str = "1756828800.000000";
const MODAL_LATEST: &str = "1772467200.000000";
const PARENT_TS: &str = "1772380802.000001";
const REPLY_TS: &str = "1772380803.000001";

fn routes() -> Vec<Route> {
    let input: Value = serde_json::from_str(INPUT).unwrap();
    let route = |path: &str, value: Value| {
        Route::new("GET", "slack.com", path, 200).body(value.to_string())
    };
    let mut history = input["history"].clone();
    history[0]["ts"] = json!(PARENT_TS);
    let mut replies = input["replies"].clone();
    replies[0]["ts"] = json!(PARENT_TS);
    replies[1]["ts"] = json!(REPLY_TS);
    replies[1]["thread_ts"] = json!(PARENT_TS);
    vec![
        Route::new("POST", "slack.com", "/api/oauth.v2.access", 200).body(json!({"ok":true,"team":{"id":"TCLAIM","name":"Claim fixture"},"authed_user":{"id":"UCLAIM","access_token":grant(),"scope":slack::oauth::USER_SCOPES.join(",")}}).to_string()),
        route("/api/users.list?limit=1000", json!({"ok":true,"members":input["members"]})),
        route("/api/conversations.list?types=im%2Cmpim&exclude_archived=true&limit=1000", json!({"ok":true,"channels":[input["conversation"]]})),
        route(&format!("/api/conversations.history?channel=DCLAIM&oldest={MODAL_OLDEST}&limit=10"), json!({"ok":true,"messages":history})),
        route(&format!("/api/conversations.history?channel=DCLAIM&oldest={MODAL_OLDEST}&latest={MODAL_LATEST}&limit=1000"), json!({"ok":true,"messages":history})),
        route(&format!("/api/conversations.replies?channel=DCLAIM&ts={PARENT_TS}&oldest={MODAL_OLDEST}&latest={MODAL_LATEST}&limit=1000"), json!({"ok":true,"messages":replies})),
    ]
}
async fn app() -> (TestApp, Arc<Recorded>, FakeServer) {
    let (server, network) = slack::client::tests::fake(routes()).await;
    let auth =
        crate::controllers::presenters::test_support::repo_json("vectors/two_factor_views.json");
    let a = crate::test_support::with_auth_inputs(
        campfire_db::FixtureAuthInputs {
            totp_secret: "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP".into(),
            backup_codes: auth["codes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect(),
        },
        TestApp::boot_with_network_clock_and_env(
            network,
            Arc::new(campfire_kit::FrozenClock::new(NOW.parse().unwrap())),
            &[
                ("GOOGLE_CLIENT_ID", "test-client-id"),
                ("GOOGLE_CLIENT_SECRET", "FAKE-google-client-secret"),
                ("GOOGLE_SIGN_IN_DOMAINS", "smartdata.net"),
            ],
        ),
    )
    .await
    .expect("pinned default seed required")
    .without_job_runner()
    .await;
    let r = Arc::new(Recorded {
        response: Mutex::new(Err(())),
        calls: Mutex::new(vec![]),
        certs: Mutex::new(None),
        meanwhile: Mutex::new(None),
    });
    a.booted.app.google.install(SignIn::with_client(
        Config {
            client_id: "test-client-id".into(),
            client_secret: "FAKE-google-client-secret".into(),
            domains: vec!["smartdata.net".into()],
        },
        r.clone(),
    ));
    (a, r, server)
}
async fn arrange(a: &TestApp) -> i64 {
    let crypto = a.booted.app.ar_encryption.clone();
    let run_id = a
        .db()
        .write(move |tx| {
            tx.conn().execute("DELETE FROM google_identities", [])?;
            tx.conn().execute("DELETE FROM audit_logs", [])?;
            for table in [
                "users",
                "rooms",
                "messages",
                "channel_threads",
                "memberships",
                "thread_memberships",
                "slack_imports",
                "slack_import_records",
                "slack_workspaces",
                "slack_connections",
                "google_identities",
            ] {
                tx.conn()
                    .execute("DELETE FROM sqlite_sequence WHERE name=?", [table])?;
                tx.conn().execute(
                    "INSERT INTO sqlite_sequence(name,seq) VALUES(?,9000000000)",
                    [table],
                )?;
            }
            let w = SlackWorkspace::create(
                tx,
                &crypto,
                "fixture-client",
                "fixture-secret",
                Some(DAVID),
            )?;
            w.name_team(tx, &crypto, "TCLAIM", Some("Claim fixture"), None)?;
            let run = SlackImport::create(
                tx,
                NewImport {
                    workspace_id: w.id,
                    connection_id: None,
                    user_id: DAVID,
                    kind: Kind::Workspace,
                    mode: Mode::Import,
                    options: json!({}),
                },
            )?;
            tx.conn().execute(
                "UPDATE slack_imports SET status='completed' WHERE id=?",
                [run.id],
            )?;
            let input: Value = serde_json::from_str(INPUT).unwrap();
            slack::store::tests::save_directory(tx, w.id, &input["members"])?;
            users::map_page(
                tx,
                &run,
                &input["members"],
                false,
                &["smartdata.net".into()].into(),
            )?;
            Ok(run.id)
        })
        .await
        .unwrap();
    // Match Rails' commit boundary: active placeholders receive open rooms before
    // the conversation phase assigns memberships and mapping record IDs.
    a.db()
        .write(move |tx| {
            let run = SlackImport::find(tx.conn(), run_id)?.unwrap();
            let input: Value = serde_json::from_str(INPUT).unwrap();
            let ids = [json!("UCLAIM"), json!("UPEER")];
            let mut mapped = users::users_for(tx.conn(), &run, &ids)?;
            let room = conversations::resolve(
                tx,
                &run,
                &input["initial_conversation"],
                &ids,
                &mapped,
                false,
            )?
            .room
            .unwrap();
            let history = writer::history(
                tx,
                &run,
                &room,
                "CCLAIM",
                input["initial_history"].as_array().unwrap(),
                writer::Bounds::default(),
                &mut mapped,
            )?;
            writer::replies(
                tx,
                &run,
                &room,
                writer::Replies {
                    conversation: "CCLAIM",
                    parent_ts: "1700000000.000001",
                    parent_id: history.parents[0]["message_id"].as_i64().unwrap(),
                    messages: input["initial_replies"].as_array().unwrap(),
                    bounds: writer::Bounds::default(),
                    state: &mut json!({}),
                },
                &mut mapped,
            )?;
            Ok(mapped["UCLAIM"].id)
        })
        .await
        .unwrap()
}
async fn snapshot(a: &TestApp, id: i64, columns: Value) -> Value {
    let crypto = a.booted.app.ar_encryption.clone();
    a.db().read(move |db| {
        let mut state = json!({});
        for (table, columns) in columns.as_object().unwrap() {
            let predicate = match table.as_str() {
                "users" => format!("WHERE id={id}"),
                "memberships" => format!("WHERE user_id={id} OR room_id IN (SELECT record_id FROM slack_import_records WHERE record_type='Room')"),
                "messages" | "channel_threads" => "WHERE id>9000000000".into(),
                "thread_memberships" => "WHERE thread_id>9000000000".into(),
                _ => String::new(),
            };
            let columns: Vec<_> = columns.as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
            let select = columns.iter().map(|c|format!("\"{c}\"")).collect::<Vec<_>>().join(",");
            let order = if table == "google_identities" { "user_id" } else { "id" };
            let sql = format!("SELECT {select} FROM {table} {predicate} ORDER BY {order}");
            let rows = db.prepare(&sql)?.query_map([], |row| {
                let mut value = json!({});
                for (i, c) in columns.iter().enumerate() {
                    use rusqlite::types::Value as Sql;
                    value[*c] = match row.get::<_,Sql>(i)? {
                        Sql::Null => Value::Null,
                        Sql::Integer(n) => json!(n),
                        Sql::Real(n) => json!(n),
                        Sql::Text(s) if ["options","details"].contains(c) => serde_json::from_str(&s).unwrap(),
                        Sql::Text(s) => json!(s),
                        Sql::Blob(_) => panic!("unexpected blob"),
                    };
                }
                Ok(value)
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            state[table] = json!(rows);
        }
        state["sessions"] = json!(db.prepare("SELECT user_id,two_factor_verified_at,last_active_at FROM sessions WHERE user_id=? ORDER BY id")?.query_map([id], |r| Ok(json!({"user_id":r.get::<_,i64>(0)?,"two_factor_verified_at":r.get::<_,Option<String>>(1)?,"last_active_at":r.get::<_,String>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?);
        state["google_accounts"] = json!(db.query_row("SELECT COUNT(*) FROM google_accounts WHERE user_id=?", [id], |r| r.get::<_,i64>(0))?);
        let connection = SlackConnection::for_user(db,id)?;
        state["connection"] = match &connection {
            Some(c) => json!({"id":c.id,"slack_workspace_id":c.slack_workspace_id,"user_id":c.user_id,"slack_user_id":c.slack_user_id,"scopes":c.scopes,"disconnected_reason":c.disconnected_reason}),
            None => Value::Null,
        };
        let encrypted = connection.as_ref().map(|c| db.query_row("SELECT access_token FROM slack_connections WHERE id=?", [c.id], |r| r.get::<_,String>(0)).map(|token|token!=grant())).transpose()?;
        let token_matches = connection.as_ref().map(|c| c.access_token(&crypto).map(|token|token.as_deref()==Some(&grant()))).transpose()?;
        let user = campfire_db::User::find(db,id)?;
        state["credential_checks"] = json!({"password_absent":user.password_digest.is_none(),"token_matches":token_matches,"encrypted":encrypted,"enrolled":user.two_factor_enabled(db)?,"backup_count":db.query_row("SELECT COUNT(*) FROM two_factor_backup_codes b JOIN two_factor_credentials c ON c.id=b.two_factor_credential_id WHERE c.user_id=?", [id], |r|r.get::<_,i64>(0))?});
        Ok(state)
    }).await.unwrap()
}
// Actual TCP HTTP, with one browser cookie jar throughout. This is not Router::oneshot.
async fn send(
    b: &mut Browser<'_>,
    address: SocketAddr,
    method: Method,
    path: &str,
    params: &[(&str, &str)],
    bad_csrf: bool,
) -> Reply {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter().copied())
        .finish();
    exchange(b, address, method, path, Encoding::Form(body), bad_csrf).await
}
/// The SPA's JSON request for the same step, over the same real TCP connection and cookie jar.
async fn send_json(
    b: &mut Browser<'_>,
    address: SocketAddr,
    method: Method,
    path: &str,
    body: Value,
    bad_csrf: bool,
) -> Reply {
    exchange(
        b,
        address,
        method,
        path,
        Encoding::Json(body.to_string()),
        bad_csrf,
    )
    .await
}
enum Encoding {
    Form(String),
    Json(String),
}
async fn exchange(
    b: &mut Browser<'_>,
    address: SocketAddr,
    method: Method,
    path: &str,
    encoding: Encoding,
    bad_csrf: bool,
) -> Reply {
    let (accept, content_type, params) = match encoding {
        Encoding::Form(body) => ("text/html", "application/x-www-form-urlencoded", body),
        Encoding::Json(body) => ("application/json", "application/json", body),
    };
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
            .await
            .unwrap();
    let connection = tokio::spawn(connection);
    let mut request = axum::http::Request::builder()
        .method(method.clone())
        .uri(path)
        .header("Host", "campfire.test")
        .header("Accept", accept)
        .header("Cookie", b.cookie_header())
        .header("Connection", "close");
    let body = if method == Method::GET {
        String::new()
    } else {
        let csrf = if bad_csrf {
            "invalid".into()
        } else {
            b.real_authenticity_token()
                .expect("real CSRF cookie")
                .masked(None)
        };
        request = request
            .header("X-CSRF-Token", csrf)
            .header("Content-Type", content_type);
        params
    };
    let response = sender
        .send_request(
            request
                .body(http_body_util::Full::new(bytes::Bytes::from(body)))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    for cookie in headers.get_all("set-cookie") {
        b.absorb_cookie_header(cookie.to_str().unwrap().split(';').next().unwrap());
    }
    connection.await.unwrap().unwrap();
    Reply {
        status,
        headers,
        body,
    }
}
async fn drive(a: &TestApp, id: i64) {
    for _ in 0..100 {
        let db = a.db().clone();
        let network = a.booted.app.slack_network.clone();
        slack::jobs::perform_import(
            a.db().clone(),
            a.booted.app.ar_encryption.clone(),
            id,
            move |run, lease, token| async move {
                slack::runner::Runner::new(
                    slack::store::SqlStore {
                        db,
                        lease: Some(lease),
                        allowed_domains: ["smartdata.net".into()].into(),
                    },
                    slack::client::Client::with_network(token, None, false, network),
                    run,
                )
                .with_budget(std::time::Duration::ZERO)
                .step()
                .await
            },
        )
        .await
        .unwrap();
        let run = a
            .db()
            .read(move |db| SlackImport::find(db, id))
            .await
            .unwrap()
            .unwrap();
        if run.status == "completed" {
            return;
        }
        assert!(
            matches!(run.status.as_str(), "queued" | "running"),
            "{}",
            run.error.unwrap_or_default()
        );
    }
    panic!("personal fixture did not finish");
}
fn cookie_session(a: &TestApp, b: &Browser<'_>) -> Value {
    let raw = b
        .cookie_header()
        .split(';')
        .find_map(|p| {
            p.trim()
                .strip_prefix("_campfire_session=")
                .map(str::to_owned)
        })
        .unwrap();
    RailsCrypto::new(a.booted.app.secrets.clone())
        .decrypt_cookie(
            "_campfire_session",
            &rails_compat::cookies::unescape(&raw),
            a.booted.app.clock.now(),
        )
        .unwrap()
}
const CATALOG_SCAN: &str = "/api/v1/slack/catalog/scan";
const CATALOG: &str = "/api/v1/slack/catalog";
const IMPORT_START: &str = "/api/v1/slack/imports/start";
const PEER_ID: i64 = 712064548;

fn modal_claim_state(mut expected: Value, claimant: i64, import: i64) -> Value {
    // Preserve the recorded ownership comparisons after substituting the modal run for the two
    // legacy runs and moving the fetched Slack history inside the supported window.
    expected["slack_imports"].as_array_mut().unwrap().remove(1);
    expected["audit_logs"].as_array_mut().unwrap().remove(5);
    expected["slack_imports"][1]["id"] = json!(import);
    expected["slack_imports"][1]["options"] = json!({
        "conversation_ids":["DCLAIM"],"oldest":"2025-09-02T16:00:00.000000Z",
        "latest":"2026-03-02T16:00:00.000000Z","include_private":false,"room_targets":{},
        "window_preset":"6m","channel_names":{},"user_mappings":{"DCLAIM":{"UPEER":PEER_ID}},
        "catalog_conversations":[{
            "id":"DCLAIM","name":"Direct message","is_im":true,"is_mpim":false,"is_private":true,
            "num_members":null,"user":"UPEER","member_ids":["UCLAIM","UPEER"],"self_dm":false,
            "last_message_at":PARENT_TS
        }],
        "modal_workflow":true,"slack_owner_id":"UCLAIM"
    });
    let audit = &mut expected["audit_logs"][5];
    assert_eq!(audit["actor_id"], claimant);
    audit["target_id"] = json!(import);
    audit["target_label"] = json!(format!("SlackImport #{import}"));
    audit["details"]["window_preset"] = json!("6m");
    if expected["slack_imports"][1]["status"] == "completed" {
        let memberships = expected["memberships"].as_array_mut().unwrap();
        memberships.swap(5, 6);
        memberships[5]["id"] = json!(9000000006_i64);
        memberships[6]["id"] = json!(9000000007_i64);
    }
    for record in expected["slack_import_records"].as_array_mut().unwrap() {
        if record["slack_import_id"] == 9000000003_i64 {
            record["slack_import_id"] = json!(import);
            match record["slack_key"].as_str().unwrap() {
                "DCLAIM:1700000002.000001" => {
                    record["slack_key"] = json!(format!("DCLAIM:{PARENT_TS}"))
                }
                "DCLAIM:1700000003.000001" => {
                    record["slack_key"] = json!(format!("DCLAIM:{REPLY_TS}"))
                }
                "DCLAIM:user-712064548" => record["record_id"] = json!(9000000006_i64),
                "DCLAIM:user-9000000001" => record["record_id"] = json!(9000000007_i64),
                _ => {}
            }
        }
    }
    expected
}

#[tokio::test]
async fn google_callback_slack_opt_in_claim_matches_rails_over_real_http() {
    let expected = crate::controllers::presenters::test_support::repo_json(
        "vectors/slack/google_claim_http.json",
    );
    let (a, r, slack_server) = app().await;
    let claimant = arrange(&a).await;
    assert_eq!(
        snapshot(&a, claimant, expected["columns"].clone()).await,
        expected["initial"],
        "before first sign-in"
    );
    let listener = crate::test_support::bind_listener().await;
    let address = listener.local_addr().unwrap();
    let router = a.booted.router.clone().layer(axum::middleware::from_fn(
        |request: axum::extract::Request, next: axum::middleware::Next| async move {
            let mut entropy = [7; 64];
            if request.uri().path() == "/session/google" {
                entropy[..16].fill(1);
                entropy[16..32].fill(2);
                entropy[32..].fill(3);
            }
            // SPA cutover: the SPA starts sudo Google confirmation through the JSON API.
            if request.uri().path() == "/api/v1/sudo/google" {
                entropy[..16].fill(4);
                entropy[16..32].fill(5);
                entropy[32..].fill(6);
            }
            crate::test_support::with_oauth_entropy(
                entropy,
                with_fixed_render_secrets(next.run(request)),
            )
            .await
        },
    ));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut b = a.anonymous();
    let mut google = std::collections::BTreeMap::<String, String>::new();
    let mut slack_state = String::new();
    let mut personal = None;
    let code = rails_compat::totp::at(
        "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP",
        a.booted.app.clock.now().as_second(),
    )
    .unwrap();
    let mut differences = Vec::new();
    for row in expected["rows"].as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        if name == "slack-needs-sudo" {
            use crate::concerns::session_keys::{SUDO_TIMEOUT, SUDO_VERIFIED_KEY};
            use crate::controllers::spa::signed_out_contracts_tests::replace_session_value;

            // Keep the pinned HTTP and audit clock while making the sign-in's sudo expire.
            let expired_at = a.booted.app.clock.now().as_second() - SUDO_TIMEOUT.as_secs();
            replace_session_value(&a, &mut b, SUDO_VERIFIED_KEY, json!(expired_at));
        }
        match name {
            "preview-needs-opt-in" | "preview-csrf" | "preview-start" => {
                let reply = send_json(
                    &mut b,
                    address,
                    Method::POST,
                    CATALOG_SCAN,
                    json!({}),
                    name == "preview-csrf",
                )
                .await;
                if name == "preview-start" {
                    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
                    assert!(reply.json()["scanId"].is_number());
                } else {
                    assert_eq!(
                        reply.status,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "{}",
                        reply.text()
                    );
                    if name == "preview-needs-opt-in" {
                        assert_eq!(
                            reply.json()["error"]["message"],
                            "Connect your Slack account first."
                        );
                    }
                    assert_eq!(
                        snapshot(&a, claimant, expected["columns"].clone()).await,
                        row["state"]
                    );
                }
                continue;
            }
            "preview-complete" => {
                let catalog = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    loop {
                        let reply =
                            send_json(&mut b, address, Method::GET, CATALOG, json!({}), false)
                                .await;
                        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
                        let catalog = reply.json();
                        if catalog["status"] != "running" {
                            break catalog;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    }
                })
                .await
                .unwrap();
                assert_eq!(catalog["status"], "completed", "{catalog}");
                assert_eq!(catalog["conversations"][0]["id"], "DCLAIM");
                assert_eq!(
                    catalog["conversations"][0]["peers"][0]["suggestedUserId"],
                    PEER_ID
                );
                continue;
            }
            "import-start" => {
                let reply = send_json(&mut b, address, Method::POST, IMPORT_START, json!({
                    "window":"6m","conversations":[{"conversationId":"DCLAIM","userMappings":{"UPEER": PEER_ID}}]
                }), false).await;
                assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
                let body = reply.json();
                assert_eq!(body["notice"], "Import started.");
                let id = body["run"]["id"].as_i64().unwrap();
                assert_eq!(id, 9000000002, "only the modal import creates a run");
                assert_eq!(body["run"]["status"], "queued");
                assert_eq!(
                    snapshot(&a, claimant, expected["columns"].clone()).await,
                    modal_claim_state(row["state"].clone(), claimant, id)
                );
                personal = Some(id);
                continue;
            }
            "import-complete" => {
                let id = personal.unwrap();
                drive(&a, id).await;
                let reply = send_json(
                    &mut b,
                    address,
                    Method::GET,
                    &format!("/api/v1/slack/imports/{id}/status"),
                    json!({}),
                    false,
                )
                .await;
                assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
                assert_eq!(reply.json()["status"], "completed");
                assert_eq!(reply.json()["importedRooms"][0]["conversationId"], "DCLAIM");
            }
            _ => {}
        }
        let (method, path, params) = match name {
            "login" => (Method::GET, "/session/new".into(), vec![]),
            "google-csrf" | "google-start" => (Method::POST, "/session/google".into(), vec![]),
            "google-claim" | "google-sudo-confirm" => {
                let mut v = claims(&a, &google, "ws16-claim-subject", "jane@smartdata.net");
                v["name"] = json!("Google Jane");
                answer(&r, v);
                (
                    Method::GET,
                    format!(
                        "/session/google/callback?state={}&code=fixture-code",
                        crate::controllers::presenters::test_support::encode(&google["state"])
                    ),
                    vec![],
                )
            }
            "enrollment-setup" => (Method::GET, "/two_factor_setup".into(), vec![]),
            "enrollment-csrf" | "enrollment-confirm" => (
                Method::POST,
                "/two_factor_setup".into(),
                vec![("code", code.as_str())],
            ),
            "slack-needs-sudo" | "slack-start" | "slack-retry" => (
                Method::GET,
                "/slack/oauth/start?return_to=/slack/imports".into(),
                vec![],
            ),
            "sudo-prompt" => (Method::GET, "/sudo/new".into(), vec![]),
            "sudo-csrf" | "google-sudo-start" => (Method::POST, "/sudo/google".into(), vec![]),
            "slack-forged-state" | "slack-opt-in" | "slack-replay" => (
                Method::GET,
                format!(
                    "/slack/oauth/callback?state={}&code=fixture-slack-code",
                    crate::controllers::presenters::test_support::encode(
                        if name == "slack-forged-state" {
                            "forged"
                        } else {
                            &slack_state
                        }
                    )
                ),
                vec![],
            ),
            "import-complete" => (
                Method::GET,
                format!("/slack/imports/{}", personal.unwrap()),
                vec![],
            ),
            "enrollment-required"
            | "personal-unconnected"
            | "opt-in-alert"
            | "slack-expired-page"
            | "personal-connected"
            | "personal-final"
            | "replay-page" => (Method::GET, "/slack/imports".into(), vec![]),
            _ => panic!("unknown Rails interaction: {name}"),
        };
        // SPA cutover: the retained sign-in, setup and sudo pages now redirect to the SPA, and
        // the SPA enrolls and starts sudo Google confirmation through JSON. Each of these steps
        // asserts the retained page's redirect, then makes the SPA's request for the same step;
        // its body (and JSON media type) is the SPA's, so status, redirect, flash and ownership
        // are what is compared with Rails.
        let spa_step = matches!(
            name,
            "login"
                | "enrollment-setup"
                | "enrollment-csrf"
                | "enrollment-confirm"
                | "sudo-prompt"
                | "sudo-csrf"
                | "google-sudo-start"
        );
        let mut reply = match name {
            "login" | "enrollment-setup" | "sudo-prompt" => {
                let retained = send(&mut b, address, Method::GET, &path, &[], false).await;
                let spa = if name == "enrollment-setup" {
                    "http://campfire.test/app/two_factor/setup".to_owned()
                } else {
                    spa_auth_location(&format!("http://campfire.test{path}"))
                };
                assert_eq!(
                    (retained.status, retained.location()),
                    (StatusCode::FOUND, Some(spa.as_str())),
                    "{name}: retained page"
                );
                match name {
                    "login" => {
                        send(&mut b, address, Method::GET, "/app/session/new", &[], false).await
                    }
                    "enrollment-setup" => {
                        send_json(
                            &mut b,
                            address,
                            Method::GET,
                            "/api/v1/two_factor/setup",
                            json!({}),
                            false,
                        )
                        .await
                    }
                    _ => {
                        send_json(
                            &mut b,
                            address,
                            Method::GET,
                            "/api/v1/sudo",
                            json!({}),
                            false,
                        )
                        .await
                    }
                }
            }
            "enrollment-csrf" | "enrollment-confirm" => {
                send_json(
                    &mut b,
                    address,
                    Method::POST,
                    "/api/v1/two_factor/setup",
                    json!({ "code": code }),
                    name.ends_with("csrf"),
                )
                .await
            }
            "sudo-csrf" | "google-sudo-start" => {
                let mut reply = send_json(
                    &mut b,
                    address,
                    Method::POST,
                    "/api/v1/sudo/google",
                    json!({}),
                    name.ends_with("csrf"),
                )
                .await;
                // The SPA follows a navigate reply where the retained form redirected.
                if reply.status == StatusCode::OK {
                    assert_eq!(reply.json()["kind"], "navigate", "{name}");
                    let location = reply.json()["location"].as_str().unwrap().to_owned();
                    reply.status = StatusCode::FOUND;
                    reply
                        .headers
                        .insert(axum::http::header::LOCATION, location.parse().unwrap());
                }
                reply
            }
            _ => {
                send(
                    &mut b,
                    address,
                    method.clone(),
                    &path,
                    &params,
                    name.ends_with("csrf"),
                )
                .await
            }
        };
        match name {
            "enrollment-confirm" => {
                assert_eq!(reply.json()["kind"], "recoveryCodes", "{name}");
                assert_eq!(
                    reply.json()["codes"].as_array().unwrap().len(),
                    10,
                    "{name}"
                );
            }
            "sudo-prompt" => assert!(
                reply.json()["reauthentication"]["methods"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("google")),
                "{name}: {}",
                reply.text()
            ),
            _ => {}
        }
        let application_page =
            method == Method::GET && path.starts_with("/slack/imports") && row["status"] == 200;
        if application_page {
            assert_eq!(reply.status, StatusCode::FOUND, "{name}: classic alias");
            let location = reply.location().unwrap().to_owned();
            let expected_path = path.strip_prefix("/slack/imports").unwrap();
            assert_eq!(
                location,
                format!("http://campfire.test/app/settings/slack{expected_path}")
            );
            let path = url::Url::parse(&location).unwrap().path().to_owned();
            reply = send(&mut b, address, Method::GET, &path, &[], false).await;
        }
        assert_eq!(
            reply.status.as_u16() as u64,
            row["status"].as_u64().unwrap(),
            "{name}: status; {}",
            reply.text()
        );
        let mut expected_location = if row["location"] == "http://campfire.test/" {
            json!("http://campfire.test/app/")
        } else if path.starts_with("/slack/oauth/callback")
            && row["location"] == "http://campfire.test/slack/imports"
        {
            json!("http://campfire.test/app/settings/slack")
        } else {
            row["location"].clone()
        };
        // SPA cutover: redirects to retained auth pages now go to the SPA's pages.
        spa_auth_locations(&mut expected_location);
        if name == "google-sudo-start" {
            let original = expected_location
                .as_str()
                .unwrap()
                .strip_suffix("&prompt=login&max_age=0")
                .unwrap();
            let mut url = url::Url::parse(original).unwrap();
            url.query_pairs_mut()
                .extend_pairs([("prompt", "select_account"), ("max_age", "0")]);
            expected_location = json!(url.as_str());
        }
        // SPA cutover: a JSON-started sudo confirmation returns to the SPA, which resumes the
        // pending request (checked through the continue API below).
        if name == "google-sudo-confirm" {
            expected_location = json!("http://campfire.test/app/sudo/continue");
        }
        assert_eq!(
            json!(reply.location()),
            expected_location,
            "{name}: redirect"
        );
        let json_step = spa_step
            && reply
                .content_type()
                .is_some_and(|t| t.starts_with("application/json"));
        if !json_step {
            assert_eq!(
                json!(reply.content_type()),
                row["content_type"],
                "{name}: media type"
            );
        }
        if !application_page
            && !spa_step
            && !crate::form_contracts::same_page(&reply.text(), row["body"].as_str().unwrap())
        {
            let dir = std::env::temp_dir().join("claim-diff");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(format!("{name}.actual")), reply.body.clone()).unwrap();
            std::fs::write(
                dir.join(format!("{name}.expected")),
                row["body"].as_str().unwrap(),
            )
            .unwrap();
            differences.push(format!("{name}: body"));
        }
        let session = cookie_session(&a, &b);
        let flash = if reply.status.is_redirection() {
            session
                .get("flash")
                .and_then(|f| f.get("flashes"))
                .cloned()
                .unwrap_or(json!({}))
        } else {
            json!({})
        };
        assert_eq!(flash, row["flash"], "{name}: flash");
        assert_eq!(
            snapshot(&a, claimant, expected["columns"].clone()).await,
            personal.map_or_else(
                || row["state"].clone(),
                |id| modal_claim_state(row["state"].clone(), claimant, id)
            ),
            "{name}: ownership"
        );
        if name == "google-sudo-confirm" {
            // SPA cutover: the continue API names the request Rails redirected to, once.
            let continued = send_json(
                &mut b,
                address,
                Method::GET,
                "/api/v1/sudo/continue",
                json!({}),
                false,
            )
            .await;
            assert_eq!(
                continued.status,
                StatusCode::OK,
                "{name}: continue; {}",
                continued.text()
            );
            let retry = &continued.json()["retry"];
            assert_eq!(
                (
                    retry["method"].clone(),
                    format!("http://campfire.test{}", retry["path"].as_str().unwrap())
                ),
                (json!("GET"), row["location"].as_str().unwrap().to_owned()),
                "{name}: continue; {}",
                continued.text()
            );
        }
        if name == "google-start" || name == "google-sudo-start" {
            google = url::Url::parse(reply.location().unwrap())
                .unwrap()
                .query_pairs()
                .into_owned()
                .collect();
        }
        if name == "slack-start" || name == "slack-retry" {
            slack_state = url::Url::parse(reply.location().unwrap())
                .unwrap()
                .query_pairs()
                .find(|(k, _)| k == "state")
                .unwrap()
                .1
                .into_owned();
        }
    }
    server.abort();
    let _ = server.await;
    let mut calls = Vec::new();
    for (_, target, body) in r.calls.lock().unwrap().iter() {
        if target.ends_with("/token") {
            let form: std::collections::BTreeMap<_, _> = url::form_urlencoded::parse(body)
                .into_owned()
                .filter(|(k, _)| {
                    ["code", "redirect_uri", "grant_type", "code_verifier"].contains(&k.as_str())
                })
                .collect();
            calls.push(json!({"provider":"google","path":"/token","form":form}));
        } else {
            calls.push(json!({"provider":"google","path":"/oauth2/v3/certs"}));
        }
    }
    for request in slack_server.received() {
        let url = url::Url::parse(&format!("https://slack.com{}", request.target)).unwrap();
        if request.method == "POST" {
            let form: std::collections::BTreeMap<_, _> = url::form_urlencoded::parse(&request.body)
                .into_owned()
                .filter(|(k, _)| k != "client_secret")
                .collect();
            calls.push(json!({"provider":"slack","path":url.path(),"form":form}));
        } else {
            assert_eq!(
                request.header("authorization"),
                Some(["Bearer", &grant()].join(" ").as_str())
            );
            calls.push(json!({"provider":"slack","path":url.path(),"query":url.query_pairs().into_owned().collect::<std::collections::BTreeMap<_,_>>()}));
        }
    }
    assert_eq!(
        &calls[..4],
        &expected["calls"].as_array().unwrap()[..4],
        "recorded Google and Slack OAuth inputs"
    );
    assert_eq!(
        &calls[4..],
        [
            json!({"provider":"slack","path":"/api/users.list","query":{"limit":"1000"}}),
            json!({"provider":"slack","path":"/api/conversations.list","query":{"types":"im,mpim","exclude_archived":"true","limit":"1000"}}),
            json!({"provider":"slack","path":"/api/conversations.history","query":{"channel":"DCLAIM","oldest":MODAL_OLDEST,"limit":"10"}}),
            json!({"provider":"slack","path":"/api/conversations.history","query":{"channel":"DCLAIM","oldest":MODAL_OLDEST,"latest":MODAL_LATEST,"limit":"1000"}}),
            json!({"provider":"slack","path":"/api/conversations.replies","query":{"channel":"DCLAIM","ts":PARENT_TS,"oldest":MODAL_OLDEST,"latest":MODAL_LATEST,"limit":"1000"}})
        ],
        "exact modal scan and import requests"
    );
    println!(
        "Google → Slack claim HTTP parity: {} responses; 2 Google verifications; modal scan and import; {} ownership tables; {} byte mismatches",
        expected["rows"].as_array().unwrap().len(),
        expected["columns"].as_object().unwrap().len(),
        differences.len()
    );
    assert!(differences.is_empty(), "{differences:?}");
}
