//! `SessionsController` (reference/app/controllers/sessions_controller.rb): sign in and out.

pub mod transfers;

use campfire_db::{PushSubscription, User, UserDevice};
use campfire_kit::{Ctx, Error, RateLimit, Result, StatusCode, format, halt};
use jiff::SignedDuration;

use super::auth::{self, ResponseMode};
use super::presenters;
use crate::app::AppCtx;
use crate::concerns::{self, Before, current_user};

/// `rate_limit to: 10, within: 3.minutes, only: :create`
const RATE_LIMIT_TO: u64 = 10;
const RATE_LIMIT_WITHIN: SignedDuration = SignedDuration::from_mins(3);

/// Failed passwords one account takes, whatever addresses they come from. An address gets about 50
/// tries in this time, so one alone can't use them up, and 100 is far too few to guess a password.
const ACCOUNT_LIMIT_TO: u64 = 100;
const ACCOUNT_LIMIT_WITHIN: SignedDuration = SignedDuration::from_mins(15);

const REJECTION: &str = "Too many requests or unauthorized.";

/// `allow_unauthenticated_access only: %i[ new create ]`, `before_action :ensure_user_exists, only: :new`.
/// The sign-in page is the SPA's (`/app/session/new`), with this request's query string.
pub async fn new(c: &mut Ctx) -> Result {
    auth::before_actions(
        c,
        "sessions#new",
        Before::default().allow_unauthenticated_access(),
        ResponseMode::Html,
    )
    .await?;
    ensure_user_exists(c).await?;
    // Our Rails app: background polls redirected to sign in keep their JSON Accept header, and
    // get a 401 (`format.json { head :unauthorized }`) rather than UnknownFormat's 406.
    if *c.respond_to(&[&format::HTML, &format::JSON])? == format::JSON {
        return Ok(c.head(StatusCode::UNAUTHORIZED));
    }
    concerns::redirect_to_signed_out_spa(c, "/app/session/new", StatusCode::FOUND)
}

/// A sign-in form posted from a page loaded before the cutover goes to the SPA's sign-in page
/// unread: no attempt is made with it, and nothing is counted against the rate limit.
pub async fn create(c: &mut Ctx) -> Result {
    concerns::redirect_to_signed_out_spa(c, "/app/session/new", StatusCode::SEE_OTHER)
}

pub async fn create_json(c: &mut Ctx) -> Result {
    let result = create_response(c, ResponseMode::Json).await;
    auth::complete(c, result)
}

async fn create_response(c: &mut Ctx, mode: ResponseMode) -> Result {
    auth::before_actions(
        c,
        "sessions#create",
        Before::default().allow_unauthenticated_access(),
        mode,
    )
    .await?;
    if mode == ResponseMode::Json {
        let body: campfire_api_types::PasswordSignIn = match auth::body(c).await {
            Ok(body) => body,
            Err(error) => {
                rate_limit(c, mode).await?;
                return Err(error);
            }
        };
        c.params.insert(
            "email_address",
            campfire_kit::Param::Str(body.email_address),
        );
        c.params
            .insert("password", campfire_kit::Param::Str(body.password));
    }
    rate_limit(c, mode).await?;

    let email_address = c.param_str("email_address").map(str::to_string);
    let password = c.param_str("password").map(str::to_string);
    let user = match (email_address, password) {
        (Some(email_address), Some(password)) => {
            let by = account_limit_key(c, &email_address).await?;
            if c.rate_limited(&account_limit_rule(), Some(&by))? {
                return render_rejection(c, StatusCode::TOO_MANY_REQUESTS, mode).await;
            }
            let user = concerns::authenticate_by(c, email_address, password).await?;
            if user.is_some() {
                c.refund_rate_limit(&account_limit_rule(), &by);
            }
            user
        }
        _ => None,
    };

    match user {
        Some((user, proof)) => {
            super::two_factor::begin_session_response(
                c,
                user,
                crate::authentication::PASSWORD_SIGN_IN,
                Some(proof),
                mode,
            )
            .await
        }
        None => render_rejection(c, StatusCode::UNAUTHORIZED, mode).await,
    }
}

pub async fn destroy(c: &mut Ctx) -> Result {
    destroy_response(c, ResponseMode::Html).await
}

pub async fn destroy_json(c: &mut Ctx) -> Result {
    let result = destroy_response(c, ResponseMode::Json).await;
    auth::complete(c, result)
}

async fn destroy_response(c: &mut Ctx, mode: ResponseMode) -> Result {
    auth::before_actions(c, "sessions#destroy", Before::default(), mode).await?;
    if mode == ResponseMode::Json {
        let body: campfire_api_types::SignOut = auth::body(c).await?;
        c.params.remove("push_subscription_endpoint");
        if let Some(endpoint) = body.push_subscription_endpoint {
            c.params.insert(
                "push_subscription_endpoint",
                campfire_kit::Param::Str(endpoint),
            );
        }
    }
    let push = remove_push_subscription(c).await?;
    concerns::terminate_current_session(c).await?;
    let root = c.url_for(&campfire_routes::root());
    mode.signed_out(c, &root, push)
}

