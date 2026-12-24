//! The classic people directory and person page as JSON (S7).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{Presence, User};

/// `GET /api/v1/people` (`users#index`): everyone active but the viewer, as the classic directory
/// lists them (starred first, then by name, case-insensitively: `presentation::directory`'s order).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PeopleDirectory {
    pub people: Vec<DirectoryPerson>,
    /// The `User` entry for every row (`dto::users`, as `directs/candidates` does).
    pub users: Vec<User>,
}

/// A classic directory row (`users/index.html:27-31`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DirectoryPerson {
    pub user_id: i64,
    pub ignored_by_me: bool,
    /// The classic row's "Online" / "Offline" (`Person.online`).
    pub online: bool,
    /// Starred by the viewer.
    pub starred: bool,
    /// Has an `agents` row (the classic "Agent" badge; a bot without one shows "Bot").
    pub agent: bool,
}

/// `GET /api/v1/people/{id}` (`users#show`): what the classic page shows this viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PersonProfile {
    pub user: User,
    pub ignored_by_me: bool,
    /// `profile_status_in_zone`, worded in the request's time zone. Set for a person who isn't
    /// deactivated, including banned people; `None` for bots (`users/show.html:21,45-49`).
    pub status: Option<PersonStatus>,
    /// `Some(allowed)` for an active person other than the viewer (`users/show.html:51` and
    /// `users/statuses/_allowance.html:2-8`); otherwise `None`.
    pub dnd_allowed: Option<bool>,
    /// Administrators only, for a person who isn't deactivated (`users/show.html:45-47`).
    pub email_address: Option<String>,
    /// An administrator, for an active person: `POST /api/v1/people/{id}/sign_in_link` makes the
    /// link that signs them in on another device.
    pub can_create_sign_in_link: bool,
    /// Administrator, not the viewer, a person, not deactivated (`users/show.html:45,62-65`).
    /// The button bans or removes the ban according to `user.status` (`users/_ban_button.html:1-7`).
    pub can_ban: bool,
    /// Active bot and administrator or agent owner (`users/show.html:28`): the capability-grants link.
    pub can_manage_bot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct BlockList {
    /// Whose list this is: the signed-in viewer the server answered for.
    pub viewer_id: i64,
    pub people: Vec<BlockedPerson>,
    /// The bot users of those people's personal agents, ignored along with them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub agent_user_ids: Option<Vec<i64>>,
    pub revision: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct BlockedPerson {
    pub user: User,
    pub ignored_by_me: bool,
    pub created_at: crate::Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct BlockState {
    /// Whose ignore list changed: the signed-in viewer who made the change.
    pub viewer_id: i64,
    pub user_id: i64,
    pub ignored_by_me: bool,
    /// Orders concurrent changes and the viewer's notification badge refresh.
    pub revision: i64,
}

/// `POST /api/v1/people/{id}/sign_in_link`: a link that signs the person in on another device for
/// the next four hours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SignInLink {
    /// The absolute sign-in transfer URL, as `AccountSettings` has the member's own.
    pub transfer_url: String,
    /// `transfer_url`'s QR code, a whole SVG document drawn here, so the page needn't put the link
    /// in a `/qr_code/...` URL.
    pub transfer_qr_svg: String,
}

/// The badge rendered by `users/statuses/_profile_status.html:2`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PersonStatus {
    /// The existing workspace presence.
    pub presence: Presence,
    /// The badge's status line, `None` when there's none.
    pub status_text: Option<String>,
}
