//! Room form facts and the non-direct room writes behind classic settings pages.
use serde::{Deserialize, Deserializer, Serialize};
use ts_rs::TS;

use crate::{Involvement, PostingMode, Room, RoomDetail, RoomKind, SidebarRow, StageRole, User};

/// `GET /api/v1/rooms/new?type=...` and `GET /api/v1/rooms/:id/edit`.
/// Existing forms are membership-scoped even for administrators and creators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomForm {
    #[serde(rename = "type")]
    #[ts(rename = "type")]
    pub kind: RoomKind,
    pub room_id: Option<i64>,
    pub name: Option<String>,
    pub icon_name: Option<String>,
    pub display_name: String,
    /// Effective selected active users. New selected-members forms select the viewer.
    pub user_ids: Vec<i64>,
    /// All persisted members, including inactive people; empty for a new room.
    pub member_ids: Vec<i64>,
    /// Active options in classic order. Direct edit contains only nonmembers.
    pub candidate_ids: Vec<i64>,
    /// The direct edit page's other members, or the viewer for a solo direct.
    pub display_member_ids: Vec<i64>,
    pub users: Vec<User>,
    /// The types the workspace creation rule allows, including Direct.
    pub allowed_types: Vec<RoomKind>,
    pub conversion_types: Vec<RoomKind>,
    pub can_submit: bool,
    pub can_delete: bool,
    pub can_leave: bool,
    pub group_capable: bool,
    pub default_involvement: Involvement,
    pub stage_roles: Vec<RoomFormStageRole>,
    pub topic: Option<String>,
    /// Configured audio target in bits per second; null uses the current huddle default.
    pub voice_bitrate: Option<i64>,
    /// Maximum distinct huddle users; null means unlimited. Room administrators bypass it.
    pub voice_user_limit: Option<i64>,
    /// Who may post; `normal` for new rooms and direct messages.
    pub posting_mode: PostingMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomFormStageRole {
    pub user_id: i64,
    pub role: StageRole,
}

/// `POST /api/v1/rooms`. Direct creation uses the existing `CreateDirect` endpoint.
/// `clientRoomId` identifies one create attempt, scoped to the viewer. Replays return 200.
/// No name presence/length rule is added beyond the classic domain's validations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
#[ts(export)]
pub enum CreateRoom {
    Open {
        client_room_id: String,
        name: Option<String>,
        icon_name: Option<String>,
        /// Optional initial members; the creator is always granted membership.
        #[ts(as = "Option<Vec<i64>>", optional)]
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        user_ids: Vec<i64>,
        /// Grant membership to every active non-personal-agent user when true.
        #[ts(optional)]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        add_everyone: Option<bool>,
        #[ts(optional)]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        posting_mode: Option<PostingMode>,
    },
    Closed {
        client_room_id: String,
        name: Option<String>,
        icon_name: Option<String>,
        user_ids: Vec<i64>,
        #[ts(optional)]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        posting_mode: Option<PostingMode>,
    },
    Voice {
        client_room_id: String,
        name: Option<String>,
        icon_name: Option<String>,
        user_ids: Vec<i64>,
        #[ts(optional)]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        posting_mode: Option<PostingMode>,
    },
    Stage {
        client_room_id: String,
        name: Option<String>,
        icon_name: Option<String>,
        user_ids: Vec<i64>,
        #[ts(optional)]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        posting_mode: Option<PostingMode>,
    },
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum CreateRoomFields {
    Open {
        #[serde(default)]
        client_room_id: String,
        name: Option<String>,
        icon_name: Option<String>,
        #[serde(default)]
        user_ids: Vec<i64>,
        #[serde(default, deserialize_with = "present_non_null")]
        add_everyone: Option<bool>,
        #[serde(default, deserialize_with = "present_non_null")]
        posting_mode: Option<PostingMode>,
    },
    Closed {
        #[serde(default)]
        client_room_id: String,
        name: Option<String>,
        icon_name: Option<String>,
        user_ids: Vec<i64>,
        #[serde(default, deserialize_with = "present_non_null")]
        posting_mode: Option<PostingMode>,
    },
    Voice {
        #[serde(default)]
        client_room_id: String,
        name: Option<String>,
        icon_name: Option<String>,
        user_ids: Vec<i64>,
        #[serde(default, deserialize_with = "present_non_null")]
        posting_mode: Option<PostingMode>,
    },
    Stage {
        #[serde(default)]
        client_room_id: String,
        name: Option<String>,
        icon_name: Option<String>,
        user_ids: Vec<i64>,
        #[serde(default, deserialize_with = "present_non_null")]
        posting_mode: Option<PostingMode>,
    },
}

impl<'de> Deserialize<'de> for CreateRoom {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match CreateRoomFields::deserialize(deserializer)? {
            CreateRoomFields::Open {
                client_room_id,
                name,
                icon_name,
                user_ids,
                add_everyone,
                posting_mode,
            } => Self::Open {
                client_room_id,
                name,
                icon_name,
                user_ids,
                add_everyone,
                posting_mode,
            },
            CreateRoomFields::Closed {
                client_room_id,
                name,
                icon_name,
                user_ids,
                posting_mode,
            } => Self::Closed {
                client_room_id,
                name,
                icon_name,
                user_ids,
                posting_mode,
            },
            CreateRoomFields::Voice {
                client_room_id,
                name,
                icon_name,
                user_ids,
                posting_mode,
            } => Self::Voice {
                client_room_id,
                name,
                icon_name,
                user_ids,
                posting_mode,
            },
            CreateRoomFields::Stage {
                client_room_id,
                name,
                icon_name,
                user_ids,
                posting_mode,
            } => Self::Stage {
                client_room_id,
                name,
                icon_name,
                user_ids,
                posting_mode,
            },
        })
    }
}

