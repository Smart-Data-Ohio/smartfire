use base64::{Engine as _, engine::general_purpose::STANDARD};
use campfire_mail::{
    config::{Config, RelayAuth, relay_auth},
    parse::authenticated_sender,
};

fn unicode_auth_cases() -> serde_json::Value {
    serde_json::from_str(include_str!("../../../vectors/unicode_casing_parity.json")).unwrap()
}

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

fn mail_auth_cases() -> serde_json::Value {
    let mut corpus: serde_json::Value = reference_corpus().clone();
    let overrides = [
        // A prefixed name is not the header.d property (case 393).
        "mx.mail.test; dkim=pass xheader.d=example.com",
        // Comments cannot supply a signing domain (case 475).
        "mx.mail.test; dkim=pass (header.d=example.com) header.d=attacker.test",
        // A quoted reason cannot supply a signing domain (case 476).
        "mx.mail.test; dkim=pass reason=\"header.d=example.com test\" header.d=attacker.test",
        // header.d must be a domain, not an @domain identity.
        "mx.mail.test; dkim=pass (comment) header.d=@example.com",
        // header.d must be a domain, not a mailbox identity.
        "mx.mail.test; dkim=pass (comment) header.d=a@example.com",
        // A case-insensitive pass still requires a domain value.
        "mx.mail.test; dkim=PASS (comment) header.d=@example.com",
        // A case-insensitive pass does not turn a mailbox into a domain.
        "mx.mail.test; dkim=PASS (comment) header.d=a@example.com",
    ];
    for header in overrides {
        let case = corpus["auth"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|case| case["headers"] == serde_json::json!([header]))
            .unwrap();
        assert_eq!(case["expected"], true);
        case["dkim_only_expected"] = false.into();
    }
    corpus
}

fn dkim_only_expected(case: &serde_json::Value) -> bool {
    // Preserve the recorded Rails verdicts, with explicit overrides for the stricter policy.
    case.get("dkim_only_expected")
        .unwrap_or(&case["expected"])
        .as_bool()
        .unwrap()
}

#[test]
fn unicode_parity_authenticated_domains_use_downcase_without_folding() {
    for case in unicode_auth_cases()["auth"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["relay"] == "mx.mail.test")
    {
        assert_eq!(
            authenticated_sender(
                &[case["header"].as_str().unwrap().into()],
                case["relay"].as_str(),
                case["address"].as_str().unwrap()
            ),
            dkim_only_expected(case),
            "{case}"
        );
    }
}

#[test]
fn unicode_parity_relay_ids_use_full_folding_and_topmost_header() {
    for case in unicode_auth_cases()["auth"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["relay"] != "mx.mail.test")
    {
        let header = case["header"].as_str().unwrap();
        let relay = case["relay"].as_str();
        let address = case["address"].as_str().unwrap();
        assert_eq!(
            authenticated_sender(&[header.into()], relay, address),
            dkim_only_expected(case),
            "{case}"
        );
        assert!(!authenticated_sender(
            &[header.replace("=pass", "=fail"), header.into()],
            relay,
            address
        ));
    }
}

