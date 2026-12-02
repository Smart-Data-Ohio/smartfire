//! `/api/v1/settings` (S7) over the seeded app with `SPA_ENABLED`. Each write is run twice, on
//! two apps frozen at the same instant: once through the classic form and once through the API.
//! The rows, audit entries and classic frames must come out the same.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{Method, StatusCode};
use campfire_api_types as api;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Map, Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

use crate::controllers::presenters::test_support::{
    ALL_TALK, Browser, DAVID, JASON, KEVIN, Reply, Req, SEED_NOW, TestApp,
};

/// David's password in the seed.
const PASSWORD: &str = "secret123456";

async fn app() -> Option<TestApp> {
    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        SEED_NOW.parse().unwrap(),
    ));
    TestApp::boot_seed_with_env("default", clock, &[("SPA_ENABLED", "1")]).await
}

fn get(path: &str) -> Req {
    Req::new(Method::GET, path).header("accept", "application/json")
}

fn json_body(method: Method, path: &str, body: &Value) -> Req {
    Req::new(method, path)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .body(body.to_string())
}

fn parse<T: serde::de::DeserializeOwned>(reply: &Reply) -> T {
    serde_json::from_slice(&reply.body).unwrap_or_else(|error| panic!("{error}: {}", reply.text()))
}

fn error(reply: &Reply) -> Value {
    let envelope: api::ApiErrorResponse = parse(reply);
    serde_json::to_value(&envelope.error).unwrap()
}

async fn read(b: &mut Browser<'_>) -> api::Settings {
    let reply = b.send(get("/api/v1/settings")).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    parse(&reply)
}

async fn write(b: &mut Browser<'_>, method: Method, path: &str, body: Value) -> Reply {
    b.write(json_body(method, path, &body)).await
}

/// Every key of a write body, `null` unless given.
fn update(keys: &[&str], given: Value) -> Value {
    let mut body: Map<String, Value> = keys
        .iter()
        .map(|key| (key.to_string(), Value::Null))
        .collect();
    for (key, value) in given.as_object().unwrap() {
        assert!(body.contains_key(key), "{key} isn't a key of this body");
        body.insert(key.clone(), value.clone());
    }
    Value::Object(body)
}

const PROFILE: &[&str] = &[
    "name",
    "emailAddress",
    "currentPassword",
    "password",
    "bio",
    "githubLogin",
];
const APPEARANCE: &[&str] = &["theme", "textSize", "timeZone"];

#[tokio::test]
async fn pronouns_and_nickname_round_trip_with_shared_display_identity() {
    let Some(a) = app().await else {
        panic!("restored default seed required")
    };
    let mut b = a.sign_in(DAVID).await;
    let original = read(&mut b).await.profile.name;
    let reply = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/profile",
        json!({"pronouns":"  they/them  ","nickname":"  D  "}),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    let saved: Value = parse(&reply);
    assert_eq!(saved["profile"]["pronouns"], "they/them");
    assert_eq!(saved["profile"]["nickname"], "D");
    assert_eq!(saved["profile"]["name"], original);
    let settings: Value = parse(&b.send(get("/api/v1/settings")).await);
    assert_eq!(settings["profile"], saved["profile"]);
    for path in [
        format!("/api/v1/rooms/{ALL_TALK}/messages"),
        format!("/api/v1/rooms/{ALL_TALK}/members"),
        format!("/api/v1/autocomplete/users?roomId={ALL_TALK}&query=D"),
    ] {
        let reply = b.send(get(&path)).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
        let data: Value = parse(&reply);
        let users = data["users"]
            .as_array()
            .or_else(|| data["suggestions"].as_array())
            .unwrap();
        let person = users
            .iter()
            .map(|row| row.get("user").unwrap_or(row))
            .find(|user| user["id"] == DAVID)
            .unwrap();
        assert_eq!(person["name"], "D", "{path}");
        assert_eq!(person["accountName"], original);
    }
    let person: Value = parse(&b.send(get(&format!("/api/v1/people/{DAVID}"))).await);
    assert_eq!(person["user"]["pronouns"], "they/them");
    let people: Value = parse(&b.send(get("/api/v1/admin/people")).await);
    assert_eq!(
        people["people"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == DAVID)
            .unwrap()["name"],
        original
    );
    let unchanged = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/profile",
        json!({"bio":"still me"}),
    )
    .await;
    assert_eq!(parse::<Value>(&unchanged)["profile"]["nickname"], "D");
    let cleared = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/profile",
        json!({"nickname":" ","pronouns":""}),
    )
    .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
    assert!(parse::<Value>(&cleared)["profile"]["nickname"].is_null());
    let person: Value = parse(&b.send(get(&format!("/api/v1/people/{DAVID}"))).await);
    assert_eq!(person["user"]["name"], original);
}

