//! `Sessions::TransfersController` (reference/app/controllers/sessions/transfers_controller.rb):
//! sign in on another device with a user's transfer link.

use campfire_db::User;
use campfire_kit::{Ctx, Error, Result, StatusCode, format};

use crate::app::AppCtx;
use crate::authentication::{SignInProof, TRANSFER_SIGN_IN};
use crate::concerns::{self, Before};
use crate::controllers::auth::{self, ResponseMode};
use crate::controllers::two_factor;
use campfire_runtime::transfer_links;

/// `allow_unauthenticated_access`. The transfer page is the SPA's
/// (`/app/session/transfers/:id`), which signs in with `PUT /api/v1/session/transfers/:id`.
pub async fn show(c: &mut Ctx) -> Result {
    auth::before_actions(
        c,
        "sessions/transfers#show",
        Before::default().allow_unauthenticated_access(),
        ResponseMode::Html,
    )
    .await?;
    c.respond_to(&[&format::HTML])?;
    let path = spa_path(c);
    concerns::redirect_to_signed_out_spa(c, &path, StatusCode::FOUND)
}

/// The retained page's auto-submitted form goes to the SPA's transfer page with the link unused:
/// the SPA asks before it signs in.
pub async fn update(c: &mut Ctx) -> Result {
    let path = spa_path(c);
    concerns::redirect_to_signed_out_spa(c, &path, StatusCode::SEE_OTHER)
}

fn spa_path(c: &Ctx) -> String {
    format!(
        "/app/session/transfers/{}",
        campfire_routes::escape(c.param_str("id").unwrap_or_default(), false)
    )
}

pub async fn update_json(c: &mut Ctx) -> Result {
    let result = update_response(c, ResponseMode::Json).await;
    auth::complete(c, result)
}

async fn update_response(c: &mut Ctx, mode: ResponseMode) -> Result {
    auth::before_actions(
        c,
        "sessions/transfers#update",
        Before::default().allow_unauthenticated_access(),
        mode,
    )
    .await?;
    let transfer_id = c.param_str("id").unwrap_or_default().to_string();
    let secrets = c.app().secrets.clone();
    let now = c.app().db.env().now();
    let link = transfer_id.clone();
    // `User.active.find_by_transfer_id(params[:id])`
    let user = c
        .app()
        .db
        .read_snapshot(move |conn| {
            Ok(match transfer_links::verify(conn, &secrets, &link, now)? {
                Some(id) => User::find_by_id(conn, id)?.filter(User::is_active),
                None => None,
            })
        })
        .await
        .map_err(Error::internal)?;
    match user {
        Some(user) => {
            // Checked again when the session starts, so a link ended meanwhile starts none.
            let proof = SignInProof::transfer(&c.app().secrets, &user, transfer_id);
            two_factor::begin_session_response(c, user, TRANSFER_SIGN_IN, Some(proof), mode).await
        }
        None => {
            super::record_sign_in_failure(c, "transfer", String::new()).await?;
            if mode == ResponseMode::Json {
                return auth::field_error(
                    c,
                    StatusCode::BAD_REQUEST,
                    "base",
                    "This sign-in link is invalid or expired.",
                );
            }
            Ok(c.head(StatusCode::BAD_REQUEST))
        }
    }
}
