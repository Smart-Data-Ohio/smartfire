//! Ordered user and boost fields for bot responses.
use serde::{Deserialize, Serialize};

/// `users/_user.json.jbuilder`: `json.(user, :id, :name, :role)` and `avatar_url`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct UserJson {
    pub id: i64,
    pub name: String,
    /// "member", "administrator" or "bot".
    pub role: String,
    /// `fresh_user_avatar_url(user)`: a full URL.
    pub avatar_url: String,
}

/// `messages/boosts/_boost.json.jbuilder`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct BoostJson {
    pub id: i64,
    pub content: String,
    /// `boost.created_at.utc`, formatted by [`super::support::json_time`].
    pub created_at: String,
    pub booster: UserJson,
    pub message: BoostMessageJson,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct BoostMessageJson {
    pub id: i64,
    /// `room_message_url(boost.message.room, boost.message)`.
    pub url: String,
}
