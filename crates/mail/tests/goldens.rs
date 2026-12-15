use campfire_mail::{
    config::Config,
    outbound::{self, SignIn, User},
    parse::html_to_text,
};

fn reference_corpus() -> &'static serde_json::Value {
    static CORPUS: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    CORPUS.get_or_init(|| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../vectors/mail/reference.json");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        serde_json::from_str(&text).unwrap()
    })
}

#[test]
fn ruby_whitespace_contract_matches_rails() {
    let corpus = reference_corpus();
    for case in corpus["whitespace"].as_array().unwrap() {
        let value = case["value"].as_str().unwrap();
        assert_eq!(
            campfire_mail::ruby::strip(&format!("{value}text{value}")),
            case["stripped"].as_str().unwrap()
        );
        assert_eq!(
            campfire_mail::ruby::blank(value),
            case["blank"].as_bool().unwrap()
        );
        let config = Config::from_map(
            &[
                ("SMTP_ADDRESS".into(), "mail.test".into()),
                ("SMTP_PORT".into(), format!("{value}25suffix")),
            ]
            .into(),
        )
        .unwrap();
        assert_eq!(
            config.smtp.unwrap().port as u64,
            case["integer"].as_u64().unwrap()
        );
    }
}
#[test]
fn review_tab_display_name_header_matches_rails() {
    let corpus = reference_corpus();
    let case = corpus["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["kind"] == "sign_in" && case["name"] == "John\tSmith")
        .unwrap();
    let config = Config {
        mailer_from: Some("Smartfire <alerts@example.com>".into()),
        app_url: Some("https://example.com".into()),
        ..Default::default()
    };
    let now = "2026-09-29T12:30:00Z".parse().unwrap();
    let item = SignIn {
        user: User {
            name: case["name"].as_str().unwrap().into(),
            email: case["email"].as_str().unwrap().into(),
        },
        device: "Chrome on macOS".into(),
        created_at: now,
    };
    let message = outbound::new_sign_in_alert(&config, Some(&item)).unwrap();
    let raw = String::from_utf8(
        message
            .encoded(now, "id@example.com", "test-boundary")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        raw.lines().find(|line| line.starts_with("To:")).unwrap(),
        case["raw"]
            .as_str()
            .unwrap()
            .lines()
            .find(|line| line.starts_with("To:"))
            .unwrap()
    );
}
#[test]
fn html_text_matches_nokogiri_corpus() {
    let v = reference_corpus();
    for case in v["html"].as_array().unwrap() {
        assert_eq!(
            html_to_text(case["html"].as_str().unwrap()).unwrap(),
            case["expected"].as_str().unwrap(),
            "{case}"
        );
    }
}
#[test]
fn multipart_messages_match_rails_byte_for_byte() {
    let v = reference_corpus();
    let config = Config {
        mailer_from: Some("Smartfire <alerts@example.com>".into()),
        app_url: Some("https://example.com".into()),
        ..Default::default()
    };
    for case in v["messages"].as_array().unwrap() {
        let user = User {
            name: case["name"].as_str().unwrap().into(),
            email: case["email"].as_str().unwrap().into(),
        };
        let now = case["timestamp"].as_str().unwrap().parse().unwrap();
        let message = if case["kind"] == "sign_in" {
            outbound::new_sign_in_alert(
                &config,
                Some(&SignIn {
                    user,
                    device: case["device"].as_str().unwrap().into(),
                    created_at: now,
                }),
            )
            .unwrap()
        } else {
            outbound::lockout_notice(&user)
        };
        assert_eq!(message.text, case["text"].as_str().unwrap());
        assert_eq!(message.html, case["html"].as_str().unwrap());
        assert_eq!(
            String::from_utf8(
                message
                    .encoded(
                        now,
                        case["message_id"].as_str().unwrap(),
                        case["boundary"].as_str().unwrap()
                    )
                    .unwrap()
            )
            .unwrap(),
            case["raw"].as_str().unwrap()
        );
    }
}
#[test]
fn revoked_session_skips_delivery() {
    assert!(outbound::new_sign_in_alert(&Config::default(), None).is_none());
}
#[test]
fn header_injection_is_rejected() {
    let m = outbound::lockout_notice(&User {
        name: "Person".into(),
        email: "victim@example.com\r\nBcc: attacker@example.com".into(),
    });
    assert!(
        m.encoded(
            "2026-09-29T12:30:00Z".parse().unwrap(),
            "id@example.com",
            "test-boundary"
        )
        .is_err()
    );
}

#[test]
fn oauth_refresh_reuse_notice_names_owner_and_reconnect_location_and_escapes_html() {
    let config =
        Config::from_map(&[("APP_URL".into(), "https://smartfire.example".into())].into()).unwrap();
    let message = outbound::oauth_refresh_reuse(
        &config,
        &User {
            name: "Owner <script>".into(),
            email: "owner@example.com".into(),
        },
    );
    assert_eq!(message.to, "\"Owner <script>\" <owner@example.com>");
    assert_eq!(
        message.subject,
        "Agent connection revoked: refresh token reused"
    );
    assert!(
        message
            .text
            .contains("All tokens for that connection have stopped working.")
    );
    assert!(
        message
            .text
            .contains("https://smartfire.example/app/settings/agents")
    );
    assert!(message.html.contains("Owner &lt;script&gt;"));
    assert!(!message.html.contains("Owner <script>"));
}
#[test]
fn password_reset_links_the_token_from_the_configured_sender() {
    let config = Config {
        mailer_from: Some("Smartfire <alerts@example.com>".into()),
        app_url: Some("https://example.com".into()),
        ..Default::default()
    };
    let url = "https://example.com/app/passwords/abc--123";
    let message = outbound::password_reset(
        &config,
        &User {
            name: "Ada <Lovelace>".into(),
            email: "ada@example.com".into(),
        },
        url,
    );
    assert_eq!(message.from, "Smartfire <alerts@example.com>");
    assert_eq!(message.to, "\"Ada <Lovelace>\" <ada@example.com>");
    assert_eq!(message.subject, outbound::PASSWORD_RESET_SUBJECT);
    assert!(
        message.text.contains(&format!("\n{url}\n")),
        "{}",
        message.text
    );
    assert!(message.text.contains("15 minutes"));
    assert!(message.html.contains(&format!("<a href=\"{url}\">")));
    assert!(message.html.contains("Ada &lt;Lovelace&gt;"));
    assert!(message.html.contains("15 minutes"));
    let raw = String::from_utf8(
        message
            .encoded("2026-09-29T12:30:00Z".parse().unwrap(), "id@test", "b")
            .unwrap(),
    )
    .unwrap();
    assert!(raw.contains("Subject: Reset your Smartfire password\r\n"));
}
