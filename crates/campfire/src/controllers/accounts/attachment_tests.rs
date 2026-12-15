//! Owned icon/logo endpoints use #171's shared attachment producer. Expected rows are Rails.
use crate::controllers::presenters::{attachments, test_support::*};
use axum::http::{Method, StatusCode};
use campfire_storage::{Blob, Filename, Json};
use serde_json::Value;
fn vectors() -> Value {
    serde_json::from_str(include_str!(
        "../../../../../vectors/users_attachment_endpoints.json"
    ))
    .unwrap()
}
pub(crate) async fn direct_blob(app: &TestApp, bytes: &[u8], filename: &str) -> Blob {
    let staged = app
        .booted
        .app
        .storage
        .stage_bytes(
            bytes,
            Filename::new(filename),
            Some("application/octet-stream"),
        )
        .unwrap();
    app.db().write(move |tx| {
        let mut blob = crate::controllers::messages::save_staged(tx, staged)?;
        tx.conn().execute("UPDATE active_storage_blobs SET content_type='application/octet-stream' WHERE id=?", [blob.id])?;
        blob.content_type = Some("application/octet-stream".into());
        blob.update_metadata(tx.conn(), Json::object()).map_err(attachments::storage_error)?;
        Ok(blob)
    }).await.unwrap()
}
pub(crate) fn signed(app: &TestApp, blob: &Blob) -> String {
    campfire_storage::paths::signed_blob_id(&*app.booted.app.storage.verifier, blob.id, None)
}
async fn hold(app: &TestApp) {
    app.db().write(|tx| {
        tx.conn().execute_batch("CREATE TRIGGER ws8br2_hold_analysis AFTER INSERT ON background_jobs WHEN NEW.job_class='ActiveStorage::AnalyzeJob' BEGIN UPDATE background_jobs SET status='held' WHERE id=NEW.id; END;")?;
        Ok(())
    }).await.unwrap();
}
#[tokio::test]
async fn signed_icon_http_assignments_match_rails_filenames_metadata_and_jobs() {
    let app = TestApp::boot_frozen().await.expect("seed required");
    hold(&app).await;
    let mut browser = app.david();
    for row in vectors()["rows"].as_array().unwrap() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../vectors/workspace_icons")
            .join(row["fixture"].as_str().unwrap());
        let blob = direct_blob(
            &app,
            &std::fs::read(fixture).unwrap(),
            row["filename"].as_str().unwrap(),
        )
        .await;
        let before = app.db().read(|c| Ok(c.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class='ActiveStorage::AnalyzeJob'", [], |r| r.get::<_, i64>(0))?)).await.unwrap();
        let before_audits = app
            .db()
            .read(|c| {
                Ok(c.query_row("SELECT COUNT(*) FROM audit_logs", [], |r| {
                    r.get::<_, i64>(0)
                })?)
            })
            .await
            .unwrap();
        let signature = signed(&app, &blob);
        let logo = row["kind"] == "logo";
        if logo {
            continue;
        }
        let reply = {
            browser
                .write(Req::new(Method::POST, "/account/icons").form(&[
                    ("workspace_icon[name]", row["name"].as_str().unwrap()),
                    ("workspace_icon[title]", "Signed blob"),
                    ("workspace_icon[image]", &signature),
                ]))
                .await
        };
        assert_eq!(
            reply.status.as_u16(),
            row["status"].as_u64().unwrap() as u16,
            "{}: {}",
            row["name"],
            reply.text()
        );
        assert_eq!(reply.location(), row["location"].as_str());
        let row = row.clone();
        app.db().read(move |c| {
            let record = if logo { campfire_db::Account::first(c)?.unwrap().id } else { c.query_row("SELECT id FROM workspace_icons WHERE name=?", [row["name"].as_str().unwrap()], |r| r.get(0))? };
            let attached = attachments::attached_blob(c, if logo {"Account"} else {"WorkspaceIcon"}, record, if logo {"logo"} else {"image"})?.unwrap();
            assert_eq!(attached.id, blob.id, "reuse the signed blob, never copy it");
            assert_eq!(attached.filename.raw(), row["raw_filename"]);
            assert_eq!(attached.filename.sanitized(), row["sanitized"]);
            assert_eq!(attached.content_type(), row["content_type"]);
            // An attached logo keeps Rails' metadata; the branding mark is written only on detach.
            assert_eq!(serde_json::from_str::<Value>(&attached.metadata.encode()).unwrap(), row["metadata"]);
            let jobs = c.query_row("SELECT COUNT(*) FROM background_jobs WHERE job_class='ActiveStorage::AnalyzeJob'", [], |r| r.get::<_, i64>(0))?;
            assert_eq!(jobs - before, row["analysis_jobs"].as_i64().unwrap());
            let audits = c.query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get::<_, i64>(0))?;
            assert_eq!(audits - before_audits, row["audits"].as_i64().unwrap());
            Ok(())
        }).await.unwrap();
    }
}
#[tokio::test]
async fn signed_icon_analysis_enqueue_failure_rolls_back_icon_identification_and_audit() {
    let app = TestApp::boot_frozen().await.expect("seed required");
    let bytes = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../vectors/workspace_icons/square_64.png"),
    )
    .unwrap();
    let blob = direct_blob(&app, &bytes, "square_64.png ").await;
    let before = app
        .db()
        .read(|c| {
            Ok(c.query_row("SELECT COUNT(*) FROM audit_logs", [], |r| {
                r.get::<_, i64>(0)
            })?)
        })
        .await
        .unwrap();
    app.db().write(|tx| { tx.conn().execute_batch("CREATE TRIGGER ws8br2_reject_analysis BEFORE INSERT ON background_jobs WHEN NEW.job_class='ActiveStorage::AnalyzeJob' BEGIN SELECT RAISE(ABORT,'deliberate analysis enqueue failure'); END;")?; Ok(()) }).await.unwrap();
    let reply = app
        .david()
        .write(Req::new(Method::POST, "/account/icons").form(&[
            ("workspace_icon[name]", "enqueue_failure"),
            ("workspace_icon[title]", "Enqueue failure"),
            ("workspace_icon[image]", &signed(&app, &blob)),
        ]))
        .await;
    assert_eq!(reply.status, StatusCode::INTERNAL_SERVER_ERROR);
    app.db()
        .read(move |c| {
            assert_eq!(
                c.query_row(
                    "SELECT COUNT(*) FROM workspace_icons WHERE name='enqueue_failure'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                0
            );
            assert_eq!(
                c.query_row(
                    "SELECT COUNT(*) FROM active_storage_attachments WHERE blob_id=?",
                    [blob.id],
                    |r| r.get::<_, i64>(0)
                )?,
                0
            );
            assert_eq!(
                c.query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r
                    .get::<_, i64>(0))?,
                before
            );
            let stored = Blob::find(c, blob.id)
                .map_err(attachments::storage_error)?
                .unwrap();
            assert!(!stored.is_identified());
            assert!(!stored.is_analyzed());
            assert_eq!(stored.content_type(), "application/octet-stream");
            Ok(())
        })
        .await
        .unwrap();
}

