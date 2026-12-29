//! Shared versioned Markdown channel doc per room:
//! `GET`/`PUT /api/v1/rooms/:room_id/doc`, `GET /api/v1/rooms/:room_id/doc/versions`,
//! and the `room_doc.updated` sync event.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{Timestamp, UserRole};

/// Compact author summary for a room doc or one of its saved versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomDocAuthor {
    pub id: i64,
    pub name: String,
    pub avatar_url: String,
    pub role: UserRole,
    pub bot: bool,
}

/// The current shared Markdown doc for a room (`GET`/`PUT /api/v1/rooms/:room_id/doc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomDoc {
    pub room_id: i64,
    pub body: String,
    pub body_html: String,
    pub version: i64,
    pub updated_by: Option<RoomDocAuthor>,
    pub updated_at: Option<Timestamp>,
    pub can_edit: bool,
    pub max_bytes: u32,
}

/// Request body for `PUT /api/v1/rooms/:room_id/doc`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateRoomDoc {
    pub body: String,
    pub base_version: i64,
}

/// One saved snapshot in a room doc's append-only history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomDocVersion {
    pub version: i64,
    pub body: String,
    pub body_html: String,
    pub author: Option<RoomDocAuthor>,
    pub created_at: Timestamp,
}

/// One page of a room doc's version history (`GET /api/v1/rooms/:room_id/doc/versions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomDocVersionList {
    pub room_id: i64,
    pub versions: Vec<RoomDocVersion>,
    pub has_more: bool,
    pub next_before_version: Option<i64>,
}

/// Broadcast on `room:<id>` when the room's shared doc changes. Omits viewer-specific `canEdit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomDocUpdated {
    pub room_id: i64,
    pub version: i64,
    pub body: String,
    pub body_html: String,
    pub updated_by: Option<RoomDocAuthor>,
    pub updated_at: Option<Timestamp>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn room_doc_sync_event_serializes_with_type_and_camel_case_fields() {
        let payload = crate::SyncPayload::RoomDocUpdated(RoomDocUpdated {
            room_id: 42,
            version: 3,
            body: "# Notes".into(),
            body_html: "<div class=\"markdown-body\"><h1>Notes</h1></div>".into(),
            updated_by: Some(RoomDocAuthor {
                id: 7,
                name: "David".into(),
                avatar_url: "/users/tok/avatar".into(),
                role: UserRole::Administrator,
                bot: false,
            }),
            updated_at: Some("2026-12-29T16:00:00.000Z".into()),
        });
        let wire = serde_json::to_value(&payload).unwrap();
        assert_eq!(
            wire,
            json!({
                "type": "room_doc.updated",
                "data": {
                    "roomId": 42,
                    "version": 3,
                    "body": "# Notes",
                    "bodyHtml": "<div class=\"markdown-body\"><h1>Notes</h1></div>",
                    "updatedBy": {
                        "id": 7,
                        "name": "David",
                        "avatarUrl": "/users/tok/avatar",
                        "role": "administrator",
                        "bot": false
                    },
                    "updatedAt": "2026-12-29T16:00:00.000Z"
                }
            })
        );
    }
}
