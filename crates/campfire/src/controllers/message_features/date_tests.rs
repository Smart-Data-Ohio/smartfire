use crate::controllers::presenters::test_support::*;
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
#[test]
fn builder_calendar_inputs_match_actual_rails_including_exception_and_nil_results() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../../../vectors/messaging/date_inputs.json"
    ))
    .unwrap();
    for row in oracle["cases"].as_array().unwrap() {
        let zone =
            campfire_presentation::time::Zone::lookup(row["zone"].as_str().unwrap()).unwrap();
        let result = super::parse_time(
            row["input"].as_str().unwrap(),
            &zone,
            SEED_NOW.parse().unwrap(),
        );
        if row["error"].is_string() {
            assert!(result.is_err(), "{row}: {result:?}");
        } else {
            let result = result.unwrap().map(|t| t.jiff());
            let expected = row["result"]
                .as_str()
                .map(|s| s.parse::<jiff::Timestamp>().unwrap());
            assert_eq!(result, expected, "{row}");
        }
    }
}

#[test]
fn broader_calendar_inputs_match_actual_rails() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../../../vectors/messaging/date_coercions.json"
    ))
    .unwrap();
    let mut mismatches = Vec::new();
    let widths: Value = serde_json::from_str(include_str!(
        "../../../../../vectors/messaging/date_compact_widths.json"
    ))
    .unwrap();
    for row in oracle["cases"]
        .as_array()
        .unwrap()
        .iter()
        .chain(widths["cases"].as_array().unwrap())
    {
        let zone =
            campfire_presentation::time::Zone::lookup(row["zone"].as_str().unwrap()).unwrap();
        let result = super::parse_time(
            row["input"].as_str().unwrap(),
            &zone,
            SEED_NOW.parse().unwrap(),
        );
        let matches = if row["error"].is_string() {
            result.is_err()
        } else {
            result.as_ref().ok().map(|t| t.map(|t| t.jiff()))
                == Some(
                    row["result"]
                        .as_str()
                        .map(|s| s.parse::<jiff::Timestamp>().unwrap()),
                )
        };
        if !matches {
            mismatches.push(format!("{row}: {result:?}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    println!("WS8bm2 broader dates: 202/202 Rails coercion/compact-width cases match");
}

#[test]
fn request_string_and_presence_coercions_match_actual_rails() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../../../vectors/messaging/date_coercions.json"
    ))
    .unwrap();
    for row in oracle["coercions"].as_array().unwrap() {
        let param = campfire_kit::Param::from_json(row["input"].clone());
        assert_eq!(
            super::param_string(&param),
            row["string"].as_str().unwrap(),
            "{row}"
        );
        assert_eq!(
            param.is_present(),
            row["present"].as_bool().unwrap(),
            "{row}"
        );
    }
}

#[tokio::test]
async fn array_search_queries_and_slash_text_keep_their_ruby_strings() {
    let app = super::quote_integration_tests::app_rows(json!({})).await;
    let response = app.david().get("/searches?q%5B%5D=coercionword").await;
    assert_eq!(response.status, StatusCode::FOUND);

    let response = app
        .david()
        .write(
            Req::new(Method::POST, &format!("/rooms/{ALL_TALK}/slash_commands"))
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&json!({"text":["/shrug"]})).unwrap()),
        )
        .await;
    assert_eq!(response.status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&response.body).unwrap()["status"],
        "error"
    );
}

#[test]
fn review_regression_compact_clocks_offsets_and_dst_match_rails() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../../../vectors/messaging/review_dates.json"
    ))
    .unwrap();
    let mut mismatches = Vec::new();
    for row in oracle["cases"].as_array().unwrap() {
        let zone =
            campfire_presentation::time::Zone::lookup(row["zone"].as_str().unwrap()).unwrap();
        let result = super::parse_time(
            row["input"].as_str().unwrap(),
            &zone,
            SEED_NOW.parse().unwrap(),
        );
        let matches = if row["error"].is_string() {
            result.is_err()
        } else {
            result.as_ref().ok().map(|t| t.map(|t| t.jiff()))
                == Some(
                    row["result"]
                        .as_str()
                        .map(|s| s.parse::<jiff::Timestamp>().unwrap()),
                )
        };
        if !matches {
            mismatches.push(format!("{row}: {result:?}"));
        }
        let slash = campfire_db::slash_commands::time_parser::parse(
            row["input"].as_str().unwrap(),
            row["zone"].as_str().unwrap(),
            campfire_db::Timestamp::from_jiff(SEED_NOW.parse().unwrap()),
        );
        let expected = row["slash_result"]
            .as_str()
            .map(|s| s.parse::<jiff::Timestamp>().unwrap());
        if slash.map(|t| t.jiff()) != expected {
            mismatches.push(format!("slash {row}: {slash:?}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    println!("WS8bm2 review dates: 88/88 Rails compact/offset/DST cases match");
}

#[test]
fn signed_years_and_extended_offsets_match_actual_rails() {
    let oracle = crate::controllers::presenters::test_support::repo_json(
        "vectors/messaging/date_years.json",
    );
    let mut mismatches = Vec::new();
    for row in oracle["cases"].as_array().unwrap() {
        let zone =
            campfire_presentation::time::Zone::lookup(row["zone"].as_str().unwrap()).unwrap();
        let result = super::parse_time(
            row["input"].as_str().unwrap(),
            &zone,
            SEED_NOW.parse().unwrap(),
        );
        let matches = if row["error"].is_string() {
            result.is_err()
        } else {
            result.as_ref().ok().map(|t| t.map(|t| t.as_microsecond()))
                == Some(row["micros"].as_i64())
        };
        if !matches {
            mismatches.push(format!("{row}: {result:?}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    println!(
        "WS8bm2 signed years: 120/120 Rails signed/expanded-year/offset/fraction/DST cases match"
    );
}