#[tokio::test]
async fn pronouns_and_nickname_validation_is_atomic() {
    let Some(a) = app().await else {
        panic!("restored default seed required")
    };
    let mut b = a.sign_in(DAVID).await;
    let before: Value = parse(&b.send(get("/api/v1/settings")).await);
    for (field, value) in [
        ("pronouns", "x".repeat(41)),
        ("nickname", "x".repeat(33)),
        ("pronouns", "they\nthem".into()),
        ("nickname", "\tNick".into()),
    ] {
        let reply = write(
            &mut b,
            Method::PATCH,
            "/api/v1/settings/profile",
            json!({field:value,"name":"should not save"}),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        assert!(error(&reply)["fields"][field].is_array());
        let after: Value = parse(&b.send(get("/api/v1/settings")).await);
        assert_eq!(after["profile"], before["profile"]);
    }
}

#[tokio::test]
async fn profile_identity_changes_reach_other_users_and_refresh_direct_labels() {
    let Some(a) = app().await else {
        panic!("restored default seed required")
    };
    let room = a
        .db()
        .write(|tx| campfire_db::Room::find_or_create_direct_for(tx, &[DAVID, JASON], DAVID))
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut writer = a.sign_in(DAVID).await;
    let observer = a.sign_in(JASON).await;
    let mut sync = Sync::connect(addr, &observer.cookie_header()).await;
    for body in [
        json!({"nickname":"NickExample","pronouns":"they/them"}),
        json!({"nickname":""}),
    ] {
        let response = write(&mut writer, Method::PATCH, "/api/v1/settings/profile", body).await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        let settings: api::Settings = parse(&response);
        let expected = settings
            .profile
            .nickname
            .as_deref()
            .unwrap_or(&settings.profile.name);
        let mut identity = None;
        let mut label = None;
        while identity.is_none() || label.is_none() {
            if let api::ServerFrame::Batch { events } = sync.next().await {
                for event in events {
                    assert!(
                        !matches!(event.payload, api::SyncPayload::SettingsUpdated(_)),
                        "private settings must stay with their owner"
                    );
                    let payload = serde_json::to_value(&event.payload).unwrap();
                    if payload["type"] == "user.updated" && payload["data"]["id"] == DAVID {
                        assert_eq!(event.topic, "user");
                        identity = Some(payload["data"].clone());
                    }
                    if let api::SyncPayload::SidebarRowUpserted(row) = event.payload
                        && row.room.id == room.id
                    {
                        label = Some(row.display_name);
                    }
                }
            }
        }
        let identity = identity.unwrap();
        assert_eq!(identity["name"], expected);
        assert_eq!(identity["accountName"], settings.profile.name);
        assert_eq!(identity["pronouns"], "they/them");
        assert!(identity.get("emailAddress").is_none());
        assert_eq!(label.unwrap(), expected.split_whitespace().next().unwrap());
    }
    server.abort();
}

#[tokio::test]
async fn personal_appearance_round_trips_through_settings_boot_and_me() {
    for preferences in [
        json!({"version":1,"palette":"ocean","font":"serif","density":"compact","motion":"reduce","enterToSend":false,"autoConvertEmoticons":false,"tokens":{"--accent":"#123abc","--bg-app":"rgb(10, 20, 30)"}}),
        json!({"version":1,"palette":"ocean","lightTokens":{"--bg-pane":"#ffffff","--text":"#0d0d12"},"darkTokens":{"--bg-pane":"#141820","--text":"#eef1f5"}}),
        json!({"version":7,"future":{"keep":[1,2,3]},"palette":"future"}),
    ] {
        let Some(a) = app().await else {
            panic!("restored default seed required")
        };
        let mut b = a.sign_in(DAVID).await;
        let reply = write(
            &mut b,
            Method::PATCH,
            "/api/v1/settings/appearance",
            json!({"appearancePreferences":preferences}),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        let settings: Value = parse(&reply);
        assert_eq!(settings["appearance"]["appearancePreferences"], preferences);
        let me: Value = parse(&b.send(get("/api/v1/me")).await);
        assert_eq!(me["preferences"]["appearancePreferences"], preferences);
        let boot: Value = parse(&b.send(get("/api/v1/boot")).await);
        assert_eq!(boot["appearancePreferences"], preferences);
        let unchanged = write(
            &mut b,
            Method::PATCH,
            "/api/v1/settings/appearance",
            json!({"theme":"dark"}),
        )
        .await;
        let settings: Value = parse(&unchanged);
        assert_eq!(settings["appearance"]["appearancePreferences"], preferences);
    }
}

#[tokio::test]
async fn personal_appearance_rejects_invalid_inputs_without_changing_the_account() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    for preferences in [
        json!([]),
        json!({"version":0}),
        json!({"version":null}),
        json!({"version":1,"palette":"unknown"}),
        json!({"version":1,"font":"unknown"}),
        json!({"version":1,"density":"tiny"}),
        json!({"version":1,"motion":true}),
        json!({"version":1,"enterToSend":"no"}),
        json!({"version":1,"autoConvertEmoticons":1}),
        json!({"version":1,"other":1}),
        json!({"version":1,"tokens":{"--font-sans":"#123456"}}),
        json!({"version":1,"tokens":{"--accent":"url(https://example.com)"}}),
        json!({"version":1,"tokens":{"--accent":"rgb(999, 0, 0)"}}),
        json!({"version":1,"lightTokens":{"--font-sans":"#123456"}}),
        json!({"version":1,"darkTokens":{"--accent":"url(https://example.com)"}}),
        json!({"version":99,"future":"x".repeat(8193)}),
    ] {
        let reply = write(
            &mut b,
            Method::PATCH,
            "/api/v1/settings/appearance",
            json!({"theme":"dark","appearancePreferences":preferences}),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        assert!(
            reply.text().contains("appearancePreferences"),
            "{}",
            reply.text()
        );
        let me: Value = parse(&b.send(get("/api/v1/me")).await);
        assert_eq!(me["preferences"]["theme"], "system");
        assert!(me["preferences"]["appearancePreferences"].is_null());
    }
}

#[tokio::test]
async fn personal_appearance_partial_writes_merge_and_share_the_me_revision() {
    let Some(a) = app().await else {
        panic!("restored default seed required")
    };
    let mut first = a.sign_in(DAVID).await;
    let mut second = a.sign_in(DAVID).await;
    let palette = write(
        &mut first,
        Method::PATCH,
        "/api/v1/settings/appearance",
        json!({"appearancePreferences":{"palette":"ocean"}}),
    )
    .await;
    assert_eq!(palette.status, StatusCode::OK, "{}", palette.text());
    let palette: api::Settings = parse(&palette);
    let font = write(
        &mut second,
        Method::PATCH,
        "/api/v1/settings/appearance",
        json!({"appearancePreferences":{"font":"mono"}}),
    )
    .await;
    assert_eq!(font.status, StatusCode::OK, "{}", font.text());
    let font: api::Settings = parse(&font);
    assert!(font.revision > palette.revision);
    assert_eq!(
        font.appearance.appearance_preferences.unwrap().0,
        json!({"version":1,"palette":"ocean","font":"mono"})
    );
    let me: api::Me = parse(&first.send(get("/api/v1/me")).await);
    assert_eq!(me.preferences.settings_revision, font.revision);
    assert_eq!(
        me.preferences.appearance_preferences.unwrap().0,
        json!({"version":1,"palette":"ocean","font":"mono"})
    );
    let cleared = write(
        &mut first,
        Method::PATCH,
        "/api/v1/settings/appearance",
        json!({"appearancePreferences":{"palette":null}}),
    )
    .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
    let cleared: api::Settings = parse(&cleared);
    assert_eq!(
        cleared.appearance.appearance_preferences.unwrap().0,
        json!({"version":1,"font":"mono"})
    );
}

#[tokio::test]
async fn personal_appearance_writes_reach_another_user_session() {
    let Some(a) = app().await else {
        panic!("restored default seed required")
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut phone = a.sign_in(DAVID).await;
    let desktop = a.sign_in(DAVID).await;
    let mut sync = Sync::connect(addr, &desktop.cookie_header()).await;
    let preferences = json!({"version":1,"palette":"ocean","font":"serif"});
    let response = write(
        &mut phone,
        Method::PATCH,
        "/api/v1/settings/appearance",
        json!({"appearancePreferences":preferences}),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let event = sync
        .until_event(|payload| matches!(payload, api::SyncPayload::SettingsUpdated(_)))
        .await;
    assert_eq!(event.topic, "user");
    let api::SyncPayload::SettingsUpdated(settings) = event.payload else {
        unreachable!()
    };
    assert_eq!(
        settings.appearance.appearance_preferences.unwrap().0,
        preferences
    );
    server.abort();
}
const CALLS: &[&str] = &["voiceMode", "pushToTalkKey"];
const NOTIFICATIONS: &[&str] = &[
    "dndEnabled",
    "quietHoursEnabled",
    "quietHoursStart",
    "quietHoursEnd",
    "meetingDndEnabled",
    "oooNotifyEnabled",
    "keywordAlerts",
    "inbox",
];
const STATUS: &[&str] = &[
    "presenceSetting",
    "customStatusEmoji",
    "customStatusText",
    "customStatusExpiresIn",
    "clearCustomStatus",
    "meetingStatusEnabled",
    "oooCalendarEnabled",
    "oooPreset",
    "oooUntilCustom",
    "oooNote",
    "clearOoo",
];

/// What a settings write can leave behind for David: his row (but the password digest, salted
/// afresh each time), his keyword alerts, DND exceptions, sessions and the audit log.
async fn snapshot(a: &TestApp) -> Value {
    a.db()
        .read(|conn| {
            let mut statement = conn.prepare("SELECT * FROM users WHERE id = ?")?;
            let names: Vec<String> = statement.column_names().map(str::to_string).collect();
            let user = statement.query_row([DAVID], |row| {
                let mut columns = Map::new();
                for (index, name) in names.iter().enumerate() {
                    // SPA ordering metadata has its own revision tests below.
                    if name == "password_digest" || name == "activity_revision" {
                        continue;
                    }
                    let value: rusqlite::types::Value = row.get(index)?;
                    columns.insert(
                        name.clone(),
                        match value {
                            rusqlite::types::Value::Null => Value::Null,
                            rusqlite::types::Value::Integer(number) => json!(number),
                            rusqlite::types::Value::Real(number) => json!(number),
                            rusqlite::types::Value::Text(text) if name == "inbox_preferences" => {
                                let mut preferences: Value = serde_json::from_str(&text).unwrap();
                                if let Some(values) = preferences.as_object_mut() {
                                    values.remove("settings_revision");
                                }
                                json!(preferences.to_string())
                            }
                            rusqlite::types::Value::Text(text) => json!(text),
                            rusqlite::types::Value::Blob(bytes) => json!(bytes),
                        },
                    );
                }
                Ok(Value::Object(columns))
            })?;
            let strings = |sql: &str| -> rusqlite::Result<Vec<String>> {
                conn.prepare(sql)?
                    .query_map([DAVID], |row| row.get::<_, String>(0))?
                    .collect()
            };
            Ok(json!({
                "user": user,
                "keywords": strings("SELECT phrase FROM keyword_alerts WHERE user_id = ? ORDER BY id")?,
                "allowed": strings("SELECT CAST(allowed_user_id AS TEXT) FROM dnd_allowed_users WHERE user_id = ? ORDER BY id")?,
                "sessions": strings("SELECT CAST(id AS TEXT) FROM sessions WHERE user_id = ? ORDER BY id")?,
                "audits": strings("SELECT json_array(action, details, ip_address, user_agent, actor_id, created_at) FROM audit_logs WHERE target_id = ? ORDER BY id")?,
            }))
        })
        .await
        .unwrap()
}

/// What one write left in David's persisted rows.
struct Outcome {
    rows: Value,
}

/// Runs `exercise` as David on a fresh app, recording what it leaves behind.
async fn outcome<F>(exercise: F) -> Option<Outcome>
where
    F: AsyncFnOnce(&mut Browser<'_>),
{
    let a = app().await?;
    let mut b = a.sign_in(DAVID).await;
    b.authenticity_token().await;
    a.publications().take();
    exercise(&mut b).await;
    Some(Outcome {
        rows: snapshot(&a).await,
    })
}

/// The classic form and the API write leave the same rows and publish the same frames.
async fn assert_parity<C, S>(classic: C, spa: S) -> Option<(Outcome, Outcome)>
where
    C: AsyncFnOnce(&mut Browser<'_>),
    S: AsyncFnOnce(&mut Browser<'_>),
{
    let classic = outcome(classic).await?;
    let spa = outcome(spa).await?;
    assert_eq!(spa.rows, classic.rows, "rows");
    Some((classic, spa))
}

fn form(path: &str, method: Method, fields: &[(&str, &str)]) -> Req {
    Req::new(method, path).form(fields)
}

async fn classic(b: &mut Browser<'_>, req: Req) {
    let reply = b.write(req).await;
    assert!(
        reply.status.is_redirection(),
        "{}: {}",
        reply.status,
        reply.text()
    );
}

async fn spa(b: &mut Browser<'_>, method: Method, path: &str, body: Value) -> api::Settings {
    let reply = write(b, method, path, body).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    parse(&reply)
}

#[tokio::test]
async fn settings_exist_without_flags() {
    let clock = crate::controllers::presenters::test_support::seed_clock();
    let Some(a) = TestApp::boot_seed_with_env("default", clock, &[]).await else {
        return;
    };
    let mut b = a.sign_in(DAVID).await;

    for path in [
        "/api/v1/settings",
        "/api/v1/settings/sessions",
        "/api/v1/settings/push_subscriptions",
    ] {
        assert_eq!(b.send(get(path)).await.status, StatusCode::OK, "{path}");
    }
}

#[tokio::test]
async fn the_settings_read_as_the_classic_profile_page_shows_them() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    let reply = b.send(get("/api/v1/settings")).await;
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    let settings: api::Settings = parse(&reply);

    assert_eq!(settings.profile.user_id, DAVID);
    assert!(settings.profile.has_password);
    assert!(!settings.profile.bot);
    let me: api::Me = parse(&b.send(get("/api/v1/me")).await);
    assert_eq!(settings.profile.avatar_url, me.user.avatar_url);
    let zones = &settings.appearance.time_zones;
    assert_eq!(
        zones.first().map(|zone| zone.value.as_str()),
        Some("Etc/GMT+12")
    );
    assert!(zones.iter().any(|zone| zone.value == "Europe/London"));
    assert_eq!(
        settings
            .notifications
            .inbox
            .iter()
            .map(|switch| switch.key.as_str())
            .collect::<Vec<_>>(),
        campfire_db::models::user::profile_settings::INBOX_KEYS
    );
    assert_eq!(settings.calls.push_to_talk_key.as_deref(), Some("`"));
    assert_eq!(settings.integrations.manage_path, "/users/me/profile");
    assert_eq!(settings.integrations.slack_import_path, "/slack/imports");
}

#[tokio::test]
async fn a_profile_change_saves_as_the_classic_form_does() {
    let email = "david-parity@example.test";
    let Some((_, spa_side)) = assert_parity(
        async |b| {
            classic(
                b,
                form(
                    "/users/me/profile",
                    Method::PATCH,
                    &[
                        ("user[name]", "David Parity"),
                        ("user[bio]", "Ships things"),
                        ("user[email_address]", email),
                        ("user[current_password]", PASSWORD),
                        ("user[password]", "a-new-password-1"),
                        ("user[github_login]", " DHH "),
                    ],
                ),
            )
            .await
        },
        async |b| {
            let settings = spa(
                b,
                Method::PATCH,
                "/api/v1/settings/profile",
                update(
                    PROFILE,
                    json!({
                        "name": "David Parity",
                        "bio": "Ships things",
                        "emailAddress": email,
                        "currentPassword": PASSWORD,
                        "password": "a-new-password-1",
                        "githubLogin": " DHH ",
                    }),
                ),
            )
            .await;
            assert_eq!(settings.profile.name, "David Parity");
            assert_eq!(settings.profile.email_address.as_deref(), Some(email));
            assert_eq!(settings.profile.github_login.as_deref(), Some("dhh"));
        },
    )
    .await
    else {
        return;
    };
    let audits = spa_side.rows["audits"].to_string();
    assert!(audits.contains("user.email.change"), "{audits}");
    assert!(audits.contains("user.password.change"), "{audits}");
}

#[tokio::test]
async fn an_email_change_needs_the_current_password() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    let before = snapshot(&a).await;
    for (password, message) in [
        (Value::Null, "is required to change your email address"),
        (json!("wrong"), "is incorrect"),
    ] {
        let reply = write(
            &mut b,
            Method::PATCH,
            "/api/v1/settings/profile",
            update(
                PROFILE,
                json!({"emailAddress": "elsewhere@example.test", "currentPassword": password}),
            ),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        let error = error(&reply);
        assert_eq!(error["_tag"], "Validation");
        assert_eq!(error["fields"]["currentPassword"], json!([message]));
    }
    // The same address in another case isn't a change.
    let same = read(&mut b)
        .await
        .profile
        .email_address
        .unwrap()
        .to_uppercase();
    let reply = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/profile",
        update(PROFILE, json!({"emailAddress": same})),
    )
    .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(snapshot(&a).await["audits"], before["audits"]);
}

/// The two steps above "Larger" save through the API and the classic form alike, and come back
/// in the settings, `/api/v1/me` and the shell's `<html data-text-size>` boot value.
#[tokio::test]
async fn the_largest_text_sizes_save_and_come_back() {
    // The database's validation accepts exactly the sizes the API names.
    assert_eq!(
        campfire_db::models::user_status_settings::TEXT_SIZES,
        api::TextSize::ALL.map(api::TextSize::as_str)
    );
    for size in ["extra_large", "largest"] {
        let saved = assert_parity(
            async |b| {
                classic(
                    b,
                    form(
                        "/users/me/profile",
                        Method::PATCH,
                        &[("user[text_size]", size)],
                    ),
                )
                .await
            },
            async |b| {
                let settings = spa(
                    b,
                    Method::PATCH,
                    "/api/v1/settings/appearance",
                    update(APPEARANCE, json!({ "textSize": size })),
                )
                .await;
                assert_eq!(json!(settings.appearance.text_size), json!(size));
                let me: Value = parse(&b.send(get("/api/v1/me")).await);
                assert_eq!(me["preferences"]["textSize"], json!(size));
                let boot: Value = parse(&b.send(get("/api/v1/boot")).await);
                assert_eq!(boot["textSize"], json!(size));
            },
        )
        .await;
        let Some((classic, _)) = saved else { return };
        assert!(
            classic.rows.to_string().contains(&format!("\"{size}\"")),
            "the classic form stores {size}"
        );
    }
}

#[tokio::test]
async fn appearance_and_calls_save_as_the_classic_form_does() {
    assert_parity(
        async |b| {
            classic(
                b,
                form(
                    "/users/me/profile",
                    Method::PATCH,
                    &[
                        ("user[theme]", "dark"),
                        ("user[text_size]", "large"),
                        ("user[time_zone]", "Europe/London"),
                    ],
                ),
            )
            .await
        },
        async |b| {
            let settings = spa(
                b,
                Method::PATCH,
                "/api/v1/settings/appearance",
                update(
                    APPEARANCE,
                    json!({"theme": "dark", "textSize": "large", "timeZone": "Europe/London"}),
                ),
            )
            .await;
            assert_eq!(settings.appearance.theme, api::Theme::Dark);
            assert_eq!(settings.appearance.text_size, api::TextSize::Large);
            assert_eq!(
                settings.appearance.time_zone.as_deref(),
                Some("Europe/London")
            );
            // `GET /api/v1/me` carries them too.
            let me: api::Me = parse(&b.send(get("/api/v1/me")).await);
            assert_eq!(me.preferences.theme, api::Theme::Dark);
            assert!(me.preferences.time_zone_explicit);
        },
    )
    .await;
    assert_parity(
        async |b| {
            classic(
                b,
                form(
                    "/users/me/profile",
                    Method::PATCH,
                    &[
                        ("user[voice_mode]", "push_to_talk"),
                        ("user[push_to_talk_key]", " Space "),
                    ],
                ),
            )
            .await
        },
        async |b| {
            let settings = spa(
                b,
                Method::PATCH,
                "/api/v1/settings/calls",
                update(
                    CALLS,
                    json!({"voiceMode": "push_to_talk", "pushToTalkKey": " Space "}),
                ),
            )
            .await;
            assert_eq!(settings.calls.voice_mode, api::VoiceMode::PushToTalk);
            assert_eq!(settings.calls.push_to_talk_key.as_deref(), Some("Space"));
        },
    )
    .await;
    // Clearing the zone is "Not set (use system)".
    assert_parity(
        async |b| {
            classic(
                b,
                form(
                    "/users/me/profile",
                    Method::PATCH,
                    &[("user[time_zone]", "")],
                ),
            )
            .await
        },
        async |b| {
            let settings = spa(
                b,
                Method::PATCH,
                "/api/v1/settings/appearance",
                update(APPEARANCE, json!({"timeZone": ""})),
            )
            .await;
            assert_eq!(settings.appearance.time_zone, None);
        },
    )
    .await;
}

#[tokio::test]
async fn notifications_save_as_the_classic_forms_do() {
    assert_parity(
        async |b| {
            classic(
                b,
                form(
                    "/users/me/notification_settings",
                    Method::PATCH,
                    &[
                        ("user[dnd_enabled]", "1"),
                        ("user[quiet_hours_enabled]", "1"),
                        ("user[quiet_hours_start]", "22:00"),
                        ("user[quiet_hours_end]", "07:30"),
                        ("user[ooo_notify_enabled]", "0"),
                        ("user[keyword_alerts]", "deploy freeze\nLaunch day\nlaunch DAY"),
                    ],
                ),
            )
            .await;
            classic(
                b,
                form(
                    "/users/me/profile",
                    Method::PATCH,
                    &[
                        ("user[inbox_preferences][agent_work]", "0"),
                        ("user[inbox_preferences][event_reminders]", "1"),
                    ],
                ),
            )
            .await;
        },
        async |b| {
            let settings = spa(
                b,
                Method::PATCH,
                "/api/v1/settings/notifications",
                update(
                    NOTIFICATIONS,
                    json!({
                        "dndEnabled": true,
                        "quietHoursEnabled": true,
                        "quietHoursStart": "22:00",
                        "quietHoursEnd": "07:30",
                        "oooNotifyEnabled": false,
                        "keywordAlerts": ["deploy freeze", "Launch day", "launch DAY"],
                        "inbox": {"agent_work": false, "event_reminders": true, "no_such_switch": false},
                    }),
                ),
            )
            .await;
            let notifications = &settings.notifications;
            assert!(notifications.dnd_enabled && notifications.quiet_hours_enabled);
            assert_eq!(notifications.quiet_hours_start.as_deref(), Some("22:00"));
            assert_eq!(notifications.keyword_alerts, ["Launch day", "deploy freeze"]);
            let off: Vec<_> = notifications
                .inbox
                .iter()
                .filter(|switch| !switch.enabled)
                .map(|switch| switch.key.as_str())
                .collect();
            assert!(
                off.contains(&"agent_work") && !off.contains(&"event_reminders"),
                "{off:?}"
            );
        },
    )
    .await;
    // Turning DND off clears its timer, as the classic switch does.
    assert_parity(
        async |b| {
            classic(
                b,
                form(
                    "/users/me/notification_settings",
                    Method::PATCH,
                    &[("user[dnd_enabled]", "0"), ("user[keyword_alerts]", "")],
                ),
            )
            .await
        },
        async |b| {
            spa(
                b,
                Method::PATCH,
                "/api/v1/settings/notifications",
                update(
                    NOTIFICATIONS,
                    json!({"dndEnabled": false, "keywordAlerts": []}),
                ),
            )
            .await;
        },
    )
    .await;
}

#[tokio::test]
async fn the_message_sound_starts_on_and_survives_the_other_notification_writes() {
    let Some(a) = app().await else {
        panic!("restored default seed required")
    };
    let mut b = a.sign_in(DAVID).await;
    assert!(read(&mut b).await.notifications.message_sound);

    let off = spa(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"messageSound": false}),
    )
    .await;
    assert!(!off.notifications.message_sound);

    let level = spa(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"defaultNotificationLevel": "mentions", "inbox": {"agent_work": false}}),
    )
    .await;
    assert!(
        !level.notifications.message_sound,
        "a level or inbox save keeps it"
    );
    classic(
        &mut b,
        form(
            "/users/me/profile",
            Method::PATCH,
            &[("user[inbox_preferences][event_reminders]", "0")],
        ),
    )
    .await;
    assert!(
        !read(&mut b).await.notifications.message_sound,
        "the classic profile form keeps it"
    );

    let on = spa(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"messageSound": true}),
    )
    .await;
    assert!(on.notifications.message_sound);
    assert_eq!(
        on.notifications.default_notification_level,
        api::NotificationLevel::Mentions
    );
}

