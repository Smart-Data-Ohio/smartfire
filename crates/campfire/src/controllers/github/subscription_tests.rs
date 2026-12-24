use super::card_tests::Fresh;
use super::spa_write_tests::call;
use crate::integrations::github::subscriptions::RepositorySubscription;
use serde_json::{Value, json};

async fn submit(fresh: &Fresh, method: &str, id: i64, body: Value) -> (u16, Value) {
    let mut path = "/api/v1/rooms/815/github_subscriptions".to_string();
    if method != "POST" {
        path = format!("{path}/{id}");
    }
    call(fresh, method, &path, body).await
}
/// The recorded form's fields as `/api/v1` takes them. The form also submitted a blank event.
fn submission(form: &Value) -> Value {
    let events = form["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|event| *event != "")
        .collect::<Vec<_>>();
    let mut body = json!({"events":events});
    if form["full_name"].is_string() {
        body["fullName"] = form["full_name"].clone();
        body["skipAccessCheck"] = json!(form["skip_access_check"] == "1");
    }
    body
}
#[tokio::test]
async fn github_subscription_http_security_rejects_nonmembers_plain_members_direct_deleted_and_cross_room()
 {
    for (input, status) in [
        (json!({"member":false,"linked":true}), 404),
        (json!({"role":0,"room_creator":812,"linked":true}), 403),
        (json!({"kind":"Rooms::Direct","linked":true}), 404),
        (json!({"deleted":true,"linked":true}), 404),
    ] {
        let fresh = Fresh::new(&input).await;
        let sub = fresh
            .app
            .db
            .write(|tx| {
                RepositorySubscription::create(
                    tx,
                    825,
                    "rails",
                    "rails",
                    Value::Null,
                    Some(811),
                    true,
                )
            })
            .await;
        let id = sub.ok().map(|s| s.id).unwrap_or(9999);
        for method in ["POST", "PATCH", "DELETE"] {
            let body = json!({"fullName":"rails/rails","events":["merged"],"skipAccessCheck":true});
            let (actual, _) = submit(&fresh, method, id, body).await;
            assert_eq!(actual, status, "{input} {method}");
        }
        assert!(fresh.server.received().is_empty());
    }
    let fresh = Fresh::new(&json!({"linked":true})).await;
    let sub = fresh
        .app
        .db
        .write(|tx| {
            RepositorySubscription::create(tx, 825, "rails", "rails", Value::Null, Some(811), true)
        })
        .await
        .unwrap();
    for method in ["PATCH", "DELETE"] {
        assert_eq!(
            submit(&fresh, method, sub.id, json!({"events":["merged"]}))
                .await
                .0,
            404
        );
    }
    assert!(fresh.server.received().is_empty());
}

#[tokio::test]
async fn github_subscription_http_status_messages_token_events_and_membership_match_rails() {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../../vectors/github_subscription_http.json"
    ))
    .unwrap();
    // The recorded 400s are forms without the fields; the JSON body's fields are typed.
    for case in cases
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["status"] != 400)
    {
        let fresh = Fresh::new(case).await;
        let input = case.clone();
        let ids = fresh
            .app
            .db
            .write(move |tx| {
                let mut ids = Vec::new();
                for name in input["preset"].as_array().into_iter().flatten() {
                    let (owner, repo) = name.as_str().unwrap().split_once('/').unwrap();
                    let s = RepositorySubscription::create(
                        tx,
                        input["preset_room"].as_i64().unwrap_or(815),
                        owner,
                        repo,
                        Value::Null,
                        Some(811),
                        true,
                    )?;
                    ids.push(s.id);
                }
                Ok(ids)
            })
            .await
            .unwrap();
        let method = case["method"].as_str().unwrap_or("POST");
        let mut form = case["request_body"]["github_repository_subscription"].clone();
        if case["name"] == "explicit" {
            // The form dropped repeated events; the dialog's checkboxes can't repeat one.
            form["events"] = json!(["opened", "merged"]);
        }
        let (status, reply) = submit(
            &fresh,
            method,
            ids.first().copied().unwrap_or_default(),
            submission(&form),
        )
        .await;
        // The recorded form redirected with a notice or an alert.
        let expected = match (&case["flash"]["alert"], case["status"].as_u64().unwrap()) {
            (Value::String(_), _) => 422,
            (_, 302) if method == "POST" => 201,
            (_, 302) => 200,
            (_, status) => status,
        };
        assert_eq!(u64::from(status), expected, "{} {reply}", case["name"]);
        if case["flash"]["alert"].is_string() {
            assert_eq!(
                reply["error"]["message"], case["flash"]["alert"],
                "{}",
                case["name"]
            );
        }
        let (rows,bot_member,disconnected)=fresh.app.db.read(|conn| {
   let rows=conn.prepare("SELECT room_id,owner,repo,events,created_by_id,reader_verified FROM github_repository_subscriptions ORDER BY owner,repo")?.query_map([],|r|Ok(json!({"room_id":r.get::<_,i64>(0)?,"owner":r.get::<_,String>(1)?,"repo":r.get::<_,String>(2)?,"events":serde_json::from_str::<Value>(&r.get::<_,String>(3)?).unwrap(),"created_by_id":r.get::<_,Option<i64>>(4)?,"reader_verified":r.get::<_,bool>(5)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
   let bot=conn.query_row("SELECT EXISTS(SELECT 1 FROM memberships WHERE room_id=815 AND user_id IN (SELECT id FROM users WHERE role=2 AND status=0 AND name='GitHub'))",[],|r|r.get::<_,bool>(0))?;
   let disconnected=crate::integrations::github::accounts::Account::for_user(conn,811)?.and_then(|a|a.disconnected_reason);Ok((rows,bot,disconnected))
  }).await.unwrap();
        assert_eq!(
            serde_json::to_value(rows).unwrap(),
            case["rows"],
            "{}",
            case["name"]
        );
        assert_eq!(bot_member, case["bot_member"], "{}", case["name"]);
        assert_eq!(
            serde_json::to_value(disconnected).unwrap(),
            case["disconnected"],
            "{}",
            case["name"]
        );
        let requests = fresh.server.received();
        assert_eq!(
            requests.len(),
            case["requests"].as_array().unwrap().len(),
            "{}",
            case["name"]
        );
        for (actual, expected) in requests.iter().zip(case["requests"].as_array().unwrap()) {
            assert_eq!(
                actual.target,
                format!(
                    "/repos/{}/{}",
                    expected[0].as_str().unwrap(),
                    expected[1].as_str().unwrap()
                )
            );
            assert!(
                actual
                    .headers
                    .iter()
                    .any(|(key, value)| key.eq_ignore_ascii_case("authorization")
                        && value == &format!("Bearer {}", expected[2].as_str().unwrap()))
            );
        }
    }
}
