//! `Users::PushSubscriptionsController` (reference/app/controllers/users/push_subscriptions_controller.rb):
//! the signed-in user's Web Push subscriptions.

pub mod test_notifications;

use std::collections::HashMap;
use std::sync::Mutex;

use campfire_db::{CachedStatements, Connection, DeviceClass, PushSubscription, Session};
use campfire_kit::{Ctx, Error, ParamMap, Result, StatusCode, halt, permit_keys};
use rusqlite::types::Value;

use crate::app::AppCtx;
use crate::concerns::current_session;
use crate::net::{Network, guard};

/// The classic save path after the caller has authenticated the owner and supplied its params.
pub async fn enroll(c: &mut Ctx, user_id: i64) -> Result {
    enroll_for_device(c, user_id, None).await
}

pub async fn enroll_for_device(
    c: &mut Ctx,
    user_id: i64,
    device_class: Option<DeviceClass>,
) -> Result {
    let params = push_subscription_params(c)?;

    let network = c.app().subscription_network.clone();
    let session = current_session(c).cloned();
    let existing = {
        let params = params.clone();
        c.app()
            .db
            .read(move |conn| find_by(conn, user_id, &params))
            .await
            .map_err(Error::internal)?
    };
    match existing {
        // Existing endpoints must pass current validations
        Some(subscription) => {
            if !validate(&subscription, &network).await.is_empty() {
                return Ok(c.head(StatusCode::UNPROCESSABLE_ENTITY));
            }
            let signed_in = c
                .app()
                .db
                .write(move |tx| {
                    // Signed out while the endpoint resolved.
                    if !Session::exists(tx.conn(), session.as_ref().map(|session| session.id))? {
                        return Ok(false);
                    }
                    subscription.touch_for_device(tx, device_class, session.as_ref())?;
                    Ok(true)
                })
                .await
                .map_err(Error::internal)?;
            if signed_in {
                Ok(c.head(StatusCode::OK))
            } else {
                halt(c.head(StatusCode::UNAUTHORIZED))
            }
        }
        None => {
            let value = |key: &str| params.get(key).and_then(|p| p.to_s());
            let mut subscription = PushSubscription::new(
                user_id,
                value("endpoint").as_deref(),
                value("p256dh_key").as_deref(),
                value("auth_key").as_deref(),
                c.request.user_agent(),
            );
            subscription.device_class = device_class;
            subscription.session_id = session.as_ref().map(|session| session.id);
            let resolved = resolve_endpoint(&subscription, &network).await;
            let result = c
                .app()
                .db
                .write(move |tx| {
                    // Signed out while the endpoint resolved.
                    if !Session::exists(tx.conn(), session.as_ref().map(|session| session.id))? {
                        return Ok(Enrolled::SignedOut);
                    }
                    let resolve = |host: &str| resolved.get(host).cloned().flatten();
                    // Two requests for one subscription (two tabs, or the SPA's retry) can both
                    // find no row and then await DNS. The write lock serializes them here, so the
                    // later one finds the row the earlier one saved. Like the existing-row path,
                    // it must pass current validations (with its own resolution) before touching
                    // that row instead of inserting a duplicate; the table has no unique index.
                    if let Some(saved) = find_by(tx.conn(), user_id, &params)? {
                        if !subscription.validate(&resolve).is_empty() {
                            return Ok(Enrolled::OverlapRefused);
                        }
                        saved.touch_for_device(tx, device_class, session.as_ref())?;
                        return Ok(Enrolled::OverlapTouched);
                    }
                    PushSubscription::create(tx, &subscription, &resolve)?;
                    Ok(Enrolled::Inserted)
                })
                .await;
            if let Ok(outcome @ (Enrolled::OverlapTouched | Enrolled::OverlapRefused)) = &result {
                tracing::debug!(
                    ?outcome,
                    "push subscription enrollment found the row an overlapping request saved"
                );
            }
            match result {
                Ok(Enrolled::Inserted | Enrolled::OverlapTouched) => Ok(c.head(StatusCode::OK)),
                Ok(Enrolled::SignedOut) => halt(c.head(StatusCode::UNAUTHORIZED)),
                Ok(Enrolled::OverlapRefused) | Err(campfire_db::Error::RecordInvalid(_)) => {
                    Ok(c.head(StatusCode::UNPROCESSABLE_ENTITY))
                }
                Err(error) => Err(Error::internal(error)),
            }
        }
    }
}