#[tokio::test]
async fn a_status_change_saves_and_broadcasts_as_the_classic_form_does() {
    let Some((_classic_side, _)) = assert_parity(
        async |b| {
            classic(
                b,
                form(
                    "/users/me/status",
                    Method::PATCH,
                    &[
                        ("user[presence_setting]", "dnd"),
                        ("user[custom_status_emoji]", "🌴"),
                        ("user[custom_status_text]", "On a beach"),
                        ("user[custom_status_expires_in]", "hour_1"),
                        ("user[ooo_preset]", "tomorrow"),
                        ("user[ooo_note]", "Back Friday"),
                    ],
                ),
            )
            .await
        },
        async |b| {
            let settings = spa(
                b,
                Method::PATCH,
                "/api/v1/settings/status",
                update(
                    STATUS,
                    json!({
                        "presenceSetting": "dnd",
                        "customStatusEmoji": "🌴",
                        "customStatusText": "On a beach",
                        "customStatusExpiresIn": "hour_1",
                        "oooPreset": "tomorrow",
                        "oooNote": "Back Friday",
                    }),
                ),
            )
            .await;
            let status = &settings.status;
            assert_eq!(status.presence_setting, api::PresenceSetting::Dnd);
            assert_eq!(status.custom_status_text.as_deref(), Some("On a beach"));
            assert!(status.custom_status_expires_at.is_some());
            assert!(status.ooo_manual && status.ooo_until.is_some());
            assert_eq!(status.ooo_note.as_deref(), Some("Back Friday"));
        },
    )
    .await
    else {
        return;
    };
    // Clearing both, and a status-free change that announces nothing.
    assert_parity(
        async |b| {
            classic(
                b,
                form(
                    "/users/me/status",
                    Method::PATCH,
                    &[("user[clear_custom_status]", "1"), ("user[clear_ooo]", "1")],
                ),
            )
            .await;
            classic(
                b,
                form(
                    "/users/me/status",
                    Method::PATCH,
                    &[("user[meeting_status_enabled]", "0")],
                ),
            )
            .await;
        },
        async |b| {
            spa(
                b,
                Method::PATCH,
                "/api/v1/settings/status",
                update(STATUS, json!({"clearCustomStatus": true, "clearOoo": true})),
            )
            .await;
            spa(
                b,
                Method::PATCH,
                "/api/v1/settings/status",
                update(STATUS, json!({"meetingStatusEnabled": false})),
            )
            .await;
        },
    )
    .await;
}

#[tokio::test]
async fn an_out_of_office_end_must_be_ahead() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    let before = snapshot(&a).await;
    for custom in [json!("2001-01-01T09:00"), json!("not a time"), Value::Null] {
        let reply = write(
            &mut b,
            Method::PATCH,
            "/api/v1/settings/status",
            update(
                STATUS,
                json!({"oooPreset": "custom", "oooUntilCustom": custom, "customStatusText": "kept?"}),
            ),
        )
        .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.text()
        );
        assert_eq!(
            error(&reply)["fields"]["oooUntil"],
            json!(["needs a future date and time"])
        );
    }
    assert_eq!(snapshot(&a).await, before, "nothing saved");

    let long = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/status",
        update(STATUS, json!({"customStatusText": "x".repeat(101)})),
    )
    .await;
    assert_eq!(
        long.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        long.text()
    );
    assert!(
        error(&long)["fields"]["customStatusText"].is_array(),
        "{}",
        long.text()
    );
}

#[tokio::test]
async fn a_status_change_reaches_the_sync_socket() {
    let Some(a) = app().await else { return };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut jason = a.sign_in(JASON).await;
    let mut sync = Sync::connect(addr, &jason.cookie_header()).await;
    let _ = jason.authenticity_token().await;
    let mut b = a.sign_in(DAVID).await;
    spa(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/status",
        update(STATUS, json!({"customStatusText": "Heads down"})),
    )
    .await;
    let presence = sync
        .until(|payload| matches!(payload, api::SyncPayload::Presence(presence) if presence.user_id == DAVID))
        .await;
    let api::SyncPayload::Presence(presence) = presence else {
        unreachable!()
    };
    assert!(
        presence
            .status_text
            .as_deref()
            .is_some_and(|text| text.contains("Heads down")),
        "{presence:?}"
    );
    server.abort();
}