/// `redirect_to first_run_url if User.none?`
async fn ensure_user_exists(c: &mut Ctx) -> Result<()> {
    let none = c
        .app()
        .db
        .read(presenters::accounts::no_users)
        .await
        .map_err(Error::internal)?;
    if none {
        let first_run = concerns::auth_page_url(c, "/app/first_run", &campfire_routes::first_run());
        return halt(c.redirect_to(&first_run)?);
    }
    Ok(())
}

/// `flash.now[:alert] = "Too many requests or unauthorized."; render :new, status:`
async fn render_rejection(c: &mut Ctx, status: StatusCode, mode: ResponseMode) -> Result {
    record_sign_in_failure(
        c,
        "password",
        c.params
            .get("email_address")
            .map(|p| {
                p.to_s()
                    .unwrap_or_else(|| campfire_richtext::ruby::json_value_inspect(&p.to_json()))
            })
            .unwrap_or_default(),
    )
    .await?;
    c.flash().now("alert", REJECTION);
    if mode == ResponseMode::Json {
        return auth::field_error(c, status, "base", REJECTION);
    }
    concerns::redirect_to_signed_out_spa(c, "/app/session/new", StatusCode::FOUND)
}

pub async fn record_sign_in_failure(c: &Ctx, method: &'static str, email: String) -> Result<()> {
    let context = super::two_factor::audit_context(c)?;
    c.app()
        .db
        .write(move |tx| {
            campfire_db::models::audit_log::AuditLog::record_sign_in_failure(
                tx, &email, method, &context,
            )?;
            Ok(())
        })
        .await
        .map_err(Error::internal)
}

/// What signing out did with the push subscription endpoint the request named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushRelease {
    /// The request named no endpoint.
    NotNamed,
    /// The signed-in person had no saved subscription to it (removed elsewhere already).
    NotFound,
    /// Removed the saved subscription of `owner_id`, the person the session belonged to.
    Removed { owner_id: i64 },
}

/// `Push::Subscription.destroy_by(endpoint: params[:push_subscription_endpoint], user_id: Current.user.id)`.
pub(crate) async fn remove_push_subscription(c: &mut Ctx) -> Result<PushRelease> {
    let Some(endpoint) = c
        .param_str("push_subscription_endpoint")
        .map(str::to_string)
    else {
        return Ok(PushRelease::NotNamed);
    };
    let Some(user_id) = current_user(c).map(|user| user.id) else {
        return Ok(PushRelease::NotFound);
    };
    let removed = c
        .app()
        .db
        .write(move |tx| PushSubscription::destroy_by_endpoint(tx, user_id, &endpoint))
        .await
        .map_err(Error::internal)?;
    Ok(if removed {
        PushRelease::Removed { owner_id: user_id }
    } else {
        PushRelease::NotFound
    })
}

// --- Rate limiting ---------------------------------------------------------------------------------

/// `rate_limit to: 10, within: 3.minutes, only: :create, with: -> { render_rejection :too_many_requests }`
pub fn rate_limit_rule() -> RateLimit {
    RateLimit::new("sessions", RATE_LIMIT_TO, RATE_LIMIT_WITHIN)
}

/// Failed password sign-ins per account. Google sign-in, sign-in links and password resets don't
/// count and stay open.
fn account_limit_rule() -> RateLimit {
    RateLimit::new("sessions", ACCOUNT_LIMIT_TO, ACCOUNT_LIMIT_WITHIN).named("account")
}

/// Who the account limit counts by: the account the address names, or the address itself when it
/// names none, so both are refused alike. A browser the member has signed in from before has a
/// counter of its own, which other people's failures don't touch, and so does a new password, for
/// who resets it to get in.
async fn account_limit_key(c: &mut Ctx, email_address: &str) -> Result<String> {
    let address = email_address.to_owned();
    let device_id = c.cookies.signed("device_id");
    let account = c
        .app()
        .db
        .read_snapshot(move |conn| {
            let Some(found) = User::find_active_by_sign_in_address(conn, &address)? else {
                return Ok(None);
            };
            let device_id = match device_id {
                Some(id) if UserDevice::known(conn, found.user.id, &id)? => Some(id),
                _ => None,
            };
            let password = found.user.password_digest.unwrap_or_default();
            Ok(Some((found.user.id, password, device_id)))
        })
        .await
        .map_err(Error::internal)?;
    Ok(match account {
        Some((id, password, device_id)) => {
            format!("{id}:{password}:{}", device_id.unwrap_or_default())
        }
        None => email_address.trim().to_lowercase(),
    })
}

async fn rate_limit(c: &mut Ctx, mode: ResponseMode) -> Result<()> {
    if c.rate_limited(&rate_limit_rule(), None)? {
        return halt(render_rejection(c, StatusCode::TOO_MANY_REQUESTS, mode).await?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_like_the_reference() {
        static VECTORS: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
        let vectors = VECTORS.get_or_init(|| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../vectors/kit_security.json");
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            serde_json::from_str(&text).unwrap()
        });
        assert_eq!(
            rate_limit_rule().cache_key("10.3.0.1"),
            vectors["rate_limit"]["cache_key"].as_str().unwrap()
        );
    }
}