impl CreateRoom {
    pub fn posting_mode(&self) -> PostingMode {
        match self {
            Self::Open { posting_mode, .. }
            | Self::Closed { posting_mode, .. }
            | Self::Voice { posting_mode, .. }
            | Self::Stage { posting_mode, .. } => posting_mode.unwrap_or_default(),
        }
    }

    /// Viewer-scoped operation key; the client reuses it when a response is lost.
    pub fn client_room_id(&self) -> &str {
        match self {
            Self::Open { client_room_id, .. }
            | Self::Closed { client_room_id, .. }
            | Self::Voice { client_room_id, .. }
            | Self::Stage { client_room_id, .. } => client_room_id,
        }
    }
}

/// `PATCH /api/v1/rooms/:id`. Only Open and Closed can convert to one another.
/// Omit an attribute to retain it. Null clears nullable metadata.
/// An explicit member list replaces the full set and is required when making an open room private.
/// Empty numeric lists follow classic absent/empty-array semantics, not its blank sentinel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
#[ts(export)]
pub enum UpdateRoom {
    Open {
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        icon_name: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        topic: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        voice_bitrate: Option<Option<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        voice_user_limit: Option<Option<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        posting_mode: Option<PostingMode>,
    },
    Closed {
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        icon_name: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        user_ids: Option<Vec<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        topic: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        voice_bitrate: Option<Option<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        voice_user_limit: Option<Option<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        posting_mode: Option<PostingMode>,
    },
    Voice {
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        icon_name: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        user_ids: Option<Vec<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        topic: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        voice_bitrate: Option<Option<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        voice_user_limit: Option<Option<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        posting_mode: Option<PostingMode>,
    },
    Stage {
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        icon_name: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        user_ids: Option<Vec<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        topic: Option<Option<String>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        voice_bitrate: Option<Option<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        voice_user_limit: Option<Option<i64>>,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        posting_mode: Option<PostingMode>,
    },
}

