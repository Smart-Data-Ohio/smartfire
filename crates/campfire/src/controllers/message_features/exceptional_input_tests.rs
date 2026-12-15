//! Exact exceptional grammar, DST and structured request responses from pinned Rails.
use crate::controllers::presenters::test_support::*;
use campfire_db::slash_commands::time_parser;
use serde_json::{Value, json};
fn oracle() -> &'static Value {
    crate::controllers::presenters::test_support::repo_json(
        "vectors/messaging/exceptional_inputs.json",
    )
}
fn stamp(t: campfire_db::Timestamp) -> String {
    let s = t.to_db();
    if s.contains('.') {
        s
    } else {
        format!("{s}.000000")
    }
}
#[test]
fn exceptional_calendar_grammar_and_dst_match_rails_exact_results_and_messages() {
    let mut failures = vec![];
    for row in oracle()["cases"].as_array().unwrap() {
        let zone = time_parser::zone(row["zone"].as_str().unwrap());
        let result = time_parser::parse_calendar(
            row["input"].as_str().unwrap(),
            &zone,
            campfire_db::Timestamp::parse_db(SEED_NOW).unwrap(),
        );
        let actual = match result {
            Ok(t) => json!({"result":t.map(stamp)}),
            Err(e) => {
                let message = e.to_string();
                let (class, message) = message
                    .split_once(": ")
                    .filter(|(c, _)| *c == "RangeError" || *c == "ArgumentError")
                    .unwrap_or(("ArgumentError", &message));
                json!({"error":class,"message":message})
            }
        };
        if actual != row["calendar"] {
            failures.push(json!({"input":row["input"],"zone":row["zone"],"rails":row["calendar"],"rust":actual}));
        }
    }
    for f in failures.iter().take(20) {
        eprintln!("{f}");
    }
    println!(
        "WS8bm2 exceptional calendar: {} matched; {} differed",
        315 - failures.len(),
        failures.len()
    );
    assert!(failures.is_empty(), "calendar differential");
}
#[test]
fn exceptional_slash_fallback_and_dst_match_rails() {
    let mut failures = vec![];
    for row in oracle()["cases"].as_array().unwrap() {
        let result = time_parser::parse_checked(
            row["input"].as_str().unwrap(),
            row["zone"].as_str().unwrap(),
            campfire_db::Timestamp::parse_db(SEED_NOW).unwrap(),
        );
        let actual = match result {
            Ok(t) => json!({"result":t.map(stamp)}),
            Err(e) => {
                let s = e.to_string();
                let (class, message) = s.split_once(": ").unwrap_or(("ArgumentError", &s));
                json!({"error":class,"message":message})
            }
        };
        if actual != row["slash"] {
            failures.push(
                json!({"input":row["input"],"zone":row["zone"],"rails":row["slash"],"rust":actual}),
            );
        }
    }
    for f in failures.iter().take(20) {
        eprintln!("{f}");
    }
    println!(
        "WS8bm2 exceptional slash: {} matched; {} differed",
        315 - failures.len(),
        failures.len()
    );
    assert!(failures.is_empty(), "slash differential");
}