/// Saves this browser's subscription in place of the user's saved row `replaced_id` (a
/// background refresh or a key rotation), in one write: 404 when that row is gone (removed from
/// another device), creating nothing, so a refresh never brings a removed device back; 422 when
/// the endpoint fails validation; otherwise the matching row is touched, or a new one inserted,
/// and the replaced row goes when it isn't the one kept.
pub async fn replace_for_device(
    c: &mut Ctx,
    user_id: i64,
    device_class: Option<DeviceClass>,
    replaced_id: i64,
) -> Result {
    let params = push_subscription_params(c)?;
    let network = c.app().subscription_network.clone();
    let value = |key: &str| params.get(key).and_then(|p| p.to_s());
    let mut subscription = PushSubscription::new(
        user_id,
        value("endpoint").as_deref(),
        value("p256dh_key").as_deref(),
        value("auth_key").as_deref(),
        c.request.user_agent(),
    );
    subscription.device_class = device_class;
    let session = current_session(c).cloned();
    subscription.session_id = session.as_ref().map(|session| session.id);
    let resolved = resolve_endpoint(&subscription, &network).await;
    let result = c
        .app()
        .db
        .write(move |tx| {
            if !Session::exists(tx.conn(), session.as_ref().map(|session| session.id))? {
                return Ok(Replaced::SignedOut);
            }
            let replaced = match PushSubscription::find(tx.conn(), replaced_id) {
                Ok(saved) if saved.user_id == user_id => saved,
                Ok(_) | Err(campfire_db::Error::RecordNotFound(_)) => return Ok(Replaced::Gone),
                Err(error) => return Err(error),
            };
            let resolve = |host: &str| resolved.get(host).cloned().flatten();
            if !subscription.validate(&resolve).is_empty() {
                return Ok(Replaced::Refused);
            }
            let kept = match find_by(tx.conn(), user_id, &params)? {
                Some(saved) => {
                    saved.touch_for_device(tx, device_class, session.as_ref())?;
                    saved.id
                }
                None => PushSubscription::create(tx, &subscription, &resolve)?.id,
            };
            if kept != replaced.id {
                replaced.destroy(tx)?;
            }
            Ok(Replaced::Saved)
        })
        .await;
    match result {
        Ok(Replaced::Saved) => Ok(c.head(StatusCode::OK)),
        Ok(Replaced::SignedOut) => halt(c.head(StatusCode::UNAUTHORIZED)),
        Ok(Replaced::Gone) => Ok(c.head(StatusCode::NOT_FOUND)),
        Ok(Replaced::Refused) | Err(campfire_db::Error::RecordInvalid(_)) => {
            Ok(c.head(StatusCode::UNPROCESSABLE_ENTITY))
        }
        Err(error) => Err(Error::internal(error)),
    }
}

/// How a replacing save ended.
enum Replaced {
    Saved,
    Gone,
    Refused,
    /// The session that asked had ended by then.
    SignedOut,
}

/// How a new enrollment's write ended: its own row, or the row an overlapping request saved
/// first (touched when this request's endpoint still validates, refused when it doesn't), or
/// nothing, as the session that asked had ended.
#[derive(Debug, Clone, Copy)]
enum Enrolled {
    Inserted,
    OverlapTouched,
    OverlapRefused,
    SignedOut,
}

/// `params.require(:push_subscription).permit(:endpoint, :p256dh_key, :auth_key)`
fn push_subscription_params(c: &Ctx) -> Result<ParamMap> {
    Ok(c.params
        .require("push_subscription")?
        .permit(&permit_keys(&["endpoint", "p256dh_key", "auth_key"])))
}

/// `Current.user.push_subscriptions.find_by(push_subscription_params)`: only the given keys are
/// conditions (none at all finds the user's first subscription); nil is `IS NULL`.
fn find_by(
    conn: &Connection,
    user_id: i64,
    params: &ParamMap,
) -> campfire_db::Result<Option<PushSubscription>> {
    let mut sql = String::from(
        r#"SELECT "push_subscriptions"."id" FROM "push_subscriptions" WHERE "push_subscriptions"."user_id" = ?"#,
    );
    let mut values = vec![Value::Integer(user_id)];
    for (key, param) in params.iter() {
        match param.to_s() {
            Some(value) => {
                sql.push_str(&format!(r#" AND "push_subscriptions"."{key}" = ?"#));
                values.push(Value::Text(value));
            }
            None => sql.push_str(&format!(r#" AND "push_subscriptions"."{key}" IS NULL"#)),
        }
    }
    sql.push_str(" LIMIT 1");
    let id: Option<i64> = conn
        .query_row_cached(&sql, rusqlite::params_from_iter(values), |row| row.get(0))
        .map(Some)
        .or_else(|error| {
            if error == rusqlite::Error::QueryReturnedNoRows {
                Ok(None)
            } else {
                Err(error)
            }
        })?;
    id.map(|id| PushSubscription::find(conn, id)).transpose()
}

/// `subscription.valid?`
async fn validate(subscription: &PushSubscription, network: &Network) -> campfire_db::Errors {
    let resolved = resolve_endpoint(subscription, network).await;
    subscription.validate(&|host| resolved.get(host).cloned().flatten())
}

/// `RestrictedHTTP::PrivateNetworkGuard.resolve(endpoint_uri.host)`, done ahead of the (synchronous)
/// validation for the one host it asks about: a first pass records the host, then it's resolved.
async fn resolve_endpoint(
    subscription: &PushSubscription,
    network: &Network,
) -> HashMap<String, Option<String>> {
    let asked = Mutex::new(None);
    subscription.validate(&|host| {
        *asked.lock().unwrap() = Some(host.to_string());
        None
    });
    let mut resolved = HashMap::new();
    if let Some(host) = asked.into_inner().unwrap() {
        let ip = guard::resolve(&*network.resolver, &host)
            .await
            .ok()
            .map(|ip| ip.to_string());
        resolved.insert(host, ip);
    }
    resolved
}