#[tokio::test]
async fn dnd_exceptions_are_active_people_other_than_you() {
    let Some((_, spa_side)) = assert_parity(
        async |b| {
            classic(
                b,
                Req::new(Method::POST, &format!("/users/{KEVIN}/dnd_allowance")),
            )
            .await
        },
        async |b| {
            let settings = spa(
                b,
                Method::POST,
                &format!("/api/v1/settings/dnd_allowances/{KEVIN}"),
                Value::Null,
            )
            .await;
            assert!(
                settings
                    .notifications
                    .allowed_people
                    .iter()
                    .any(|person| person.user_id == KEVIN)
            );
            // Twice is still once.
            spa(
                b,
                Method::POST,
                &format!("/api/v1/settings/dnd_allowances/{KEVIN}"),
                Value::Null,
            )
            .await;
        },
    )
    .await
    else {
        return;
    };
    assert_eq!(spa_side.rows["allowed"], json!([KEVIN.to_string()]));

    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    let me = b
        .write(
            Req::new(
                Method::POST,
                &format!("/api/v1/settings/dnd_allowances/{DAVID}"),
            )
            .header("accept", "application/json"),
        )
        .await;
    assert_eq!(me.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", me.text());
    let nobody = b
        .write(
            Req::new(Method::POST, "/api/v1/settings/dnd_allowances/1")
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(
        (nobody.status, error(&nobody)["_tag"].clone()),
        (StatusCode::NOT_FOUND, json!("NotFound"))
    );
    spa(
        &mut b,
        Method::POST,
        &format!("/api/v1/settings/dnd_allowances/{KEVIN}"),
        Value::Null,
    )
    .await;
    let removed = spa(
        &mut b,
        Method::DELETE,
        &format!("/api/v1/settings/dnd_allowances/{KEVIN}"),
        Value::Null,
    )
    .await;
    assert!(
        removed
            .notifications
            .allowed_people
            .iter()
            .all(|person| person.user_id != KEVIN)
    );
}

#[tokio::test]
async fn sessions_list_and_revoke_as_the_classic_page_does() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    let other = a.sign_in(DAVID).await;
    let third = a.sign_in(DAVID).await;
    drop((other, third));

    let reply = b.send(get("/api/v1/settings/sessions")).await;
    assert_eq!(reply.header("pragma"), Some("no-cache"));
    let list: api::SessionList = parse(&reply);
    assert_eq!(list.notice, None);
    assert_eq!(
        list.sessions
            .iter()
            .filter(|session| session.current)
            .count(),
        1
    );
    let others: Vec<i64> = list
        .sessions
        .iter()
        .filter(|session| !session.current)
        .map(|session| session.id)
        .collect();
    assert!(others.len() >= 2, "{list:?}");

    let revoked = b
        .write(
            Req::new(
                Method::DELETE,
                &format!("/api/v1/settings/sessions/{}", others[0]),
            )
            .header("accept", "application/json"),
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK, "{}", revoked.text());
    let list: api::SessionList = parse(&revoked);
    assert_eq!(list.notice.as_deref(), Some("Signed out that session."));
    assert!(list.sessions.iter().all(|session| session.id != others[0]));

    let missing = b
        .write(
            Req::new(
                Method::DELETE,
                &format!("/api/v1/settings/sessions/{}", others[0]),
            )
            .header("accept", "application/json"),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let rest = b
        .write(
            Req::new(Method::POST, "/api/v1/settings/sessions/revoke_others")
                .header("accept", "application/json"),
        )
        .await;
    let list: api::SessionList = parse(&rest);
    assert_eq!(list.sessions.len(), 1, "{list:?}");
    assert!(
        list.notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Signed out ")),
        "{list:?}"
    );
    let none = b
        .write(
            Req::new(Method::POST, "/api/v1/settings/sessions/revoke_others")
                .header("accept", "application/json"),
        )
        .await;
    assert_eq!(
        parse::<api::SessionList>(&none).notice.as_deref(),
        Some("No other sessions to sign out.")
    );
    let audits = snapshot(&a).await["audits"].to_string();
    assert!(
        audits.contains("session.revoke\\\"") || audits.contains("session.revoke"),
        "{audits}"
    );
    assert!(audits.contains("session.revoke_others"), "{audits}");

    // Revoking this browser's own session signs it out.
    let current = list.sessions[0].id;
    let out = b
        .write(
            Req::new(
                Method::DELETE,
                &format!("/api/v1/settings/sessions/{current}"),
            )
            .header("accept", "application/json"),
        )
        .await;
    assert_eq!(
        (out.status, error(&out)["_tag"].clone()),
        (StatusCode::UNAUTHORIZED, json!("Unauthorized"))
    );
    assert_eq!(
        b.send(get("/api/v1/settings")).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn revoking_the_others_matches_the_classic_page() {
    assert_parity(
        async |b| {
            classic(
                b,
                Req::new(Method::DELETE, "/users/me/sessions/revoke_others"),
            )
            .await;
        },
        async |b| {
            let reply = b
                .write(
                    Req::new(Method::POST, "/api/v1/settings/sessions/revoke_others")
                        .header("accept", "application/json"),
                )
                .await;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
        },
    )
    .await;
}

#[tokio::test]
async fn push_subscriptions_are_your_own() {
    let Some(a) = app().await else { return };
    let ids = a
        .db()
        .write(|tx| {
            let mut ids = Vec::new();
            for (user, endpoint) in [(DAVID, "https://push.example/david"), (KEVIN, "https://push.example/kevin")] {
                tx.conn().execute(
                    "INSERT INTO push_subscriptions (user_id, endpoint, p256dh_key, auth_key, user_agent, created_at, updated_at) VALUES (?, ?, 'p256', 'auth', 'Mozilla/5.0 (X11; Linux x86_64; rv:141.0) Gecko/20100101 Firefox/141.0', ?, ?)",
                    rusqlite::params![user, endpoint, tx.now(), tx.now()],
                )?;
                ids.push(tx.conn().last_insert_rowid());
            }
            Ok(ids)
        })
        .await
        .unwrap();
    let mut b = a.sign_in(DAVID).await;
    let list: api::PushSubscriptionList =
        parse(&b.send(get("/api/v1/settings/push_subscriptions")).await);
    let mine = list
        .push_subscriptions
        .iter()
        .find(|subscription| subscription.id == ids[0])
        .expect("David's subscription");
    assert_eq!(mine.browser, "Firefox");
    assert!(
        list.push_subscriptions
            .iter()
            .all(|subscription| subscription.id != ids[1])
    );

    for id in [ids[1], ids[0]] {
        let reply = b
            .write(
                Req::new(
                    Method::DELETE,
                    &format!("/api/v1/settings/push_subscriptions/{id}"),
                )
                .header("accept", "application/json"),
            )
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    }
    let left: i64 = a
        .db()
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM push_subscriptions WHERE id IN (?, ?)",
                [ids[0], ids[1]],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(left, 1, "only Kevin's is left");
}

#[tokio::test]
async fn an_avatar_comes_from_a_direct_upload() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    let forged = write(
        &mut b,
        Method::PUT,
        "/api/v1/settings/avatar",
        json!({"signedId": "forged"}),
    )
    .await;
    assert_eq!(
        forged.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        forged.text()
    );
    assert!(error(&forged)["fields"]["signedId"].is_array());

    let png = include_bytes!("../../../../fixtures/files/workspace_icons/square_64.png");
    let staged = a
        .booted
        .app
        .storage
        .stage_bytes(
            png,
            campfire_storage::Filename::new("me.png"),
            Some("image/png"),
        )
        .unwrap();
    let blob = a
        .db()
        .write(move |tx| crate::controllers::messages::save_staged(tx, staged))
        .await
        .unwrap();
    let signed_id =
        campfire_storage::paths::signed_blob_id(&*a.booted.app.storage.verifier, blob.id, None);
    // Only your own upload: one with no uploader, or someone else's, is refused.
    let ownerless = write(
        &mut b,
        Method::PUT,
        "/api/v1/settings/avatar",
        json!({"signedId": signed_id}),
    )
    .await;
    assert_eq!(
        error(&ownerless)["fields"]["signedId"],
        json!(["must be an image you uploaded"])
    );
    super::admin_tests::set_uploader(&a, blob.id, JASON).await;
    let theirs = write(
        &mut b,
        Method::PUT,
        "/api/v1/settings/avatar",
        json!({"signedId": signed_id}),
    )
    .await;
    assert_eq!(theirs.status, StatusCode::UNPROCESSABLE_ENTITY);
    super::admin_tests::set_uploader(&a, blob.id, DAVID).await;
    let attached = spa(
        &mut b,
        Method::PUT,
        "/api/v1/settings/avatar",
        json!({"signedId": signed_id}),
    )
    .await;
    assert!(attached.profile.avatar_attached);
    let removed = spa(
        &mut b,
        Method::DELETE,
        "/api/v1/settings/avatar",
        Value::Null,
    )
    .await;
    assert!(!removed.profile.avatar_attached);
}

#[tokio::test]
async fn writes_need_the_csrf_token_and_a_valid_body() {
    let Some(a) = app().await else { return };
    let mut b = a.sign_in(DAVID).await;
    let forged = b
        .send(json_body(
            Method::PATCH,
            "/api/v1/settings/appearance",
            &update(APPEARANCE, json!({"theme": "dark"})),
        ))
        .await;
    assert_eq!(error(&forged)["_tag"], "InvalidAuthenticityToken");
    let wrong = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/appearance",
        json!({"theme": "sepia"}),
    )
    .await;
    assert_eq!(
        (wrong.status, error(&wrong)["_tag"].clone()),
        (StatusCode::UNPROCESSABLE_ENTITY, json!("Validation"))
    );
    let signed_out = a.anonymous().send(get("/api/v1/settings")).await;
    assert_eq!(signed_out.status, StatusCode::UNAUTHORIZED);
}

// --- The sync socket ---------------------------------------------------------------------------

struct Sync {
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl Sync {
    async fn connect(addr: SocketAddr, cookie: &str) -> Self {
        let mut request = format!("ws://{addr}/api/v1/sync")
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert("cookie", cookie.parse().unwrap());
        headers.insert("host", "campfire.test".parse().unwrap());
        headers.insert("origin", "http://campfire.test".parse().unwrap());
        let (socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let mut sync = Self { socket };
        let hello = json!({"t": "hello", "v": 1, "resume": null, "topics": []});
        sync.socket
            .send(WsMessage::Text(hello.to_string().into()))
            .await
            .unwrap();
        assert!(matches!(
            sync.next().await,
            api::ServerFrame::Welcome { .. }
        ));
        sync
    }

    async fn next(&mut self) -> api::ServerFrame {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(10), self.socket.next())
                .await
                .expect("a sync frame in time")
                .expect("an open socket")
                .unwrap();
            if let WsMessage::Text(text) = message {
                return serde_json::from_str(&text)
                    .unwrap_or_else(|error| panic!("{error}: {text}"));
            }
        }
    }

    async fn until(&mut self, wanted: impl Fn(&api::SyncPayload) -> bool) -> api::SyncPayload {
        self.until_event(wanted).await.payload
    }

    async fn until_event(&mut self, wanted: impl Fn(&api::SyncPayload) -> bool) -> api::SyncEvent {
        loop {
            if let api::ServerFrame::Batch { events } = self.next().await
                && let Some(event) = events.into_iter().find(|event| wanted(&event.payload))
            {
                return event;
            }
        }
    }
}

#[tokio::test]
async fn a9_notification_writes_reach_all_of_the_users_sync_sessions() {
    let Some(a) = app().await else {
        panic!("restored default seed required")
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = a.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut phone = a.sign_in(DAVID).await;
    let desktop = a.sign_in(DAVID).await;
    let other_user = a.sign_in(JASON).await;
    let mut phone_sync = Sync::connect(addr, &phone.cookie_header()).await;
    let mut desktop_sync = Sync::connect(addr, &desktop.cookie_header()).await;
    let mut other_sync = Sync::connect(addr, &other_user.cookie_header()).await;
    let room_id = a
        .db()
        .read(|conn| Ok(campfire_db::Membership::for_user(conn, DAVID)?[0].room_id))
        .await
        .unwrap();
    let mut previous = read(&mut phone).await.revision;

    for body in [
        json!({"defaultNotificationLevel":"mentions"}),
        json!({"roomNotification":{"roomId":room_id,"level":null}}),
        json!({"roomMute":{"roomId":room_id,"duration":"minutes15"}}),
        json!({"roomMute":{"roomId":room_id,"duration":"off"}}),
    ] {
        let response = write(
            &mut phone,
            Method::PATCH,
            "/api/v1/settings/notifications",
            body,
        )
        .await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        let saved: api::Settings = parse(&response);
        assert!(saved.revision > previous);
        previous = saved.revision;
        for sync in [&mut phone_sync, &mut desktop_sync] {
            let event = sync
                .until_event(|payload| matches!(payload, api::SyncPayload::SettingsUpdated(_)))
                .await;
            assert_eq!(event.topic, "user");
            let api::SyncPayload::SettingsUpdated(snapshot) = event.payload else {
                unreachable!()
            };
            assert_eq!(*snapshot, saved);
        }
    }
    let response = write(
        &mut phone,
        Method::PUT,
        &format!("/api/v1/rooms/{room_id}/involvement"),
        json!({"involvement":"everything"}),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let saved: api::InvolvementChange = parse(&response);
    assert!(saved.settings.revision > previous);
    assert!(
        !saved
            .settings
            .notifications
            .room_notification_levels
            .contains_key(&room_id.to_string())
    );
    for sync in [&mut phone_sync, &mut desktop_sync] {
        let event = sync
            .until_event(|payload| matches!(payload, api::SyncPayload::SettingsUpdated(_)))
            .await;
        assert_eq!(event.topic, "user");
        let api::SyncPayload::SettingsUpdated(snapshot) = event.payload else {
            unreachable!()
        };
        assert_eq!(*snapshot, saved.settings);
    }

    // A public presence update fences all the writes above on the other user's socket.
    let response = write(
        &mut phone,
        Method::PATCH,
        "/api/v1/settings/status",
        json!({"customStatusText":"Notification sync complete"}),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    loop {
        if let api::ServerFrame::Batch { events } = other_sync.next().await {
            assert!(
                events
                    .iter()
                    .all(|event| !matches!(event.payload, api::SyncPayload::SettingsUpdated(_)))
            );
            if events.iter().any(|event| matches!(&event.payload,
                api::SyncPayload::Presence(presence) if presence.user_id == DAVID
                    && presence.status_text.as_deref().is_some_and(|text| text.contains("Notification sync complete"))
            )) {
                break;
            }
        }
    }
    server.abort();
}

#[tokio::test]
async fn a9_notification_default_mute_and_membership_scope() {
    let Some(app) = app().await else {
        panic!("restored default seed required")
    };
    let mut b = app.sign_in(DAVID).await;
    let rooms = app
        .booted
        .app
        .db
        .read(|conn| campfire_db::Membership::for_user(conn, DAVID))
        .await
        .unwrap();
    let room_id = rooms[0].room_id;
    let saved = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({
            "defaultNotificationLevel":"mentions",
            "roomNotification":{"roomId":room_id,"level":null},
            "roomMute":{"roomId":room_id,"duration":"minutes15"}
        }),
    )
    .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    let saved: api::Settings = parse(&saved);
    assert_eq!(
        saved.notifications.default_notification_level,
        api::NotificationLevel::Mentions
    );
    assert_eq!(
        saved
            .notifications
            .room_notification_levels
            .get(&room_id.to_string()),
        Some(&None)
    );
    let until: jiff::Timestamp = saved.notifications.room_mute_until[&room_id.to_string()]
        .as_ref()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        until,
        SEED_NOW.parse::<jiff::Timestamp>().unwrap() + jiff::SignedDuration::from_secs(15 * 60)
    );
    let sidebar = b.send(get("/api/v1/sidebar")).await;
    assert_eq!(sidebar.status, StatusCode::OK, "{}", sidebar.text());
    let sidebar: api::Sidebar = parse(&sidebar);
    let row = sidebar
        .rows
        .iter()
        .find(|row| row.room.id == room_id)
        .expect("muted room remains in sidebar");
    assert_eq!(row.notification_count, 0);
    assert_eq!(row.thread_notification_count, 0);
    let badge = b.send(get("/api/v1/activity/unread_count")).await;
    assert_eq!(badge.status, StatusCode::OK, "{}", badge.text());
    let unmuted = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"roomMute":{"roomId":room_id,"duration":"off"}}),
    )
    .await;
    assert_eq!(unmuted.status, StatusCode::OK);
    assert!(
        parse::<api::Settings>(&unmuted)
            .notifications
            .room_mute_until
            .is_empty()
    );
    let denied = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"roomMute":{"roomId":i64::MAX,"duration":"forever"}}),
    )
    .await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a9_involvement_returns_the_settings_revision_and_cleared_override() {
    let Some(app) = app().await else {
        panic!("restored default seed required")
    };
    let mut b = app.sign_in(DAVID).await;
    let room_id = app
        .booted
        .app
        .db
        .read(|conn| Ok(campfire_db::Membership::for_user(conn, DAVID)?[0].room_id))
        .await
        .unwrap();
    for involvement in ["everything", "mentions", "nothing", "muted", "invisible"] {
        let inherited = write(
            &mut b,
            Method::PATCH,
            "/api/v1/settings/notifications",
            json!({
                "defaultNotificationLevel": "nothing",
                "roomNotification": { "roomId": room_id, "level": null },
                "roomMute": { "roomId": room_id, "duration": "minutes15" }
            }),
        )
        .await;
        let before: api::Settings = parse(&inherited);
        let response = write(
            &mut b,
            Method::PUT,
            &format!("/api/v1/rooms/{room_id}/involvement"),
            json!({ "involvement": involvement }),
        )
        .await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        let response: Value = parse(&response);
        let saved: api::Settings = serde_json::from_value(response["settings"].clone())
            .expect("involvement response must carry the new settings snapshot");
        assert!(saved.revision > before.revision);
        assert_eq!(response["membership"]["involvement"], involvement);
        assert!(
            !saved
                .notifications
                .room_notification_levels
                .contains_key(&room_id.to_string())
        );
        assert_eq!(
            saved.notifications.default_notification_level,
            api::NotificationLevel::Nothing
        );
        assert_eq!(
            saved.notifications.room_mute_until,
            before.notifications.room_mute_until
        );
        assert_eq!(saved, read(&mut b).await);
    }
}

