//! `Google::CalendarNotificationsController` is an API controller without session or CSRF.
use crate::app::AppCtx;
use campfire_db::models::google_calendar;
use campfire_kit::{Ctx, Error, Result, StatusCode};
pub async fn notifications(c: &mut Ctx) -> Result {
    let header = |name: &str| {
        c.request
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let (id, token, state, number) = (
        header("x-goog-channel-id"),
        header("x-goog-channel-token"),
        header("x-goog-resource-state"),
        header("x-goog-message-number"),
    );
    // Refused by a reader, so only a channel's own notifications wait for the writer.
    let (channel_id, channel_token) = (id.clone(), token.clone());
    let refused = c
        .app()
        .db
        .read(move |conn| {
            Ok(google_calendar::notified_channel(conn, &channel_id, &channel_token)?.err())
        })
        .await
        .map_err(Error::internal)?;
    if let Some(status) = refused {
        return Ok(c.head(StatusCode::from_u16(status).unwrap()));
    }
    let status = c
        .app()
        .db
        .write(move |tx| google_calendar::notification(tx, &id, &token, &state, &number))
        .await
        .map_err(Error::internal)?;
    Ok(c.head(StatusCode::from_u16(status).unwrap()))
}
