//! Signed link-preview images (`app/controllers/embeds/images_controller.rb`).
use crate::app::AppCtx;
use crate::concerns::{Before, before_actions, require_current_user};
use crate::integrations::{image_proxy, net::Network};
use campfire_kit::{Ctx, ExpiresIn, Result, SendOptions, StatusCode};

pub async fn show(c: &mut Ctx) -> Result {
    before_actions(c, Before::default()).await?;
    let signed = c.param_str("signed").unwrap_or("");
    let Some(url) = image_proxy::verified_url(&c.app().secrets, signed, c.now()) else {
        return Ok(c.head(StatusCode::NOT_FOUND));
    };
    let net = c
        .current::<Network>()
        .cloned()
        .unwrap_or_else(Network::for_links);
    let member_id = require_current_user(c)?.id;
    match image_proxy::fetch_for(member_id, &net, &url).await {
        Ok((body, content_type)) => {
            c.expires_in(3600, ExpiresIn::default());
            // The front would copy the image to compress it, and `body` counts it until it's sent.
            c.set_header("no-gzip-compression", "1");
            Ok(c.send_data(body, SendOptions::inline(&content_type)))
        }
        Err(error) => Ok(c.head(if error.denied() {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_GATEWAY
        })),
    }
}