#[test]
fn review_non_ascii_authentication_whitespace_is_rejected() {
    let corpus = reference_corpus();
    let case = corpus["auth"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["headers"][0] == "mx.mail.test; dkim=pass\u{00a0}header.d=example.com")
        .unwrap();
    assert_eq!(case["expected"], false);
    let header = case["headers"][0].as_str().unwrap();
    assert!(!authenticated_sender(
        &[header.into()],
        Some("mx.mail.test"),
        "member@example.com"
    ));
    let raw = format!(
        "From: member@example.com\r\nTo: room-token@mail.test\r\nAuthentication-Results: {header}\r\n\r\nHello"
    );
    let email = campfire_mail::parse::Email::parse(raw.as_bytes()).unwrap();
    assert!(!authenticated_sender(
        &email.auth_headers,
        Some("mx.mail.test"),
        "member@example.com"
    ));
}
#[test]
fn trusted_relay_authentication_matches_corpus_with_dkim_only_policy() {
    let corpus = mail_auth_cases();
    for case in corpus["auth"].as_array().unwrap() {
        let headers = case
            .get("parsed_headers")
            .unwrap_or(&case["headers"])
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h.as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            authenticated_sender(
                &headers,
                case["authserv_id"].as_str(),
                case["address"].as_str().unwrap()
            ),
            dkim_only_expected(case),
            "{case}"
        );
    }
}
#[test]
fn spoofed_sender_without_trusted_relay_is_never_a_member() {
    assert!(!authenticated_sender(
        &[],
        Some("mx.mail.test"),
        "member@example.com"
    ));
    assert!(!authenticated_sender(
        &["foreign.test; dkim=pass header.d=example.com".into()],
        Some("mx.mail.test"),
        "member@example.com"
    ));
    assert!(!authenticated_sender(
        &["mx.mail.test; spf=pass smtp.helo=example.com".into()],
        Some("mx.mail.test"),
        "member@example.com"
    ));
    assert!(!authenticated_sender(
        &["mx.mail.test; dkim=pass header.d=example.com".into()],
        None,
        "member@example.com"
    ));
}
#[test]
fn topmost_matching_relay_header_wins() {
    let h = vec![
        "mx.mail.test; dkim=fail header.d=example.com".into(),
        "mx.mail.test; dkim=pass header.d=example.com".into(),
    ];
    assert!(!authenticated_sender(
        &h,
        Some("mx.mail.test"),
        "member@example.com"
    ));
}
#[test]
fn relay_basic_auth_matrix() {
    let mut cfg = Config {
        domain: Some("mail.test".into()),
        ingress_password: Some("fixture-mail-password".into()),
        ..Default::default()
    };
    let good = format!(
        "Basic {}",
        STANDARD.encode("actionmailbox:fixture-mail-password")
    );
    let wrong = format!("Basic {}", STANDARD.encode("actionmailbox:wrong"));
    let bearer = format!("Bearer {}", "fixture-mail-password");
    assert_eq!(relay_auth(&cfg, Some(&good)), RelayAuth::Accepted);
    for bad in [
        None,
        Some("Basic invalid"),
        Some(bearer.as_str()),
        Some(wrong.as_str()),
    ] {
        assert_eq!(relay_auth(&cfg, bad), RelayAuth::Unauthorized);
    }
    cfg.ingress_password = None;
    assert_eq!(relay_auth(&cfg, None), RelayAuth::MissingPassword);
    cfg.domain = None;
    assert_eq!(relay_auth(&cfg, Some(&good)), RelayAuth::Disabled);
}

#[test]
fn relay_base64_and_scheme_coercions_match_rails() {
    let corpus = reference_corpus();
    let cfg = Config {
        domain: Some("mail.test".into()),
        ingress_password: Some("fixture-mail-password".into()),
        ..Default::default()
    };
    for case in corpus["relay"].as_array().unwrap() {
        let authorization = relay_header(case);
        assert_eq!(
            relay_auth(&cfg, authorization.as_deref()) == RelayAuth::Accepted,
            case["expected"].as_bool().unwrap(),
            "{case}"
        );
    }
}

// Store fixture credentials and mutations separately; assemble wire headers only at runtime.
fn relay_header(case: &serde_json::Value) -> Option<String> {
    if case["missing"] == true {
        return None;
    }
    let chunks = |key: &str| {
        case[key].as_array().map(|parts| {
            parts
                .iter()
                .map(|part| part.as_str().unwrap())
                .collect::<String>()
        })
    };
    if let Some(literal) = chunks("literal_chunks") {
        return Some(literal);
    }
    let token = chunks("encoded_chunks").unwrap_or_else(|| {
        STANDARD.encode(format!(
            "{}:{}",
            case["user"].as_str().unwrap(),
            case["password"].as_str().unwrap()
        ))
    });
    let token = match case["transform"].as_str() {
        Some("remove_padding") => token.replace('=', ""),
        Some("append_bang") => format!("{token}!"),
        Some("remove_padding_append_a") => format!("{}A", token.replace('=', "")),
        Some("insert_bangs") => format!("{}!!{}", &token[..8], &token[8..]),
        None => token,
        other => panic!("unknown fixture transform: {other:?}"),
    };
    Some(format!(
        "{}{}{}{token}",
        case["prefix"].as_str().unwrap_or(""),
        case["scheme"].as_str().unwrap(),
        case["separator"].as_str().unwrap()
    ))
}

#[test]
fn parsed_mail_authentication_headers_match_corpus_with_dkim_only_policy() {
    let corpus = mail_auth_cases();
    for case in corpus["auth"].as_array().unwrap() {
        let fields = case["headers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| format!("Authentication-Results: {}\r\n", h.as_str().unwrap()))
            .collect::<String>();
        let raw = format!(
            "From: {}\r\nTo: room-token@mail.test\r\n{fields}\r\nHello",
            case["address"].as_str().unwrap()
        );
        let email = campfire_mail::parse::Email::parse(raw.as_bytes()).unwrap();
        if let Some(expected) = case.get("parsed_headers") {
            assert_eq!(serde_json::json!(email.auth_headers), *expected, "{case}");
        }
        assert_eq!(
            authenticated_sender(
                &email.auth_headers,
                case["authserv_id"].as_str(),
                case["address"].as_str().unwrap()
            ),
            dkim_only_expected(case),
            "{case}"
        );
    }
}