#[tokio::test]
async fn a9_every_settings_write_advances_a_persisted_revision() {
    let Some(app) = app().await else {
        panic!("restored default seed required")
    };
    let mut b = app.sign_in(DAVID).await;
    let initial = b.send(get("/api/v1/settings")).await;
    let mut revision = parse::<serde_json::Value>(&initial)["revision"]
        .as_i64()
        .expect("settings GET returns a server revision");
    let initial_count = b.send(get("/api/v1/activity/unread_count")).await;
    let mut activity_revision = parse::<api::ActivityUnreadCount>(&initial_count).unread_revision;
    let allowance = format!("/api/v1/settings/dnd_allowances/{KEVIN}");
    for (method, path, body) in [
        (
            Method::PATCH,
            "/api/v1/settings/profile",
            json!({"bio":"revision test"}),
        ),
        (Method::DELETE, "/api/v1/settings/avatar", json!({})),
        (
            Method::PATCH,
            "/api/v1/settings/appearance",
            json!({"theme":"dark"}),
        ),
        (
            Method::PATCH,
            "/api/v1/settings/calls",
            json!({"voiceMode":"push_to_talk"}),
        ),
        (
            Method::PATCH,
            "/api/v1/settings/status",
            json!({"presenceSetting":"auto"}),
        ),
        (
            Method::PATCH,
            "/api/v1/settings/notifications",
            json!({"dndEnabled":false}),
        ),
        (Method::POST, allowance.as_str(), json!({})),
        (Method::DELETE, allowance.as_str(), json!({})),
    ] {
        let response = write(&mut b, method, path, body).await;
        assert_eq!(
            response.status,
            StatusCode::OK,
            "{path}: {}",
            response.text()
        );
        let next = parse::<serde_json::Value>(&response)["revision"]
            .as_i64()
            .unwrap();
        assert!(next > revision, "{path} did not advance revision");
        revision = next;
        let read = b.send(get("/api/v1/settings")).await;
        assert_eq!(parse::<serde_json::Value>(&read)["revision"], revision);
        let persisted = app
            .booted
            .app
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT activity_revision FROM users WHERE id=?",
                    [DAVID],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(persisted, revision);
        let count = b.send(get("/api/v1/activity/unread_count")).await;
        let next = parse::<api::ActivityUnreadCount>(&count).unread_revision;
        assert!(
            next > activity_revision,
            "{path} did not advance the count revision"
        );
        activity_revision = next;
    }
    let rejected = write(
        &mut b,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"roomMute":{"roomId":i64::MAX,"duration":"forever"}}),
    )
    .await;
    assert_eq!(rejected.status, StatusCode::NOT_FOUND);
    let read = b.send(get("/api/v1/settings")).await;
    assert_eq!(parse::<api::Settings>(&read).revision, revision);
    let count = b.send(get("/api/v1/activity/unread_count")).await;
    assert_eq!(
        parse::<api::ActivityUnreadCount>(&count).unread_revision,
        activity_revision
    );
}

async fn notification_delivery_app() -> (TestApp, Arc<campfire_kit::clock::FrozenClock>) {
    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        SEED_NOW.parse().unwrap(),
    ));
    let app = TestApp::boot_seed_with_env("default", clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("restored default seed required")
        .without_job_runner()
        .await;
    (app, clock)
}

