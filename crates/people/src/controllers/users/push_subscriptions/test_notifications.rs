//! `Users::PushSubscriptions::TestNotificationsController`
//! (reference/app/controllers/users/push_subscriptions/test_notifications_controller.rb).

use campfire_db::{Event, PushSubscription, models::push_subscription::TestNotificationJob};
use campfire_kit::{Ctx, Error, Result};

use crate::app::AppCtx;

/// Find an owned subscription and enqueue the classic durable test push. Returns its destination.
pub async fn enqueue(c: &mut Ctx, user_id: i64, id: i64) -> Result<String> {
    let subscription = c
        .app()
        .db
        .read(move |conn| match PushSubscription::find(conn, id) {
            Ok(subscription) if subscription.user_id == user_id => Ok(Some(subscription)),
            Ok(_) | Err(campfire_db::Error::RecordNotFound(_)) => Ok(None),
            Err(error) => Err(error),
        })
        .await
        .map_err(Error::internal)?
        .ok_or(Error::NotFound)?;

    let location = c.url_for(&campfire_routes::user_push_subscriptions());
    let job = TestNotificationJob {
        subscription_id: subscription.id,
        user_id,
        body: uuid::Uuid::new_v4().to_string(),
        path: location.clone(),
    };
    c.app()
        .db
        .write(move |tx| {
            tx.emit_after_commit(Event::job(&job));
            Ok(())
        })
        .await
        .map_err(Error::internal)?;
    Ok(location)
}
