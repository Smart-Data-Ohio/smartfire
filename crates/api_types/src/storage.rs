//! An agent's storage folder: `/api/v1/storage/:agent_id` and
//! `GET /api/v1/storage_preview/:agent_id/*path`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::Timestamp;

/// The agent whose folder it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StorageAgent {
    pub id: i64,
    pub name: String,
    pub avatar_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StorageFile {
    pub path: String,
    pub size_bytes: i64,
    pub content_type: String,
    pub sha256: String,
    pub updated_at: Timestamp,
    /// Where the file is served; `?download=1` always downloads it.
    pub url: String,
}

/// `GET /api/v1/storage/:agent_id?prefix=`: every file under `prefix`, in path order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StorageFolder {
    pub agent: StorageAgent,
    pub prefix: String,
    pub used_bytes: i64,
    /// Zero when uploads are turned off.
    pub quota_bytes: i64,
    pub max_file_bytes: i64,
    pub can_write: bool,
    pub files: Vec<StorageFile>,
}

/// `GET /api/v1/storage_preview/:agent_id/*path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StoragePreviewResponse {
    pub agent: StorageAgent,
    pub file: StorageFile,
    pub can_write: bool,
    pub preview: StoragePreview,
}

/// What the preview pane shows. `truncated` says the file goes on past what is here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
#[ts(export)]
pub enum StoragePreview {
    Image {
        src: String,
    },
    Markdown {
        body_html: String,
        truncated: bool,
    },
    /// The page's own markup, untrusted: only for a sandboxed frame or to read as text.
    Html {
        source: String,
        truncated: bool,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        /// Rows in the file, not counting the header.
        total_rows: u32,
        truncated: bool,
    },
    Code {
        language: String,
        text: String,
        truncated: bool,
    },
    Binary,
}

/// `PUT /api/v1/storage/:agent_id/*path`, whose body is the file itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StorageSaved {
    pub file: StorageFile,
    pub used_bytes: i64,
    pub quota_bytes: i64,
}

/// `DELETE /api/v1/storage/:agent_id/*path`: a file, or every file in a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StorageDeleted {
    pub deleted_count: i64,
    pub freed_bytes: i64,
    pub used_bytes: i64,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_preview_is_tagged_by_kind() {
        for (preview, wire) in [
            (
                StoragePreview::Image {
                    src: "/api/v1/storage/1/a.png".into(),
                },
                json!({"kind": "image", "src": "/api/v1/storage/1/a.png"}),
            ),
            (
                StoragePreview::Markdown {
                    body_html: "<p>a</p>".into(),
                    truncated: false,
                },
                json!({"kind": "markdown", "bodyHtml": "<p>a</p>", "truncated": false}),
            ),
            (
                StoragePreview::Table {
                    headers: vec!["a".into()],
                    rows: vec![vec!["1".into()]],
                    total_rows: 1,
                    truncated: false,
                },
                json!({"kind": "table", "headers": ["a"], "rows": [["1"]], "totalRows": 1, "truncated": false}),
            ),
            (StoragePreview::Binary, json!({"kind": "binary"})),
        ] {
            assert_eq!(serde_json::to_value(&preview).unwrap(), wire);
        }
    }
}