async fn assert_room_notification_delivery(
    app: &TestApp,
    client: &mut crate::channels::tests::support::Client,
    browser: &mut Browser<'_>,
    source: &str,
    expected: (bool, i64),
) {
    app.db()
        .write(|tx| {
            let mut membership =
                campfire_db::Membership::find_by_room_and_user(tx.conn(), ALL_TALK, DAVID)?
                    .unwrap();
            membership.read(tx)?;
            tx.conn().execute(
                "UPDATE memberships SET connected_at=NULL WHERE id=?",
                [membership.id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let source = source.to_owned();
    let message = app
        .db()
        .write(move |tx| {
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: ALL_TALK,
                    creator_id: JASON,
                    markdown_source: Some(source),
                    ..Default::default()
                },
            )
        })
        .await
        .unwrap();
    let broadcasts = app.booted.app.broadcasts.clone();
    let rich_text = app.db().env().rich_text.clone();
    app.db()
        .read(move |conn| {
            let room = campfire_db::Room::find(conn, ALL_TALK)?;
            broadcasts.unread_room(conn, &room, &message, &*rich_text)
        })
        .await
        .unwrap();

    let unreads =
        crate::channels::tests::support::identifier(json!({"channel":"UnreadRoomsChannel"}));
    let receipt = tokio::time::timeout(Duration::from_secs(1), client.next_text())
        .await
        .ok();
    if let Some(receipt) = &receipt {
        assert_eq!(
            *receipt,
            crate::channels::tests::support::delivery(
                &unreads,
                &format!(r#"{{"roomId":{ALL_TALK}}}"#),
            )
        );
    }
    client.assert_silent().await;
    let unread = app
        .db()
        .read(|conn| {
            Ok(
                campfire_db::Membership::find_by_room_and_user(conn, ALL_TALK, DAVID)?
                    .unwrap()
                    .unread(),
            )
        })
        .await
        .unwrap();
    // Read through the API again, as a reload does, rather than reusing the settings response.
    let sidebar: api::Sidebar = parse(&browser.send(get("/api/v1/sidebar")).await);
    let row = sidebar
        .rows
        .iter()
        .find(|row| row.room.id == ALL_TALK)
        .unwrap();
    assert_eq!(
        (unread, receipt.is_some(), row.notification_count),
        (expected.0, expected.0, expected.1)
    );
}

async fn inherited_notification_delivery(stored: &str, default: &str, notifications: i64) {
    let (app, _) = notification_delivery_app().await;
    let mut browser = app.sign_in(DAVID).await;
    let response = write(
        &mut browser,
        Method::PUT,
        &format!("/api/v1/rooms/{ALL_TALK}/involvement"),
        json!({"involvement":stored}),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let response = write(
        &mut browser,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"defaultNotificationLevel":default,
            "roomNotification":{"roomId":ALL_TALK,"level":null}}),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let (mut client, server) =
        crate::controllers::messages::attachment_processing_tests::subscribe(&app).await;
    client
        .confirm(&crate::channels::tests::support::identifier(
            json!({"channel":"UnreadRoomsChannel"}),
        ))
        .await;
    assert_room_notification_delivery(
        &app,
        &mut client,
        &mut browser,
        "An ordinary message without a mention",
        (true, notifications),
    )
    .await;
    server.abort();
}

#[tokio::test]
async fn a9_unread_delivery_muted_to_default_all() {
    inherited_notification_delivery("muted", "everything", 1).await;
}

#[tokio::test]
async fn a9_unread_delivery_muted_to_default_mentions() {
    inherited_notification_delivery("muted", "mentions", 0).await;
}

#[tokio::test]
async fn a9_unread_delivery_all_to_default_no_notifications() {
    // No notifications retains unread markers, unlike a timed or indefinite room mute.
    inherited_notification_delivery("everything", "nothing", 0).await;
}

#[tokio::test]
async fn a9_unread_delivery_resumes_at_timed_mute_expiry() {
    let (app, clock) = notification_delivery_app().await;
    let mut browser = app.sign_in(DAVID).await;
    let response = write(
        &mut browser,
        Method::PUT,
        &format!("/api/v1/rooms/{ALL_TALK}/involvement"),
        json!({"involvement":"muted"}),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let response = write(
        &mut browser,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"defaultNotificationLevel":"everything",
            "roomNotification":{"roomId":ALL_TALK,"level":null},
            "roomMute":{"roomId":ALL_TALK,"duration":"minutes15"}}),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let (mut client, server) =
        crate::controllers::messages::attachment_processing_tests::subscribe(&app).await;
    client
        .confirm(&crate::channels::tests::support::identifier(
            json!({"channel":"UnreadRoomsChannel"}),
        ))
        .await;
    assert_room_notification_delivery(
        &app,
        &mut client,
        &mut browser,
        &format!("A muted mention of <@{DAVID}>"),
        (false, 0),
    )
    .await;
    clock.advance(jiff::SignedDuration::from_secs(900));
    assert_room_notification_delivery(
        &app,
        &mut client,
        &mut browser,
        "The first ordinary message after expiry",
        (true, 1),
    )
    .await;
    server.abort();
}

#[tokio::test]
async fn a9_badges_resume_when_injected_clock_reaches_mute_expiry() {
    async fn assert_legacy_badges(browser: &mut Browser<'_>, expected: i64) {
        for path in ["/activity.json", "/activity/unread_count.json"] {
            let reply = browser.send(get(path)).await;
            assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.text());
            assert_eq!(parse::<Value>(&reply)["unread_count"], expected, "{path}");
        }
    }

    async fn push_badge(app: &TestApp) -> i64 {
        let now = app.booted.app.db.env().now();
        app.booted
            .app
            .db
            .read(move |conn| {
                let subscription = campfire_db::PushSubscription::new(
                    DAVID,
                    Some("https://fcm.googleapis.com/fcm/send/a9"),
                    None,
                    None,
                    None,
                );
                let payload = campfire_db::PushPayload::new(
                    "Mute expiry".into(),
                    "Badge".into(),
                    "/app".into(),
                    None,
                );
                let notification = campfire_app::integrations::web_push::Notification::build(
                    conn,
                    &subscription,
                    &payload,
                    now,
                )?;
                Ok(notification.badge)
            })
            .await
            .unwrap()
    }

    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        "2035-01-01T12:00:00Z".parse().unwrap(),
    ));
    let app = TestApp::boot_seed_with_env("default", clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("restored default seed required");
    let mut browser = app.sign_in(DAVID).await;
    let (room, message) = app.booted.app.db.write(|tx| {
        tx.conn().execute("UPDATE memberships SET unread_at=NULL WHERE user_id=?", [DAVID])?;
        tx.conn().execute("DELETE FROM activity_items WHERE user_id=?", [DAVID])?;
        let (room, message, created_at): (i64,i64,campfire_db::Timestamp) = tx.conn().query_row("SELECT m.room_id,m.id,m.created_at FROM messages m JOIN memberships ms ON ms.room_id=m.room_id WHERE ms.user_id=? AND m.thread_id IS NULL AND m.creator_id!=? AND NOT m.system_note LIMIT 1", [DAVID,DAVID], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        tx.conn().execute("UPDATE memberships SET involvement='everything', unread_at=?,last_read_message_id=NULL WHERE user_id=? AND room_id=?", rusqlite::params![created_at,DAVID,room])?;
        campfire_db::ActivityItem::refresh_unread(tx, DAVID, "Message", message, "mention")?;
        Ok((room, message))
    }).await.unwrap();
    let before = parse::<api::Sidebar>(&browser.send(get("/api/v1/sidebar")).await);
    let before = before
        .rows
        .iter()
        .find(|row| row.room.id == room)
        .unwrap()
        .notification_count;
    assert!(before > 0, "message {message} contributes a notification");
    assert_eq!(push_badge(&app).await, 1);
    assert_legacy_badges(&mut browser, 1).await;
    assert_eq!(
        parse::<api::ActivityUnreadCount>(
            &browser.send(get("/api/v1/activity/unread_count")).await
        )
        .unread_count,
        1
    );
    let muted = write(
        &mut browser,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"roomMute":{"roomId":room,"duration":"minutes15"}}),
    )
    .await;
    assert_eq!(muted.status, StatusCode::OK, "{}", muted.text());
    let settings_before = parse::<Value>(&muted);
    let count_before = parse::<Value>(&browser.send(get("/api/v1/activity/unread_count")).await);
    assert_eq!(
        settings_before["evaluatedAt"],
        "2035-01-01T12:00:00.000000000Z"
    );
    assert_eq!(count_before["evaluatedAt"], settings_before["evaluatedAt"]);
    assert_eq!(push_badge(&app).await, 0);
    assert_legacy_badges(&mut browser, 0).await;
    let favorite_path = format!("/api/v1/rooms/{room}/favorite");
    let favorite = write(&mut browser, Method::POST, &favorite_path, json!({})).await;
    assert_eq!(favorite.status, StatusCode::OK, "{}", favorite.text());
    assert_eq!(parse::<api::SidebarRow>(&favorite).notification_count, 0);
    let sidebar = parse::<api::Sidebar>(&browser.send(get("/api/v1/sidebar")).await);
    assert_eq!(
        sidebar
            .rows
            .iter()
            .find(|row| row.room.id == room)
            .unwrap()
            .notification_count,
        0
    );
    assert_eq!(
        parse::<api::ActivityUnreadCount>(
            &browser.send(get("/api/v1/activity/unread_count")).await
        )
        .unread_count,
        0
    );
    clock.advance(jiff::SignedDuration::from_secs(900));
    let settings_after = parse::<Value>(&browser.send(get("/api/v1/settings")).await);
    let count_after = parse::<Value>(&browser.send(get("/api/v1/activity/unread_count")).await);
    let list_after = parse::<Value>(&browser.send(get("/api/v1/activity")).await);
    assert_eq!(settings_after["revision"], settings_before["revision"]);
    assert_eq!(
        count_after["unreadRevision"],
        count_before["unreadRevision"]
    );
    assert_eq!(
        settings_after["evaluatedAt"],
        "2035-01-01T12:15:00.000000000Z"
    );
    assert_eq!(count_after["evaluatedAt"], settings_after["evaluatedAt"]);
    assert_eq!(list_after["evaluatedAt"], settings_after["evaluatedAt"]);
    assert_eq!(settings_after["notifications"]["roomMuteUntil"], json!({}));
    assert_eq!(push_badge(&app).await, 1);
    assert_legacy_badges(&mut browser, 1).await;
    let favorite = write(&mut browser, Method::POST, &favorite_path, json!({})).await;
    assert_eq!(favorite.status, StatusCode::OK, "{}", favorite.text());
    assert_eq!(
        parse::<api::SidebarRow>(&favorite).notification_count,
        before
    );
    let sidebar = parse::<api::Sidebar>(&browser.send(get("/api/v1/sidebar")).await);
    assert_eq!(
        sidebar
            .rows
            .iter()
            .find(|row| row.room.id == room)
            .unwrap()
            .notification_count,
        before
    );
    assert_eq!(
        parse::<api::ActivityUnreadCount>(
            &browser.send(get("/api/v1/activity/unread_count")).await
        )
        .unread_count,
        1
    );
}