impl UpdateRoom {
    /// The posting mode to set; `None` retains it.
    pub fn posting_mode(&self) -> Option<PostingMode> {
        match self {
            Self::Open { posting_mode, .. }
            | Self::Closed { posting_mode, .. }
            | Self::Voice { posting_mode, .. }
            | Self::Stage { posting_mode, .. } => *posting_mode,
        }
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum UpdateRoomFields {
    Open {
        #[serde(default, deserialize_with = "present")]
        name: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        icon_name: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        topic: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        voice_bitrate: Option<Option<i64>>,
        #[serde(default, deserialize_with = "present")]
        voice_user_limit: Option<Option<i64>>,
        #[serde(default, deserialize_with = "present_non_null")]
        posting_mode: Option<PostingMode>,
    },
    Closed {
        #[serde(default, deserialize_with = "present")]
        name: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        icon_name: Option<Option<String>>,
        #[serde(default, deserialize_with = "present_non_null")]
        user_ids: Option<Vec<i64>>,
        #[serde(default, deserialize_with = "present")]
        topic: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        voice_bitrate: Option<Option<i64>>,
        #[serde(default, deserialize_with = "present")]
        voice_user_limit: Option<Option<i64>>,
        #[serde(default, deserialize_with = "present_non_null")]
        posting_mode: Option<PostingMode>,
    },
    Voice {
        #[serde(default, deserialize_with = "present")]
        name: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        icon_name: Option<Option<String>>,
        #[serde(default, deserialize_with = "present_non_null")]
        user_ids: Option<Vec<i64>>,
        #[serde(default, deserialize_with = "present")]
        topic: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        voice_bitrate: Option<Option<i64>>,
        #[serde(default, deserialize_with = "present")]
        voice_user_limit: Option<Option<i64>>,
        #[serde(default, deserialize_with = "present_non_null")]
        posting_mode: Option<PostingMode>,
    },
    Stage {
        #[serde(default, deserialize_with = "present")]
        name: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        icon_name: Option<Option<String>>,
        #[serde(default, deserialize_with = "present_non_null")]
        user_ids: Option<Vec<i64>>,
        #[serde(default, deserialize_with = "present")]
        topic: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        voice_bitrate: Option<Option<i64>>,
        #[serde(default, deserialize_with = "present")]
        voice_user_limit: Option<Option<i64>>,
        #[serde(default, deserialize_with = "present_non_null")]
        posting_mode: Option<PostingMode>,
    },
}

impl<'de> Deserialize<'de> for UpdateRoom {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match UpdateRoomFields::deserialize(deserializer)? {
            UpdateRoomFields::Open {
                name,
                icon_name,
                topic,
                voice_bitrate,
                voice_user_limit,
                posting_mode,
            } => Self::Open {
                name,
                icon_name,
                topic,
                voice_bitrate,
                voice_user_limit,
                posting_mode,
            },
            UpdateRoomFields::Closed {
                name,
                icon_name,
                user_ids,
                topic,
                voice_bitrate,
                voice_user_limit,
                posting_mode,
            } => Self::Closed {
                name,
                icon_name,
                user_ids,
                topic,
                voice_bitrate,
                voice_user_limit,
                posting_mode,
            },
            UpdateRoomFields::Voice {
                name,
                icon_name,
                user_ids,
                topic,
                voice_bitrate,
                voice_user_limit,
                posting_mode,
            } => Self::Voice {
                name,
                icon_name,
                user_ids,
                topic,
                voice_bitrate,
                voice_user_limit,
                posting_mode,
            },
            UpdateRoomFields::Stage {
                name,
                icon_name,
                user_ids,
                topic,
                voice_bitrate,
                voice_user_limit,
                posting_mode,
            } => Self::Stage {
                name,
                icon_name,
                user_ids,
                topic,
                voice_bitrate,
                voice_user_limit,
                posting_mode,
            },
        })
    }
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn present_non_null<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// A successful room write. The viewer may have omitted or removed their own membership.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomMutation {
    pub room: Room,
    pub detail: Option<RoomDetail>,
    pub row: Option<SidebarRow>,
}

/// `DELETE /api/v1/rooms/:id`: access was revoked and destruction durably requested.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomRemoved {
    pub room_id: i64,
    pub deleted: bool,
}

