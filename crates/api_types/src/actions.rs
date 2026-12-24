//! Message actions beyond editing: pins, saved items and forwards.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::{MessageDTO, Timestamp, User};

/// The reply to `POST` (201) and `DELETE` (200) `/api/v1/messages/:id/pin`
/// (`messages/pins#create` / `#destroy`), and the `message.pinned` event on `room:<id>` (the JSON
/// twin of the pin badge, `pins_count` and `pins_list` replaces).
///
/// Any human member of the message's room may pin or unpin any message, replies included.
/// Pinning a pinned message and unpinning an unpinned one succeed unchanged. A room holds at most
/// 50 pins (`MessagePin::MAX_PER_ROOM`): one more is a 422.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PinState {
    pub message_id: i64,
    pub room_id: i64,
    pub pinned: bool,
    /// The room's pin count afterwards (`MessagePin::count_for_room`), for the header.
    pub pin_count: i64,
}

/// `GET /api/v1/rooms/:id/pins`: the room's pins, newest first (`created_at DESC, id DESC`),
/// at most 50, with the pinned messages themselves so the pane renders them in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PinList {
    pub pins: Vec<Pin>,
    /// The pinned messages, one per pin, in no particular order.
    pub messages: Vec<MessageDTO>,
    /// The pinners and the messages' creators, once each.
    pub users: Vec<User>,
}

/// One `message_pins` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Pin {
    pub message_id: i64,
    pub pinner_id: i64,
    pub pinned_at: Timestamp,
}

/// `saved_items.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SavedStatus {
    InProgress,
    Done,
}

/// One of the viewer's saved items (`saved_items`, unique per person and message). The reply
/// to `POST /api/v1/saved`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SavedItem {
    /// For `PATCH /api/v1/saved/:id` ([`crate::UpdateSavedItem`]) and `DELETE /api/v1/saved/:id`
    /// (unsave: 204, no body; its reminder activity items go too).
    pub id: i64,
    pub message_id: i64,
    pub status: SavedStatus,
    /// When to remind the viewer; `null` for no reminder. Changing it re-arms the reminder
    /// (`remindedAt` goes back to `null`).
    pub remind_at: Option<Timestamp>,
    /// When the reminder went out; `null` until it does.
    pub reminded_at: Option<Timestamp>,
    pub created_at: Timestamp,
}

/// `POST /api/v1/saved`: save a message for later (`saved_items#create`, `SavedItem::save_for`).
/// Any message the viewer can reach (404 otherwise). Saving a saved message only replaces
/// `remindAt`, clearing it when `null` (it doesn't toggle).
/// Answers the [`SavedItem`] (201) and publishes `saved.changed` to the viewer's other tabs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SaveMessage {
    pub message_id: i64,
    /// Must be in the future (422 otherwise); `null` for no reminder.
    pub remind_at: Option<Timestamp>,
}

/// Which of a page's messages the viewer saved: carried by [`crate::MessagePage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SavedMark {
    pub message_id: i64,
    pub saved_item_id: i64,
}

/// The `saved.changed` event on the viewer's `user` topic: they saved, unsaved, marked done or
/// reopened a message in another tab (or the reply to `PATCH /api/v1/saved/:id` did), or its
/// reminder went out (`reminded_at` set by the 30-second dispatcher). New: the classic app has
/// no broadcast for saved items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SavedChanged {
    pub message_id: i64,
    /// The saved item as it is now, or `null` when it was unsaved.
    pub item: Option<SavedItem>,
}

/// `GET /api/v1/forward_destinations`: where the viewer may forward to
/// (`message_forwards#destinations`): their rooms except boards, sorted by name, each with its
/// most recently active threads (up to 50; fewer for someone in more than 40 rooms). Locked
/// threads are left out.
///
/// `?query=…` searches every thread: a room whose name contains it is listed as without a query,
/// any other only with its threads whose names contain it. Case is ignored.
///
/// `?roomId=…&before=…` (with the same `query`) answers that room alone, with its next threads.
/// `before` is the room's [`ForwardDestination::next_cursor`]; anything else is a 422
/// `Validation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ForwardDestinationList {
    pub destinations: Vec<ForwardDestination>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ForwardDestination {
    pub room_id: i64,
    /// The name the viewer knows the room by (a direct message's is relative to them).
    pub name: String,
    pub direct: bool,
    pub threads: Vec<ForwardThread>,
    /// Where this room's next threads start; `null` when `threads` has the last of them.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ForwardThread {
    pub id: i64,
    pub name: String,
    pub status: crate::ThreadStatus,
}

/// `POST /api/v1/messages/:id/forwards`: forward a message the viewer can see
/// (`message_forwards#create`). Each destination gets a new message with a frozen copy of the
/// body, the attachment and the note, published as `message.created` there.
///
/// 422 when: not 1 to 5 destinations, a room isn't the viewer's or is a board, a thread doesn't
/// belong to its room or is locked, a destination repeats, or the note is
/// over 50 000 characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateForwards {
    /// Shown above the forwarded body; blank or `null` for none.
    pub note: Option<String>,
    pub destinations: Vec<ForwardTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ForwardTarget {
    pub room_id: i64,
    /// A thread in that room, or `null` for its root timeline.
    pub thread_id: Option<i64>,
}

/// The reply to `POST /api/v1/messages/:id/forwards` (201): one per destination, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ForwardResult {
    pub forwards: Vec<MessageDTO>,
}