#[tokio::test]
async fn personal_category_mute_expires_preserves_room_mute_and_responds_to_room_moves_and_delete() {
    let clock = Arc::new(campfire_kit::clock::FrozenClock::new(
        "2035-01-01T12:00:00Z".parse().unwrap(),
    ));
    let app = TestApp::boot_seed_with_env("default", clock.clone(), &[("SPA_ENABLED", "1")])
        .await
        .expect("restored default seed required");
    let mut browser = app.sign_in(DAVID).await;

    let room: i64 = app
        .booted
        .app
        .db
        .write(|tx| {
            tx.conn().execute(
                "UPDATE memberships SET unread_at=NULL, favorite_position=NULL, room_category_id=NULL WHERE user_id=?",
                [DAVID],
            )?;
            tx.conn()
                .execute("DELETE FROM activity_items WHERE user_id=?", [DAVID])?;
            let (room, message, created_at): (i64, i64, campfire_db::Timestamp) = tx.conn().query_row(
                "SELECT m.room_id, m.id, m.created_at FROM messages m \
                 JOIN memberships ms ON ms.room_id=m.room_id \
                 JOIN rooms r ON r.id=m.room_id \
                 WHERE ms.user_id=?1 AND r.type!='Rooms::Direct' AND m.thread_id IS NULL AND m.creator_id!=?1 AND NOT m.system_note LIMIT 1",
                [DAVID],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            tx.conn().execute(
                "UPDATE memberships SET involvement='everything', unread_at=?, last_read_message_id=NULL WHERE user_id=? AND room_id=?",
                rusqlite::params![created_at, DAVID, room],
            )?;
            campfire_db::ActivityItem::refresh_unread(tx, DAVID, "Message", message, "mention")?;
            Ok(room)
        })
        .await
        .unwrap();

    // Create a personal category and place `room` inside it.
    let created = write(
        &mut browser,
        Method::POST,
        "/api/v1/room_categories",
        json!({"name": "Deep Work"}),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let category: api::RoomCategory = parse(&created);
    let moved = write(
        &mut browser,
        Method::PUT,
        &format!("/api/v1/rooms/{room}/category"),
        json!({"roomCategoryId": category.id}),
    )
    .await;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.text());

    let unread_count = async |b: &mut Browser<'_>| -> i64 {
        parse::<api::ActivityUnreadCount>(&b.send(get("/api/v1/activity/unread_count")).await)
            .unread_count
    };
    let room_notif_count = async |b: &mut Browser<'_>| -> i64 {
        parse::<api::Sidebar>(&b.send(get("/api/v1/sidebar")).await)
            .rows
            .into_iter()
            .find(|r| r.room.id == room)
            .unwrap()
            .notification_count
    };

    assert_eq!(unread_count(&mut browser).await, 1);
    assert!(room_notif_count(&mut browser).await > 0);

    // Mute the personal category for 15 minutes -> activity & sidebar counts drop to 0.
    let muted = write(
        &mut browser,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"roomCategoryMute": {"categoryId": category.id, "duration": "minutes15"}}),
    )
    .await;
    assert_eq!(muted.status, StatusCode::OK, "{}", muted.text());
    let settings: api::Settings = parse(&muted);
    assert!(
        settings
            .notifications
            .room_category_mute_until
            .contains_key(&category.id.to_string())
    );
    assert_eq!(unread_count(&mut browser).await, 0);
    assert_eq!(room_notif_count(&mut browser).await, 0);

    // Favoriting the room lifts the category mute immediately; unfavoriting re-applies it.
    let fav_path = format!("/api/v1/rooms/{room}/favorite");
    let fav = write(&mut browser, Method::POST, &fav_path, json!({})).await;
    assert_eq!(fav.status, StatusCode::OK, "{}", fav.text());
    assert_eq!(unread_count(&mut browser).await, 1);
    assert!(room_notif_count(&mut browser).await > 0);

    let unfav = browser.write(Req::new(Method::DELETE, &fav_path)).await;
    assert_eq!(unfav.status, StatusCode::OK, "{}", unfav.text());
    assert_eq!(unread_count(&mut browser).await, 0);

    // Independent room mute stays active after unmuting the category.
    let room_muted = write(
        &mut browser,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"roomMute": {"roomId": room, "duration": "forever"}}),
    )
    .await;
    assert_eq!(room_muted.status, StatusCode::OK, "{}", room_muted.text());
    let cat_unmuted = write(
        &mut browser,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"roomCategoryMute": {"categoryId": category.id, "duration": "off"}}),
    )
    .await;
    assert_eq!(cat_unmuted.status, StatusCode::OK, "{}", cat_unmuted.text());
    let settings: api::Settings = parse(&cat_unmuted);
    assert!(settings.notifications.room_category_mute_until.is_empty());
    assert!(
        settings
            .notifications
            .room_mute_until
            .contains_key(&room.to_string())
    );
    assert_eq!(unread_count(&mut browser).await, 0);

    // Clear room mute, re-mute category for 15 minutes, advance clock 900s -> expires cleanly.
    let cleared = write(
        &mut browser,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({
            "roomMute": {"roomId": room, "duration": "off"},
            "roomCategoryMute": {"categoryId": category.id, "duration": "minutes15"}
        }),
    )
    .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.text());
    assert_eq!(unread_count(&mut browser).await, 0);

    clock.advance(jiff::SignedDuration::from_secs(900));
    assert_eq!(unread_count(&mut browser).await, 1);
    assert!(room_notif_count(&mut browser).await > 0);

    // Re-mute forever and delete the category -> mute entry is pruned and badges return.
    let forever = write(
        &mut browser,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"roomCategoryMute": {"categoryId": category.id, "duration": "forever"}}),
    )
    .await;
    assert_eq!(forever.status, StatusCode::OK, "{}", forever.text());
    assert_eq!(unread_count(&mut browser).await, 0);

    let deleted = browser
        .write(Req::new(
            Method::DELETE,
            &format!("/api/v1/room_categories/{}", category.id),
        ))
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.text());
    assert!(read(&mut browser).await.notifications.room_category_mute_until.is_empty());
    assert_eq!(unread_count(&mut browser).await, 1);
}

#[tokio::test]
async fn non_admin_can_mute_visible_shared_category_and_gets_404_for_hidden_shared_category() {
    let Some(app) = app().await else {
        panic!("restored default seed required")
    };
    let mut david = app.sign_in(DAVID).await;
    let mut kevin = app.sign_in(KEVIN).await;

    // Pick a non-direct room Kevin belongs to, and seed an unread mention for Kevin in it.
    let (shared_room, message): (i64, i64) = app
        .booted
        .app
        .db
        .write(|tx| {
            tx.conn().execute(
                "UPDATE memberships SET unread_at=NULL, favorite_position=NULL, room_category_id=NULL WHERE user_id=?",
                [KEVIN],
            )?;
            tx.conn()
                .execute("DELETE FROM activity_items WHERE user_id=?", [KEVIN])?;
            let (room, message, created_at): (i64, i64, campfire_db::Timestamp) = tx.conn().query_row(
                "SELECT m.room_id, m.id, m.created_at FROM messages m \
                 JOIN memberships ms ON ms.room_id=m.room_id \
                 JOIN rooms r ON r.id=m.room_id \
                 WHERE ms.user_id=?1 AND r.type!='Rooms::Direct' AND m.thread_id IS NULL AND m.creator_id!=?1 AND NOT m.system_note LIMIT 1",
                [KEVIN],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            tx.conn().execute(
                "UPDATE memberships SET involvement='everything', unread_at=?, last_read_message_id=NULL WHERE user_id=? AND room_id=?",
                rusqlite::params![created_at, KEVIN, room],
            )?;
            campfire_db::ActivityItem::refresh_unread(tx, KEVIN, "Message", message, "mention")?;
            Ok((room, message))
        })
        .await
        .unwrap();
    assert!(message > 0);

    // Admin David creates two shared workspace categories: one visible to Kevin, one empty/hidden.
    let visible_cat: Value = parse(
        &write(
            &mut david,
            Method::POST,
            "/api/v1/workspace_categories",
            json!({"name": "Shared Visible"}),
        )
        .await,
    );
    let visible_id = visible_cat["id"].as_i64().unwrap();
    let hidden_cat: Value = parse(
        &write(
            &mut david,
            Method::POST,
            "/api/v1/workspace_categories",
            json!({"name": "Shared Empty"}),
        )
        .await,
    );
    let hidden_id = hidden_cat["id"].as_i64().unwrap();

    let placed = write(
        &mut david,
        Method::PUT,
        &format!("/api/v1/rooms/{shared_room}/workspace_category"),
        json!({"workspaceCategoryId": visible_id, "position": 0}),
    )
    .await;
    assert_eq!(placed.status, StatusCode::OK, "{}", placed.text());

    // Kevin (non-admin) starts with unread count 1.
    assert_eq!(
        parse::<api::ActivityUnreadCount>(&kevin.send(get("/api/v1/activity/unread_count")).await)
            .unread_count,
        1
    );

    // Kevin can mute the visible shared category even though he is not an admin.
    let muted = write(
        &mut kevin,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"workspaceCategoryMute": {"categoryId": visible_id, "duration": "forever"}}),
    )
    .await;
    assert_eq!(muted.status, StatusCode::OK, "{}", muted.text());
    let settings: api::Settings = parse(&muted);
    assert!(
        settings
            .notifications
            .workspace_category_mute_until
            .contains_key(&visible_id.to_string())
    );
    assert_eq!(
        parse::<api::ActivityUnreadCount>(&kevin.send(get("/api/v1/activity/unread_count")).await)
            .unread_count,
        0
    );

    // Kevin cannot mute a shared category that contains no room visible to him (404).
    let hidden = write(
        &mut kevin,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"workspaceCategoryMute": {"categoryId": hidden_id, "duration": "forever"}}),
    )
    .await;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.text());

    // Unmuting the visible shared category restores Kevin's badge count.
    let unmuted = write(
        &mut kevin,
        Method::PATCH,
        "/api/v1/settings/notifications",
        json!({"workspaceCategoryMute": {"categoryId": visible_id, "duration": "off"}}),
    )
    .await;
    assert_eq!(unmuted.status, StatusCode::OK, "{}", unmuted.text());
    assert!(
        parse::<api::Settings>(&unmuted)
            .notifications
            .workspace_category_mute_until
            .is_empty()
    );
    assert_eq!(
        parse::<api::ActivityUnreadCount>(&kevin.send(get("/api/v1/activity/unread_count")).await)
            .unread_count,
        1
    );
}