/// `DELETE /api/v1/rooms/:id/membership`: a direct member left; the last one deletes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoomLeft {
    pub room_id: i64,
    pub deleted: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn voice_user_limit_patch_distinguishes_omitted_null_and_target() {
        for kind in ["open", "closed", "voice", "stage"] {
            let mut omitted = json!({"type":kind});
            if kind != "open" {
                omitted["userIds"] = json!([]);
            }
            for value in [None, Some(json!(null)), Some(json!(5))] {
                let mut input = omitted.clone();
                if let Some(value) = value {
                    input["voiceUserLimit"] = value;
                }
                let request: UpdateRoom = serde_json::from_value(input.clone()).unwrap();
                assert_eq!(serde_json::to_value(request).unwrap(), input);
            }
            for value in [json!("5"), json!(5.5), json!(true)] {
                let mut input = omitted.clone();
                input["voiceUserLimit"] = value;
                assert!(serde_json::from_value::<UpdateRoom>(input).is_err());
            }
        }
    }

    #[test]
    fn voice_bitrate_patch_distinguishes_omitted_null_and_target() {
        for kind in ["open", "closed", "voice", "stage"] {
            let mut omitted = json!({"type":kind});
            if kind != "open" {
                omitted["userIds"] = json!([]);
            }
            for value in [None, Some(json!(null)), Some(json!(384_000))] {
                let mut input = omitted.clone();
                if let Some(value) = value {
                    input["voiceBitrate"] = value;
                }
                let request: UpdateRoom = serde_json::from_value(input.clone()).unwrap();
                assert_eq!(serde_json::to_value(request).unwrap(), input);
            }
            for value in [json!("384000"), json!(384_000.5), json!(true)] {
                let mut input = omitted.clone();
                input["voiceBitrate"] = value;
                assert!(serde_json::from_value::<UpdateRoom>(input).is_err());
            }
        }
    }

    #[test]
    fn tagged_room_requests_reject_direct_and_unsupported_fields() {
        for kind in ["open", "closed", "voice", "stage"] {
            let mut input = json!({"type":kind,"name":null,"iconName":null});
            if kind != "open" {
                input["userIds"] = json!([]);
            }
            let mut create_input = input.clone();
            create_input["clientRoomId"] = json!("room-key");
            let create: CreateRoom = serde_json::from_value(create_input.clone()).unwrap();
            assert_eq!(serde_json::to_value(create).unwrap(), create_input);
            let update: UpdateRoom = serde_json::from_value(input.clone()).unwrap();
            assert_eq!(serde_json::to_value(update).unwrap(), input);
            input["creatorId"] = json!(4);
            assert!(serde_json::from_value::<CreateRoom>(input.clone()).is_err());
            assert!(serde_json::from_value::<UpdateRoom>(input).is_err());
        }
        for input in [
            json!({"type":"direct","userIds":[]}),
            json!({"type":"stage","userIds":[""]}),
            json!({"type":"open","userIds":null}),
            json!({"type":"open","userIds":[""]}),
            json!({"type":"open","addEveryone":null}),
            json!({"type":"open","addEveryone":"true"}),
        ] {
            assert!(serde_json::from_value::<CreateRoom>(input.clone()).is_err());
            assert!(serde_json::from_value::<UpdateRoom>(input).is_err());
        }
        assert!(serde_json::from_value::<UpdateRoom>(json!({"type":"open","userIds":[]})).is_err());
        assert!(
            serde_json::from_value::<UpdateRoom>(json!({"type":"open","addEveryone":true}))
                .is_err()
        );
        for input in [
            json!({"type":"open","clientRoomId":"room-key","name":null,"iconName":null}),
            json!({"type":"open","clientRoomId":"room-key","name":"test","iconName":null,"userIds":[5, 9]}),
            json!({"type":"open","clientRoomId":"room-key","name":"test","iconName":null,"addEveryone":false}),
            json!({"type":"open","clientRoomId":"room-key","name":"test","iconName":null,"addEveryone":true}),
            json!({"type":"open","clientRoomId":"room-key","name":"test","iconName":null,"userIds":[5],"addEveryone":true}),
        ] {
            let create: CreateRoom = serde_json::from_value(input.clone()).unwrap();
            assert_eq!(serde_json::to_value(create).unwrap(), input);
        }
        let open_omitted: CreateRoom = serde_json::from_value(
            json!({"type":"open","clientRoomId":"room-key","name":null,"iconName":null,"userIds":[]}),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&open_omitted).unwrap(),
            json!({"type":"open","clientRoomId":"room-key","name":null,"iconName":null})
        );
        assert!(matches!(
            open_omitted,
            CreateRoom::Open {
                add_everyone: None,
                ..
            }
        ));
        let open_explicit_false: CreateRoom = serde_json::from_value(
            json!({"type":"open","clientRoomId":"room-key","name":null,"iconName":null,"userIds":[],"addEveryone":false}),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&open_explicit_false).unwrap(),
            json!({"type":"open","clientRoomId":"room-key","name":null,"iconName":null,"addEveryone":false})
        );
        assert!(matches!(
            open_explicit_false,
            CreateRoom::Open {
                add_everyone: Some(false),
                ..
            }
        ));
        for kind in ["closed", "voice", "stage"] {
            assert!(
                serde_json::from_value::<CreateRoom>(
                    json!({"type":kind,"clientRoomId":"room-key"})
                )
                .is_err()
            );
        }
    }

    #[test]
    fn room_management_patch_accepts_omitted_and_explicit_member_lists() {
        for kind in ["closed", "voice", "stage"] {
            let omitted = json!({"type":kind,"topic":"New topic"});
            let explicit = json!({"type":kind,"topic":"New topic","userIds":[5, 9]});
            for input in [omitted, explicit] {
                let update: UpdateRoom = serde_json::from_value(input.clone()).unwrap();
                assert_eq!(serde_json::to_value(update).unwrap(), input);
            }
            assert!(
                serde_json::from_value::<UpdateRoom>(json!({"type":kind,"userIds":null})).is_err()
            );
        }
    }

    #[test]
    fn room_patch_distinguishes_missing_null_and_strings_for_every_type() {
        for kind in ["open", "closed", "voice", "stage"] {
            for value in [None, Some(json!(null)), Some(json!(" :FIRE: "))] {
                let mut input = json!({"type":kind});
                if kind != "open" {
                    input["userIds"] = json!([]);
                }
                if let Some(value) = value {
                    input["name"] = value.clone();
                    input["iconName"] = value.clone();
                    input["topic"] = value;
                }
                let update: UpdateRoom = serde_json::from_value(input.clone()).unwrap();
                assert_eq!(serde_json::to_value(update).unwrap(), input);
            }
        }
    }
    #[test]
    fn management_refresh_is_optional_in_existing_sidebar_payloads() {
        let mut row = crate::tests::row();
        let old = serde_json::to_value(&row).unwrap();
        assert!(old.get("refreshRoom").is_none());
        assert_eq!(
            serde_json::from_value::<crate::SidebarRow>(old).unwrap(),
            row
        );
        row.refresh_room = Some(true);
        let wire = serde_json::to_value(&row).unwrap();
        assert_eq!(wire["refreshRoom"], json!(true));
        assert_eq!(
            serde_json::from_value::<crate::SidebarRow>(wire).unwrap(),
            row
        );
        let removed: crate::SidebarRowRemoved =
            serde_json::from_value(json!({"roomId": 12})).unwrap();
        assert_eq!(removed.refresh_room, None);
        assert_eq!(
            serde_json::to_value(removed).unwrap(),
            json!({"roomId": 12})
        );
        let refreshed = crate::SidebarRowRemoved {
            room_id: 12,
            refresh_room: Some(true),
        };
        let wire = json!({"roomId": 12, "refreshRoom": true});
        assert_eq!(serde_json::to_value(refreshed).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<crate::SidebarRowRemoved>(wire).unwrap(),
            refreshed
        );
    }
}
