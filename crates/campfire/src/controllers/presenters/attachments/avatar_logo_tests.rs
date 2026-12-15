use super::*;
use crate::controllers::presenters::test_support::*;
use base64::Engine as _;
use campfire_kit::clock::FrozenClock;
use campfire_storage::Filename;
use serde_json::Value;
use std::sync::Arc;

#[tokio::test]
async fn avatar_bot_logo_uploads_match_pinned_rails() {
    let oracle: Value = serde_json::from_str(include_str!(
        "../../../../../../vectors/messaging/avatar-logo-uploads.json"
    ))
    .unwrap();
    for expected in oracle["rows"].as_array().unwrap() {
        println!(
            "WS8bm avatar case: {} {} {}",
            expected["kind"], expected["mode"], expected["input"]["kind"]
        );
        let app =
            TestApp::boot_with_test_clock(Arc::new(FrozenClock::new(SEED_NOW.parse().unwrap())))
                .await
                .unwrap();
        app.db().write(|tx| {
            tx.conn().execute_batch("CREATE TRIGGER hold_avatar_analysis AFTER INSERT ON background_jobs WHEN NEW.job_class = 'ActiveStorage::AnalyzeJob' BEGIN UPDATE background_jobs SET run_at='2099-01-01 00:00:00' WHERE id=NEW.id; END;")?;
            Ok(())
        }).await.unwrap();
        let input = &expected["input"];
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(input["data_base64"].as_str().unwrap())
            .unwrap();
        let filename = input["filename"].as_str().unwrap();
        let mime = input["content_type"].as_str().unwrap();
        let assignment = if expected["mode"] == "multipart" {
            let req = Req::new(axum::http::Method::POST, "/")
                .multipart(&[], ("file", filename, mime, &bytes));
            let mut headers = axum::http::HeaderMap::new();
            for (name, value) in req.headers {
                headers.insert(
                    axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    value.parse().unwrap(),
                );
            }
            let parsed = campfire_kit::body::parse(
                &req.method,
                &headers,
                axum::body::Body::from(req.body),
                None,
            )
            .await
            .unwrap();
            Assignment::from_params(&parsed.params.unwrap(), "file")
                .unwrap()
                .stage(&app.booted.app)
                .await
                .unwrap()
        } else {
            let staged = app
                .booted
                .app
                .storage
                .stage_bytes(&bytes, Filename::new(filename), Some(mime))
                .unwrap();
            let declared = mime.to_owned();
            let blob = app
                .db()
                .write(move |tx| {
                    let mut blob = crate::controllers::messages::save_staged(tx, staged)?;
                    tx.conn().execute(
                        "UPDATE active_storage_blobs SET content_type=?1,metadata='{}' WHERE id=?2",
                        rusqlite::params![declared, blob.id],
                    )?;
                    blob.content_type = Some(declared);
                    blob.metadata = campfire_storage::Json::object();
                    Ok(blob)
                })
                .await
                .unwrap();
            let signed = campfire_storage::paths::signed_blob_id(
                &*app.booted.app.storage.verifier,
                blob.id,
                None,
            );
            Assignment::Signed(signed)
                .stage(&app.booted.app)
                .await
                .unwrap()
        };
        let kind = expected["kind"].as_str().unwrap().to_owned();
        let secrets = app.booted.app.secrets.clone();
        app.db()
            .write(move |tx| {
                let (record, name) = match kind.as_str() {
                    "avatar" => (Record::user(DAVID), "avatar"),
                    "bot" => (Record::user(BENDER), "avatar"),
                    _ => (
                        Record::account(
                            campfire_db::Account::first(tx.conn())?.unwrap().id,
                            &secrets,
                        ),
                        "logo",
                    ),
                };
                assign(tx, record, name, assignment)
            })
            .await
            .unwrap();
        let kind = expected["kind"].as_str().unwrap().to_owned();
        let secrets = app.booted.app.secrets.clone();
        let snapshot=app.db().read(move |conn| {
            let (record,name) = match kind.as_str() {
                "avatar" => (Record::user(DAVID),"avatar"),
                "bot" => (Record::user(BENDER),"avatar"),
                _ => (Record::account(campfire_db::Account::first(conn)?.unwrap().id, &secrets),"logo"),
            };
            let blob=attached_blob(conn,record.record_type,record.id,name)?.unwrap_or_else(|| panic!("missing {kind} attachment"));
            let jobs:i64=conn.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class='ActiveStorage::AnalyzeJob'",[],|r|r.get(0))?;
            Ok((blob,jobs))
        }).await.unwrap();
        assert_eq!(snapshot.1, expected["analysis_jobs"].as_i64().unwrap());
        assert_eq!(snapshot.0.filename.raw(), expected["raw_filename"]);
        assert_eq!(snapshot.0.filename.sanitized(), expected["filename"]);
        assert_eq!(snapshot.0.content_type(), expected["content_type"]);
        assert_eq!(
            serde_json::from_str::<Value>(&snapshot.0.metadata.encode()).unwrap(),
            expected["metadata"]
        );
        assert_eq!(
            app.booted
                .app
                .storage
                .service
                .download(&snapshot.0.key)
                .unwrap(),
            bytes
        );
    }
}
