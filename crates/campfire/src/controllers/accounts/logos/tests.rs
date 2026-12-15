use crate::controllers::presenters::{attachments, test_support::*};
use axum::http::{Method, StatusCode};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use campfire_db::Account;
use serde_json::Value;
fn vectors() -> &'static Value {
    crate::controllers::presenters::test_support::repo_json("vectors/users_logos.json")
}
fn file(name: &str) -> Vec<u8> {
    std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../vectors/users_logos")
            .join(name),
    )
    .unwrap()
}
#[tokio::test]
async fn stock_uploaded_and_unresizable_logo_responses_match_rails_bytes_and_headers() {
    let app = TestApp::boot_frozen().await.expect("seed required");
    let mut browser = app.david();
    let mut uploaded = None;
    for case in vectors()["cases"].as_array().unwrap() {
        let name = case["file"].as_str();
        if name != uploaded {
            let name = name.unwrap();
            install(&app, name).await;
            uploaded = Some(name);
        }
        let path = format!(
            "/account/logo{}",
            case["size"]
                .as_str()
                .map_or(String::new(), |s| format!("?size={s}"))
        );
        let response = browser.get(&path).await;
        assert_eq!(
            response.status.as_u16(),
            case["status"].as_u64().unwrap() as u16
        );
        assert_eq!(response.content_type(), case["content_type"].as_str());
        assert_eq!(
            response.header("cache-control"),
            case["cache_control"].as_str()
        );
        assert_eq!(
            response.body,
            STANDARD.decode(case["body"].as_str().unwrap()).unwrap(),
            "{name:?} {} complete Rails PNG bytes",
            case["size"]
        );
        let size = if case["size"] == "small" {
            192_u32
        } else {
            512_u32
        };
        assert_eq!(&response.body[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(
            u32::from_be_bytes(response.body[16..20].try_into().unwrap()),
            size,
            "original logo width"
        );
        assert_eq!(
            u32::from_be_bytes(response.body[20..24].try_into().unwrap()),
            size,
            "original logo height"
        );
        assert_eq!(
            response.header("etag"),
            case["etag"].as_str(),
            "{name:?} {}",
            case["size"]
        );
    }
}
#[tokio::test]
async fn logo_deletion_audits_and_cache_validation_match_rails() {
    let app = TestApp::boot_frozen().await.expect("seed required");
    let mut browser = app.david();
    let stock = browser.get("/account/logo").await;
    assert_eq!(
        app.anonymous()
            .send(
                Req::new(Method::GET, "/account/logo")
                    .header("if-none-match", stock.header("etag").unwrap())
            )
            .await
            .status,
        StatusCode::NOT_MODIFIED
    );
    for name in ["moon.jpg", "pixel.bmp"] {
        install(&app, name).await;
    }
    let removed = browser
        .write(Req::new(Method::DELETE, "/account/logo"))
        .await;
    assert_eq!(removed.status, StatusCode::FOUND);
    assert_eq!(
        removed.location(),
        Some("http://campfire.test/account/edit")
    );
    app.db()
        .read(|c| {
            let account = Account::first(c)?.unwrap();
            assert!(attachments::attached_blob(c, "Account", account.id, "logo")?.is_none());
            let details:String=c.query_row("SELECT details FROM audit_logs WHERE action='account.settings.change' ORDER BY id DESC LIMIT 1",[],|r|r.get(0))?;
            assert_eq!(serde_json::from_str::<Value>(&details).unwrap(),serde_json::json!({"logo":{"before":true,"after":false}}),"original logo removal audit pair");
            assert_eq!(
                c.query_row(
                    "SELECT COUNT(*) FROM audit_logs WHERE action='account.settings.change'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                1,
                "deleting the logo records one settings audit"
            );
            Ok(())
        })
        .await
        .unwrap();
}

async fn install(app: &TestApp, name: &str) {
    use crate::controllers::accounts::attachment_tests::{assign_logo, direct_blob, signed};
    let blob = direct_blob(app, &file(name), name).await;
    assign_logo(app, &signed(app, &blob), None).await.unwrap();
}