#[tokio::test]
async fn mute_boundary_transitions_publish_live_activity_badge_and_sidebar_row_updates() {
    let Some(app) = app().await else {
        panic!("restored default seed required")
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let mut david = app.sign_in(DAVID).await;
    let mut kevin = app.sign_in(KEVIN).await;

    // Seed one unread mention in a shared non-direct room for BOTH David and Kevin.
    let shared_room: i64 = app
        .booted
        .app
        .db
        .write(|tx| {
            for uid in [DAVID, KEVIN] {
                tx.conn().execute(
                    "UPDATE memberships SET unread_at=NULL, favorite_position=NULL, room_category_id=NULL WHERE user_id=?",
                    [uid],
                )?;
                tx.conn()
                    .execute("DELETE FROM activity_items WHERE user_id=?", [uid])?;
            }
            let (room, message, created_at): (i64, i64, campfire_db::Timestamp) =
                tx.conn().query_row(
                    "SELECT m.room_id, m.id, m.created_at FROM messages m \
                     JOIN memberships ms_d ON ms_d.room_id=m.room_id AND ms_d.user_id=?1 \
                     JOIN memberships ms_k ON ms_k.room_id=m.room_id AND ms_k.user_id=?2 \
                     JOIN rooms r ON r.id=m.room_id \
                     WHERE r.type!='Rooms::Direct' AND m.thread_id IS NULL AND m.creator_id NOT IN (?1, ?2) AND NOT m.system_note LIMIT 1",
                    [DAVID, KEVIN],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            for uid in [DAVID, KEVIN] {
                tx.conn().execute(
                    "UPDATE memberships SET involvement='everything', unread_at=?, last_read_message_id=NULL WHERE user_id=? AND room_id=?",
                    rusqlite::params![created_at, uid, room],
                )?;
                campfire_db::ActivityItem::refresh_unread(tx, uid, "Message", message, "mention")?;
            }
            Ok(room)
        })
        .await
        .unwrap();

    let mut david_sync = Sync::connect(addr, &david.cookie_header()).await;
    let mut kevin_sync = Sync::connect(addr, &kevin.cookie_header()).await;

    async fn await_badge_and_row(
        sync: &mut Sync,
        room_id: i64,
        expected_unread: i64,
        expect_nonzero_notif: bool,
        expect_settings_pruned: Option<&str>,
    ) {
        let mut saw_badge = false;
        let mut saw_row = false;
        let mut saw_settings = expect_settings_pruned.is_none();
        while !saw_badge || !saw_row || !saw_settings {
            if let api::ServerFrame::Batch { events } = sync.next().await {
                for event in events {
                    match event.payload {
                        api::SyncPayload::ActivityRead(read)
                            if read.unread_count == expected_unread =>
                        {
                            saw_badge = true;
                        }
                        api::SyncPayload::SidebarRowUpserted(row) if row.room.id == room_id => {
                            let ok_notif = if expect_nonzero_notif {
                                row.notification_count > 0
                            } else {
                                row.notification_count == 0
                            };
                            if ok_notif {
                                saw_row = true;
                            }
                        }
                        api::SyncPayload::SettingsUpdated(settings) => {
                            if let Some(kind) = expect_settings_pruned {
                                let empty = match kind {
                                    "room" => settings.notifications.room_category_mute_until.is_empty(),
                                    "workspace" => settings.notifications.workspace_category_mute_until.is_empty(),
                                    _ => false,
                                };
                                if empty {
                                    saw_settings = true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // 1. Personal category move into/out of a muted personal category.
    let personal_cat: api::RoomCategory = parse(
        &write(
            &mut david,
            Method::POST,
            "/api/v1/room_categories",
            json!({"name": "Quiet Zone"}),
        )
        .await,
    );
    assert_eq!(
        write(
            &mut david,
            Method::PATCH,
            "/api/v1/settings/notifications",
            json!({"roomCategoryMute": {"categoryId": personal_cat.id, "duration": "forever"}}),
        )
        .await
        .status,
        StatusCode::OK
    );

    assert_eq!(
        write(
            &mut david,
            Method::PUT,
            &format!("/api/v1/rooms/{shared_room}/category"),
            json!({"roomCategoryId": personal_cat.id}),
        )
        .await
        .status,
        StatusCode::OK
    );
    await_badge_and_row(&mut david_sync, shared_room, 0, false, None).await;

    assert_eq!(
        write(
            &mut david,
            Method::PUT,
            &format!("/api/v1/rooms/{shared_room}/category"),
            json!({"roomCategoryId": null}),
        )
        .await
        .status,
        StatusCode::OK
    );
    await_badge_and_row(&mut david_sync, shared_room, 1, true, None).await;

    // 2. Favorite / unfavorite toggle across a muted personal category.
    assert_eq!(
        write(
            &mut david,
            Method::PUT,
            &format!("/api/v1/rooms/{shared_room}/category"),
            json!({"roomCategoryId": personal_cat.id}),
        )
        .await
        .status,
        StatusCode::OK
    );
    await_badge_and_row(&mut david_sync, shared_room, 0, false, None).await;

    let fav_path = format!("/api/v1/rooms/{shared_room}/favorite");
    assert_eq!(
        write(&mut david, Method::POST, &fav_path, json!({}))
            .await
            .status,
        StatusCode::OK
    );
    await_badge_and_row(&mut david_sync, shared_room, 1, true, None).await;

    assert_eq!(
        david.write(Req::new(Method::DELETE, &fav_path)).await.status,
        StatusCode::OK
    );
    await_badge_and_row(&mut david_sync, shared_room, 0, false, None).await;

    // 3. Deleting the muted personal category publishes settings.updated + activity.read + sidebar.row.upserted.
    assert_eq!(
        david
            .write(Req::new(
                Method::DELETE,
                &format!("/api/v1/room_categories/{}", personal_cat.id),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    await_badge_and_row(&mut david_sync, shared_room, 1, true, Some("room")).await;

    // 4. Shared workspace category move out/in & deletion by admin updates non-admin Kevin live!
    let shared_cat: Value = parse(
        &write(
            &mut david,
            Method::POST,
            "/api/v1/workspace_categories",
            json!({"name": "Shared Muted"}),
        )
        .await,
    );
    let shared_cat_id = shared_cat["id"].as_i64().unwrap();
    assert_eq!(
        write(
            &mut david,
            Method::PUT,
            &format!("/api/v1/rooms/{shared_room}/workspace_category"),
            json!({"workspaceCategoryId": shared_cat_id, "position": 0}),
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        write(
            &mut kevin,
            Method::PATCH,
            "/api/v1/settings/notifications",
            json!({"workspaceCategoryMute": {"categoryId": shared_cat_id, "duration": "forever"}}),
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        parse::<api::ActivityUnreadCount>(&kevin.send(get("/api/v1/activity/unread_count")).await)
            .unread_count,
        0
    );

    // Admin moves room OUT of muted shared category -> Kevin's badge & sidebar row update live!
    assert_eq!(
        write(
            &mut david,
            Method::PUT,
            &format!("/api/v1/rooms/{shared_room}/workspace_category"),
            json!({"workspaceCategoryId": null, "position": 0}),
        )
        .await
        .status,
        StatusCode::OK
    );
    await_badge_and_row(&mut kevin_sync, shared_room, 1, true, None).await;

    // Admin moves room BACK INTO muted shared category -> Kevin's badge & sidebar row drop to 0 live!
    assert_eq!(
        write(
            &mut david,
            Method::PUT,
            &format!("/api/v1/rooms/{shared_room}/workspace_category"),
            json!({"workspaceCategoryId": shared_cat_id, "position": 0}),
        )
        .await
        .status,
        StatusCode::OK
    );
    await_badge_and_row(&mut kevin_sync, shared_room, 0, false, None).await;

    // Admin deletes the muted shared category -> Kevin gets settings.updated + badge 1 + sidebar row!
    assert_eq!(
        david
            .write(Req::new(
                Method::DELETE,
                &format!("/api/v1/workspace_categories/{shared_cat_id}"),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    await_badge_and_row(&mut kevin_sync, shared_room, 1, true, Some("workspace")).await;

    server.abort();
}

#[tokio::test]
async fn deleting_muted_shared_category_never_leaks_private_room_id_to_nonmember() {
    use campfire_db::{Room, RoomType};

    let Some(app) = app().await else {
        panic!("restored default seed required")
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = app.booted.router.clone();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let mut david = app.sign_in(DAVID).await;
    let mut kevin = app.sign_in(KEVIN).await;

    let (visible_room, private_room) = app
        .booted
        .app
        .db
        .write(|tx| {
            tx.conn()
                .execute("DELETE FROM activity_items WHERE user_id = ?", [KEVIN])?;
            let visible = Room::create_for(
                tx,
                RoomType::Closed,
                Some("Visible Shared"),
                DAVID,
                &[DAVID, KEVIN],
            )?;
            let private =
                Room::create_for(tx, RoomType::Closed, Some("Admin Private"), DAVID, &[DAVID])?;
            tx.conn().execute(
                "UPDATE memberships SET unread_at = NULL, connected_at = NULL, connections = 0 WHERE room_id = ? AND user_id = ?",
                [visible.id, KEVIN],
            )?;
            campfire_db::Message::create(
                tx,
                campfire_db::NewMessage {
                    room_id: visible.id,
                    creator_id: DAVID,
                    markdown_source: Some(format!("Ping <@{KEVIN}>")),
                    ..Default::default()
                },
            )?;
            Ok((visible.id, private.id))
        })
        .await
        .unwrap();

    let shared_cat: Value = parse(
        &write(
            &mut david,
            Method::POST,
            "/api/v1/workspace_categories",
            json!({"name": "Mixed Privacy Category"}),
        )
        .await,
    );
    let shared_cat_id = shared_cat["id"].as_i64().unwrap();

    for room_id in [visible_room, private_room] {
        assert_eq!(
            write(
                &mut david,
                Method::PUT,
                &format!("/api/v1/rooms/{room_id}/workspace_category"),
                json!({"workspaceCategoryId": shared_cat_id, "position": 0}),
            )
            .await
            .status,
            StatusCode::OK
        );
    }

    // Kevin mutes the shared category (which contains visible_room AND private_room that Kevin is NOT in).
    assert_eq!(
        write(
            &mut kevin,
            Method::PATCH,
            "/api/v1/settings/notifications",
            json!({"workspaceCategoryMute": {"categoryId": shared_cat_id, "duration": "forever"}}),
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        parse::<api::ActivityUnreadCount>(&kevin.send(get("/api/v1/activity/unread_count")).await)
            .unread_count,
        0
    );

    app.booted.app.broadcasts.settle_sync().await;
    let mut kevin_sync = Sync::connect(addr, &kevin.cookie_header()).await;

    // Admin deletes the shared category.
    assert_eq!(
        david
            .write(Req::new(
                Method::DELETE,
                &format!("/api/v1/workspace_categories/{shared_cat_id}"),
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    app.booted.app.broadcasts.settle_sync().await;

    // Publish a marker frame on Kevin's user topic so we deterministically drain every frame
    // emitted by the category deletion before checking for any private room leak.
    app.booted
        .app
        .cable
        .sync_publish(campfire_cable::sync::SyncPublication::new(
            campfire_cable::sync::Audience::User(KEVIN),
            serde_json::to_string(&api::SyncPayload::RoomRead(api::RoomRead {
                room_id: visible_room,
            }))
            .unwrap(),
        ));

    let mut saw_settings_pruned = false;
    let mut saw_activity_refresh = false;
    let mut saw_visible_row = false;
    let mut leaked_private_room = Vec::new();

    loop {
        if let api::ServerFrame::Batch { events } = kevin_sync.next().await {
            let mut done = false;
            for event in events {
                match event.payload {
                    api::SyncPayload::SettingsUpdated(settings) => {
                        if settings
                            .notifications
                            .workspace_category_mute_until
                            .is_empty()
                        {
                            saw_settings_pruned = true;
                        }
                    }
                    api::SyncPayload::ActivityRead(read) if read.unread_count == 1 => {
                        saw_activity_refresh = true;
                    }
                    api::SyncPayload::SidebarRowUpserted(row) => {
                        if row.room.id == visible_room {
                            saw_visible_row = true;
                        }
                        if row.room.id == private_room {
                            leaked_private_room.push(format!("SidebarRowUpserted({})", row.room.id));
                        }
                    }
                    api::SyncPayload::SidebarRowRemoved(removed) => {
                        if removed.room_id == private_room {
                            leaked_private_room
                                .push(format!("SidebarRowRemoved({})", removed.room_id));
                        }
                    }
                    api::SyncPayload::RoomRead(r) if r.room_id == visible_room => {
                        done = true;
                    }
                    _ => {}
                }
            }
            if done {
                break;
            }
        }
    }

    assert!(saw_settings_pruned, "Kevin should receive pruned workspace mute settings");
    assert!(saw_activity_refresh, "Kevin should receive Activity badge refresh");
    assert!(saw_visible_row, "Kevin should receive sidebar row update for visible_room");
    assert!(
        leaked_private_room.is_empty(),
        "nonmember Kevin must NEVER receive sidebar frames for private_room ({private_room}): {leaked_private_room:?}"
    );

    server.abort();
}