pub(crate) async fn assign_logo(
    app: &TestApp,
    signed: &str,
    rename: Option<&'static str>,
) -> campfire_db::Result<()> {
    let assignment = attachments::Assignment::Signed(signed.to_owned())
        .stage(&app.booted.app)
        .await
        .unwrap();
    let secrets = app.booted.app.secrets.clone();
    app.db()
        .write(move |tx| {
            let account = campfire_db::Account::first(tx.conn())?.unwrap();
            if let Some(name) = rename {
                tx.conn().execute(
                    "UPDATE accounts SET name=? WHERE id=?",
                    rusqlite::params![name, account.id],
                )?;
            }
            attachments::assign(
                tx,
                attachments::Record::account(account.id, &secrets),
                "logo",
                assignment,
            )
        })
        .await
}

pub(crate) async fn owned_upload(
    app: &TestApp,
    bytes: &[u8],
    name: &str,
    content_type: &str,
) -> String {
    let staged = app
        .booted
        .app
        .storage
        .stage_bytes(bytes, Filename::new(name), Some(content_type))
        .unwrap();
    let blob = app
        .db()
        .write(move |tx| {
            let mut blob = crate::controllers::messages::save_staged(tx, staged)?;
            let mut metadata = blob.metadata.clone();
            metadata.set("uploader_id", Json::Int(DAVID));
            blob.update_metadata(tx.conn(), metadata)
                .map_err(attachments::storage_error)?;
            Ok(blob)
        })
        .await
        .unwrap();
    signed(app, &blob)
}
