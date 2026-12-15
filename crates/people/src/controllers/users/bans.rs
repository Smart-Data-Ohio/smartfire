//! `Users::BansController` (reference/app/controllers/users/bans_controller.rb).

use campfire_kit::{Ctx, Error, Result};

use crate::app::AppCtx;

/// The transaction shared by classic bans and their JSON twins. Preserve `RecordInvalid` for
/// the API's `Validation` envelope; classic handlers map it to their original bare 422.
pub async fn set_banned(c: &Ctx, mut user: campfire_db::User, banned: bool) -> Result<()> {
    let audit = crate::controllers::two_factor::audit_context(c)?;
    c.app()
        .db
        .write(move |tx| {
            campfire_db::models::user::profile_settings::update(tx, user.id, Default::default())?;
            crate::authentication::set_user_banned(tx, &mut user, banned, &audit)
        })
        .await
        .map_err(Error::internal)
}
