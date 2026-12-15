//! Rooms::Boards::AutomationsController: board membership first, then creator/admin.
mod sla;
use crate::app::AppCtx;
use crate::concerns::{Before, before_actions, require_current_user};
use crate::controllers::presenters::page::db_error;
use campfire_db::{NewBoardSlaRule, Room};
use campfire_kit::{Ctx, Redirect, Result};
pub use sla::update_sla_rules;

pub async fn board(c: &mut Ctx) -> Result<Room> {
    before_actions(c, Before::default()).await?;
    let id = c.param_str("board_id").and_then(super::cast_integer);
    let user = require_current_user(c)?.id;
    let room = c
        .app()
        .db
        .read(move |conn| {
            Ok(match id {
                Some(id) => Room::find_for_user(conn, user, id)?,
                None => None,
            })
        })
        .await
        .map_err(db_error)?;
    let Some(room) = room.filter(Room::board) else {
        return super::inaccessible_room(c);
    };
    super::ensure_can_administer(c, &room)?;
    Ok(room)
}
fn path(room: &Room) -> String {
    format!("/rooms/boards/{}/automations", room.id)
}
fn redirect(c: &mut Ctx, room: &Room, notice: Option<&str>, alert: Option<&str>) -> Result {
    c.redirect_to_with(
        &path(room),
        Redirect {
            notice: notice.map(str::to_owned),
            alert: alert.map(str::to_owned),
            ..Default::default()
        },
    )
}

fn blank(input: &NewBoardSlaRule) -> bool {
    input
        .nudge_after_minutes
        .as_deref()
        .is_none_or(campfire_richtext::ruby::is_blank)
        && input
            .escalate_after_minutes
            .as_deref()
            .is_none_or(campfire_richtext::ruby::is_blank)
}
fn label(status: &str) -> &str {
    match status {
        "in_progress" => "In progress",
        "blocked" => "Blocked",
        "done" => "Done",
        _ => "Planned",
    }
}
fn sentence(messages: &[String]) -> String {
    match messages {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        many => format!(
            "{}, and {}",
            many[..many.len() - 1].join(", "),
            many.last().unwrap()
        ),
    }
}
