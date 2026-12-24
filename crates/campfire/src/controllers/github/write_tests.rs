use super::card_tests::Fresh;
use super::spa_write_tests::{COMMENTS, REVIEWERS, REVIEWS, call};
use serde_json::{Value, json};
#[tokio::test]
async fn github_write_http_results_payloads_own_token_prompts_and_retry_text_match_rails() {
    use crate::integrations::test_support::Route;
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../../vectors/github_write_http.json"
    ))
    .unwrap();
    // The recorded page forms: `show` is the page itself, and `/api/v1` accepts a review comment.
    for case in cases
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["action"] != "show" && case["name"] != "review_event")
    {
        let mut body = case["request_body"].clone();
        let (path, api_path) = match case["action"].as_str().unwrap() {
            "comments" => (COMMENTS, "/repos/rails/rails/issues/12/comments"),
            "reviews" => {
                body["event"] = json!(body["event"].as_str().unwrap().to_ascii_lowercase());
                (REVIEWS, "/repos/rails/rails/pulls/12/reviews")
            }
            _ => (REVIEWERS, "/repos/rails/rails/pulls/12/requested_reviewers"),
        };
        body.as_object_mut().unwrap().remove("pull_request_id");
        let mut input = case.clone();
        input["mapping"] = case.get("mapping").cloned().unwrap_or(json!(true));
        let fresh = Fresh::with_routes(
            &input,
            vec![
                Route::new(
                    "POST",
                    "api.github.com",
                    api_path,
                    case["api_status"].as_u64().unwrap_or(201) as u16,
                )
                .body(
                    json!({"message":"Denied <review> @[Member]\nTry again","id":12}).to_string(),
                ),
            ],
        )
        .await;
        let count = fresh
            .app
            .db
            .read(|conn| {
                Ok(conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))?)
            })
            .await
            .unwrap();
        let (status, reply) = call(&fresh, "POST", path, body).await;
        assert_eq!(status, case["status"], "{} {reply}", case["name"]);
        let said = &case["render_data"];
        if said["notice"].is_string() {
            assert_eq!(reply["notice"], said["notice"], "{}", case["name"]);
        }
        if said["alert"].is_string() {
            assert_eq!(reply["error"]["message"], said["alert"], "{}", case["name"]);
        }

        let requests = fresh.server.received();
        assert_eq!(
            requests.len(),
            case["requests"].as_array().unwrap().len(),
            "{}",
            case["name"]
        );
        for (actual, expected) in requests.iter().zip(case["requests"].as_array().unwrap()) {
            assert_eq!(actual.method, expected[0]);
            assert_eq!(actual.target, expected[1]);
            assert_eq!(
                serde_json::from_slice::<Value>(&actual.body).unwrap(),
                expected[2]
            );
            assert!(
                actual
                    .headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("authorization")
                        && v == &format!("Bearer {}", expected[3].as_str().unwrap()))
            );
        }
        let (disconnected, after) = fresh
            .app
            .db
            .read(|conn| {
                Ok((
                    crate::integrations::github::accounts::Account::for_user(conn, 811)?
                        .and_then(|a| a.disconnected_reason),
                    conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))?,
                ))
            })
            .await
            .unwrap();
        assert_eq!(
            json!(disconnected),
            case["disconnected"],
            "{}",
            case["name"]
        );
        assert_eq!(after, count);
    }
}
#[test]
fn github_review_logins_normalization_matches_rails_odd_shapes_and_boundaries() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../../vectors/github_review_logins.json"
    ))
    .unwrap();
    for case in cases
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["action"] != "show")
    {
        assert_eq!(
            json!(crate::integrations::github::actions::normalize_reviewers(
                &case["input"]
            )),
            case["expected"],
            "{}",
            case["input"]
        );
    }
}
